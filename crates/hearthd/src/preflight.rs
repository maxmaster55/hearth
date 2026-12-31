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

/// A host port some container publishes.
#[derive(Clone, Debug, PartialEq)]
pub struct Taken {
    pub port: u16,
    pub proto: String,
    /// The app it belongs to, by name.
    pub by: String,
}

/// What one install is checked against.
#[derive(Clone)]
pub struct Host {
    /// The app's stack folder, which may not exist yet.
    pub stack: PathBuf,
    /// `--data-root`. Children are created only while it exists.
    pub data_root: PathBuf,
    /// The variables Hearth sets for compose (`AppID`, `PUID`, ...).
    pub vars: Vec<(&'static str, String)>,
    /// The app is placed on Kiri.
    pub kiri: bool,
    /// Ports other apps already publish.
    pub taken: Vec<Taken>,
    /// Ports this app's own containers publish now. They are let go when
    /// the app is made again, so they are not in its way.
    pub own: Vec<(u16, String)>,
}

impl Host {
    /// A variable's value as compose will see it.
    pub fn var(&self, name: &str) -> Option<String> {
        self.vars
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.clone())
            .or_else(|| std::env::var(name).ok())
    }

    /// `text` with its variables filled in.
    pub fn expand(&self, text: &str) -> Result<String, String> {
        interpolate(text, &|name| self.var(name))
    }
}

/// What the install will do before `compose up`.
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    /// Missing bind sources to create, each allowed by the rule above.
    pub create: Vec<PathBuf>,
}

/// Checks `text` against the host, and returns what to create.
pub fn check(text: &str, host: &Host) -> Result<Plan, String> {
    let plan = check_binds(text, host)?;
    let doc = parse(text)?;
    let lookup = |name: &str| host.var(name);
    let ports = ports(&doc, &lookup)?;
    for Port { of, profiled } in &ports {
        if let Some(why) = port_in_use(of.port, &of.proto, of.ip.as_deref(), host) {
            return Err(format!("{why} Stop what uses it, or change the port."));
        }
        let both = |other: &Port| !other.profiled && other.of.clashes(of);
        if !profiled && ports.iter().any(both) {
            return Err(format!("{} Change one of them.", of.twice()));
        }
    }
    Ok(plan)
}

/// Says so when a host port is not free for this app.
pub fn port_in_use(port: u16, proto: &str, ip: Option<&str>, host: &Host) -> Option<String> {
    let same = |p: u16, other: &str| p == port && other.eq_ignore_ascii_case(proto);
    if let Some(taken) = host.taken.iter().find(|t| same(t.port, &t.proto)) {
        return Some(format!("Port {port}/{proto} is already in use by {}.", taken.by));
    }
    if host.own.iter().any(|(p, other)| same(*p, other)) || !bound(port, proto, ip) {
        return None;
    }
    Some(format!("Port {port}/{proto} is already in use on this server."))
}

/// The bind half of `check`: for a file whose containers may already be
/// running, so their own ports are not in the way.
pub fn check_binds(text: &str, host: &Host) -> Result<Plan, String> {
    let doc = parse(text)?;
    let lookup = |name: &str| host.var(name);
    let mut plan = Plan::default();
    for bind in binds(&doc, &lookup, &host.stack)? {
        if check_bind(&bind.source, bind.create, host)? == Found::Missing
            && !plan.create.contains(&bind.source)
        {
            plan.create.push(bind.source);
        }
    }
    Ok(plan)
}

/// What there is at a bind source that an install can go ahead with.
#[derive(Debug, PartialEq)]
pub enum Found {
    There,
    /// Nothing yet, in a place where Hearth creates it.
    Missing,
}

/// Checks one bind source. `create` is false for one the file says must be
/// there already.
pub fn check_bind(source: &Path, create: bool, host: &Host) -> Result<Found, String> {
    if host.kiri && is_docker_socket(source) {
        return Err(format!(
            "This app binds {}, the engine's root API. On a Kiri host that path is \
             missing, a link to /run/kiri/docker.sock, or Docker Engine's own socket, \
             so the app would not get what it expects. Edit the file, or send the app \
             to Docker Engine.",
            source.display()
        ));
    }
    if source.symlink_metadata().is_ok() {
        return Ok(Found::There);
    }
    if create
        && (inside(source, &host.stack)
            || (host.data_root.is_dir() && inside(source, &host.data_root)))
    {
        return Ok(Found::Missing);
    }
    if source.starts_with(CASAOS_ROOT) && !Path::new(CASAOS_ROOT).is_dir() {
        return Err(format!(
            "This app keeps its data in {}, but {CASAOS_ROOT} does not exist on this \
             server. Create it (or mount your storage there), or choose another folder.",
            source.display()
        ));
    }
    Err(format!(
        "This app binds {}, which does not exist. Create it, or choose another folder.",
        source.display()
    ))
}

pub fn is_docker_socket(source: &Path) -> bool {
    DOCKER_SOCKETS.iter().any(|s| source == Path::new(s))
}

/// A bind source as it is written, made absolute.
pub fn bind_source(source: &str, host: &Host) -> PathBuf {
    absolute(source, &host.stack, &|name| host.var(name))
}

/// Every bind source in the file, absolute, as `check` sees them.
pub fn bind_sources(text: &str, host: &Host) -> Result<Vec<PathBuf>, String> {
    let doc = parse(text)?;
    let lookup = |name: &str| host.var(name);
    Ok(binds(&doc, &lookup, &host.stack)?
        .into_iter()
        .map(|bind| bind.source)
        .collect())
}

/// The app's own folder under the data root, `<data root>/AppData/<id>`,
/// when the file binds something inside it. Never a shared folder such as
/// `/DATA/Media`, another app's folder, or the data root itself. For
/// removing an app with its data.
pub fn app_data(text: &str, id: &str, host: &Host) -> Option<PathBuf> {
    let doc = parse(text).ok()?;
    let lookup = |name: &str| host.var(name);
    let folder = host.data_root.join("AppData").join(id);
    let used = binds(&doc, &lookup, &host.stack)
        .ok()?
        .into_iter()
        .any(|bind| bind.source.starts_with(&folder));
    (used && inside(&folder, &host.data_root)).then_some(folder)
}

/// The file as compose reads it, with `<<:` merge keys applied.
fn parse(text: &str) -> Result<Value, String> {
    let mut doc: Value =
        serde_yaml_ng::from_str(text).map_err(|e| format!("This is not valid YAML: {e}"))?;
    doc.apply_merge()
        .map_err(|e| format!("This file's `<<:` merge keys are not valid: {e}"))?;
    Ok(doc)
}

/// One bind mount's host side.
struct Bind {
    /// Absolute, with `.` and `..` resolved.
    source: PathBuf,
    /// Whether a missing source may be created: not when the long syntax
    /// says `create_host_path: false`.
    create: bool,
}

/// Every bind in the file.
fn binds(
    doc: &Value,
    lookup: &dyn Fn(&str) -> Option<String>,
    stack: &Path,
) -> Result<Vec<Bind>, String> {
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
                let create = volume
                    .get("bind")
                    .and_then(|b| b.get("create_host_path"))
                    .and_then(Value::as_bool)
                    != Some(false);
                found.push(Bind {
                    source: absolute(&source, stack, lookup),
                    create,
                });
            }
        }
    }
    Ok(found)
}

/// One host port, and what in the file it leads to.
#[derive(Clone, Debug, PartialEq)]
pub struct PortUse {
    pub port: u16,
    pub proto: String,
    /// The address it is published on, when the file names one.
    pub ip: Option<String>,
    service: String,
    container: String,
}

impl PortUse {
    /// Whether the two cannot both be had. The same entry written twice is
    /// one to compose.
    pub fn clashes(&self, other: &PortUse) -> bool {
        let every = |ip: &Option<String>| ip.as_deref().is_none_or(|ip| ip == "0.0.0.0" || ip == "::");
        (self.port, &self.proto) == (other.port, &other.proto)
            && (&self.service, &self.container) != (&other.service, &other.container)
            && (every(&self.ip) || every(&other.ip) || self.ip == other.ip)
    }

    pub fn twice(&self) -> String {
        format!("Port {}/{} is in this file twice.", self.port, self.proto)
    }
}

/// The host ports `ports`, for the port or range `inside` the container.
pub fn uses(service: &str, ports: Vec<u16>, inside: &str, proto: &str, ip: Option<&str>) -> Vec<PortUse> {
    let within = range(inside).unwrap_or_default();
    let one = |(i, port)| PortUse {
        port,
        proto: proto.to_owned(),
        ip: ip.map(str::to_owned),
        service: service.to_owned(),
        container: within.get(i).map_or(inside.to_owned(), u16::to_string),
    };
    ports.into_iter().enumerate().map(one).collect()
}

/// One host port the file needs free.
struct Port {
    of: PortUse,
    /// Its service only starts when asked for by name, so it does not stand
    /// in the way of another.
    profiled: bool,
}

/// Every host port the file needs free. A host range for a single
/// container port lets Docker pick any free port in it, so it is not
/// checked; a range mapped onto a range of the same size needs each one.
fn ports(doc: &Value, lookup: &dyn Fn(&str) -> Option<String>) -> Result<Vec<Port>, String> {
    let mut found = Vec::new();
    let all = doc.get("services").and_then(Value::as_mapping);
    for (name, service) in all.into_iter().flatten() {
        let name = name.as_str().unwrap_or_default();
        let profiles = service.get("profiles").and_then(Value::as_sequence);
        let profiled = profiles.is_some_and(|names| !names.is_empty());
        let Some(list) = service.get("ports").and_then(Value::as_sequence) else {
            continue;
        };
        for entry in list {
            let spec = match entry {
                Value::String(short) => short_port(&interpolate(short, lookup)?),
                Value::Mapping(_) => {
                    let text = |key: &str| -> Result<Option<String>, String> {
                        Ok(match entry.get(key) {
                            Some(Value::String(text)) => Some(interpolate(text, lookup)?),
                            Some(Value::Number(n)) => Some(n.to_string()),
                            _ => None,
                        })
                    };
                    PortSpec {
                        ip: text("host_ip")?,
                        host: text("published")?,
                        container: text("target")?.unwrap_or_default(),
                        proto: entry
                            .get("protocol")
                            .and_then(Value::as_str)
                            .unwrap_or("tcp")
                            .to_ascii_lowercase(),
                    }
                }
                // A bare number is a container port; Docker picks the host one.
                _ => continue,
            };
            let Some(host) = spec.host.filter(|h| !h.is_empty()) else {
                continue;
            };
            let hosts = range(&host)?;
            let containers = range(&spec.container).map_or(1, |c| c.len());
            if hosts.len() > 1 && hosts.len() != containers {
                continue;
            }
            let ip = spec.ip.filter(|ip| !ip.is_empty());
            let uses = uses(name, hosts, &spec.container, &spec.proto, ip.as_deref());
            found.extend(uses.into_iter().map(|of| Port { of, profiled }));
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

/// A port entry's parts, as written.
#[derive(Debug, PartialEq)]
struct PortSpec {
    ip: Option<String>,
    host: Option<String>,
    container: String,
    proto: String,
}

/// `[IP:][HOST:]CONTAINER[/PROTO]`, an IPv6 address in brackets.
fn short_port(text: &str) -> PortSpec {
    let (spec, proto) = match text.rsplit_once('/') {
        Some((spec, proto)) => (spec, proto.to_ascii_lowercase()),
        None => (text, "tcp".to_owned()),
    };
    // A bracketed IPv6 address first, so its colons do not count.
    let (ip, spec) = match spec.strip_prefix('[').and_then(|rest| rest.split_once(']')) {
        Some((ip, rest)) => (Some(ip.to_owned()), rest.trim_start_matches(':')),
        None => (None, spec),
    };
    let parts: Vec<&str> = spec.split(':').collect();
    let (ip, host, container) = match parts.as_slice() {
        [ip, host, container] => (Some((*ip).to_owned()), Some(*host), *container),
        [host, container] => (ip, Some(*host), *container),
        _ => (None, None, spec),
    };
    PortSpec {
        ip,
        host: host.map(str::to_owned),
        container: container.to_owned(),
        proto,
    }
}

/// `8080` or `8080-8090`.
pub fn range(text: &str) -> Result<Vec<u16>, String> {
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
fn bound(port: u16, proto: &str, ip: Option<&str>) -> bool {
    use std::io::ErrorKind::AddrInUse;
    let addr = (ip.unwrap_or("0.0.0.0"), port);
    let result = if proto == "udp" {
        std::net::UdpSocket::bind(addr).map(drop)
    } else {
        std::net::TcpListener::bind(addr).map(drop)
    };
    matches!(result, Err(e) if e.kind() == AddrInUse)
}

pub fn looks_like_path(source: &str) -> bool {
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
        host(Path::new("/nowhere"), false, &[]).expand(text)
    }

    fn host(dir: &Path, kiri: bool, taken: &[(u16, &str)]) -> Host {
        Host {
            stack: dir.join("stacks/demo"),
            data_root: dir.join("DATA"),
            vars: vars(),
            kiri,
            taken: taken
                .iter()
                .map(|&(port, proto)| Taken {
                    port,
                    proto: proto.into(),
                    by: "Other".into(),
                })
                .collect(),
            own: Vec::new(),
        }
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
        taken: &[(u16, &str)],
    ) -> Result<Plan, String> {
        check(text, &host(dir, kiri, taken))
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
        let spec = |ip: Option<&str>, host: Option<&str>, container: &str, proto: &str| PortSpec {
            ip: ip.map(str::to_owned),
            host: host.map(str::to_owned),
            container: container.into(),
            proto: proto.into(),
        };
        assert_eq!(short_port("8080:80"), spec(None, Some("8080"), "80", "tcp"));
        assert_eq!(
            short_port("127.0.0.1:53:53/UDP"),
            spec(Some("127.0.0.1"), Some("53"), "53", "udp")
        );
        assert_eq!(
            short_port("[::1]:8443:443"),
            spec(Some("::1"), Some("8443"), "443", "tcp")
        );
        assert_eq!(short_port("80"), spec(None, None, "80", "tcp"));
        assert_eq!(range("7000-7002").unwrap(), vec![7000, 7001, 7002]);
        assert!(range("http").is_err());
    }

    #[test]
    fn a_host_range_for_one_port_is_not_required_free() {
        let doc = parse(
            "services:\n  web:\n    image: x\n    ports:\n      - 8080-8090:80\n      - 9000-9001:9000-9001\n      - published: 7000-7005\n        target: 70\n",
        )
        .unwrap();
        let found: Vec<u16> = ports(&doc, &|_| None)
            .unwrap()
            .iter()
            .map(|p| p.of.port)
            .collect();
        assert_eq!(found, vec![9000, 9001]);
    }

    #[test]
    fn merge_keys_and_create_host_path_are_honoured() {
        let dir = scratch("merge");
        let text = "x-common: &common\n  volumes:\n    - /var/run/docker.sock:/var/run/docker.sock\nservices:\n  web:\n    <<: *common\n    image: x\n";
        assert!(check_in(&dir.0, text, true, &[])
            .unwrap_err()
            .contains("docker.sock"));
        let text = format!(
            "services:\n  web:\n    image: x\n    volumes:\n      - type: bind\n        source: {}/AppData/x\n        target: /x\n        bind:\n          create_host_path: false\n",
            dir.0.join("DATA").display()
        );
        assert!(check_in(&dir.0, &text, false, &[])
            .unwrap_err()
            .contains("does not exist"));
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
        let err = check_in(&dir.0, text, false, &[(8096, "tcp")]).unwrap_err();
        assert!(err.contains("8096/tcp") && err.contains("by Other"), "{err}");
        // Same number, other protocol: no clash.
        assert!(check_in(
            &dir.0,
            text,
            false,
            &[(8096, "udp"), (53, "tcp")]
        )
        .is_ok());
        // Something really listening counts too.
        let listener = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let text = format!("services:\n  web:\n    image: x\n    ports:\n      - {port}:80\n");
        assert!(check_in(&dir.0, &text, false, &[])
            .unwrap_err()
            .contains(&port.to_string()));
        // Unless it is this app's own container, which the new one replaces.
        let mut host = host(&dir.0, false, &[]);
        host.own = vec![(port, "tcp".into())];
        assert_eq!(check(&text, &host), Ok(Plan::default()));
    }

    #[test]
    fn app_data_is_only_the_folder_named_after_the_app() {
        let dir = scratch("appdata");
        let data_root = dir.0.join("DATA");
        let host = host(&dir.0, false, &[]);
        let text = format!(
            "services:\n  web:\n    image: x\n    volumes:\n      - {r}/AppData/$AppID/config:/config\n      - {r}/AppData/$AppID/cache:/cache\n      - {r}/Media:/media\n      - {r}:/all\n",
            r = data_root.display()
        );
        assert_eq!(
            app_data(&text, "demo", &host),
            Some(data_root.join("AppData/demo"))
        );
        // A shared folder, or another app's, that happens to carry the id
        // as a name is never the app's own.
        for shared in ["demo/x", "Media/demo", "AppData/plex/demo"] {
            let text = format!(
                "services:\n  web:\n    image: x\n    volumes:\n      - {}:/x\n",
                data_root.join(shared).display()
            );
            assert_eq!(app_data(&text, "demo", &host), None, "{shared}");
        }
    }
}
