//! Folders shared over SMB, and shares on other machines.
//!
//! Samba shares are rows in SQLite. Saving one writes Samba's include file
//! through `hearth-priv` (`samba_conf`, then `smbcontrol`) as a staged
//! storage change: the same one-at-a-time wait for Keep as a mount
//! (`disks.rs`), so a wrong share takes itself back. The rows always hold
//! what Samba was last given, and go back with it.
//!
//! A remote share is a `cifs` mount at a folder, remembered as a row. Its
//! login lives in a file under the data folder (mount.cifs's credentials
//! format, mode 0600), which only the row points to; the helper gets the
//! password in the request and hands it to mount.cifs in its environment.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hearth_kit::host::find;
use hearth_kit::places::{self, MOUNT_BASE};
use hearth_kit::stage::Staged;
use hearth_proto::{Person, RemoteShare, SambaPassword, Shares, SmbShare};
use serde_json::{json, Value};

use crate::db::{Remote, Store};
use crate::disks::{self, Touched};
use crate::privileged::ask;
use crate::Shared;

/// The setting that remembers the Mac options.
const MAC_KEY: &str = "samba_mac";
/// Where CasaOS lists its shares (`service/shares.go`).
const CASA_CONF: &str = "/etc/samba/smb.casa.conf";
/// Where the helper's Samba file is included from.
const SAMBA_MAIN: &str = "/etc/samba/smb.conf";
const SAMBA_INCLUDE: &str = "include = /etc/samba/hearth.conf";

type Reply = Result<Vec<hearth_proto::ServerMsg>, String>;

/// What Samba is given: every share, and whether Macs get their options.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Samba {
    pub shares: Vec<SmbShare>,
    pub mac: bool,
}

/// A share Samba serves: open to guests, or naming somebody. One just
/// imported names nobody and waits for the admin.
fn served(share: &SmbShare) -> bool {
    share.guest || !share.users.is_empty()
}

/// The helper request that writes Samba's file for `samba`.
pub fn samba_request(samba: &Samba) -> Value {
    let shares: Vec<Value> = samba
        .shares
        .iter()
        .filter(|s| served(s))
        .map(|s| {
            json!({
                "name": s.name,
                "path": s.path,
                "users": s.users,
                "read_only": s.read_only,
                "guest": s.guest,
            })
        })
        .collect();
    json!({ "op": "samba_conf", "shares": shares, "mac": samba.mac })
}

/// What Samba was last given.
pub fn current(shared: &Shared) -> Samba {
    Samba {
        shares: shared.db.samba_shares(),
        mac: shared.db.get(MAC_KEY).as_deref() == Some("true"),
    }
}

/// Remembers what Samba was just given.
pub fn record(shared: &Shared, samba: &Samba) {
    shared.db.set_samba_shares(&samba.shares);
    shared
        .db
        .set(MAC_KEY, if samba.mac { "true" } else { "false" });
}

/// A file under `/etc`; `HEARTH_ETC` points elsewhere, for tests. Only
/// what the page offers comes from it: the helper reads `/etc` itself.
fn etc(name: &str) -> String {
    let dir = std::env::var_os("HEARTH_ETC")
        .filter(|d| !d.is_empty())
        .map_or_else(|| PathBuf::from("/etc"), PathBuf::from);
    std::fs::read_to_string(dir.join(name)).unwrap_or_default()
}

fn people() -> Vec<String> {
    places::share_people(&etc("group"), &etc("passwd"))
}

/// CasaOS's shares, from its Samba file: each section's name and `path`.
pub fn parse_casa(text: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut section = None;
    for line in text.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = (!name.eq_ignore_ascii_case("global")).then(|| name.trim().to_owned());
        } else if let (Some(name), Some((key, value))) = (&section, line.split_once('=')) {
            if key.trim() == "path" {
                found.push((name.clone(), value.trim().to_owned()));
            }
        }
    }
    found
}

fn casa_shares() -> Vec<(String, String)> {
    let path = std::env::var("HEARTH_CASA_SMB").unwrap_or_else(|_| CASA_CONF.into());
    parse_casa(&std::fs::read_to_string(path).unwrap_or_default())
}

/// The shares part of the storage page.
pub async fn state(shared: &Shared) -> Shares {
    let samba = current(shared);
    let set = shared.db.samba_users();
    let mounted = disks::findmnt().await.unwrap_or(Value::Null);
    let remotes = shared
        .db
        .remotes()
        .into_iter()
        .map(|remote| RemoteShare {
            connected: disks::mounted_at(&mounted, &remote.target)
                .is_some_and(|(_, fstype)| fstype == "cifs"),
            username: read_login(&remote)
                .map(|(user, _)| user)
                .unwrap_or_default(),
            source: remote.source,
            target: remote.target,
        })
        .collect();
    let casaos = importable(shared, &samba)
        .0
        .into_iter()
        .map(|share| share.path)
        .collect();
    Shares {
        samba: find("smbd").is_some(),
        cifs: find("mount.cifs").is_some(),
        mac: samba.mac,
        people: people()
            .into_iter()
            .map(|name| Person {
                samba: set.contains(&name),
                name,
            })
            .collect(),
        shares: samba.shares,
        remotes,
        casaos,
    }
}

fn samba_ready() -> Result<(), String> {
    if find("smbd").is_some() {
        Ok(())
    } else {
        Err("Sharing folders needs Samba. Install the samba package, then try again.".into())
    }
}

/// Sets `user`'s Samba password through the helper, which sends it to
/// `smbpasswd` on standard input. The one way Hearth sets one: accounts
/// call it too.
pub async fn set_samba_password(shared: &Shared, user: &str, password: &str) -> Result<(), String> {
    if password.is_empty() {
        return Err(format!("Type a password for {user}."));
    }
    ask(json!({ "op": "smbpasswd", "username": user, "password": password }))
        .await
        .map_err(|e| format!("{user}'s Samba password was not set: {e}"))?;
    shared.db.add_samba_user(user);
    Ok(())
}

/// Gives Samba `after`, then waits for Keep. When that fails, Samba gets
/// `before` again; a refusal changed nothing, and the same file written
/// twice is harmless.
async fn apply(
    shared: &Arc<Shared>,
    mut staged: tokio::sync::MutexGuard<'_, Staged<Touched>>,
    before: Samba,
    after: Samba,
    note: String,
) -> Reply {
    let (before, after) = (
        Touched {
            samba: Some(before),
            ..Touched::default()
        },
        Touched {
            samba: Some(after),
            ..Touched::default()
        },
    );
    // Every share is written each time, so one that broke since (its
    // folder gone, its person out of the group) is named here, not as a
    // path from the helper.
    let people = people();
    let broken = after
        .samba
        .iter()
        .flat_map(|s| &s.shares)
        .filter(|s| served(s))
        .find_map(|share| {
            check(shared, share, &people).err().map(|e| {
                format!(
                    "The share {} cannot be served now: {e} Change or remove it first.",
                    share.name
                )
            })
        });
    if let Some(e) = broken {
        return Err(e);
    }
    if let Err(e) = disks::go(shared, &before, &after).await {
        let _ = disks::go(shared, &after, &before).await;
        drop(staged);
        disks::broadcast(shared).await;
        let hint = if e.contains(SAMBA_MAIN) {
            format!(" Add this line to {SAMBA_MAIN} yourself, then try again: {SAMBA_INCLUDE}")
        } else {
            String::new()
        };
        return Err(format!("Samba was not changed: {e}.{hint}"));
    }
    disks::stage(shared, &mut staged, before, after, note.clone());
    drop(staged);
    shared.emit(None, format!("{note}. Keep it, or it goes back."));
    disks::broadcast(shared).await;
    Ok(Vec::new())
}

/// Checks a share as the page sent it; the helper checks it again.
fn check(shared: &Shared, share: &SmbShare, people: &[String]) -> Result<(), String> {
    if !places::share_name(&share.name) {
        return Err(
            "A share's name is up to 31 letters, digits, spaces, - and _, and not global, homes or printers."
                .into(),
        );
    }
    let path = Path::new(&share.path);
    if !path.is_absolute() || !path.is_dir() {
        return Err(format!("{} is not a folder.", share.path));
    }
    let real = path.canonicalize().unwrap_or_else(|_| path.to_owned());
    if !places::mount_place(Some(&shared.config.data_root), &real) {
        return Err(format!(
            "Hearth shares folders in {MOUNT_BASE} and in {}.",
            shared.config.data_root.display()
        ));
    }
    if share.guest && !share.users.is_empty() {
        return Err("A share open to everyone names no people.".into());
    }
    if let Some(stranger) = share.users.iter().find(|u| !people.contains(u)) {
        return Err(format!(
            "{stranger} is not in the {} group, so Hearth does not share with them.",
            places::SHARE_GROUP
        ));
    }
    Ok(())
}

pub async fn save(
    shared: &Arc<Shared>,
    previous: String,
    mut share: SmbShare,
    passwords: Vec<SambaPassword>,
) -> Reply {
    disks::allowed(shared)?;
    samba_ready()?;
    share.name = share.name.trim().to_owned();
    share.path = share.path.trim().trim_end_matches('/').to_owned();
    share.users.sort();
    share.users.dedup();
    let people = people();
    check(shared, &share, &people)?;
    if !share.guest && share.users.is_empty() {
        return Err("Choose who may use the share, or open it to everyone.".into());
    }
    let staged = disks::idle(shared).await?;
    let before = current(shared);
    let mut after = before.clone();
    let at = if previous.is_empty() {
        after.shares.push(share.clone());
        after.shares.len() - 1
    } else {
        let at = after
            .shares
            .iter()
            .position(|s| s.name.eq_ignore_ascii_case(&previous))
            .ok_or_else(|| format!("There is no share named {previous}."))?;
        after.shares[at] = share.clone();
        at
    };
    let taken = after
        .shares
        .iter()
        .enumerate()
        .any(|(i, s)| i != at && s.name.eq_ignore_ascii_case(&share.name));
    if taken {
        return Err(format!("A share is already named {}.", share.name));
    }
    // Everyone needs a Samba password before the share names them. Only
    // one just typed can be sent: Hearth keeps hashes, not passwords.
    let set = shared.db.samba_users();
    let typed = |user: &String| {
        passwords
            .iter()
            .any(|p| &p.user == user && !p.password.is_empty())
    };
    if let Some(user) = share.users.iter().find(|u| !set.contains(*u) && !typed(u)) {
        return Err(format!(
            "Type a Samba password for {user}: they have none from Hearth yet."
        ));
    }
    for typed in passwords.iter().filter(|p| !p.password.is_empty()) {
        if !people.contains(&typed.user) {
            return Err(format!("{} cannot be given a Samba password.", typed.user));
        }
        set_samba_password(shared, &typed.user, &typed.password)
            .await
            .map_err(|e| format!("{e} The share was not saved."))?;
    }
    let note = if previous.is_empty() {
        format!("{} shared as {}", share.path, share.name)
    } else {
        format!("the share {} changed", share.name)
    };
    apply(shared, staged, before, after, note).await
}

pub async fn remove(shared: &Arc<Shared>, name: String) -> Reply {
    disks::allowed(shared)?;
    let staged = disks::idle(shared).await?;
    let before = current(shared);
    let mut after = before.clone();
    after.shares.retain(|s| !s.name.eq_ignore_ascii_case(&name));
    if after == before {
        return Err(format!("There is no share named {name}."));
    }
    apply(
        shared,
        staged,
        before,
        after,
        format!("the share {name} removed"),
    )
    .await
}

pub async fn set_mac(shared: &Arc<Shared>, on: bool) -> Reply {
    let result = set_mac_now(shared, on).await;
    if result.is_err() {
        // The page's switch waits for a fresh state to settle.
        disks::broadcast(shared).await;
    }
    result
}

async fn set_mac_now(shared: &Arc<Shared>, on: bool) -> Reply {
    disks::allowed(shared)?;
    samba_ready()?;
    let staged = disks::idle(shared).await?;
    let before = current(shared);
    let after = Samba {
        mac: on,
        ..before.clone()
    };
    let note = format!("Mac options {}", if on { "on" } else { "off" });
    apply(shared, staged, before, after, note).await
}

/// CasaOS's shares not yet Hearth's, as rows that name nobody, and the
/// folders of those Hearth cannot take as they are.
fn importable(shared: &Shared, samba: &Samba) -> (Vec<SmbShare>, Vec<String>) {
    let mut found: Vec<SmbShare> = Vec::new();
    let mut skipped = Vec::new();
    for (name, path) in casa_shares() {
        if samba.shares.iter().any(|s| s.path == path) {
            continue;
        }
        let share = SmbShare {
            name,
            path,
            ..SmbShare::default()
        };
        let named = samba
            .shares
            .iter()
            .chain(&found)
            .any(|s| s.name.eq_ignore_ascii_case(&share.name));
        if named || check(shared, &share, &[]).is_err() {
            skipped.push(share.path);
        } else {
            found.push(share);
        }
    }
    (found, skipped)
}

/// Adds CasaOS's shares as rows that name nobody, and stops: Samba's file
/// changes when the admin saves one.
pub async fn import_casaos(shared: &Arc<Shared>) -> Reply {
    disks::allowed(shared)?;
    let staged = disks::idle(shared).await?;
    let mut samba = current(shared);
    let (found, skipped) = importable(shared, &samba);
    let added: Vec<String> = found.iter().map(|s| s.name.clone()).collect();
    samba.shares.extend(found);
    record(shared, &samba);
    drop(staged);
    let mut text = if added.is_empty() {
        "No CasaOS shares were added.".to_owned()
    } else {
        format!(
            "Added CasaOS's shares {}. Choose who may use each one to share it again.",
            added.join(", ")
        )
    };
    if !skipped.is_empty() {
        text.push_str(&format!(
            " Left out, as Hearth cannot share them as they are: {}.",
            skipped.join(", ")
        ));
    }
    shared.emit(None, text);
    disks::broadcast(shared).await;
    Ok(Vec::new())
}

// ---- Remote shares

/// Where a remote share's login is kept: the data folder's `cifs/`, named
/// after the mount point.
fn login_file(shared: &Shared, target: &str) -> PathBuf {
    let unit = places::unit_name(Path::new(target));
    let name = unit.trim_end_matches(".mount");
    shared.config.data.join("cifs").join(format!("{name}.cred"))
}

/// Writes mount.cifs's credentials file, readable by Hearth alone.
fn write_login(path: &Path, username: &str, password: &str) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if [username, password]
        .iter()
        .any(|v| v.contains(['\0', '\n', '\r']))
    {
        return Err("A user name or password cannot span lines.".into());
    }
    let dir = path.parent().ok_or("no folder for the login")?;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    // A new file, so the mode is the one asked for.
    let _ = std::fs::remove_file(path);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    file.write_all(format!("username={username}\npassword={password}\n").as_bytes())
        .map_err(|e| {
            let _ = std::fs::remove_file(path);
            format!("cannot write {}: {e}", path.display())
        })
}

/// The user name and password in a remote share's credentials file.
fn read_login(remote: &Remote) -> Option<(String, String)> {
    if remote.credentials.is_empty() {
        return None;
    }
    let text = std::fs::read_to_string(&remote.credentials).ok()?;
    let fields: BTreeMap<&str, &str> = text.lines().filter_map(|l| l.split_once('=')).collect();
    Some((
        fields.get("username")?.to_string(),
        fields.get("password").unwrap_or(&"").to_string(),
    ))
}

/// The remote share remembered at `target`.
pub fn remote_at(shared: &Shared, target: &str) -> Option<Remote> {
    shared.db.remotes().into_iter().find(|r| r.target == target)
}

/// Adds the login a `cifs` mount request needs, from the share's file, and
/// the owner its files show as. A login that cannot be read is an error,
/// never a quiet guest login.
pub fn add_login(shared: &Shared, request: &mut Value) -> Result<(), String> {
    let target = request["target"].as_str().unwrap_or_default().to_owned();
    let remote =
        remote_at(shared, &target).ok_or_else(|| format!("Hearth has no login for {target}."))?;
    if !remote.credentials.is_empty() {
        let (username, password) = read_login(&remote)
            .ok_or_else(|| format!("The login in {} cannot be read.", remote.credentials))?;
        request["username"] = json!(username);
        request["password"] = json!(password);
    }
    let (uid, gid) = shared.config.owner;
    // Root's files would be the helper's to refuse; leave them root's.
    if uid != 0 && gid != 0 {
        request["owner"] = json!([uid, gid]);
    }
    Ok(())
}

/// Mounts a remembered share and waits for Keep.
async fn connect_locked(
    shared: &Arc<Shared>,
    staged: &mut Staged<Touched>,
    remote: &Remote,
) -> Result<(), String> {
    let after = Touched {
        mounts: disks::Mounts::from([(
            remote.target.clone(),
            (remote.source.clone(), "cifs".to_owned()),
        )]),
        ..Touched::default()
    };
    disks::go(shared, &Touched::default(), &after)
        .await
        .map_err(|e| format!("{} was not connected: {e}", remote.source))?;
    let note = format!("{} connected at {}", remote.source, remote.target);
    disks::stage(shared, staged, Touched::default(), after, note.clone());
    shared.emit(None, format!("{note}. Keep it, or it is disconnected."));
    Ok(())
}

pub async fn add_remote(
    shared: &Arc<Shared>,
    source: String,
    target: String,
    username: String,
    password: String,
) -> Reply {
    disks::allowed(shared)?;
    if find("mount.cifs").is_none() {
        return Err(
            "Connecting to a share needs cifs-utils. Install the cifs-utils package, then try again."
                .into(),
        );
    }
    let (source, target, username) = (
        source.trim().trim_end_matches('/').to_owned(),
        target.trim().trim_end_matches('/').to_owned(),
        username.trim().to_owned(),
    );
    let shaped = source
        .strip_prefix("//")
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(host, name)| !host.is_empty() && !name.is_empty());
    if !shaped || source.contains([',', ' ']) {
        return Err(format!(
            "{source} is not a share. Write it as //server/share."
        ));
    }
    if !places::disk_place(Some(&shared.config.data_root), Path::new(&target)) {
        return Err(format!(
            "Connect it at a folder in {MOUNT_BASE} or directly in {}.",
            shared.config.data_root.display()
        ));
    }
    places::empty_or_missing(Path::new(&target))?;
    if username.is_empty() && !password.is_empty() {
        return Err("Give the user name that goes with the password.".into());
    }
    let mut staged = disks::idle(shared).await?;
    if remote_at(shared, &target).is_some() {
        return Err(format!("A share is already connected at {target}."));
    }
    let credentials = if username.is_empty() {
        String::new()
    } else {
        let path = login_file(shared, &target);
        write_login(&path, &username, &password)?;
        path.display().to_string()
    };
    let remote = Remote {
        target,
        source,
        credentials,
    };
    // Kept only once it connects, so a wrong login leaves nothing behind.
    let result = if shared.db.add_remote(&remote) {
        connect_locked(shared, &mut staged, &remote).await
    } else {
        Err("The share could not be remembered.".into())
    };
    if result.is_err() {
        shared.db.remove_remote(&remote.target);
        if !remote.credentials.is_empty() {
            let _ = std::fs::remove_file(&remote.credentials);
        }
    }
    drop(staged);
    disks::broadcast(shared).await;
    result.map(|()| Vec::new())
}

pub async fn connect(shared: &Arc<Shared>, target: String) -> Reply {
    disks::allowed(shared)?;
    let remote =
        remote_at(shared, &target).ok_or_else(|| format!("No share is remembered at {target}."))?;
    let mut staged = disks::idle(shared).await?;
    let result = connect_locked(shared, &mut staged, &remote).await;
    drop(staged);
    disks::broadcast(shared).await;
    result.map(|()| Vec::new())
}

pub async fn remove_remote(shared: &Arc<Shared>, target: String) -> Reply {
    disks::allowed(shared)?;
    let staged = disks::idle(shared).await?;
    let remote =
        remote_at(shared, &target).ok_or_else(|| format!("No share is remembered at {target}."))?;
    let list = disks::findmnt().await?;
    if disks::mounted_at(&list, &target).is_some() {
        return Err(format!("Disconnect {target} first."));
    }
    shared.db.remove_remote(&target);
    if !remote.credentials.is_empty() {
        let _ = std::fs::remove_file(&remote.credentials);
    }
    drop(staged);
    shared.emit(None, format!("{} forgotten.", remote.source));
    disks::broadcast(shared).await;
    Ok(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn casaos_shares_are_read_by_section() {
        let text = "[global]\npath = /nope\n\n[Media]\n   comment = CasaOS share Media\n   path = /DATA/Media\n   guest ok = yes\n[Downloads]\npath=/DATA/Downloads\n";
        assert_eq!(
            parse_casa(text),
            [
                ("Media".to_owned(), "/DATA/Media".to_owned()),
                ("Downloads".to_owned(), "/DATA/Downloads".to_owned())
            ]
        );
    }

    #[test]
    fn only_served_shares_reach_samba() {
        let share = |name: &str, guest: bool, users: &[&str]| SmbShare {
            name: name.into(),
            path: format!("/DATA/{name}"),
            read_only: false,
            guest,
            users: users.iter().map(|u| u.to_string()).collect(),
        };
        let samba = Samba {
            shares: vec![
                share("media", false, &["alice"]),
                share("drop", true, &[]),
                share("imported", false, &[]),
            ],
            mac: true,
        };
        let request = samba_request(&samba);
        assert_eq!(request["op"], "samba_conf");
        assert_eq!(request["mac"], true);
        let names: Vec<&str> = request["shares"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["media", "drop"]);
        assert!(!request.to_string().contains("password"));
    }

    #[test]
    fn a_login_file_is_for_hearth_alone() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("hearth-cifs-{}", std::process::id()));
        let path = dir.join("cifs/nas.cred");
        write_login(&path, "alex", "hunter2").unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let remote = Remote {
            target: "/mnt/hearth/nas".into(),
            source: "//nas/films".into(),
            credentials: path.display().to_string(),
        };
        assert_eq!(read_login(&remote), Some(("alex".into(), "hunter2".into())));
        assert!(write_login(&path, "alex", "two\nlines").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
