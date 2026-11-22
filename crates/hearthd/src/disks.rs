//! The storage page's disks. `lsblk` and `findmnt` are read here; mounting,
//! unmounting and USB auto-mount go through `hearth-priv`
//! (`privileged.rs`), which checks every request again. A mount or an
//! unmount is a staged change (kit's `stage`): it is undone unless the
//! admin keeps it in time, so a wrong unmount puts itself back.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hearth_kit::host::output;
use hearth_kit::stage::{confirm_time, Staged};
use hearth_proto::{AppState, BlockDev, MountPoint, ServerMsg, Storage, StorageChange};
use serde_json::{json, Value};

use crate::privileged::ask;
use crate::Shared;

/// Where new mounts go. The helper allows this and the data root.
pub const MOUNT_BASE: &str = "/mnt/hearth";
/// Seconds a change waits for Keep; tests shorten it.
const CONFIRM_VAR: &str = "HEARTH_CONFIRM_SECS";
/// File systems the helper mounts from a local device.
const MOUNTABLE: [&str; 6] = ["ext4", "xfs", "btrfs", "vfat", "exfat", "ntfs"];
/// The devmon instance that mounts USB disks, and where systemd records
/// that it is enabled. The udevil package ships the template.
const DEVMON_WANTS: &str = "/etc/systemd/system/multi-user.target.wants/devmon@hearth.service";
const DEVMON_TEMPLATES: [&str; 2] = [
    "/usr/lib/systemd/system/devmon@.service",
    "/lib/systemd/system/devmon@.service",
];
const WAITING: &str = "Keep or undo the last disk change first.";

/// What a staged change mounted or unmounted, by mount point: the source
/// and its file system type.
pub type Mounts = BTreeMap<String, (String, String)>;
/// The disk change waiting for Keep, if any.
pub type Staging = tokio::sync::Mutex<Staged<Mounts>>;

pub fn staging() -> Staging {
    tokio::sync::Mutex::new(Staged::new(Mounts::new()))
}

type Reply = Result<Vec<ServerMsg>, String>;

fn allowed(shared: &Shared) -> Result<(), String> {
    if shared.config.caps.mount {
        Ok(())
    } else {
        Err("Disk controls are off. Start hearthd with --allow-mount to enable them.".into())
    }
}

/// Whether Hearth may unmount `path`: inside [`MOUNT_BASE`] or the data
/// root, not either one itself. The helper holds the same rule.
fn hearth_place(path: &str, data_root: &Path) -> bool {
    let path = Path::new(path);
    (path.starts_with(MOUNT_BASE) && path != Path::new(MOUNT_BASE))
        || (path.starts_with(data_root) && path != data_root)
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
                    hearth: hearth_place(p, data_root),
                })
                .collect();
            let children = &device["children"];
            let whole = children.as_array().is_none_or(|c| c.is_empty());
            let fstype = text(&device["fstype"]);
            // What the helper takes: a partition or volume, or a whole
            // disk that holds a file system and no partitions.
            let kind_ok = match kind.as_str() {
                "part" | "crypt" | "lvm" => true,
                "disk" => whole,
                _ => false,
            };
            let size = &device["size"];
            out.push(BlockDev {
                mountable: kind_ok && mounts.is_empty() && MOUNTABLE.contains(&fstype.as_str()),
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

/// The helper requests that take the machine from mounts `from` to `to`:
/// unmount what `to` lacks, then mount what `from` lacks.
pub fn requests(from: &Mounts, to: &Mounts) -> Vec<Value> {
    let gone = from
        .iter()
        .filter(|(target, mount)| to.get(*target) != Some(mount))
        .map(|(target, _)| json!({ "op": "umount", "target": target }));
    let new = to
        .iter()
        .filter(|(target, mount)| from.get(*target) != Some(mount))
        .map(|(target, (source, fstype))| {
            json!({ "op": "mount", "source": source, "target": target, "fstype": fstype })
        });
    gone.chain(new).collect()
}

async fn go(from: &Mounts, to: &Mounts) -> Result<(), String> {
    for request in requests(from, to) {
        ask(request).await?;
    }
    Ok(())
}

async fn devices(data_root: &Path) -> Result<Vec<BlockDev>, String> {
    const COLUMNS: &str = "NAME,TYPE,SIZE,FSTYPE,LABEL,MODEL,TRAN,MOUNTPOINTS";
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
        seconds_left: left.as_secs(),
    });
    Ok(ServerMsg::Storage(Storage {
        devices,
        usb_automount: usb_automount(),
        mount_base: MOUNT_BASE.into(),
        change,
    }))
}

/// Tells every open browser how storage stands now.
async fn broadcast(shared: &Shared) {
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
fn stage(
    shared: &Arc<Shared>,
    staged: &mut Staged<Mounts>,
    before: Mounts,
    after: Mounts,
    note: String,
) {
    let wait = confirm_time(CONFIRM_VAR);
    *staged = Staged::new(before);
    let Some(generation) = staged.applied_now(after, note, wait) else {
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
        let text = match go(&now, &previous).await {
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
    let mut staged = shared.mounts.lock().await;
    if staged.waiting().is_some() {
        return Err(WAITING.into());
    }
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
    let after = Mounts::from([(target, (device, fstype))]);
    stage(shared, &mut staged, Mounts::new(), after, note.clone());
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
    if holds_apps(shared, Path::new(&target)) && apps_running(shared) {
        return Err(format!(
            "{target} holds your apps' folders or data. Stop the apps first."
        ));
    }
    let mut staged = shared.mounts.lock().await;
    if staged.waiting().is_some() {
        return Err(WAITING.into());
    }
    let list = output(
        "findmnt",
        &["--json", "--list", "--output", "TARGET,SOURCE,FSTYPE"],
    )
    .await?;
    let list: Value = serde_json::from_str(&list)
        .map_err(|e| format!("findmnt's list was not understood: {e}"))?;
    let (source, fstype) =
        mounted_at(&list, &target).ok_or_else(|| format!("Nothing is mounted at {target}."))?;
    // `/dev/sda1[/home]`: a subvolume or a bind mount, which a plain mount
    // would not put back.
    if source.contains('[') {
        return Err(format!(
            "{target} is part of a disk mounted elsewhere; unmount it by hand."
        ));
    }
    ask(json!({ "op": "umount", "target": target }))
        .await
        .map_err(|e| format!("{target} was not unmounted: {e}"))?;
    let note = format!("{source} unmounted from {target}");
    let before = Mounts::from([(target, (source, fstype))]);
    stage(shared, &mut staged, before, Mounts::new(), note.clone());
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
        let now = staged.applied().clone();
        let previous = staged.take_back().unwrap_or_default();
        go(&now, &previous)
            .await
            .map_err(|e| format!("\"{note}\" was not undone: {e}"))?;
        format!("Undone: {note}.")
    };
    drop(staged);
    shared.emit(None, text);
    broadcast(shared).await;
    Ok(Vec::new())
}

pub async fn set_usb(shared: &Arc<Shared>, on: bool) -> Reply {
    allowed(shared)?;
    let word = if on { "on" } else { "off" };
    ask(json!({ "op": "usb_automount", "enable": on }))
        .await
        .map_err(|e| format!("USB auto-mount was not turned {word}: {e}"))?;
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
                {"name":"/dev/sda3", "type":"part", "size":2147483648, "fstype":"swap", "label":null, "model":null, "tran":null, "mountpoints":["[SWAP]"]}
             ]
          },
          {"name":"/dev/sdb", "type":"disk", "size":32010928128, "fstype":null, "label":null, "model":"Ultra Fit", "tran":"usb", "mountpoints":[null],
             "children": [
                {"name":"/dev/sdb1", "type":"part", "size":32009879552, "fstype":"exfat", "label":"PHOTOS", "model":null, "tran":null, "mountpoints":[null]}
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
                "/dev/sda3",
                "/dev/sdb",
                "/dev/sdb1",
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
        let usb = Mounts::from([(
            "/mnt/hearth/usb".to_owned(),
            ("/dev/sdb1".to_owned(), "exfat".to_owned()),
        )]);
        // Undoing a mount unmounts; undoing an unmount mounts again.
        assert_eq!(
            requests(&usb, &Mounts::new()),
            [json!({ "op": "umount", "target": "/mnt/hearth/usb" })]
        );
        assert_eq!(
            requests(&Mounts::new(), &usb),
            [
                json!({ "op": "mount", "source": "/dev/sdb1", "target": "/mnt/hearth/usb", "fstype": "exfat" })
            ]
        );
        assert!(requests(&usb, &usb).is_empty());
    }

    #[test]
    fn hearth_unmounts_only_in_its_places() {
        let root = Path::new("/DATA");
        assert!(hearth_place("/mnt/hearth/usb", root));
        assert!(hearth_place("/DATA/Media", root));
        assert!(!hearth_place("/mnt/hearth", root));
        assert!(!hearth_place("/DATA", root));
        assert!(!hearth_place("/media/usb", root));
        assert!(!hearth_place("/mnt/hearthx", root));
    }
}
