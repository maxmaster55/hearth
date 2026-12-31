//! The storage page's disks. `lsblk` and `findmnt` are read here; mounting,
//! unmounting and USB auto-mount go through `hearth-priv`
//! (`privileged.rs`), which checks every request again. A mount or an
//! unmount is a staged change (kit's `stage`): it is undone unless the
//! admin keeps it in time, so a wrong unmount puts itself back. Changes to
//! Samba's shares (`shares.rs`) wait in the same place, so one storage
//! change waits at a time.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hearth_kit::host::output;
use hearth_kit::places::{self, LOCAL_FS, MOUNT_BASE, UNIT_DIR};
use hearth_kit::stage::{confirm_time, Staged};
use hearth_proto::{AppState, BlockDev, MountPoint, ServerMsg, Storage, StorageChange};
use serde_json::{json, Value};

use crate::privileged::{ask, ask_how_far};
use crate::shares::{self, Samba};
use crate::{apps, preflight, Shared};

/// Seconds a change waits for Keep; tests shorten it.
const CONFIRM_VAR: &str = "HEARTH_CONFIRM_SECS";
/// The devmon instance that mounts USB disks, and where systemd records
/// that it is enabled. The udevil package ships the template.
const DEVMON_WANTS: &str = "/etc/systemd/system/multi-user.target.wants/devmon@hearth.service";
const DEVMON_TEMPLATES: [&str; 2] = [
    "/usr/lib/systemd/system/devmon@.service",
    "/lib/systemd/system/devmon@.service",
];
pub const WAITING: &str = "Keep or undo the last storage change first.";

/// Mounts by mount point: the source and its file system type.
pub type Mounts = BTreeMap<String, (String, String)>;

/// What a staged change touched: the mounts it made or took away, the
/// pool's members when it changed the pool, and Samba's shares when it
/// changed them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Touched {
    pub mounts: Mounts,
    pub pool: Option<Vec<String>>,
    pub samba: Option<Samba>,
}

/// The disk change waiting for Keep, if any.
pub type Staging = tokio::sync::Mutex<Staged<Touched>>;

pub fn staging() -> Staging {
    tokio::sync::Mutex::new(Staged::new(Touched::default()))
}

/// Where the helper's units are; `HEARTH_UNIT_DIR` points elsewhere, for
/// tests.
fn unit_dir() -> PathBuf {
    std::env::var_os("HEARTH_UNIT_DIR")
        .filter(|d| !d.is_empty())
        .map_or_else(|| PathBuf::from(UNIT_DIR), PathBuf::from)
}

/// The pool's members, from the unit the helper wrote for the data root.
fn pool_members(data_root: &Path) -> Vec<String> {
    let unit = unit_dir().join(places::unit_name(&real(data_root)));
    places::pool_members(&std::fs::read_to_string(unit).unwrap_or_default())
}

/// The helper request that makes the pool at `data_root` hold `members`,
/// or removes it when there are none.
fn pool_request(data_root: &Path, members: &[String]) -> Value {
    let pools = if members.is_empty() {
        json!([])
    } else {
        json!([{ "mount_point": data_root, "members": members }])
    };
    json!({ "op": "write_mount", "pools": pools })
}

type Reply = Result<Vec<ServerMsg>, String>;

/// The storage wait, once nothing waits in it: one change at a time.
pub async fn idle(shared: &Shared) -> Result<tokio::sync::MutexGuard<'_, Staged<Touched>>, String> {
    let staged = shared.mounts.lock().await;
    if staged.waiting().is_some() {
        return Err(WAITING.into());
    }
    Ok(staged)
}

pub fn allowed(shared: &Shared) -> Result<(), String> {
    if shared.config.caps.mount {
        Ok(())
    } else {
        Err("Disk controls are off. Start hearthd with --allow-mount to enable them.".into())
    }
}

/// The devices in `lsblk --json --bytes --paths` output, each disk followed
/// by what is on it. Loop devices, optical drives and RAM disks are left
/// out; they are not storage to mount.
pub fn parse_lsblk(json: &Value, data_root: &Path) -> Vec<BlockDev> {
    fn text(value: &Value) -> String {
        value.as_str().unwrap_or_default().trim().to_owned()
    }
    fn walk(devices: &Value, parent: &str, usb: bool, data_root: &Path, out: &mut Vec<BlockDev>) {
        for device in devices.as_array().into_iter().flatten() {
            let path = text(&device["name"]);
            let kind = text(&device["type"]);
            let skip = matches!(kind.as_str(), "loop" | "rom")
                || path.starts_with("/dev/zram")
                || path.starts_with("/dev/ram");
            // A volume on two disks (RAID, LVM) is listed under each.
            if skip || out.iter().any(|d| d.path == path) {
                continue;
            }
            let usb = usb || device["tran"].as_str() == Some("usb");
            // Newer lsblk lists `mountpoints`, older `mountpoint`. Swap
            // shows as `[SWAP]`, which is not a place.
            let points = match device["mountpoints"].as_array() {
                Some(points) => points.clone(),
                None => vec![device["mountpoint"].clone()],
            };
            let mounts: Vec<MountPoint> = points
                .iter()
                .filter_map(Value::as_str)
                .filter(|p| p.starts_with('/'))
                .map(|p| MountPoint {
                    path: p.to_owned(),
                    // Where Hearth could mount it back, should the
                    // unmount be undone.
                    hearth: places::disk_place(Some(data_root), Path::new(p)),
                })
                .collect();
            let children = &device["children"];
            let whole = children.as_array().is_none_or(|c| c.is_empty());
            let fstype = text(&device["fstype"]);
            let kind_ok = places::mountable_kind(&kind, !whole);
            let size = &device["size"];
            out.push(BlockDev {
                mountable: kind_ok && mounts.is_empty() && LOCAL_FS.contains(&fstype.as_str()),
                formattable: kind == "part"
                    && whole
                    && mounts.is_empty()
                    && fstype.is_empty()
                    && places::data_partition(device["parttype"].as_str().unwrap_or_default()),
                path: path.clone(),
                kind,
                parent: parent.to_owned(),
                // Older lsblk writes numbers as strings.
                size: size
                    .as_u64()
                    .or_else(|| size.as_str()?.parse().ok())
                    .unwrap_or(0),
                fstype,
                label: text(&device["label"]),
                model: text(&device["model"]),
                usb,
                mounts,
            });
            walk(children, &path, usb, data_root, out);
        }
    }
    let mut out = Vec::new();
    walk(&json["blockdevices"], "", false, data_root, &mut out);
    out
}

/// What is mounted at `target` in `findmnt --json --list` output: its
/// source and type. The last entry wins, since a later mount covers an
/// earlier one.
pub fn mounted_at(json: &Value, target: &str) -> Option<(String, String)> {
    json["filesystems"]
        .as_array()?
        .iter()
        .rev()
        .find(|fs| fs["target"].as_str() == Some(target))
        .map(|fs| {
            let field = |key: &str| fs[key].as_str().unwrap_or_default().to_owned();
            (field("source"), field("fstype"))
        })
}

/// The helper requests that take the machine from `from` to `to`:
/// unmount what `to` lacks, mount what `from` lacks, set the pool, then
/// give Samba its shares and have it read them.
pub fn requests(from: &Touched, to: &Touched, data_root: &Path) -> Vec<Value> {
    let gone = from
        .mounts
        .iter()
        .filter(|(target, mount)| to.mounts.get(*target) != Some(mount))
        .map(|(target, _)| json!({ "op": "umount", "target": target }));
    let new = to
        .mounts
        .iter()
        .filter(|(target, mount)| from.mounts.get(*target) != Some(mount))
        .map(|(target, (source, fstype))| {
            json!({ "op": "mount", "source": source, "target": target, "fstype": fstype })
        });
    let pool = to
        .pool
        .as_ref()
        .filter(|members| from.pool.as_ref() != Some(*members))
        .map(|members| pool_request(data_root, members));
    let samba = to
        .samba
        .as_ref()
        .filter(|samba| from.samba.as_ref() != Some(*samba))
        .into_iter()
        .flat_map(|samba| [shares::samba_request(samba), json!({ "op": "smbcontrol" })]);
    gone.chain(new).chain(pool).chain(samba).collect()
}

/// Takes the machine from `from` to `to`, and records Samba's shares once
/// Samba has them.
pub async fn go(shared: &Shared, from: &Touched, to: &Touched) -> Result<(), String> {
    for mut request in requests(from, to, &shared.config.data_root) {
        match (request["op"].as_str(), request["fstype"].as_str()) {
            (Some("mount"), Some("cifs")) => shares::add_login(shared, &mut request)?,
            // Samba not running reads the file when it starts; the
            // change stands.
            (Some("smbcontrol"), _) => {
                if let Err(e) = ask(request).await {
                    shared.emit(
                        None,
                        format!(
                            "Samba did not reload ({e}); it reads the shares when it next starts."
                        ),
                    );
                }
                continue;
            }
            _ => {}
        }
        ask(request).await?;
    }
    if let Some(samba) = &to.samba {
        shares::record(shared, samba);
    }
    Ok(())
}

/// Everything mounted now, from `findmnt --json --list`.
pub async fn findmnt() -> Result<Value, String> {
    let list = output(
        "findmnt",
        &["--json", "--list", "--output", "TARGET,SOURCE,FSTYPE"],
    )
    .await?;
    serde_json::from_str(&list).map_err(|e| format!("findmnt's list was not understood: {e}"))
}

async fn devices(data_root: &Path) -> Result<Vec<BlockDev>, String> {
    const COLUMNS: &str = "NAME,TYPE,SIZE,FSTYPE,LABEL,MODEL,TRAN,PARTTYPE,MOUNTPOINTS";
    let list = |columns: String| async move {
        output(
            "lsblk",
            &["--json", "--bytes", "--paths", "--output", &columns],
        )
        .await
    };
    let text = match list(COLUMNS.to_owned()).await {
        Ok(text) => text,
        // util-linux before 2.37 knows MOUNTPOINT only.
        Err(_) => list(COLUMNS.replace("MOUNTPOINTS", "MOUNTPOINT")).await?,
    };
    let json =
        serde_json::from_str(&text).map_err(|e| format!("lsblk's list was not understood: {e}"))?;
    Ok(parse_lsblk(&json, data_root))
}

/// Whether USB disks mount on their own: devmon for `hearth` is enabled.
/// `None` when the udevil package that brings devmon is not installed.
fn usb_automount() -> Option<bool> {
    if Path::new(DEVMON_WANTS).exists() {
        Some(true)
    } else if DEVMON_TEMPLATES.iter().any(|t| Path::new(t).exists()) {
        Some(false)
    } else {
        None
    }
}

/// The storage page as it is now.
pub async fn storage(shared: &Shared) -> Result<ServerMsg, String> {
    let devices = devices(&shared.config.data_root).await?;
    let staged = shared.mounts.lock().await;
    let change = staged.waiting().map(|left| StorageChange {
        text: staged.note().unwrap_or_default().to_owned(),
        seconds_left: left.as_millis().div_ceil(1000) as u64,
    });
    Ok(ServerMsg::Storage(Storage {
        devices,
        usb_automount: usb_automount(),
        mount_base: MOUNT_BASE.into(),
        data_root: shared.config.data_root.display().to_string(),
        pool: pool_members(&shared.config.data_root),
        change,
        shares: shares::state(shared).await,
    }))
}

/// Tells every open browser how storage stands now.
pub async fn broadcast(shared: &Shared) {
    match storage(shared).await {
        // No receivers just means no browser is open.
        Ok(message) => {
            let _ = shared.wire.send(message);
        }
        Err(e) => hearth_kit::log!("storage: {e}"),
    }
}

pub async fn page(shared: &Arc<Shared>) -> Reply {
    allowed(shared)?;
    Ok(vec![storage(shared).await?])
}

/// Records an applied change and starts its wait. When nobody keeps it in
/// time, the timer goes back.
pub fn stage(
    shared: &Arc<Shared>,
    staged: &mut Staged<Touched>,
    before: Touched,
    after: Touched,
    note: String,
) {
    let wait = confirm_time(CONFIRM_VAR);
    // The numbering goes on from earlier changes, so the timer of one
    // that was kept or undone never takes this one back.
    staged.rebase(before);
    let Some(generation) = staged.applied_now(after, note, wait) else {
        // Callers refuse while a change waits; nothing to time.
        return;
    };
    let shared = shared.clone();
    tokio::spawn(async move {
        tokio::time::sleep(wait).await;
        let mut staged = shared.mounts.lock().await;
        let now = staged.applied().clone();
        let note = staged.note().unwrap_or_default().to_owned();
        let Some(previous) = staged.take_back_if(generation) else {
            return;
        };
        let text = match go(&shared, &now, &previous).await {
            Ok(()) => format!("Undone because it was not kept: {note}."),
            Err(e) => format!("Undoing \"{note}\" failed: {e}"),
        };
        drop(staged);
        shared.emit(None, text);
        broadcast(&shared).await;
    });
}

pub async fn mount(shared: &Arc<Shared>, device: String, target: String) -> Reply {
    allowed(shared)?;
    let target = target.trim().to_owned();
    if !target.starts_with('/') {
        return Err("Give the full path of the folder to mount on.".into());
    }
    let mut staged = idle(shared).await?;
    let devices = devices(&shared.config.data_root).await?;
    let found = devices
        .iter()
        .find(|d| d.path == device)
        .ok_or_else(|| format!("{device} is not a disk this machine lists."))?;
    if !found.mountable {
        return Err(format!(
            "{device} is mounted already, or holds no file system Hearth mounts."
        ));
    }
    let fstype = found.fstype.clone();
    ask(json!({ "op": "mount", "source": device, "target": target, "fstype": fstype }))
        .await
        .map_err(|e| format!("{device} was not mounted: {e}"))?;
    let note = format!("{device} mounted at {target}");
    let after = Touched {
        mounts: Mounts::from([(target, (device, fstype))]),
        ..Touched::default()
    };
    stage(shared, &mut staged, Touched::default(), after, note.clone());
    drop(staged);
    shared.emit(None, format!("{note}. Keep it, or it is undone."));
    broadcast(shared).await;
    Ok(Vec::new())
}

/// The real path, when it exists.
fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_owned())
}

/// Whether unmounting `target` could pull the app folders or app data from
/// under running apps: it is the stacks folder or the data root, holds
/// one, or is inside one.
fn holds_apps(shared: &Shared, target: &Path) -> bool {
    let target = real(target);
    [&shared.config.stacks, &shared.config.data_root]
        .into_iter()
        .map(|dir| real(dir))
        .any(|dir| dir.starts_with(&target) || target.starts_with(&dir))
}

/// Any app, managed or not: a container Hearth did not install can still
/// bind a folder on the data root.
fn apps_running(shared: &Shared) -> bool {
    shared
        .snapshot
        .borrow()
        .apps
        .iter()
        .any(|app| app.state != AppState::Stopped)
}

pub async fn unmount(shared: &Arc<Shared>, target: String) -> Reply {
    allowed(shared)?;
    if Path::new(&target) == Path::new("/") {
        return Err("/ is the system's own disk; Hearth never unmounts it.".into());
    }
    let mut staged = idle(shared).await?;
    if holds_apps(shared, Path::new(&target)) && apps_running(shared) {
        return Err(format!(
            "{target} holds your apps' folders or data. Stop the apps first."
        ));
    }
    // Only where an undo could mount it back.
    if !places::disk_place(Some(&shared.config.data_root), Path::new(&target)) {
        return Err(format!(
            "Hearth unmounts only folders in {MOUNT_BASE} or directly in the data root."
        ));
    }
    if pool_members(&shared.config.data_root).contains(&target) {
        return Err(format!(
            "{target} is in the pool. Take it out of the pool first."
        ));
    }
    let list = findmnt().await?;
    let (source, fstype) =
        mounted_at(&list, &target).ok_or_else(|| format!("Nothing is mounted at {target}."))?;
    // `/dev/sda1[/home]`: a subvolume or a bind mount, which a plain mount
    // would not put back; nor would one of a type Hearth does not mount.
    let fstype = places::mount_type(&fstype).filter(|_| !source.contains('['));
    // A share on another machine goes back only with the login Hearth
    // keeps for it.
    let fstype = fstype.filter(|f| *f != "cifs" || shares::remote_at(shared, &target).is_some());
    let Some(fstype) = fstype.map(str::to_owned) else {
        return Err(format!(
            "Hearth could not mount {target} back if asked, so unmount it by hand."
        ));
    };
    ask(json!({ "op": "umount", "target": target }))
        .await
        .map_err(|e| format!("{target} was not unmounted: {e}"))?;
    let note = format!("{source} unmounted from {target}");
    let before = Touched {
        mounts: Mounts::from([(target, (source, fstype))]),
        ..Touched::default()
    };
    stage(
        shared,
        &mut staged,
        before,
        Touched::default(),
        note.clone(),
    );
    drop(staged);
    shared.emit(None, format!("{note}. Keep it, or it is mounted again."));
    broadcast(shared).await;
    Ok(Vec::new())
}

/// Keeps the waiting change, or undoes it now.
pub async fn keep(shared: &Arc<Shared>, keep: bool) -> Reply {
    allowed(shared)?;
    let mut staged = shared.mounts.lock().await;
    let note = staged
        .note()
        .ok_or("No disk change is waiting.")?
        .to_owned();
    let text = if keep {
        staged.keep();
        format!("Kept: {note}.")
    } else {
        // Recorded as undone only once it is: on failure the change still
        // waits, for Keep, another try, or its timer.
        let (now, previous) = (staged.applied().clone(), staged.kept().clone());
        if let Err(e) = go(shared, &now, &previous).await {
            drop(staged);
            broadcast(shared).await;
            return Err(format!("\"{note}\" was not undone: {e}"));
        }
        staged.take_back();
        format!("Undone: {note}.")
    };
    drop(staged);
    shared.emit(None, text);
    broadcast(shared).await;
    Ok(Vec::new())
}

/// The managed apps that keep files on one of `members`: a bind source
/// under the data root that exists on that member's disk. An app whose
/// file cannot be read is counted, since it might.
fn apps_on(shared: &Shared, members: &[String]) -> Vec<String> {
    let root = &shared.config.data_root;
    let real_root = real(root);
    apps::scan_stacks(&shared.config.stacks)
        .into_iter()
        .filter(|stack| {
            let host = preflight::Host {
                stack: stack.file.parent().map(Path::to_owned).unwrap_or_default(),
                data_root: root.clone(),
                vars: shared.compose_vars(&stack.id),
                kiri: false,
                taken: Vec::new(),
                own: Vec::new(),
            };
            let sources = std::fs::read_to_string(&stack.file)
                .map_err(|e| e.to_string())
                .and_then(|text| preflight::bind_sources(&text, &host));
            let Ok(sources) = sources else {
                return true;
            };
            sources
                .iter()
                .filter_map(|s| {
                    s.strip_prefix(root)
                        .or_else(|_| s.strip_prefix(&real_root))
                        .ok()
                })
                .any(|rel| members.iter().any(|m| Path::new(m).join(rel).exists()))
        })
        .map(|stack| stack.id)
        .collect()
}

/// The job key that lets one format run at a time.
const FORMAT_JOB: &str = "format a disk";

/// Formats an empty partition as ext4 (decision 13), as a job, since it
/// can take many minutes, then mounts it at `target` unless that is empty.
pub async fn format(
    shared: &Arc<Shared>,
    device: String,
    confirm: String,
    target: String,
) -> Reply {
    allowed(shared)?;
    if confirm.trim() != device {
        return Err(format!(
            "Type {device} exactly to format it. Nothing was changed."
        ));
    }
    drop(idle(shared).await?);
    // The folder is checked before the disk is wiped, not after.
    let target = target.trim().to_owned();
    if !target.is_empty() {
        let place = Path::new(&target);
        if !places::disk_place(Some(&shared.config.data_root), place) {
            return Err(format!(
                "Mount it in {MOUNT_BASE} or directly in the data root. Nothing was changed."
            ));
        }
        places::empty_or_missing(place).map_err(|e| format!("{e}. Nothing was changed."))?;
    }
    let devices = devices(&shared.config.data_root).await?;
    if !devices.iter().any(|d| d.path == device && d.formattable) {
        return Err(format!(
            "{device} is not an empty data partition, so it is not formatted. Hearth formats only a partition with nothing on it."
        ));
    }
    // Claimed now, so a second press is refused instead of queued.
    drop(
        shared
            .jobs
            .claim(FORMAT_JOB)
            .map_err(|_| "A disk is being formatted already.".to_owned())?,
    );
    let shared = shared.clone();
    tokio::spawn(async move {
        let Ok(claim) = shared.jobs.claim(FORMAT_JOB) else {
            shared.emit(
                None,
                format!("{device} was not formatted: another disk was being formatted."),
            );
            return;
        };
        let request = json!({ "op": "mkfs_ext4", "device": device, "confirm": confirm.trim() });
        let ok = shared
            .jobs
            .run_future(format!("Formatting {device}"), false, async {
                ask(request).await.map(drop)
            })
            .await;
        drop(claim);
        if !ok {
            broadcast(&shared).await;
            return;
        }
        shared.emit(None, format!("{device} was formatted as ext4."));
        if target.is_empty() {
            broadcast(&shared).await;
        } else if let Err(e) = mount(&shared, device.clone(), target).await {
            shared.emit(None, format!("{device} was formatted but not mounted: {e}"));
            broadcast(&shared).await;
        }
    });
    Ok(Vec::new())
}

/// Makes the pool at the data root hold `members`, or removes it when
/// there are none. Waits for Keep like a mount.
pub async fn set_pool(shared: &Arc<Shared>, members: Vec<String>) -> Reply {
    allowed(shared)?;
    let mut wanted: Vec<String> = Vec::new();
    for member in members.iter().map(|m| m.trim().trim_end_matches('/')) {
        if !member.is_empty() && !wanted.iter().any(|w| w == member) {
            wanted.push(member.to_owned());
        }
    }
    if wanted.len() == 1 {
        return Err("A pool needs at least two disks; choose none to remove it.".into());
    }
    let mut staged = idle(shared).await?;
    let root = shared.config.data_root.clone();
    if apps_running(shared) {
        return Err(format!(
            "Stop your apps first: changing the pool remounts {}.",
            root.display()
        ));
    }
    let current = pool_members(&root);
    if current == wanted {
        return Ok(Vec::new());
    }
    let removed: Vec<String> = current
        .iter()
        .filter(|m| !wanted.contains(m))
        .cloned()
        .collect();
    let users = apps_on(shared, &removed);
    if !users.is_empty() {
        return Err(format!(
            "{} keep files on a disk leaving the pool: {}. Move them first.",
            users.join(", "),
            removed.join(", ")
        ));
    }
    // Another program's mergerfs pool at the data root, such as CasaOS's:
    // the helper takes it over, and there is no going back to it.
    let list = findmnt().await?;
    let take_over = current.is_empty()
        && mounted_at(&list, &root.display().to_string())
            .is_some_and(|(_, fstype)| fstype == "fuse.mergerfs");
    if let Err((e, changed)) = ask_how_far(pool_request(&root, &wanted)).await {
        // Half done goes back to the pool before at once; a refusal
        // changed nothing and is left alone.
        if changed && !take_over {
            let _ = ask(pool_request(&root, &current)).await;
        }
        drop(staged);
        broadcast(shared).await;
        return Err(format!("The pool was not changed: {e}"));
    }
    if take_over {
        drop(staged);
        shared.emit(
            None,
            format!(
                "Hearth now runs the pool at {}, joining {}. The pool it replaced cannot be put back from here.",
                root.display(),
                wanted.join(", ")
            ),
        );
        broadcast(shared).await;
        return Ok(Vec::new());
    }
    let note = if wanted.is_empty() {
        format!("the pool at {} removed", root.display())
    } else {
        format!(
            "the pool at {} now joins {}",
            root.display(),
            wanted.join(", ")
        )
    };
    let (before, after) = (
        Touched {
            pool: Some(current),
            ..Touched::default()
        },
        Touched {
            pool: Some(wanted),
            ..Touched::default()
        },
    );
    stage(shared, &mut staged, before, after, note.clone());
    drop(staged);
    shared.emit(None, format!("{note}. Keep it, or it goes back."));
    broadcast(shared).await;
    Ok(Vec::new())
}

pub async fn set_usb(shared: &Arc<Shared>, on: bool) -> Reply {
    allowed(shared)?;
    let word = if on { "on" } else { "off" };
    if let Err(e) = ask(json!({ "op": "usb_automount", "enable": on })).await {
        // The page's switch waits for a fresh state to settle.
        broadcast(shared).await;
        return Err(format!("USB auto-mount was not turned {word}: {e}"));
    }
    shared.emit(None, format!("USB auto-mount is {word}."));
    broadcast(shared).await;
    Ok(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Recorded from `lsblk --json --bytes --paths --output
    /// NAME,TYPE,SIZE,FSTYPE,LABEL,MODEL,TRAN,MOUNTPOINTS` with a USB stick in.
    const LSBLK: &str = r#"{
       "blockdevices": [
          {"name":"/dev/loop0", "type":"loop", "size":4096, "fstype":"squashfs", "label":null, "model":null, "tran":null, "mountpoints":["/snap/core/1"]},
          {"name":"/dev/sda", "type":"disk", "size":512110190592, "fstype":null, "label":null, "model":"Samsung SSD 860", "tran":"sata", "mountpoints":[null],
             "children": [
                {"name":"/dev/sda1", "type":"part", "size":536870912, "fstype":"vfat", "label":null, "model":null, "tran":null, "mountpoints":["/boot/efi"]},
                {"name":"/dev/sda2", "type":"part", "size":511571132416, "fstype":"ext4", "label":null, "model":null, "tran":null, "mountpoints":["/"]},
                {"name":"/dev/sda4", "type":"part", "size":1048576, "fstype":null, "parttype":"21686148-6449-6e6f-744e-656564454649", "label":null, "model":null, "tran":null, "mountpoints":[null]},
                {"name":"/dev/sda3", "type":"part", "size":2147483648, "fstype":"swap", "label":null, "model":null, "tran":null, "mountpoints":["[SWAP]"]}
             ]
          },
          {"name":"/dev/sdb", "type":"disk", "size":32010928128, "fstype":null, "label":null, "model":"Ultra Fit", "tran":"usb", "mountpoints":[null],
             "children": [
                {"name":"/dev/sdb1", "type":"part", "size":32009879552, "fstype":"exfat", "label":"PHOTOS", "model":null, "tran":null, "mountpoints":[null]},
                {"name":"/dev/sdb2", "type":"part", "size":1048576, "fstype":null, "parttype":"0x83", "label":null, "model":null, "tran":null, "mountpoints":[null]}
             ]
          },
          {"name":"/dev/sdc", "type":"disk", "size":"4000787030016", "fstype":"ext4", "label":"media", "model":"WDC WD40", "tran":"sata", "mountpoint":"/mnt/hearth/media"},
          {"name":"/dev/sr0", "type":"rom", "size":1073741312, "fstype":null, "label":null, "model":"DVD", "tran":"sata", "mountpoints":[null]}
       ]
    }"#;

    const FINDMNT: &str = r#"{
       "filesystems": [
          {"target":"/", "source":"/dev/sda2", "fstype":"ext4"},
          {"target":"/mnt/hearth/media", "source":"/dev/sdc", "fstype":"ext4"},
          {"target":"/srv/home", "source":"/dev/sda2[/home]", "fstype":"ext4"},
          {"target":"/mnt/hearth/media", "source":"nas:/media", "fstype":"nfs4"}
       ]
    }"#;

    #[test]
    fn lsblk_lists_disks_and_what_is_on_them() {
        let devices = parse_lsblk(&serde_json::from_str(LSBLK).unwrap(), Path::new("/DATA"));
        let paths: Vec<&str> = devices.iter().map(|d| d.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "/dev/sda",
                "/dev/sda1",
                "/dev/sda2",
                "/dev/sda4",
                "/dev/sda3",
                "/dev/sdb",
                "/dev/sdb1",
                "/dev/sdb2",
                "/dev/sdc"
            ],
            "no loop devices or optical drives"
        );
        let by = |path: &str| devices.iter().find(|d| d.path == path).unwrap();
        let stick = by("/dev/sdb1");
        assert!(stick.usb && stick.mountable, "the USB partition is free");
        assert_eq!(
            (stick.parent.as_str(), stick.label.as_str()),
            ("/dev/sdb", "PHOTOS")
        );
        assert!(!by("/dev/sda2").mountable && !by("/dev/sda2").mounts[0].hearth);
        assert!(by("/dev/sda3").mounts.is_empty(), "swap is not a place");
        assert!(
            !by("/dev/sda3").mountable,
            "swap is not a file system to mount"
        );
        assert!(!by("/dev/sdb").mountable, "a disk with partitions is not");
        // Only a partition with nothing on it may be formatted.
        assert!(by("/dev/sdb2").formattable && !by("/dev/sdb2").mountable);
        assert!(
            !by("/dev/sda4").formattable,
            "a BIOS boot partition looks empty but is not data"
        );
        for taken in [
            "/dev/sdb",
            "/dev/sdb1",
            "/dev/sda2",
            "/dev/sda3",
            "/dev/sdc",
        ] {
            assert!(!by(taken).formattable, "{taken}");
        }
        // An older lsblk: one `mountpoint`, sizes as text.
        let whole = by("/dev/sdc");
        assert_eq!(whole.size, 4_000_787_030_016);
        assert_eq!(whole.mounts[0].path, "/mnt/hearth/media");
        assert!(whole.mounts[0].hearth);
    }

    #[test]
    fn findmnt_names_what_is_mounted_last() {
        let list = serde_json::from_str(FINDMNT).unwrap();
        assert_eq!(
            mounted_at(&list, "/"),
            Some(("/dev/sda2".into(), "ext4".into()))
        );
        assert_eq!(
            mounted_at(&list, "/mnt/hearth/media"),
            Some(("nas:/media".into(), "nfs4".into()))
        );
        assert_eq!(mounted_at(&list, "/mnt/hearth/none"), None);
    }

    #[test]
    fn going_back_reverses_the_change() {
        let root = Path::new("/DATA");
        let usb = Touched {
            mounts: Mounts::from([(
                "/mnt/hearth/usb".to_owned(),
                ("/dev/sdb1".to_owned(), "exfat".to_owned()),
            )]),
            ..Touched::default()
        };
        let none = Touched::default();
        // Undoing a mount unmounts; undoing an unmount mounts again.
        assert_eq!(
            requests(&usb, &none, root),
            [json!({ "op": "umount", "target": "/mnt/hearth/usb" })]
        );
        assert_eq!(
            requests(&none, &usb, root),
            [
                json!({ "op": "mount", "source": "/dev/sdb1", "target": "/mnt/hearth/usb", "fstype": "exfat" })
            ]
        );
        assert!(requests(&usb, &usb, root).is_empty());
        // Undoing a pool writes the members it had, or none.
        let pool = |members: &[&str]| Touched {
            pool: Some(members.iter().map(|m| m.to_string()).collect()),
            ..Touched::default()
        };
        assert_eq!(
            requests(&pool(&["/mnt/hearth/a", "/mnt/hearth/b"]), &pool(&[]), root),
            [json!({ "op": "write_mount", "pools": [] })]
        );
        assert_eq!(
            requests(&pool(&[]), &pool(&["/mnt/hearth/a", "/mnt/hearth/b"]), root),
            [json!({ "op": "write_mount", "pools": [
                { "mount_point": "/DATA", "members": ["/mnt/hearth/a", "/mnt/hearth/b"] }
            ]})]
        );
        // Undoing a share writes Samba's file as it was, then reloads.
        let samba = |mac: bool| Touched {
            samba: Some(Samba {
                shares: Vec::new(),
                mac,
            }),
            ..Touched::default()
        };
        assert_eq!(
            requests(&samba(true), &samba(false), root),
            [
                json!({ "op": "samba_conf", "shares": [], "mac": false }),
                json!({ "op": "smbcontrol" })
            ]
        );
        assert!(requests(&samba(true), &samba(true), root).is_empty());
    }
}
