//! `hearth-priv`: the one way Hearth changes the machine as root.
//!
//! systemd starts it for each connection to `/run/hearth/priv.sock`
//! (`scripts/hearth-priv.socket`, `Accept=yes`), with the connection as
//! standard input and output. It reads one JSON request, checks it against
//! the machine as it reads it now (`check.rs`), does it, writes one JSON
//! reply and exits. It refuses to run unless it is root.

mod check;

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use hearth_kit::host::{find, is_root, output, write};
use hearth_kit::places;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use check::{Conf, Machine, Program, Request, Secret, Step};

/// The installer writes this as root; the helper trusts nothing else.
const CONF: &str = "/etc/hearth/helper.conf";
/// A request is a few paths and names. Anything longer is not one.
const MAX_REQUEST: u64 = 64 * 1024;
/// How long a client has to send its request. A connection that sends
/// nothing must not hold a root process.
const READ_WAIT: Duration = Duration::from_secs(10);
/// How long a program may run; formatting a large disk is the exception.
const RUN_WAIT: Duration = Duration::from_secs(120);
const MKFS_WAIT: Duration = Duration::from_secs(25 * 60);
/// Held while a request is checked and done, so two helpers never write the
/// same file at once. Outside /run/hearth, which `hearth` can enter, and
/// readable by root alone: a lock anyone can open, anyone can hold.
const LOCK: &str = "/run/hearth-priv.lock";
/// How long a request waits for the one before it.
const LOCK_WAIT: Duration = Duration::from_secs(60);

#[tokio::main(flavor = "current_thread")]
async fn main() {
    hearth_kit::init("hearth-priv");
    let reply = match serve().await {
        Ok(done) => json!({ "ok": true, "done": done }),
        // `done` says how far a failed request got: empty when it was
        // refused before anything changed.
        Err((message, done)) => {
            hearth_kit::log!("refused or failed: {message}");
            json!({ "error": message, "done": done })
        }
    };
    let mut out = tokio::io::stdout();
    let _ = out.write_all(format!("{reply}\n").as_bytes()).await;
    let _ = out.flush().await;
    // A client that never sent anything leaves a blocked read on standard
    // input, which the runtime would wait for on the way out. Leave now.
    std::process::exit(0);
}

async fn serve() -> Result<Vec<String>, (String, Vec<String>)> {
    // The lock is held to the last step, so what was checked is still true
    // and no two requests write the same file.
    let (_lock, steps) = checked().await.map_err(|e| (e, Vec::new()))?;
    let mut done = Vec::new();
    for step in steps {
        let what = step.describe();
        hearth_kit::log!("{what}");
        if let Err(e) = run(step).await {
            // An update that stopped partway leaves no unpacked copy.
            let _ = remove_any(Path::new(check::UNPACK_DIR));
            return Err((e, done));
        }
        done.push(what);
    }
    Ok(done)
}

/// Reads the request, takes the lock and checks the request against the
/// machine. Returns the lock with the steps.
async fn checked() -> Result<(std::fs::File, Vec<Step>), String> {
    if !is_root() {
        return Err("hearth-priv must run as root, from hearth-priv.socket.".into());
    }
    let mut text = String::new();
    tokio::time::timeout(
        READ_WAIT,
        tokio::io::stdin()
            .take(MAX_REQUEST)
            .read_to_string(&mut text),
    )
    .await
    .map_err(|_| "no request arrived in time".to_owned())?
    .map_err(|e| format!("the request could not be read: {e}"))?;
    let request: Request = serde_json::from_str(text.trim()).map_err(|e| {
        // A parse error can quote a field's value; a password stays out.
        if text.contains("password") {
            "that is not a request the helper takes".to_owned()
        } else {
            format!("that is not a request the helper takes: {e}")
        }
    })?;
    let lock = lock().await?;
    let machine = read_machine().await;
    Ok((lock, check::plan(request, &machine)?))
}

async fn lock() -> Result<std::fs::File, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(LOCK)
        .map_err(|e| format!("cannot open {LOCK}: {e}"))?;
    let deadline = tokio::time::Instant::now() + LOCK_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) if tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(200)).await
            }
            Err(e) => {
                return Err(format!(
                    "another request is still running ({e:?}); try again"
                ))
            }
        }
    }
}

/// The machine as it is now: disks, mounts, the conf file, own units.
async fn read_machine() -> Machine {
    let json = |text: Result<String, String>| {
        text.ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .unwrap_or(Value::Null)
    };
    let lsblk = output(
        "lsblk",
        &[
            "--json",
            "--paths",
            "--output",
            "NAME,TYPE,FSTYPE,UUID,PARTTYPE,MOUNTPOINTS",
        ],
    )
    .await;
    let findmnt = output(
        "findmnt",
        &["--json", "--list", "--output", "TARGET,SOURCE,FSTYPE"],
    )
    .await;
    let read = |path| std::fs::read_to_string(path).unwrap_or_default();
    let (group, passwd) = (read("/etc/group"), read("/etc/passwd"));
    let (accounts, made) = hearth_kit::places::passwd_accounts(&passwd);
    // `name:uid:full name` per line; none when Samba is not installed.
    let samba_users = output("pdbedit", &["-L"])
        .await
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split(':').next())
        .map(str::to_owned)
        .collect();
    Machine {
        lsblk: json(lsblk),
        findmnt: json(findmnt),
        conf: read_conf(),
        own_units: units(true),
        pools: pools(),
        foreign_units: units(false),
        users: hearth_kit::places::share_people(&group, &passwd),
        root_only,
        usb_tools: find("udevil").is_some() && find("devmon").is_some(),
        accounts,
        made,
        samba_users,
        nginx: find("nginx").is_some() && proxy_dir().is_dir(),
        proxy_file: read_proxy_file(),
    }
}

fn proxy_dir() -> &'static Path {
    Path::new(check::PROXY_FILE)
        .parent()
        .unwrap_or(Path::new("/"))
}

/// What the helper's nginx file holds; none when there is no file, and
/// empty when it cannot be read, so it is not taken for the helper's.
fn read_proxy_file() -> Option<String> {
    match std::fs::read_to_string(check::PROXY_FILE) {
        Ok(text) => Some(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => Some(String::new()),
    }
}

/// Not a link, owned by root, writable by nobody else.
fn root_only(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.uid() == 0 && m.mode() & 0o022 == 0)
}

/// The conf file, only if it, its folder and every folder above can be
/// changed by root alone, so it cannot be swapped.
fn read_conf() -> Conf {
    let trusted = Path::new(CONF).ancestors().all(root_only);
    if !trusted {
        return Conf::default();
    }
    let mut conf = Conf::parse(&std::fs::read_to_string(CONF).unwrap_or_default());
    // Compared with real paths later, so made real here.
    conf.data_root = conf.data_root.and_then(|p| p.canonicalize().ok());
    conf.stacks = conf.stacks.and_then(|p| p.canonicalize().ok());
    conf
}

/// Where else systemd finds mount units: fstab's generated ones, the
/// runtime folder, and the distribution's.
const OTHER_UNIT_DIRS: [&str; 5] = [
    "/run/systemd/generator",
    "/run/systemd/system",
    "/run/systemd/transient",
    "/usr/lib/systemd/system",
    "/lib/systemd/system",
];

/// The units in the unit folder that the helper wrote (`own`), or the
/// `.mount` units someone else wrote, in any folder systemd reads.
fn units(own: bool) -> Vec<String> {
    let dirs: Vec<&str> = if own {
        vec![check::UNIT_DIR]
    } else {
        std::iter::once(check::UNIT_DIR)
            .chain(OTHER_UNIT_DIRS)
            .collect()
    };
    dirs.into_iter()
        .flat_map(std::fs::read_dir)
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let mount = name.to_string_lossy().ends_with(".mount");
            match own {
                true => is_own_unit(&entry.path()),
                false => mount && !is_own_unit(&entry.path()),
            }
        })
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect()
}

/// The helper's own pool units in the unit folder, with their members.
fn pools() -> Vec<(String, Vec<String>)> {
    units(true)
        .into_iter()
        .filter_map(|name| {
            let text = std::fs::read_to_string(Path::new(check::UNIT_DIR).join(&name)).ok()?;
            hearth_kit::places::is_pool_unit(&text)
                .then(|| (name, hearth_kit::places::pool_members(&text)))
        })
        .collect()
}

fn is_own_unit(path: &Path) -> bool {
    std::fs::read_to_string(path).is_ok_and(|text| text.lines().next() == Some(check::UNIT_MARK))
}

async fn run(step: Step) -> Result<(), String> {
    match step {
        Step::Run {
            program,
            args,
            secret,
        } => {
            let name = program.name();
            let path = find(name).ok_or_else(|| format!("{name} is not installed"))?;
            run_program(program, &path, &args, secret).await
        }
        Step::Mkdir(path) => std::fs::create_dir_all(&path)
            .map_err(|e| format!("cannot create {}: {e}", path.display())),
        Step::Write { path, text } => write(&path, &text, false),
        Step::PoolDropins { requires } => {
            let dir = Path::new(check::UNIT_DIR);
            for engine in check::ENGINE_UNITS {
                let folder = dir.join(format!("{engine}.d"));
                let path = folder.join(check::POOL_DROPIN);
                // Someone else's file of that name stays as it is.
                if path.exists() && !is_own_unit(&path) {
                    return Err(format!(
                        "{} was written by someone else, so it is not replaced",
                        path.display()
                    ));
                }
                match &requires {
                    Some(text) => {
                        std::fs::create_dir_all(&folder)
                            .map_err(|e| format!("cannot create {}: {e}", folder.display()))?;
                        write(&path, text, false)?;
                    }
                    None if path.exists() => {
                        std::fs::remove_file(&path)
                            .map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
                        // The folder goes too when nothing else is in it.
                        let _ = std::fs::remove_dir(&folder);
                    }
                    None => {}
                }
            }
            Ok(())
        }
        // Units have no common name prefix (a pool at /DATA is DATA.mount),
        // so they are told apart by their first line, not kit's sync_units.
        Step::SyncPools { units } => {
            let dir = Path::new(check::UNIT_DIR);
            for (name, text) in &units {
                write(&dir.join(name), text, false)?;
            }
            // Only the helper's own mount units, by their first line.
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let named = units.iter().any(|(wanted, _)| *wanted == name);
                if name.ends_with(".mount") && !named && is_own_unit(&entry.path()) {
                    std::fs::remove_file(entry.path())
                        .map_err(|e| format!("cannot remove {name}: {e}"))?;
                }
            }
            Ok(())
        }
        Step::TakeArchive { archive, into } => take_archive(&archive, &into),
        Step::Replace { from, to } => replace(&from, &to),
        Step::CheckRelease => check_release(),
        Step::ClearUnpacked => remove_any(Path::new(check::UNPACK_DIR))
            .map_err(|e| format!("cannot remove {}: {e}", check::UNPACK_DIR)),
        Step::ProxyFile { text } => {
            let nginx = find("nginx").ok_or("nginx is not installed")?;
            proxy_file(Path::new(check::PROXY_FILE), &nginx, &text).await
        }
        Step::AddLine { path, line } => {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            if text.lines().any(|l| l.trim() == line) {
                return Ok(());
            }
            let mut text = text;
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&line);
            text.push('\n');
            write(&path, &text, false)
        }
    }
}

/// Writes the helper's nginx file at `path` and has `nginx -t` check the
/// whole configuration with it. If nginx refuses, what was there before is
/// put back (or the new file removed), so a later reload never meets it.
async fn proxy_file(path: &Path, nginx: &Path, text: &str) -> Result<(), String> {
    let before = match std::fs::read_to_string(path) {
        Ok(old) => Some(old),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    write(path, text, false)?;
    let checked = run_program(Program::Nginx, nginx, &["-t".to_owned()], None).await;
    if let Err(reason) = checked {
        let restored = match &before {
            Some(old) => write(path, old, false),
            None => std::fs::remove_file(path)
                .map_err(|e| format!("cannot remove {}: {e}", path.display())),
        };
        let restored = match restored {
            Ok(()) => "the file was put back as it was".to_owned(),
            Err(e) => format!("putting the file back failed too ({e})"),
        };
        return Err(format!(
            "nginx refused the app names, so {restored}. {reason}"
        ));
    }
    Ok(())
}

/// Copies `archive` into a fresh `into` that only root can enter. The file
/// belongs to `hearth`, which could swap it at any moment: it is opened
/// without following a link and without waiting (a FIFO would otherwise
/// hold the helper's lock), then the open file and the path must be the
/// same regular file. The release is unpacked by GNU tar, which refuses to
/// write through a link it unpacked; another tar might not, so it must be
/// GNU's.
fn take_archive(archive: &Path, into: &Path) -> Result<(), String> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
    let describe = |e: std::io::Error| format!("cannot take {}: {e}", archive.display());
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(archive)
        .map_err(describe)?;
    let opened = file.metadata().map_err(describe)?;
    let named = std::fs::symlink_metadata(archive).map_err(describe)?;
    if !opened.is_file() || !named.is_file() || (opened.dev(), opened.ino()) != (named.dev(), named.ino()) {
        return Err(format!("{} is not a plain file", archive.display()));
    }
    if opened.len() > places::MAX_RELEASE {
        return Err(format!("{} is too large to be a release", archive.display()));
    }
    let tar = find("tar").ok_or("tar is not installed")?;
    let version = std::process::Command::new(&tar).arg("--version").output();
    if !version.is_ok_and(|out| String::from_utf8_lossy(&out.stdout).contains("GNU tar")) {
        return Err("the helper unpacks releases with GNU tar, and this tar is another".into());
    }
    let _ = remove_any(into);
    if let Some(parent) = into.parent() {
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(parent)
            .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
    }
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(into)
        .map_err(|e| format!("cannot create {}: {e}", into.display()))?;
    let mut copy = std::fs::File::create(into.join("release.tar.gz"))
        .map_err(|e| format!("cannot copy the release: {e}"))?;
    std::io::copy(&mut std::io::Read::take(file, places::MAX_RELEASE), &mut copy)
        .map_err(|e| format!("cannot copy the release: {e}"))?;
    Ok(())
}

/// Each part of the unpacked release is there, the same kind as what it
/// replaces, and holds only plain files and folders.
fn check_release() -> Result<(), String> {
    let top = Path::new(check::UNPACK_DIR).join(check::RELEASE_TOP);
    for (name, to) in check::INSTALLED {
        let from = top.join(name);
        let folder = std::fs::symlink_metadata(&from)
            .map_err(|_| format!("the release has no {name}"))?
            .is_dir();
        let replaces_folder = std::fs::symlink_metadata(to).map(|m| m.is_dir()).unwrap_or(folder);
        if folder != replaces_folder {
            return Err(format!("the release's {name} is not the same kind as {to}"));
        }
        plain_tree(&from).map_err(|e| format!("the release's {name}: {e}"))?;
    }
    if !std::fs::symlink_metadata(top.join("web/index.html")).is_ok_and(|m| m.is_file()) {
        return Err("the release's web has no index.html".into());
    }
    Ok(())
}

fn plain_tree(path: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.is_dir() {
        for entry in std::fs::read_dir(path)? {
            plain_tree(&entry?.path())?;
        }
        Ok(())
    } else if meta.is_file() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("{} is not a plain file or folder", path.display())))
    }
}

/// Puts a copy of `from` at `to`, keeping the old `to` as `to.prev`. The
/// copy is made beside `to` first, so `to` is missing only between two
/// renames. Files are made root's, executable only if they were.
fn replace(from: &Path, to: &Path) -> Result<(), String> {
    let name = to.file_name().unwrap_or_default().to_string_lossy();
    let fresh = to.with_file_name(format!(".{name}.new"));
    let prev = to.with_file_name(format!("{name}.prev"));
    let _ = remove_any(&fresh);
    if let Err(e) = copy_tree(from, &fresh) {
        let _ = remove_any(&fresh);
        return Err(format!("cannot copy {}: {e}", from.display()));
    }
    if to.exists() {
        let _ = remove_any(&prev);
        std::fs::rename(to, &prev)
            .map_err(|e| format!("cannot move {} aside: {e}", to.display()))?;
    }
    std::fs::rename(&fresh, to).map_err(|e| format!("cannot put {} in place: {e}", to.display()))
}

fn remove_any(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) => Err(e),
    }
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let meta = std::fs::symlink_metadata(from)?;
    if meta.is_dir() {
        std::fs::DirBuilder::new().mode(0o755).create(to)?;
        std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o755))?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        Ok(())
    } else if meta.is_file() {
        std::fs::copy(from, to)?;
        let mode = if meta.permissions().mode() & 0o111 != 0 { 0o755 } else { 0o644 };
        std::fs::set_permissions(to, std::fs::Permissions::from_mode(mode))
    } else {
        Err(std::io::Error::other("a release holds plain files and folders only"))
    }
}

/// Runs a program from the table with the argument list the check built.
/// The secret, if any, goes on standard input or into the program's
/// environment, and is never logged.
async fn run_program(
    program: Program,
    path: &Path,
    args: &[String],
    secret: Option<Secret>,
) -> Result<(), String> {
    let name = program.name();
    let mut command = tokio::process::Command::new(path);
    let stdin = match secret {
        Some(Secret::Stdin(text)) => Some(text),
        Some(Secret::Env(key, value)) => {
            command.env(key, value);
            None
        }
        None => None,
    };
    let mut child = command
        .args(args)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("{name}: {e}"))?;
    if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
        pipe.write_all(text.as_bytes())
            .await
            .map_err(|e| format!("{name}: {e}"))?;
    }
    let wait = if program == Program::MkfsExt4 {
        MKFS_WAIT
    } else {
        RUN_WAIT
    };
    // kill_on_drop ends it if the wait runs out.
    let out = tokio::time::timeout(wait, child.wait_with_output())
        .await
        .map_err(|_| format!("{name} took too long and was stopped"))?
        .map_err(|e| format!("{name}: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{name} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program that records its arguments, standard input and `PASSWD`
    /// next to itself, and fails when `fail` is set.
    fn recorder(dir: &Path, name: &str, fail: bool) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        let exit = if fail { "exit 3" } else { "exit 0" };
        std::fs::write(
            &path,
            format!("#!/bin/sh\nprintf '%s' \"$*\" > \"$0.argv\"\nprintf '%s' \"$PASSWD\" > \"$0.env\"\ncat > \"$0.stdin\"\n{exit}\n"),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[tokio::test]
    async fn a_password_goes_to_stdin_or_the_environment_never_argv() {
        let dir = std::env::temp_dir().join(format!("hearth-priv-run-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let read = |path: &Path, ext: &str| {
            std::fs::read_to_string(format!("{}.{ext}", path.display())).unwrap()
        };
        let smbpasswd = recorder(&dir, "smbpasswd", false);
        let args = ["-a".to_owned(), "-s".to_owned(), "alex".to_owned()];
        let secret = Some(Secret::Stdin("hunter2\nhunter2\n".into()));
        run_program(Program::Smbpasswd, &smbpasswd, &args, secret)
            .await
            .unwrap();
        assert_eq!(read(&smbpasswd, "argv"), "-a -s alex");
        assert_eq!(read(&smbpasswd, "stdin"), "hunter2\nhunter2\n");
        let mount = recorder(&dir, "mount", false);
        let args = ["-t".to_owned(), "cifs".to_owned()];
        let secret = Some(Secret::Env("PASSWD", "hunter2".into()));
        run_program(Program::Mount, &mount, &args, secret)
            .await
            .unwrap();
        assert_eq!(read(&mount, "env"), "hunter2");
        assert!(!read(&mount, "argv").contains("hunter2") && read(&mount, "stdin").is_empty());
        // A failing smbpasswd is an error, which leaves the share unsaved.
        let failing = recorder(&dir, "smbpasswd-fails", true);
        let secret = Some(Secret::Stdin("x\nx\n".into()));
        assert!(run_program(Program::Smbpasswd, &failing, &[], secret)
            .await
            .is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_proxy_file_nginx_refuses_is_put_back() {
        let dir = std::env::temp_dir().join(format!("hearth-priv-nginx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("hearth-apps.conf");
        let (good, bad) = (
            recorder(&dir, "nginx", false),
            recorder(&dir, "nginx-fails", true),
        );
        // Accepted: the new file stays, and nginx was asked to test.
        proxy_file(&file, &good, "one\n").await.unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\n");
        assert_eq!(
            std::fs::read_to_string(dir.join("nginx.argv")).unwrap(),
            "-t"
        );
        // Refused: the old file comes back, and the reason says so.
        let err = proxy_file(&file, &bad, "two\n").await.unwrap_err();
        assert!(
            err.contains("put back") && err.contains("nginx failed"),
            "{err}"
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "one\n");
        // Refused with no file before: none is left.
        std::fs::remove_file(&file).unwrap();
        assert!(proxy_file(&file, &bad, "two\n").await.is_err());
        assert!(!file.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_socket_is_for_the_hearth_group_only() {
        let unit = include_str!("../../../scripts/hearth-priv.socket");
        let has = |line: &str| unit.lines().any(|l| l.trim() == line);
        assert!(has("ListenStream=/run/hearth/priv.sock"));
        assert!(has("SocketMode=0660"));
        assert!(has("SocketGroup=hearth"));
        assert!(has("SocketUser=root"));
        assert!(has("Accept=yes"));
        // A path, never a network port.
        assert!(unit
            .lines()
            .filter_map(|l| l.trim().strip_prefix("ListenStream="))
            .all(|value| value.starts_with('/')));
        let service = include_str!("../../../scripts/hearth-priv@.service");
        assert!(service.lines().any(|l| l.trim() == "StandardInput=socket"));
        assert!(service.lines().any(|l| l.trim() == "User=root"));
    }

    #[test]
    fn a_release_is_taken_without_links_and_replaces_keeping_the_old() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("hearth-priv-replace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("new/web/pkg")).unwrap();
        std::fs::write(dir.join("new/web/index.html"), "new").unwrap();
        std::fs::write(dir.join("new/web/pkg/app.wasm"), "wasm").unwrap();
        std::fs::write(dir.join("new/hearthd"), "binary").unwrap();
        std::fs::set_permissions(dir.join("new/hearthd"), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::create_dir_all(dir.join("installed/web")).unwrap();
        std::fs::write(dir.join("installed/web/index.html"), "old").unwrap();
        replace(&dir.join("new/web"), &dir.join("installed/web")).unwrap();
        replace(&dir.join("new/hearthd"), &dir.join("installed/hearthd")).unwrap();
        let read = |p: &str| std::fs::read_to_string(dir.join(p)).unwrap();
        assert_eq!(read("installed/web/index.html"), "new");
        assert_eq!(read("installed/web/pkg/app.wasm"), "wasm");
        assert_eq!(read("installed/web.prev/index.html"), "old");
        let mode = std::fs::metadata(dir.join("installed/hearthd")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o755);
        // A link anywhere in a release is refused, and nothing changes.
        std::os::unix::fs::symlink("/etc/hostname", dir.join("new/web/pkg/leak")).unwrap();
        assert!(replace(&dir.join("new/web"), &dir.join("installed/web")).is_err());
        assert_eq!(read("installed/web/index.html"), "new");
        assert!(!dir.join("installed/.web.new").exists());
        // The archive is never read through a link.
        std::os::unix::fs::symlink("/etc/hostname", dir.join("link.tar.gz")).unwrap();
        assert!(take_archive(&dir.join("link.tar.gz"), &dir.join("unpack")).is_err());
        std::fs::write(dir.join("real.tar.gz"), "tar").unwrap();
        take_archive(&dir.join("real.tar.gz"), &dir.join("unpack")).unwrap();
        assert_eq!(read("unpack/release.tar.gz"), "tar");
        let mode = std::fs::metadata(dir.join("unpack")).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
