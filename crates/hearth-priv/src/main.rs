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
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use check::{Conf, Machine, Program, Request, Step};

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
/// Held while a request changes anything, so two helpers never write the
/// same file at once.
const LOCK: &str = "/run/hearth/priv.lock";

#[tokio::main(flavor = "current_thread")]
async fn main() {
    hearth_kit::init("hearth-priv");
    let reply = match serve().await {
        Ok(done) => json!({ "ok": true, "done": done }),
        Err(message) => {
            hearth_kit::log!("refused or failed: {message}");
            json!({ "error": message })
        }
    };
    let mut out = tokio::io::stdout();
    let _ = out.write_all(format!("{reply}\n").as_bytes()).await;
    let _ = out.flush().await;
}

async fn serve() -> Result<Vec<String>, String> {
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
        if text.contains("smbpasswd") {
            "that is not a request the helper takes".to_owned()
        } else {
            format!("that is not a request the helper takes: {e}")
        }
    })?;
    // One request at a time from the check to the last step, so what was
    // checked is still true and no two write the same file.
    let _lock = lock()?;
    let machine = read_machine().await;
    let steps = check::plan(request, &machine)?;
    let mut done = Vec::new();
    for step in steps {
        let what = step.describe();
        hearth_kit::log!("{what}");
        run(step).await?;
        done.push(what);
    }
    Ok(done)
}

fn lock() -> Result<std::fs::File, String> {
    let _ = std::fs::create_dir_all(Path::new(LOCK).parent().unwrap_or(Path::new("/run")));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(LOCK)
        .map_err(|e| format!("cannot open {LOCK}: {e}"))?;
    file.lock()
        .map_err(|e| format!("cannot lock {LOCK}: {e}"))?;
    Ok(file)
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
            "NAME,TYPE,FSTYPE,MOUNTPOINTS",
        ],
    )
    .await;
    let findmnt = output(
        "findmnt",
        &["--json", "--list", "--output", "TARGET,SOURCE,FSTYPE"],
    )
    .await;
    Machine {
        lsblk: json(lsblk),
        findmnt: json(findmnt),
        conf: read_conf(),
        own_units: units(true),
        foreign_units: units(false),
        users: people(),
        root_only,
    }
}

/// Not a link, owned by root, writable by nobody else.
fn root_only(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path)
        .is_ok_and(|m| !m.file_type().is_symlink() && m.uid() == 0 && m.mode() & 0o022 == 0)
}

/// People's accounts from `/etc/passwd`: uid 1000 and up, not `nobody`.
fn people() -> Vec<String> {
    std::fs::read_to_string("/etc/passwd")
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(':');
            let name = fields.next()?;
            let uid: u32 = fields.nth(1)?.parse().ok()?;
            (uid >= 1000 && uid != 65534).then(|| name.to_owned())
        })
        .collect()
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

/// The units in the unit folder that the helper wrote (`own`), or the
/// `.mount` units someone else wrote.
fn units(own: bool) -> Vec<String> {
    std::fs::read_dir(check::UNIT_DIR)
        .into_iter()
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

fn is_own_unit(path: &Path) -> bool {
    std::fs::read_to_string(path).is_ok_and(|text| text.lines().next() == Some(check::UNIT_MARK))
}

async fn run(step: Step) -> Result<(), String> {
    match step {
        Step::Run {
            program,
            args,
            stdin,
        } => run_program(program, &args, stdin).await,
        Step::Mkdir(path) => std::fs::create_dir_all(&path)
            .map_err(|e| format!("cannot create {}: {e}", path.display())),
        Step::Write { path, text } => write(&path, &text, false),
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

/// Runs a program from the table with the argument list the check built.
/// Standard input, if any, is written and never logged.
async fn run_program(
    program: Program,
    args: &[String],
    stdin: Option<String>,
) -> Result<(), String> {
    let name = program.name();
    let path = find(name).ok_or_else(|| format!("{name} is not installed"))?;
    let mut child = tokio::process::Command::new(path)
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
}
