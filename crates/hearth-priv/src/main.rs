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

use hearth_kit::host::{find, is_root, output, write};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use check::{Conf, Machine, Program, Request, Step};

/// The installer writes this as root; the helper trusts nothing else.
const CONF: &str = "/etc/hearth/helper.conf";
/// A request is a few paths and names. Anything longer is not one.
const MAX_REQUEST: u64 = 64 * 1024;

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
    tokio::io::stdin()
        .take(MAX_REQUEST)
        .read_to_string(&mut text)
        .await
        .map_err(|e| format!("the request could not be read: {e}"))?;
    let request: Request = serde_json::from_str(text.trim()).map_err(|e| {
        // A parse error can quote a field's value; a password stays out.
        if text.contains("smbpasswd") {
            "that is not a request the helper takes".to_owned()
        } else {
            format!("that is not a request the helper takes: {e}")
        }
    })?;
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
        own_units: own_units(),
    }
}

/// The conf file, only if root owns it and nobody else can write it.
fn read_conf() -> Conf {
    use std::os::unix::fs::MetadataExt;
    let trusted = std::fs::metadata(CONF).is_ok_and(|m| m.uid() == 0 && m.mode() & 0o022 == 0);
    if !trusted {
        return Conf::default();
    }
    let mut conf = Conf::parse(&std::fs::read_to_string(CONF).unwrap_or_default());
    // Compared with real paths later, so made real here.
    conf.data_root = conf.data_root.and_then(|p| p.canonicalize().ok());
    conf.stacks = conf.stacks.and_then(|p| p.canonicalize().ok());
    conf
}

/// The units in the unit folder that the helper wrote.
fn own_units() -> Vec<String> {
    std::fs::read_dir(check::UNIT_DIR)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| is_own_unit(&entry.path()))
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
        .spawn()
        .map_err(|e| format!("{name}: {e}"))?;
    if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
        pipe.write_all(text.as_bytes())
            .await
            .map_err(|e| format!("{name}: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .await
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
