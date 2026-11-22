//! Checks a compose file against this server before `compose up`, so an
//! install fails with a plain reason instead of halfway through: bind
//! sources that do not exist, a published port that is taken, and Docker's
//! socket on Kiri. Nothing here changes the file; the bytes installed are
//! the ones the admin confirmed.
//!
//! The rule for bind sources: Hearth creates a missing one only inside the
//! app's stack folder or inside an existing data root (`--data-root`,
//! `/DATA` on a CasaOS-style pool). Anything else that is missing is
//! reported by name and left alone.

use serde_yaml_ng::Value;
use std::path::{Component, Path, PathBuf};

/// Where Docker's own API socket is bound from, under both spellings.
const DOCKER_SOCKETS: [&str; 2] = ["/var/run/docker.sock", "/run/docker.sock"];
/// The pool CasaOS store files bind into.
const CASAOS_ROOT: &str = "/DATA";

/// What one install is checked against.
pub struct Host {
    /// The app's stack folder, which may not exist yet.
    pub stack: PathBuf,
    /// `--data-root`. Children are created only while it exists.
    pub data_root: PathBuf,
    /// The variables Hearth sets for compose (`AppID`, `PUID`, ...).
    pub vars: Vec<(&'static str, String)>,
    /// The app is placed on Kiri.
    pub kiri: bool,
    /// Ports other containers already publish, with their protocol.
    pub taken: Vec<(u16, String)>,
}

/// What the install will do before `compose up`.
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    /// Missing bind sources to create, each allowed by the rule above.
    pub create: Vec<PathBuf>,
}

/// Checks `text` against the host, and returns what to create.
pub fn check(text: &str, host: &Host) -> Result<Plan, String> {
    let doc: Value =
        serde_yaml_ng::from_str(text).map_err(|e| format!("This is not valid YAML: {e}"))?;
    let lookup = |name: &str| lookup(&host.vars, name);
    let mut plan = Plan::default();
    for source in binds(&doc, &lookup, &host.stack)? {
        if host.kiri && DOCKER_SOCKETS.iter().any(|s| source == Path::new(s)) {
            return Err(format!(
                "This app binds {}, the engine's root API. On a Kiri host that path is \
                 missing, a link to /run/kiri/docker.sock, or Docker Engine's own socket, \
                 so the app would not get what it expects. Edit the file, or send the app \
                 to Docker Engine.",
                source.display()
            ));
        }
        if source.symlink_metadata().is_ok() {
            continue;
        }
        if inside(&source, &host.stack)
            || (host.data_root.is_dir() && inside(&source, &host.data_root))
        {
            if !plan.create.contains(&source) {
                plan.create.push(source);
            }
        } else if source.starts_with(CASAOS_ROOT) && !Path::new(CASAOS_ROOT).is_dir() {
            return Err(format!(
                "This app keeps its data in {}, but {CASAOS_ROOT} does not exist on this \
                 server. Create it (or mount your storage there), or edit the file.",
                source.display()
            ));
        } else {
            return Err(format!(
                "This app binds {}, which does not exist. Create it, or edit the file.",
                source.display()
            ));
        }
    }
    for (port, proto) in ports(&doc, &lookup)? {
        let listed = host
            .taken
            .iter()
            .any(|(p, other)| *p == port && other.eq_ignore_ascii_case(&proto));
        if listed || bound(port, &proto) {
            return Err(format!(
                "Port {port}/{proto} is already in use on this server. Stop what uses it, \
                 or change the port in the file."
            ));
        }
    }
    Ok(plan)
}

/// The bind sources under the data root that belong to app `id`: the
/// folder named after the app (`/DATA/AppData/<id>`), never a shared one
/// such as `/DATA/Media`, and never the data root itself. For removing an
/// app with its data.
pub fn app_data(text: &str, id: &str, host: &Host) -> Vec<PathBuf> {
    let Ok(doc) = serde_yaml_ng::from_str::<Value>(text) else {
        return Vec::new();
    };
    let lookup = |name: &str| lookup(&host.vars, name);
    let Ok(sources) = binds(&doc, &lookup, &host.stack) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = Vec::new();
    for source in sources {
        let Ok(rest) = source.strip_prefix(&host.data_root) else {
            continue;
        };
        let mut folder = host.data_root.to_owned();
        for part in rest.components() {
            folder.push(part);
            if part.as_os_str() == id {
                if inside(&folder, &host.data_root) && !found.contains(&folder) {
                    found.push(folder);
                }
                break;
            }
        }
    }
    found
}

fn lookup(vars: &[(&str, String)], name: &str) -> Option<String> {
    vars.iter()
        .find(|(key, _)| *key == name)
        .map(|(_, value)| value.clone())
        .or_else(|| std::env::var(name).ok())
}

/// Every bind source in the file, absolute and with `.` and `..` resolved.
fn binds(
    doc: &Value,
    lookup: &dyn Fn(&str) -> Option<String>,
    stack: &Path,
) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    for service in services(doc) {
        let Some(volumes) = service.get("volumes").and_then(Value::as_sequence) else {
            continue;
        };
        for volume in volumes {
            let source = match volume {
                // `SOURCE:TARGET[:MODE]`. A source that starts like a path is
                // a bind; anything else names a volume.
                Value::String(short) => {
                    let short = interpolate(short, lookup)?;
                    match short.split_once(':') {
                        Some((source, _)) if looks_like_path(source) => Some(source.to_owned()),
                        _ => None,
                    }
                }
                Value::Mapping(_) if volume.get("type").and_then(Value::as_str) == Some("bind") => {
                    match volume.get("source").and_then(Value::as_str) {
                        Some(source) => Some(interpolate(source, lookup)?),
                        None => None,
                    }
                }
                _ => None,
            };
            if let Some(source) = source {
                found.push(absolute(&source, stack, lookup));
            }
        }
    }
    Ok(found)
}

/// Every host port the file publishes, with its protocol.
fn ports(
    doc: &Value,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<Vec<(u16, String)>, String> {
    let mut found = Vec::new();
    for service in services(doc) {
        let Some(list) = service.get("ports").and_then(Value::as_sequence) else {
            continue;
        };
        for entry in list {
            let (published, proto) = match entry {
                Value::String(short) => short_port(&interpolate(short, lookup)?),
                // A bare number is a container port; Docker picks the host one.
                Value::Number(_) => (None, "tcp".to_owned()),
                Value::Mapping(_) => {
                    let published = match entry.get("published") {
                        Some(Value::String(text)) => Some(interpolate(text, lookup)?),
                        Some(Value::Number(n)) => Some(n.to_string()),
                        _ => None,
                    };
                    let proto = entry
                        .get("protocol")
                        .and_then(Value::as_str)
                        .unwrap_or("tcp")
                        .to_ascii_lowercase();
                    (published, proto)
                }
                _ => (None, "tcp".to_owned()),
            };
            if let Some(published) = published.filter(|p| !p.is_empty()) {
                for port in range(&published)? {
                    found.push((port, proto.clone()));
                }
            }
        }
    }
    Ok(found)
}

fn services(doc: &Value) -> impl Iterator<Item = &Value> {
    doc.get("services")
        .and_then(Value::as_mapping)
        .into_iter()
        .flat_map(|services| services.values())
}

/// `[IP:]HOST:CONTAINER[/PROTO]`, IPv6 addresses in brackets. Returns the
/// host part, if there is one, and the protocol.
fn short_port(text: &str) -> (Option<String>, String) {
    let (spec, proto) = match text.rsplit_once('/') {
        Some((spec, proto)) => (spec, proto.to_ascii_lowercase()),
        None => (text, "tcp".to_owned()),
    };
    // Drop a bracketed IPv6 address so its colons do not count.
    let spec = match spec.rfind(']') {
        Some(end) => spec[end + 1..].trim_start_matches(':'),
        None => spec,
    };
    let parts: Vec<&str> = spec.split(':').collect();
    let host = match parts.len() {
        2 => Some(parts[0]),
        3 => Some(parts[1]),
        _ => None,
    };
    (host.map(str::to_owned), proto)
}

/// `8080` or `8080-8090`.
fn range(text: &str) -> Result<Vec<u16>, String> {
    let bad = || format!("The published port {text:?} is not a port number.");
    let number = |s: &str| s.trim().parse::<u16>().map_err(|_| bad());
    match text.split_once('-') {
        Some((low, high)) => {
            let (low, high) = (number(low)?, number(high)?);
            if low > high {
                return Err(bad());
            }
            Ok((low..=high).collect())
        }
        None => Ok(vec![number(text)?]),
    }
}

/// Whether something on this machine already listens on the port. Only
/// "in use" counts: a port below 1024 that Hearth may not bind is not a
/// collision.
fn bound(port: u16, proto: &str) -> bool {
    use std::io::ErrorKind::AddrInUse;
    let addr = ("0.0.0.0", port);
    let result = if proto == "udp" {
        std::net::UdpSocket::bind(addr).map(drop)
    } else {
        std::net::TcpListener::bind(addr).map(drop)
    };
    matches!(result, Err(e) if e.kind() == AddrInUse)
}

fn looks_like_path(source: &str) -> bool {
    source.starts_with('/') || source.starts_with('.') || source.starts_with('~')
}

fn absolute(source: &str, stack: &Path, lookup: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    let path = match source.strip_prefix('~') {
        Some(rest) => {
            PathBuf::from(lookup("HOME").unwrap_or_default()).join(rest.trim_start_matches('/'))
        }
        None => stack.join(source),
    };
    normalize(&path)
}

/// Resolves `.` and `..` by text, the way compose does.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// Whether `path` is `root` or below it, also after following the links
/// that exist on the way, so a link inside the root cannot lead out of it.
fn inside(path: &Path, root: &Path) -> bool {
    path.starts_with(root) && real(path).starts_with(real(root))
}

/// The path with its deepest existing ancestor resolved through links.
fn real(path: &Path) -> PathBuf {
    let mut base = path.to_owned();
    let mut rest = Vec::new();
    loop {
        if let Ok(found) = base.canonicalize() {
            return rest.iter().rev().fold(found, |p, part| p.join(part));
        }
        match (base.file_name().map(ToOwned::to_owned), base.parent()) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                base = parent.to_owned();
            }
            _ => return path.to_owned(),
        }
    }
}

/// Compose's variable syntax: `$NAME`, `${NAME}`, `${NAME:-default}`,
/// `${NAME-default}`, `${NAME:?error}`, `${NAME?error}`, `${NAME:+other}`,
/// `${NAME+other}`, and `$$` for a dollar sign. An unset variable is empty,
/// as in compose. Written here because no crate in the tree covers the
/// whole syntax, and it is small.
fn interpolate(text: &str, lookup: &dyn Fn(&str) -> Option<String>) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        if let Some(tail) = after.strip_prefix('$') {
            out.push('$');
            rest = tail;
        } else if let Some(inner) = after.strip_prefix('{') {
            let end = closing_brace(inner)
                .ok_or_else(|| format!("{text:?} has a `${{` with no closing brace."))?;
            out.push_str(&expand(&inner[..end], lookup)?);
            rest = &inner[end + 1..];
        } else {
            let len = after
                .char_indices()
                .find(|&(i, c)| {
                    !(c == '_' || c.is_ascii_alphabetic() || (i > 0 && c.is_ascii_digit()))
                })
                .map_or(after.len(), |(i, _)| i);
            if len == 0 {
                out.push('$');
            } else {
                out.push_str(&lookup(&after[..len]).unwrap_or_default());
            }
            rest = &after[len..];
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// The index of the `}` that closes a `${`, allowing nested ones.
fn closing_brace(text: &str) -> Option<usize> {
    let mut depth = 0;
    for (i, c) in text.char_indices() {
        match c {
            '{' => depth += 1,
            '}' if depth == 0 => return Some(i),
            '}' => depth -= 1,
            _ => {}
        }
    }
    None
}

fn expand(inner: &str, lookup: &dyn Fn(&str) -> Option<String>) -> Result<String, String> {
    let name_len = inner
        .find(|c: char| !(c == '_' || c.is_ascii_alphanumeric()))
        .unwrap_or(inner.len());
    let (name, op) = inner.split_at(name_len);
    let value = lookup(name);
    let set = value.is_some();
    let nonempty = value.as_deref().is_some_and(|v| !v.is_empty());
    let word = |prefix: usize| interpolate(&op[prefix..], lookup);
    Ok(match op {
        "" => value.unwrap_or_default(),
        _ if op.starts_with(":-") => {
            if nonempty {
                value.unwrap()
            } else {
                word(2)?
            }
        }
        _ if op.starts_with('-') => {
            if set {
                value.unwrap()
            } else {
                word(1)?
            }
        }
        _ if op.starts_with(":+") => {
            if nonempty {
                word(2)?
            } else {
                String::new()
            }
        }
        _ if op.starts_with('+') => {
            if set {
                word(1)?
            } else {
                String::new()
            }
        }
        _ if op.starts_with(":?") || op.starts_with('?') => {
            let required = if op.starts_with(':') { nonempty } else { set };
            if required {
                value.unwrap()
            } else {
                let skip = if op.starts_with(':') { 2 } else { 1 };
                return Err(format!("This file needs {name} to be set: {}", word(skip)?));
            }
        }
        _ => {
            return Err(format!(
                "`${{{inner}}}` is not a variable compose understands."
            ))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars() -> Vec<(&'static str, String)> {
        vec![
            ("AppID", "demo".into()),
            ("PUID", "1000".into()),
            ("EMPTY", String::new()),
        ]
    }

    fn expand_text(text: &str) -> Result<String, String> {
        let vars = vars();
        interpolate(text, &|name| lookup(&vars, name))
    }

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn scratch(name: &str) -> Scratch {
        let dir =
            std::env::temp_dir().join(format!("hearth-preflight-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("stacks")).unwrap();
        std::fs::create_dir_all(dir.join("DATA")).unwrap();
        Scratch(dir)
    }

    fn check_in(
        dir: &Path,
        text: &str,
        kiri: bool,
        taken: &[(u16, String)],
    ) -> Result<Plan, String> {
        let host = Host {
            stack: dir.join("stacks/demo"),
            data_root: dir.join("DATA"),
            vars: vars(),
            kiri,
            taken: taken.to_vec(),
        };
        check(text, &host)
    }

    #[test]
    fn compose_variables_are_expanded() {
        assert_eq!(
            expand_text("/DATA/AppData/$AppID/config").unwrap(),
            "/DATA/AppData/demo/config"
        );
        assert_eq!(expand_text("${AppID}-${PUID}").unwrap(), "demo-1000");
        assert_eq!(
            expand_text("${MISSING_HEARTH_VAR:-/srv/${AppID}}").unwrap(),
            "/srv/demo"
        );
        assert_eq!(
            expand_text("${EMPTY-set}|${EMPTY:-unset}").unwrap(),
            "|unset"
        );
        assert_eq!(
            expand_text("${AppID:+yes}${MISSING_HEARTH_VAR+no}").unwrap(),
            "yes"
        );
        assert_eq!(expand_text("cost $$5 and $").unwrap(), "cost $5 and $");
        assert!(expand_text("${MISSING_HEARTH_VAR:?needs a path}")
            .unwrap_err()
            .contains("needs a path"));
        assert!(expand_text("${AppID").is_err());
    }

    #[test]
    fn port_specs_are_read() {
        assert_eq!(short_port("8080:80"), (Some("8080".into()), "tcp".into()));
        assert_eq!(
            short_port("127.0.0.1:53:53/UDP"),
            (Some("53".into()), "udp".into())
        );
        assert_eq!(
            short_port("[::1]:8443:443"),
            (Some("8443".into()), "tcp".into())
        );
        assert_eq!(short_port("80"), (None, "tcp".into()));
        assert_eq!(range("7000-7002").unwrap(), vec![7000, 7001, 7002]);
        assert!(range("http").is_err());
    }

    #[test]
    fn missing_binds_are_created_only_inside_the_stack_or_data_root() {
        let dir = scratch("binds");
        let root = &dir.0;
        let text = "services:\n  web:\n    image: x\n    volumes:\n      - ./config:/config\n      - ${AppID}-cache:/cache\n      - type: bind\n        source: ${DATA_ROOT_FOR_TEST:-DATAROOT}/AppData/$AppID/media\n        target: /media\n";
        let text = text.replace(
            "${DATA_ROOT_FOR_TEST:-DATAROOT}",
            &root.join("DATA").to_string_lossy(),
        );
        let plan = check_in(root, &text, false, &[]).unwrap();
        assert_eq!(
            plan.create,
            vec![
                root.join("stacks/demo/config"),
                root.join("DATA/AppData/demo/media")
            ]
        );
        // Outside both, a missing path is named and nothing is planned.
        let outside = root.join("elsewhere/x");
        let text = format!(
            "services:\n  web:\n    image: x\n    volumes:\n      - {}:/x\n",
            outside.display()
        );
        let err = check_in(root, &text, false, &[]).unwrap_err();
        assert!(err.contains(&outside.display().to_string()), "{err}");
        // `..` cannot climb out of the stack folder.
        let text =
            "services:\n  web:\n    image: x\n    volumes:\n      - ../../../etc-hearth-test:/x\n";
        assert!(check_in(root, text, false, &[]).is_err());
        // A path that exists is left as it is.
        let text = format!(
            "services:\n  web:\n    image: x\n    volumes:\n      - {}:/x\n",
            root.display()
        );
        assert_eq!(check_in(root, &text, false, &[]).unwrap(), Plan::default());
    }

    #[test]
    fn a_link_inside_the_data_root_cannot_lead_out_of_it() {
        let dir = scratch("link");
        let root = &dir.0;
        std::fs::create_dir_all(root.join("outside")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(root.join("outside"), root.join("DATA/escape")).unwrap();
        let text = format!(
            "services:\n  web:\n    image: x\n    volumes:\n      - {}/new:/x\n",
            root.join("DATA/escape").display()
        );
        assert!(check_in(root, &text, false, &[]).is_err());
    }

    #[test]
    fn docker_socket_is_refused_on_kiri_only() {
        let dir = scratch("sock");
        let text = "services:\n  web:\n    image: x\n    volumes:\n      - /var/run/docker.sock:/var/run/docker.sock\n";
        let err = check_in(&dir.0, text, true, &[]).unwrap_err();
        assert!(
            err.contains("/var/run/docker.sock") && err.contains("Docker Engine"),
            "{err}"
        );
        // On Docker Engine it is an ordinary bind: fine if it exists, named if not.
        match check_in(&dir.0, text, false, &[]) {
            Ok(_) => assert!(Path::new("/var/run/docker.sock").exists()),
            Err(e) => assert!(e.contains("does not exist"), "{e}"),
        }
    }

    #[test]
    fn a_taken_port_is_refused() {
        let dir = scratch("port");
        let text = "services:\n  web:\n    image: x\n    ports:\n      - \"8096:8096\"\n      - target: 53\n        published: \"53\"\n        protocol: udp\n";
        let err = check_in(&dir.0, text, false, &[(8096, "tcp".into())]).unwrap_err();
        assert!(err.contains("8096/tcp"), "{err}");
        // Same number, other protocol: no clash.
        assert!(check_in(
            &dir.0,
            text,
            false,
            &[(8096, "udp".into()), (53, "tcp".into())]
        )
        .is_ok());
        // Something really listening counts too.
        let listener = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let text = format!("services:\n  web:\n    image: x\n    ports:\n      - {port}:80\n");
        assert!(check_in(&dir.0, &text, false, &[])
            .unwrap_err()
            .contains(&port.to_string()));
    }

    #[test]
    fn app_data_is_only_the_folder_named_after_the_app() {
        let dir = scratch("appdata");
        let data_root = dir.0.join("DATA");
        let host = Host {
            stack: dir.0.join("stacks/demo"),
            data_root: data_root.clone(),
            vars: vars(),
            kiri: false,
            taken: Vec::new(),
        };
        let text = format!(
            "services:\n  web:\n    image: x\n    volumes:\n      - {r}/AppData/$AppID/config:/config\n      - {r}/AppData/$AppID/cache:/cache\n      - {r}/Media:/media\n      - {r}:/all\n",
            r = data_root.display()
        );
        assert_eq!(
            app_data(&text, "demo", &host),
            vec![data_root.join("AppData/demo")]
        );
    }
}
