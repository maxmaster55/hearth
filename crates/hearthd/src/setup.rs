//! What can be set in a compose file before it is installed: the ports,
//! folders and variables a store app's page offers as fields.
//!
//! A change rewrites only the value it is about. Comments, order and the
//! rest of the file stay as the store wrote them, so the file on the page is
//! the file that gets installed, and a later version of the store's file can
//! take the same changes ([`carry`]). serde_yaml_ng says what a file means
//! but not where, so the parser here is one that gives each value's place.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use hearth_proto::{Change, ServiceSetup, Setting, SettingKind};
use saphyr_parser::{Event, Parser, ScalarStyle};
use serde_yaml_ng::Value;

use crate::apps;
use crate::preflight::{self, Found, Host, PortUse};

/// How far above a taken port a free one is looked for.
const PORTS_TRIED: u16 = 200;
const IN_THE_FILE: &str = "Set in the file";
/// Folders of the machine itself. An app that binds one wants what is in it,
/// so an empty folder elsewhere is no replacement.
const SYSTEM: [&str; 9] = ["/boot", "/dev", "/etc", "/lib", "/proc", "/run", "/sys", "/usr", "/var"];

// ---- The file, with places -----------------------------------------------

struct File {
    root: Rc<Node>,
    /// Every scalar in the order written, keys too.
    scalars: Vec<String>,
}

struct Node {
    /// The bytes it is written in. Empty after a `KEY:` with no value.
    at: Range<usize>,
    kind: Kind,
}

enum Kind {
    Scalar {
        text: String,
        /// Its index in [`File::scalars`].
        index: usize,
        /// Written on one line, so another one-line value can replace it.
        plain: bool,
    },
    List(Vec<Rc<Node>>),
    Map(Vec<(String, Rc<Node>)>),
}

impl Node {
    fn text(&self) -> Option<&str> {
        match &self.kind {
            Kind::Scalar { text, .. } => Some(text),
            _ => None,
        }
    }

    fn items(&self) -> &[Rc<Node>] {
        match &self.kind {
            Kind::List(items) => items,
            _ => &[],
        }
    }

    /// A mapping's entries, with what `<<` merges in after its own.
    fn entries(&self) -> Vec<(&str, &Rc<Node>)> {
        let Kind::Map(own) = &self.kind else {
            return Vec::new();
        };
        let (merged, own): (Vec<_>, Vec<_>) = own.iter().partition(|(key, _)| key == "<<");
        let mut all: Vec<(&str, &Rc<Node>)> = own.iter().map(|(k, v)| (k.as_str(), v)).collect();
        for (_, from) in merged {
            let several = match &from.kind {
                Kind::List(several) => several.as_slice(),
                _ => std::slice::from_ref(from),
            };
            for (key, value) in several.iter().flat_map(|one| one.entries()) {
                if !all.iter().any(|(have, _)| *have == key) {
                    all.push((key, value));
                }
            }
        }
        all
    }

    fn get(&self, key: &str) -> Option<&Rc<Node>> {
        let found = self.entries().into_iter().find(|(name, _)| *name == key);
        found.map(|(_, value)| value)
    }

    fn get_text(&self, key: &str) -> &str {
        self.get(key).and_then(|node| node.text()).unwrap_or("")
    }

    /// Text in English: a string, or a mapping of locales to strings.
    fn english(&self) -> String {
        let own = self.text().map(str::to_owned);
        let found = own.or_else(|| {
            let entries = self.entries();
            let text = |key: &str| {
                let found = entries.iter().find(|(name, _)| *name == key)?;
                found.1.text().map(str::to_owned)
            };
            let first = || entries.iter().find_map(|(_, value)| value.text().map(str::to_owned));
            apps::ENGLISH.iter().find_map(|key| text(key)).or_else(first)
        });
        found.unwrap_or_default().trim().to_owned()
    }
}

/// A list or mapping whose end has not come yet.
enum Open {
    List(Vec<Rc<Node>>),
    Map {
        entries: Vec<(String, Rc<Node>)>,
        /// The key whose value is next, and where the key ends.
        key: Option<(String, usize)>,
    },
}

fn parse(text: &str) -> Result<File, String> {
    // The parser counts characters; the text is cut by bytes.
    let bytes: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    let byte = |index: usize| bytes.get(index).copied().unwrap_or(text.len());
    let mut open: Vec<(usize, usize, Open)> = Vec::new();
    let mut anchors: HashMap<usize, Rc<Node>> = HashMap::new();
    let mut scalars = Vec::new();
    let mut root = None;
    for event in Parser::new_from_str(text) {
        let (event, span) = event.map_err(|e| format!("This is not valid YAML: {e}"))?;
        let mut at = byte(span.start.index())..byte(span.end.index());
        let (anchor, node) = match event {
            Event::Scalar(value, style, anchor, tag) => {
                let index = scalars.len();
                scalars.push(value.to_string());
                let one_line = !matches!(style, ScalarStyle::Literal | ScalarStyle::Folded);
                // In `&name value` only the value is replaced, so that an
                // alias still finds the name.
                let mut only_a_name = false;
                if anchor != 0 && text[at.clone()].starts_with('&') {
                    let name = text[at.clone()].find(char::is_whitespace).unwrap_or(at.len());
                    let rest = text[at.start + name..at.end].trim_start();
                    only_a_name = rest.is_empty();
                    at.start = at.end - rest.len();
                }
                let kind = Kind::Scalar {
                    plain: one_line && !only_a_name && tag.is_none() && !value.contains('\n'),
                    text: value.into_owned(),
                    index,
                };
                (anchor, Rc::new(Node { at, kind }))
            }
            Event::Alias(anchor) => {
                let known = anchors.get(&anchor).cloned();
                (0, known.ok_or("This file has an alias before its anchor.")?)
            }
            Event::SequenceStart(anchor, _) => {
                open.push((anchor, at.start, Open::List(Vec::new())));
                continue;
            }
            Event::MappingStart(anchor, _) => {
                let map = Open::Map {
                    entries: Vec::new(),
                    key: None,
                };
                open.push((anchor, at.start, map));
                continue;
            }
            Event::SequenceEnd | Event::MappingEnd => {
                let (anchor, start, ended) = open.pop().ok_or("This is not valid YAML.")?;
                let kind = match ended {
                    Open::List(items) => Kind::List(items),
                    Open::Map { entries, .. } => Kind::Map(entries),
                };
                let at = start..at.end;
                (anchor, Rc::new(Node { at, kind }))
            }
            // One file, one document.
            Event::DocumentEnd => break,
            _ => continue,
        };
        if anchor != 0 {
            anchors.insert(anchor, node.clone());
        }
        match open.last_mut() {
            None => root = Some(node),
            Some((_, _, Open::List(items))) => items.push(node),
            Some((_, _, Open::Map { entries, key })) => match key.take() {
                None => {
                    let name = node.text().unwrap_or_default().to_owned();
                    *key = Some((name, node.at.end));
                }
                Some((name, end)) => entries.push((name, after_colon(node, text, end))),
            },
        }
    }
    Ok(File {
        root: root.ok_or("This file is empty.")?,
        scalars,
    })
}

/// The file without the places, for one that Docker reads and [`parse`] does
/// not, such as a list with its `]` below its key. Its settings are shown but
/// cannot be changed. `None` when it is no file at all.
fn without_places(text: &str) -> Option<File> {
    fn node(value: &Value, len: usize) -> Rc<Node> {
        let mut at = 0..len;
        let text = match value {
            Value::Sequence(items) => {
                let kind = Kind::List(items.iter().map(|item| node(item, len)).collect());
                return Rc::new(Node { at, kind });
            }
            Value::Mapping(entries) => {
                let entry = |(key, value): (&Value, &Value)| {
                    let key = node(key, len).text().unwrap_or_default().to_owned();
                    (key, node(value, len))
                };
                let kind = Kind::Map(entries.iter().map(entry).collect());
                return Rc::new(Node { at, kind });
            }
            Value::Tagged(tagged) => return node(&tagged.value, len),
            Value::Null => {
                at = 0..0;
                String::new()
            }
            Value::Bool(yes) => yes.to_string(),
            Value::Number(number) => number.to_string(),
            Value::String(text) => text.clone(),
        };
        let kind = Kind::Scalar {
            text,
            index: 0,
            plain: false,
        };
        Rc::new(Node { at, kind })
    }
    let doc: Value = serde_yaml_ng::from_str(text).ok()?;
    (!doc.is_null()).then(|| File {
        root: node(&doc, text.len()),
        scalars: Vec::new(),
    })
}

/// A value left out is where the next thing is, as the parser sees it. A new
/// one goes right after its key's colon, before any comment there.
fn after_colon(node: Rc<Node>, text: &str, key_end: usize) -> Rc<Node> {
    let Kind::Scalar { text: value, index, plain } = &node.kind else {
        return node;
    };
    if !value.is_empty() || !node.at.is_empty() {
        return node;
    }
    let Some(colon) = text.get(key_end..).and_then(|rest| rest.find(':')) else {
        return node;
    };
    let at = key_end + colon + 1;
    let kind = Kind::Scalar {
        text: String::new(),
        index: *index,
        plain: *plain,
    };
    Rc::new(Node { at: at..at, kind })
}

// ---- The settings in it ---------------------------------------------------

struct Service {
    name: String,
    image: String,
    reach: Vec<String>,
    /// It only starts when asked for by name.
    profiled: bool,
    slots: Vec<Slot>,
}

/// A setting, and how a new value for it is written.
struct Slot {
    setting: Setting,
    /// `None` when the setting is fixed.
    place: Option<Place>,
    /// Ports: `tcp` or `udp`.
    proto: String,
    /// Ports: the address it is published on, when the file names one.
    ip: Option<String>,
    /// Ports: how many the container's side has.
    count: usize,
    /// Folders: Hearth may create it.
    create: bool,
}

/// A scalar in the file that holds a setting's value, maybe with more
/// around it, as the port in `8080:80`.
#[derive(Clone)]
struct Place {
    at: Range<usize>,
    index: usize,
    head: String,
    tail: String,
}

impl Place {
    fn of(node: &Node, head: &str, tail: &str) -> Option<Place> {
        let Kind::Scalar { index, plain: true, .. } = &node.kind else {
            return None;
        };
        Some(Place {
            at: node.at.clone(),
            index: *index,
            head: head.to_owned(),
            tail: tail.to_owned(),
        })
    }
}

impl Slot {
    fn new(kind: SettingKind, name: &str, value: Result<String, String>, place: Option<Place>) -> Slot {
        let (value, problem) = match value {
            Ok(value) => (value, String::new()),
            Err(problem) => (String::new(), problem),
        };
        Slot {
            setting: Setting {
                key: String::new(),
                kind,
                name: name.to_owned(),
                about: String::new(),
                value,
                fixed: place.is_none(),
                web: false,
                note: String::new(),
                problem,
                instead: String::new(),
            },
            place,
            proto: String::new(),
            ip: None,
            count: 1,
            create: true,
        }
    }

    fn fixed(mut self, note: &str) -> Slot {
        self.place = None;
        self.setting.fixed = true;
        self.setting.note = note.to_owned();
        self
    }
}

/// `text` cut at each `mark` outside `${...}` and `[...]`.
fn split(text: &str, mark: char) -> Vec<&str> {
    let (mut parts, mut from, mut depth) = (Vec::new(), 0, 0usize);
    for (i, c) in text.char_indices() {
        match c {
            '{' | '[' => depth += 1,
            '}' | ']' => depth = depth.saturating_sub(1),
            _ if c == mark && depth == 0 => {
                parts.push(&text[from..i]);
                from = i + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&text[from..]);
    parts
}

/// How many ports `80` or `8000-8010` is.
fn count(ports: &str) -> usize {
    preflight::range(ports).map_or(1, |ports| ports.len())
}

/// `80/tcp`, from the container's side as written.
fn port_name(container: &str, proto: &str) -> String {
    format!("{container}/{proto}")
}

/// One entry of `ports:`.
fn port(entry: &Node, host: &Host) -> Option<Slot> {
    let kind = SettingKind::Port;
    let mut slot = match entry.text() {
        // `[IP:][HOST:]CONTAINER[/PROTO]`
        Some(raw) => {
            let halves = split(raw, '/');
            let (spec, proto) = match halves.as_slice() {
                [spec, proto] => (*spec, proto.to_lowercase()),
                _ => (raw, "tcp".to_owned()),
            };
            let suffix = &raw[spec.len()..];
            let parts = split(spec, ':');
            let (ip, published, container) = match parts.as_slice() {
                [container] => (None, None, *container),
                [published, container] => (None, Some(*published), *container),
                [ip, published, container] => (Some(*ip), Some(*published), *container),
                _ => return None,
            };
            let inside = host.expand(container).unwrap_or_else(|_| container.to_owned());
            let name = port_name(&inside, &proto);
            // A variable may stand for more than the container's port.
            if published.is_none() && inside.contains(':') {
                return Some(Slot::new(kind, &name, Ok(String::new()), None).fixed(IN_THE_FILE));
            }
            let head = ip.map(|ip| format!("{ip}:")).unwrap_or_default();
            let place = Place::of(entry, &head, &format!(":{container}{suffix}"));
            let mut slot = Slot::new(kind, &name, host.expand(published.unwrap_or_default()), place);
            slot.ip = ip.and_then(|ip| host.expand(ip).ok());
            slot.count = count(&inside);
            slot.proto = proto;
            slot
        }
        None => {
            let part = |key: &str| host.expand(entry.get_text(key));
            let inside = part("target").ok().filter(|target| !target.is_empty())?;
            let proto = match entry.get_text("protocol") {
                "" => "tcp".to_owned(),
                proto => proto.to_lowercase(),
            };
            let place = entry.get("published").and_then(|node| Place::of(node, "", ""));
            let mut slot = Slot::new(kind, &port_name(&inside, &proto), part("published"), place);
            slot.ip = part("host_ip").ok();
            slot.count = count(&inside);
            slot.proto = proto;
            slot
        }
    };
    // An IPv6 address is in brackets here and nowhere else.
    slot.ip = slot.ip.map(|ip| ip.trim_matches(['[', ']']).to_owned()).filter(|ip| !ip.is_empty());
    if slot.setting.value.is_empty() && slot.setting.problem.is_empty() {
        slot.setting.note = "Docker picks a free one".into();
    }
    Some(slot)
}

/// One entry of `volumes:`.
fn folder(entry: &Node, host: &Host) -> Option<Slot> {
    let kind = SettingKind::Folder;
    const VOLUME: &str = "Kept in a Docker volume";
    let slot = match entry.text() {
        // `[SOURCE:]TARGET[:MODE]`
        Some(raw) => {
            let parts = split(raw, ':');
            let [source, target, ..] = parts.as_slice() else {
                let target = host.expand(raw).unwrap_or_else(|_| raw.to_owned());
                return Some(Slot::new(kind, &target, Ok(String::new()), None).fixed(VOLUME));
            };
            let place = Place::of(entry, "", &raw[source.len()..]);
            let target = host.expand(target).unwrap_or_else(|_| (*target).to_owned());
            Slot::new(kind, &target, host.expand(source), place)
        }
        None => {
            let part = |key: &str| host.expand(entry.get_text(key));
            let target = part("target").unwrap_or_default();
            let place = entry.get("source").and_then(|node| Place::of(node, "", ""));
            let mut slot = Slot::new(kind, &target, part("source"), place);
            match entry.get_text("type") {
                "bind" => {}
                "volume" => return Some(slot.fixed(VOLUME)),
                _ => return None,
            }
            let create = entry.get("bind").map(|bind| bind.get_text("create_host_path") != "false");
            slot.create = create.unwrap_or(true);
            // Here `data` is a folder too: the one beside the file.
            let value = &mut slot.setting.value;
            if !value.is_empty() && !preflight::looks_like_path(value) {
                value.insert_str(0, "./");
            }
            slot
        }
    };
    let value = &slot.setting.value;
    if !slot.setting.problem.is_empty() || preflight::looks_like_path(value) {
        Some(slot)
    } else {
        Some(slot.fixed(VOLUME))
    }
}

/// Whether a value is only one of the variables Hearth sets, as `$TZ`.
fn from_hearth(raw: &str, host: &Host) -> bool {
    let name = raw.strip_prefix('$').unwrap_or("");
    let name = match name.strip_prefix('{').and_then(|rest| rest.strip_suffix('}')) {
        Some(inner) => inner.split(':').next().unwrap_or(""),
        None => name,
    };
    host.vars.iter().any(|(known, _)| *known == name)
}

/// The variables, from a mapping or a list of `NAME=value`.
fn variables(environment: &Node, host: &Host) -> Vec<Slot> {
    let one = |name: &str, raw: &str, place: Option<Place>| {
        let mut slot = Slot::new(SettingKind::Variable, name, host.expand(raw), place);
        if slot.place.is_none() {
            slot.setting.note = IN_THE_FILE.into();
        } else if from_hearth(raw, host) {
            slot.setting.note = "Filled in by Hearth".into();
        }
        slot
    };
    // With no value of its own, a variable is passed on as Docker has it.
    let passed_on = |name: &str| match name.chars().all(|c| c == '_' || c.is_ascii_alphanumeric()) {
        true => format!("${{{name}}}"),
        false => String::new(),
    };
    let listed = environment.items().iter().filter_map(|item| {
        let raw = item.text()?;
        let (name, value) = match raw.split_once('=') {
            Some((name, value)) => (name, value.to_owned()),
            None => (raw, passed_on(raw)),
        };
        Some(one(name, &value, Place::of(item, &format!("{name}="), "")))
    });
    let mapped = environment.entries().into_iter().filter_map(|(name, value)| {
        let raw = value.text()?;
        // An unquoted `null` or `~` is no value at all.
        let left_out = value.at.len() == raw.len() && matches!(raw, "" | "null" | "~");
        let raw = if left_out { passed_on(name) } else { raw.to_owned() };
        Some(one(name, &raw, Place::of(value, "", "")))
    });
    listed.chain(mapped).collect()
}

/// What the store says each port, folder or variable is for, by its name in
/// the container: `x-casaos` in the service has a list for each kind.
fn descriptions(service: &Node, list: &str) -> Vec<(String, String, String)> {
    let Some(list) = service.get("x-casaos").and_then(|block| block.get(list)) else {
        return Vec::new();
    };
    let one = |entry: &Rc<Node>| {
        let about = entry.get("description")?.english();
        let proto = entry.get_text("protocol").to_lowercase();
        Some((entry.get_text("container").to_owned(), proto, about))
    };
    list.items().iter().filter_map(one).collect()
}

/// A word in a service as Docker takes it, in small letters.
fn means(service: &Node, key: &str, host: &Host) -> String {
    host.expand(service.get_text(key)).unwrap_or_default().trim().to_lowercase()
}

/// What a service can get at beyond the folders and ports listed.
fn reach(service: &Node, host: &Host) -> Vec<String> {
    let mut found = Vec::new();
    if matches!(means(service, "privileged", host).as_str(), "true" | "yes" | "on" | "y" | "t" | "1") {
        found.push("It runs with full control of this server (privileged).".to_owned());
    }
    let volumes = service.get("volumes").map(|volumes| volumes.items()).unwrap_or_default();
    let binds: Vec<PathBuf> = volumes
        .iter()
        .filter_map(|volume| folder(volume, host))
        .filter(|slot| preflight::looks_like_path(&slot.setting.value))
        .map(|slot| preflight::bind_source(&slot.setting.value, host))
        .collect();
    if binds.iter().any(|source| preflight::is_docker_socket(source)) {
        found.push("It can control Docker, and through it every app on this server.".to_owned());
    }
    if binds.iter().any(|source| source == Path::new("/")) {
        found.push("It can get at every file on this server.".to_owned());
    }
    if means(service, "network_mode", host) == "host" {
        found.push("It uses the server's own network, and any port on it.".to_owned());
    }
    if means(service, "pid", host) == "host" {
        found.push("It sees every process on this server.".to_owned());
    }
    let words = |key: &str| -> Vec<String> {
        let items = service.get(key).map(|node| node.items()).unwrap_or_default();
        let name = |item: &Rc<Node>| {
            let raw = item.text().unwrap_or_else(|| item.get_text("source"));
            split(raw, ':')[0].to_owned()
        };
        items.iter().map(name).filter(|name| !name.is_empty()).collect()
    };
    let devices = words("devices");
    if !devices.is_empty() {
        found.push(format!("It uses these devices: {}.", devices.join(", ")));
    }
    let rights = words("cap_add");
    if !rights.is_empty() {
        found.push(format!("It asks for extra rights: {}.", rights.join(", ")));
    }
    found
}

/// The port the file says the app's web page is on.
fn web_port(file: &File) -> Option<&Rc<Node>> {
    file.root.get("x-casaos")?.get("port_map")
}

fn services(file: &File, host: &Host) -> Vec<Service> {
    let Some(all) = file.root.get("services") else {
        return Vec::new();
    };
    // What a file writes once and uses twice is one setting.
    let mut placed = HashSet::new();
    let mut keys = HashSet::new();
    let mut web = web_port(file).and_then(|node| node.text()).unwrap_or("").trim().to_owned();
    let mut found = Vec::new();
    for (name, service) in all.entries() {
        let mut slots = Vec::new();
        if let Some(list) = service.get("ports") {
            let ports = list.items().iter().filter_map(|entry| port(entry, host));
            // There Docker leaves the list out, and the app has the ports it
            // asks for itself.
            let own_network = means(service, "network_mode", host) == "host";
            slots.extend(ports.map(|slot| match own_network {
                true => slot.fixed("Set in the app itself: it uses the server's own network"),
                false => slot,
            }));
        }
        if let Some(list) = service.get("volumes") {
            slots.extend(list.items().iter().filter_map(|entry| folder(entry, host)));
        }
        if let Some(environment) = service.get("environment") {
            slots.extend(variables(environment, host));
        }
        slots.retain(|slot| slot.place.as_ref().is_none_or(|place| placed.insert(place.index)));
        let about = ["ports", "volumes", "envs"].map(|list| descriptions(service, list));
        for slot in &mut slots {
            let setting = &mut slot.setting;
            if setting.fixed && setting.note.is_empty() {
                setting.note = IN_THE_FILE.into();
            }
            let (word, known) = match setting.kind {
                SettingKind::Port => ("port", &about[0]),
                SettingKind::Folder => ("folder", &about[1]),
                SettingKind::Variable => ("variable", &about[2]),
            };
            let is_it = |(container, proto, _): &&(String, String, String)| match setting.kind {
                SettingKind::Port => {
                    let proto = if proto.is_empty() { "tcp" } else { proto };
                    port_name(container, proto) == setting.name
                }
                _ => *container == setting.name,
            };
            // Some stores leave the protocol out of the list.
            let same_port = |(container, _, _): &&(String, String, String)| {
                setting.kind == SettingKind::Port
                    && setting.name.split('/').next() == Some(container.as_str())
            };
            if let Some((_, _, about)) = known.iter().find(is_it).or(known.iter().find(same_port)) {
                setting.about.clone_from(about);
            }
            if setting.kind == SettingKind::Port && slot.proto == "tcp" && !web.is_empty() && setting.value == web {
                setting.web = true;
                web.clear();
            }
            // By name and not by place, so the same change can be made to
            // the store's next version of the file.
            let mut key = format!("{name}/{word}/{}", setting.name);
            while !keys.insert(key.clone()) {
                key.push('+');
            }
            setting.key = key;
        }
        found.push(Service {
            name: name.to_owned(),
            image: host.expand(service.get_text("image")).unwrap_or_default(),
            reach: reach(service, host),
            profiled: service.get("profiles").is_some_and(|names| !names.items().is_empty()),
            slots,
        });
    }
    found
}

// ---- What is wrong with them ----------------------------------------------

/// Says of each setting whether the app can be installed with it.
fn check(services: &mut [Service], host: &Host) {
    let ports = |service: &str, slot: &Slot| -> Vec<PortUse> {
        let setting = &slot.setting;
        if setting.kind != SettingKind::Port || setting.value.is_empty() {
            return Vec::new();
        }
        let ports = preflight::range(&setting.value).unwrap_or_default();
        // Docker picks one of a range for a single port.
        if ports.len() != slot.count {
            return Vec::new();
        }
        let inside = setting.name.split('/').next().unwrap_or_default();
        preflight::uses(service, ports, inside, &slot.proto, slot.ip.as_deref())
    };
    let mut wanted: Vec<PortUse> = Vec::new();
    // Where each folder's files will be, so that no two are given one place.
    let mut homes: HashMap<PathBuf, PathBuf> = HashMap::new();
    for service in services.iter() {
        for slot in &service.slots {
            if !service.profiled {
                wanted.extend(ports(&service.name, slot));
            }
            if slot.setting.kind == SettingKind::Folder && preflight::looks_like_path(&slot.setting.value) {
                let source = preflight::bind_source(&slot.setting.value, host);
                homes.insert(source.clone(), source);
            }
        }
    }
    let all = services.iter_mut().flat_map(|service| {
        let (name, profiled) = (service.name.clone(), service.profiled);
        service.slots.iter_mut().map(move |slot| (name.clone(), profiled, slot))
    });
    for (service, profiled, slot) in all {
        if !slot.setting.problem.is_empty() {
            continue;
        }
        match slot.setting.kind {
            SettingKind::Variable => {}
            SettingKind::Port => {
                if let Err(why) = preflight::range(&slot.setting.value) {
                    if !slot.setting.value.is_empty() {
                        slot.setting.problem = why;
                    }
                    continue;
                }
                let own = ports(&service, slot);
                let ip = slot.ip.as_deref();
                slot.setting.problem = own
                    .iter()
                    .find_map(|port| {
                        if !profiled && wanted.iter().any(|other| other.clashes(port)) {
                            return Some(port.twice());
                        }
                        preflight::port_in_use(port.port, &port.proto, ip, host)
                    })
                    .unwrap_or_default();
                if slot.setting.fixed && !slot.setting.problem.is_empty() {
                    slot.setting.problem.push_str(" Stop what uses it first: this port cannot be changed here.");
                } else if let ([PortUse { port, proto, .. }], false) =
                    (own.as_slice(), slot.setting.problem.is_empty())
                {
                    let free = (port.saturating_add(1)..=port.saturating_add(PORTS_TRIED)).find(|&next| {
                        !wanted.iter().any(|other| other.port == next && other.proto == *proto)
                            && preflight::port_in_use(next, proto, ip, host).is_none()
                    });
                    slot.setting.instead = free.map(|port| port.to_string()).unwrap_or_default();
                }
            }
            SettingKind::Folder => {
                if slot.setting.value.is_empty() || !preflight::looks_like_path(&slot.setting.value) {
                    continue;
                }
                let source = preflight::bind_source(&slot.setting.value, host);
                match preflight::check_bind(&source, slot.create, host) {
                    Ok(Found::There) => {}
                    Ok(Found::Missing) => slot.setting.note = "Will be created".into(),
                    Err(why) => {
                        slot.setting.problem = why;
                        let own = own_folder(&source, host).filter(|own| {
                            let home = homes.entry(preflight::bind_source(own, host));
                            !slot.setting.fixed && *home.or_insert_with(|| source.clone()) == source
                        });
                        slot.setting.instead = own.unwrap_or_default();
                    }
                }
            }
        }
    }
}

/// A new, empty folder for one that is not on this server. What a store puts
/// under `/DATA` keeps its place in the data root, so that apps still share
/// what they shared, and removing one with its data leaves that alone.
fn own_folder(source: &Path, host: &Host) -> Option<String> {
    let name = source.file_name()?.to_str()?;
    if name.contains(['.', ':']) || SYSTEM.iter().any(|system| source.starts_with(system)) {
        return None;
    }
    let id = host.var("AppID")?;
    let pooled = source.strip_prefix("/DATA").ok();
    let folder = if host.data_root.is_dir() {
        let own = match pooled {
            Some(place) => host.data_root.join(place),
            None => host.data_root.join("AppData").join(&id).join(name),
        };
        own.to_str()?.trim_end_matches('/').to_owned()
    } else {
        // Beside the file there is no need for the app's name again.
        let place = pooled.map(|place| place.strip_prefix(Path::new("AppData").join(&id)).unwrap_or(place));
        let place = place.filter(|place| !place.as_os_str().is_empty()).unwrap_or(Path::new(name));
        format!("./{}", place.to_str()?)
    };
    if folder.contains(':') || Path::new(&folder) == source {
        return None;
    }
    let free = preflight::check_bind(&preflight::bind_source(&folder, host), true, host).is_ok();
    free.then_some(folder)
}

/// What can be set in a compose file, and what is wrong with it here.
pub fn read(text: &str, host: &Host) -> Result<Vec<ServiceSetup>, String> {
    let file = parse(text).or_else(|why| without_places(text).ok_or(why))?;
    let mut services = services(&file, host);
    check(&mut services, host);
    Ok(services
        .into_iter()
        .map(|service| ServiceSetup {
            name: service.name,
            image: service.image,
            reach: service.reach,
            settings: service.slots.into_iter().map(|slot| slot.setting).collect(),
        })
        .collect())
}

// ---- Changing them --------------------------------------------------------

/// A change that was not made, and why.
#[derive(Debug, PartialEq)]
pub struct Refused {
    pub change: Change,
    pub why: String,
}

/// A typed value as this setting takes it.
fn accept(slot: &Slot, value: &str) -> Result<String, String> {
    if value.chars().any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')) {
        return Err("This has to fit on one line.".into());
    }
    match slot.setting.kind {
        SettingKind::Variable => Ok(value.to_owned()),
        SettingKind::Port => {
            let value = value.trim();
            let ports = preflight::range(value).unwrap_or_default();
            if ports.len() == slot.count && ports[0] != 0 {
                // `7000 - 7002` is not a range to Docker.
                return Ok(value.split_whitespace().collect());
            }
            Err(match slot.count {
                1 => "This has to be a port number, from 1 to 65535.".to_owned(),
                many => format!("This has to be {many} ports in a row, such as 7000-{}.", 6999 + many),
            })
        }
        SettingKind::Folder => {
            let value = value.trim();
            if !preflight::looks_like_path(value) {
                return Err("Start with / for a folder on the server, or with ./ for one beside the compose file.".into());
            }
            if value.contains(':') {
                return Err("A folder here cannot have a colon in its name.".into());
            }
            Ok(value.to_owned())
        }
    }
}

/// `text` with `changes` made in it, and those that could not be. A value
/// is meant as typed: a `$` in it is a dollar sign, not a variable.
pub fn change(text: &str, changes: &[Change], host: &Host) -> Result<(String, Vec<Refused>), String> {
    if changes.is_empty() {
        return Ok((text.to_owned(), Vec::new()));
    }
    let file = parse(text).map_err(|why| match without_places(text) {
        Some(_) => "Hearth cannot change this file's settings one by one. Edit the file instead.".to_owned(),
        None => why,
    })?;
    let services = services(&file, host);
    let slots: Vec<&Slot> = services.iter().flat_map(|service| &service.slots).collect();
    let mut refused = Vec::new();
    // By the scalar's index: where it is, and what it is to say.
    let mut edits: BTreeMap<usize, (Range<usize>, String)> = BTreeMap::new();
    for change in changes {
        let mut refuse = |why: String| {
            refused.push(Refused {
                change: change.clone(),
                why,
            })
        };
        let Some(slot) = slots.iter().find(|slot| slot.setting.key == change.key) else {
            refuse("This is no longer in the file.".into());
            continue;
        };
        // Left as it was, it keeps its variables, such as `$AppID`.
        if change.value == slot.setting.value && slot.setting.problem.is_empty() {
            continue;
        }
        let Some(place) = &slot.place else {
            refuse("This can only be changed in the file itself.".into());
            continue;
        };
        let value = match accept(slot, &change.value) {
            Ok(value) => value,
            Err(why) => {
                refuse(why);
                continue;
            }
        };
        let scalar = format!("{}{}{}", place.head, value.replace('$', "$$"), place.tail);
        edits.insert(place.index, (place.at.clone(), scalar));
        // The Open button goes to the web page's port.
        if slot.setting.web {
            if let Some(place) = web_port(&file).and_then(|node| Place::of(node, "", "")) {
                edits.insert(place.index, (place.at, value));
            }
        }
    }
    let mut new = text.to_owned();
    let mut expected = file.scalars;
    let mut last_first: Vec<_> = edits.into_iter().collect();
    last_first.sort_by_key(|(_, (at, _))| std::cmp::Reverse(at.start));
    for (index, (at, scalar)) in last_first {
        // A JSON string is a YAML string.
        let written = serde_json::to_string(&scalar).expect("text serialises");
        let gap = if at.is_empty() { " " } else { "" };
        new.replace_range(at, &format!("{gap}{written}"));
        expected[index] = scalar;
    }
    // Every other value in the file has to be what it was.
    match parse(&new) {
        Ok(after) if after.scalars == expected => Ok((new, refused)),
        _ => Err("Hearth cannot make this change without disturbing the rest of the file. Edit the file instead.".into()),
    }
}

/// The store's new file for an app installed as `mine` from its older file
/// `old`, with the settings chosen at install made again. `None` when `mine`
/// differs from `old` in more than those settings, or when one of them has
/// no place in the new file: Hearth does not merge an admin's own edits.
pub fn carry(old: &str, mine: &str, new: &str, host: &Host) -> Option<String> {
    if old == mine {
        return Some(new.to_owned());
    }
    let settings = |text: &str| -> Option<Vec<(String, String)>> {
        let services = services(&parse(text).ok()?, host);
        let slots = services.into_iter().flat_map(|service| service.slots);
        Some(slots.map(|slot| (slot.setting.key, slot.setting.value)).collect())
    };
    let before: HashMap<String, String> = settings(old)?.into_iter().collect();
    let changes: Vec<Change> = settings(mine)?
        .into_iter()
        .filter(|(key, value)| before.get(key).is_some_and(|was| was != value))
        .map(|(key, value)| Change { key, value })
        .collect();
    let again = |text: &str| match change(text, &changes, host) {
        Ok((text, refused)) if refused.is_empty() => Some(text),
        _ => None,
    };
    (again(old)? == mine).then(|| again(new)).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::preflight::Taken;

    struct Scratch(std::path::PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A server with an empty data root, on which `Movies` has port 8096.
    fn server(name: &str) -> (Scratch, Host) {
        let dir = std::env::temp_dir().join(format!("hearth-setup-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("DATA")).unwrap();
        let host = Host {
            stack: dir.join("stacks/demo"),
            data_root: dir.join("DATA"),
            vars: vec![("AppID", "demo".into()), ("TZ", "Africa/Cairo".into()), ("PUID", "1000".into())],
            kiri: false,
            taken: vec![Taken {
                port: 8096,
                proto: "tcp".into(),
                by: "Movies".into(),
            }],
            own: Vec::new(),
        };
        (Scratch(dir), host)
    }

    fn to(key: &str, value: &str) -> Change {
        Change {
            key: key.into(),
            value: value.into(),
        }
    }

    fn settings(text: &str, host: &Host) -> Vec<Setting> {
        let services = read(text, host).unwrap();
        services.into_iter().flat_map(|service| service.settings).collect()
    }

    fn find(text: &str, host: &Host, key: &str) -> Setting {
        let all = settings(text, host);
        let keys: Vec<String> = all.iter().map(|s| s.key.clone()).collect();
        all.into_iter().find(|s| s.key == key).unwrap_or_else(|| panic!("no {key} in {keys:?}"))
    }

    /// Makes changes that must all be possible.
    fn changed(text: &str, host: &Host, changes: &[Change]) -> String {
        let (text, refused) = change(text, changes, host).unwrap();
        assert_eq!(refused, []);
        text
    }

    const APP: &str = "\
# A comment that stays.
name: demo
services:
  web:
    image: example/demo:1   # and this one
    ports:
      - \"8080:80\"
      - 127.0.0.1:5353:53/udp
      - target: 443
        published: '8443'
        protocol: tcp
      - 9000
    environment:
      - TZ=$TZ
      - PASSWORD=change-me
      - 'QUOTED=it''s'
    volumes:
      - /DATA/AppData/$AppID/config:/config:ro
      - cache:/cache
      - type: bind
        source: ./media
        target: /media
  db:
    image: postgres:16
    environment:
      POSTGRES_PASSWORD: change-me
      EMPTY:            # nothing yet
      MAX: 5
x-casaos:
  port_map: 8080
volumes:
  cache: {}
";

    #[test]
    fn the_settings_are_read_with_their_variables_filled_in() {
        let (_dir, host) = server("read");
        let shown: Vec<(String, String, bool)> = settings(APP, &host)
            .into_iter()
            .map(|s| (s.key, s.value, s.fixed))
            .collect();
        let want = |key: &str, value: &str, fixed: bool| (key.to_owned(), value.to_owned(), fixed);
        assert_eq!(
            shown,
            [
                want("web/port/80/tcp", "8080", false),
                want("web/port/53/udp", "5353", false),
                want("web/port/443/tcp", "8443", false),
                want("web/port/9000/tcp", "", false),
                want("web/folder//config", "/DATA/AppData/demo/config", false),
                want("web/folder//cache", "cache", true),
                want("web/folder//media", "./media", false),
                want("web/variable/TZ", "Africa/Cairo", false),
                want("web/variable/PASSWORD", "change-me", false),
                want("web/variable/QUOTED", "it's", false),
                want("db/variable/POSTGRES_PASSWORD", "change-me", false),
                want("db/variable/EMPTY", "", false),
                want("db/variable/MAX", "5", false),
            ]
        );
        assert!(find(APP, &host, "web/port/80/tcp").web);
        assert!(!find(APP, &host, "web/port/443/tcp").web);
        assert_eq!(find(APP, &host, "web/variable/TZ").note, "Filled in by Hearth");
        assert_eq!(find(APP, &host, "web/folder//media").note, "Will be created");
    }

    #[test]
    fn a_change_rewrites_its_own_value_and_nothing_else() {
        let (_dir, host) = server("change");
        let text = changed(
            APP,
            &host,
            &[
                to("web/port/80/tcp", "8081"),
                to("web/port/53/udp", "5354"),
                to("web/port/443/tcp", "8444"),
                to("web/port/9000/tcp", "9001"),
                to("web/folder//config", "/srv/my config"),
                to("web/variable/PASSWORD", "a$b \"c\" # d: é\\"),
                to("db/variable/EMPTY", "full"),
                to("db/variable/MAX", "6"),
                // As it was, so it stays a variable.
                to("web/variable/TZ", "Africa/Cairo"),
            ],
        );
        let want = APP
            .replace("\"8080:80\"", "\"8081:80\"")
            .replace("port_map: 8080", "port_map: \"8081\"")
            .replace("127.0.0.1:5353:53/udp", "\"127.0.0.1:5354:53/udp\"")
            .replace("'8443'", "\"8444\"")
            .replace("- 9000\n", "- \"9001:9000\"\n")
            .replace("/DATA/AppData/$AppID/config:/config:ro", "\"/srv/my config:/config:ro\"")
            .replace("PASSWORD=change-me", "\"PASSWORD=a$$b \\\"c\\\" # d: é\\\\\"")
            .replace("EMPTY:            #", "EMPTY: \"full\"            #")
            .replace("MAX: 5", "MAX: \"6\"");
        assert_eq!(text, want);
        // What was typed is what is read back.
        assert_eq!(find(&text, &host, "web/variable/PASSWORD").value, "a$b \"c\" # d: é\\");
        assert!(find(&text, &host, "web/port/80/tcp").web);
    }

    #[test]
    fn a_value_that_cannot_be_is_refused_and_the_rest_is_changed() {
        let (_dir, host) = server("refuse");
        let changes = [
            to("web/port/80/tcp", "80a"),
            to("web/port/443/tcp", "0"),
            to("web/port/53/udp", "70000"),
            to("web/folder//config", "config"),
            to("web/folder//media", "/a:/b"),
            to("web/folder//cache", "/srv/cache"),
            to("web/variable/PASSWORD", "two\nlines"),
            to("web/variable/GONE", "x"),
            to("db/variable/MAX", "7"),
        ];
        let (text, refused) = change(APP, &changes, &host).unwrap();
        assert_eq!(text, APP.replace("MAX: 5", "MAX: \"7\""));
        let keys: Vec<&str> = refused.iter().map(|r| r.change.key.as_str()).collect();
        let want: Vec<&str> = changes[..8].iter().map(|c| c.key.as_str()).collect();
        assert_eq!(keys, want);
    }

    #[test]
    fn a_setting_says_why_it_will_not_do_and_what_would() {
        let (dir, host) = server("problems");
        let text = "services:\n  web:\n    image: x\n    ports:\n      - 8096:80\n      - 8097:81\n      - 7000:1\n      - 7000:2\n      - 6000-6010:9\n    volumes:\n      - /nowhere-here/films:/films\n      - /etc/nowhere-here:/x\n    environment:\n      KEY: ${NOT_SET_ANYWHERE:?get one from the site}\n";
        let port = find(text, &host, "web/port/80/tcp");
        assert_eq!(port.problem, "Port 8096/tcp is already in use by Movies.");
        // 8097 is free on the server, but this file wants it too.
        assert_eq!(port.instead, "8098");
        assert!(find(text, &host, "web/port/1/tcp").problem.contains("twice"));
        // Docker takes any free one of these.
        assert_eq!(find(text, &host, "web/port/9/tcp").problem, "");
        let films = find(text, &host, "web/folder//films");
        assert!(films.problem.contains("does not exist"), "{}", films.problem);
        assert_eq!(films.instead, dir.0.join("DATA/AppData/demo/films").to_str().unwrap());
        assert_eq!(find(text, &host, "web/folder//x").instead, "");
        let own = |path: &str| own_folder(Path::new(path), &host).unwrap();
        assert_eq!(own("/DATA/AppData/demo"), dir.0.join("DATA/AppData/demo").to_str().unwrap());
        assert_eq!(own("/DATA/AppData/demo/a/b"), dir.0.join("DATA/AppData/demo/a/b").to_str().unwrap());
        assert!(find(text, &host, "web/variable/KEY").problem.contains("get one from the site"));
        let text = changed(text, &host, &[to("web/variable/KEY", "abc"), to("web/folder//films", &films.instead)]);
        assert_eq!(find(&text, &host, "web/variable/KEY").problem, "");
        assert_eq!(find(&text, &host, "web/folder//films").note, "Will be created");
    }

    #[test]
    fn what_a_file_writes_once_is_one_setting() {
        let (_dir, host) = server("anchors");
        let text = "x-env: &env\n  TZ: UTC\n  LEVEL: info\nservices:\n  a:\n    image: x\n    environment:\n      <<: *env\n      LEVEL: debug\n  b:\n    image: x\n    environment: *env\n";
        let keys: Vec<(String, String)> = settings(text, &host).into_iter().map(|s| (s.key, s.value)).collect();
        let want = |key: &str, value: &str| (key.to_owned(), value.to_owned());
        assert_eq!(
            keys,
            [want("a/variable/LEVEL", "debug"), want("a/variable/TZ", "UTC"), want("b/variable/LEVEL", "info")]
        );
        assert_eq!(
            changed(text, &host, &[to("a/variable/TZ", "Asia/Tokyo")]),
            text.replace("TZ: UTC", "TZ: \"Asia/Tokyo\"")
        );
    }

    #[test]
    fn a_service_says_what_else_it_can_reach() {
        let (_dir, host) = server("reach");
        let text = "services:\n  web:\n    image: x\n    privileged: true\n    network_mode: host\n    pid: host\n    devices:\n      - /dev/dri:/dev/dri\n    cap_add: [NET_ADMIN]\n    ports:\n      - \"8096:8096\"\n    volumes:\n      - /var/run/docker.sock:/var/run/docker.sock\n  db:\n    image: y\n";
        let services = read(text, &host).unwrap();
        let said = services[0].reach.join(" ");
        for word in ["privileged", "Docker", "own network", "process", "/dev/dri.", "NET_ADMIN"] {
            assert!(said.contains(word), "{word}: {said}");
        }
        assert!(services[1].reach.is_empty());
        // Another number in the list would change nothing.
        let port = &services[0].settings[0];
        assert!(port.fixed && port.instead.is_empty() && port.problem.contains("Movies"), "{port:?}");
    }

    #[test]
    fn the_official_sample_says_what_its_settings_are_for() {
        let (_dir, host) = server("sample");
        let sample = include_str!("../tests/fixtures/sample.docker-compose.yaml");
        assert_eq!(find(sample, &host, "syncthing/port/8384/tcp").about, "WebUI HTTP Port");
        assert_eq!(find(sample, &host, "syncthing/port/22000/udp").about, "Syncthing listening Port (UDP)");
        assert_eq!(find(sample, &host, "syncthing/folder//config").about, "Syncthing config directory.");
        assert_eq!(find(sample, &host, "syncthing/variable/TZ").about, "TimeZone");
        let text = changed(sample, &host, &[to("syncthing/port/8384/tcp", "8385")]);
        assert_eq!(apps::Meta::parse(&text).port, Some(8385));
    }

    #[test]
    fn every_setting_of_every_bundled_app_can_be_changed() {
        let (_dir, host) = server("bundled");
        let catalog = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../catalog/Apps");
        let (mut apps, mut made) = (0, 0);
        for folder in std::fs::read_dir(catalog).unwrap().flatten() {
            let text = std::fs::read_to_string(folder.path().join("docker-compose.yml")).unwrap();
            let before = settings(&text, &host);
            assert!(!before.is_empty(), "{:?}", folder.path());
            for (i, setting) in before.iter().enumerate().filter(|(_, s)| !s.fixed) {
                let value = match setting.kind {
                    SettingKind::Port => "12345",
                    SettingKind::Folder => "/srv/else where",
                    SettingKind::Variable => "$new: 'value'",
                };
                let after = settings(&changed(&text, &host, &[to(&setting.key, value)]), &host);
                for (j, (was, is)) in before.iter().zip(&after).enumerate() {
                    assert_eq!(is.value, if i == j { value } else { &was.value }, "{}", is.key);
                }
                made += 1;
            }
            apps += 1;
        }
        assert!(apps >= 8 && made > apps, "{made} changes in {apps} apps");
    }

    #[test]
    fn chosen_settings_carry_over_to_the_stores_new_file() {
        let (_dir, host) = server("carry");
        let new = APP.replace("example/demo:1", "example/demo:2").replace("      - 9000\n", "      - 9000\n      - 7070:70\n");
        let chosen = [to("web/port/80/tcp", "8081"), to("web/variable/PASSWORD", "mine")];
        let mine = changed(APP, &host, &chosen);
        assert_eq!(carry(APP, APP, &new, &host).as_ref(), Some(&new));
        assert_eq!(carry(APP, &mine, &new, &host), Some(changed(&new, &host, &chosen)));
        // An edit of another kind is not merged, and neither is a setting
        // the new file no longer has.
        assert_eq!(carry(APP, &format!("{mine}# mine\n"), &new, &host), None);
        assert_eq!(carry(APP, &mine.replace("postgres:16", "postgres:17"), &new, &host), None);
        assert_eq!(carry(APP, &mine, &new.replace("PASSWORD=change-me", "SECRET=x"), &host), None);
    }

    #[test]
    fn a_file_only_docker_can_read_is_shown_and_not_changed() {
        let (_dir, host) = server("outdented");
        let text = "services:\n  web:\n    image: x\n    privileged: true\n    command: [\n      \"serve\"\n    ]\n    ports:\n      - 8080:80\n    environment:\n      A: one\n      TZ:\n      B: \"\"\n";
        assert!(parse(text).is_err());
        let services = read(text, &host).unwrap();
        assert!(services[0].reach[0].contains("privileged"));
        let shown: Vec<(&str, &str, bool, &str)> =
            services[0].settings.iter().map(|s| (&*s.name, &*s.value, s.fixed, &*s.note)).collect();
        assert_eq!(
            shown,
            [
                ("80/tcp", "8080", true, IN_THE_FILE),
                ("A", "one", true, IN_THE_FILE),
                ("TZ", "Africa/Cairo", true, IN_THE_FILE),
                ("B", "", true, IN_THE_FILE),
            ]
        );
        assert_eq!(change(text, &[], &host), Ok((text.to_owned(), Vec::new())));
        assert!(change(text, &[to("web/variable/A", "two")], &host).unwrap_err().contains("Edit the file"));
    }

    #[test]
    fn a_value_with_a_name_keeps_it() {
        let (_dir, host) = server("named");
        let text = "services:\n  db:\n    image: x\n    environment:\n      PW: &pw old   # shared\n      NONE: &none\n  web:\n    image: x\n    ports:\n      - &p 8080:80\n    environment:\n      DB_PW: *pw\n";
        assert!(find(text, &host, "db/variable/NONE").fixed);
        let new = changed(text, &host, &[to("db/variable/PW", "new"), to("web/port/80/tcp", "8081")]);
        assert_eq!(new, text.replace("&pw old", "&pw \"new\"").replace("&p 8080:80", "&p \"8081:80\""));
    }

    #[test]
    fn a_variable_passed_on_shows_what_the_app_gets() {
        let (_dir, host) = server("passed");
        let text = "services:\n  a:\n    image: x\n    environment: [TZ, PUID, odd-name]\n  b:\n    image: x\n    environment:\n      TZ:\n      PUID: \"\"\n";
        let said = |key: &str| {
            let setting = find(text, &host, key);
            (setting.value, setting.note)
        };
        let filled = |value: &str| (value.to_owned(), "Filled in by Hearth".to_owned());
        assert_eq!(said("a/variable/TZ"), filled("Africa/Cairo"));
        assert_eq!(said("a/variable/PUID"), filled("1000"));
        assert_eq!(said("a/variable/odd-name").0, "");
        assert_eq!(said("b/variable/TZ"), filled("Africa/Cairo"));
        assert_eq!(said("b/variable/PUID"), (String::new(), String::new()));
        let new = changed(text, &host, &[to("a/variable/TZ", "UTC"), to("b/variable/TZ", "UTC")]);
        assert_eq!(new, text.replace("[TZ,", "[\"TZ=UTC\",").replace("TZ:\n", "TZ: \"UTC\"\n"));
    }

    #[test]
    fn what_it_can_reach_is_said_however_it_is_written() {
        let (_dir, host) = server("written");
        let said = |line: &str| {
            let text = format!("services:\n  web:\n    image: x\n    {line}\n");
            read(&text, &host).unwrap()[0].reach.join(" ")
        };
        for line in ["privileged: True", "privileged: ${P:-true}", "privileged: \"yes\""] {
            assert!(said(line).contains("privileged"), "{line}");
        }
        assert!(said("network_mode: ${N:-host}").contains("own network"));
        assert!(said("pid: ${N:-host}").contains("process"));
        assert!(said("volumes: [\"/var/run/../run/docker.sock:/x\"]").contains("Docker"));
        assert!(said("volumes: [\"/:/host:ro\"]").contains("every file"));
        assert_eq!(said("privileged: false"), "");
        assert_eq!(said("volumes: [\"./:/x\", \"cache:/y\"]"), "");
    }

    #[test]
    fn a_folder_is_offered_a_place_of_its_own() {
        let (dir, mut host) = server("places");
        let root = |rest: &str| dir.0.join("DATA").join(rest).to_str().unwrap().to_owned();
        let text = "services:\n  app:\n    image: x\n    volumes:\n      - /nowhere/app/data:/data\n      - /nowhere/app/data:/again\n      - {type: bind, source: files, target: /files}\n  db:\n    image: x\n    volumes:\n      - /nowhere/db/data:/var/lib/db\n";
        assert_eq!(find(text, &host, "app/folder//data").instead, root("AppData/demo/data"));
        assert_eq!(find(text, &host, "app/folder//again").instead, root("AppData/demo/data"));
        // The database's files do not go in with the app's.
        assert_eq!(find(text, &host, "db/folder//var/lib/db").instead, "");
        let files = find(text, &host, "app/folder//files");
        assert_eq!((files.value.as_str(), files.fixed, files.note.as_str()), ("./files", false, "Will be created"));
        // What apps share stays where they share it.
        let own = |path: &str, host: &Host| own_folder(Path::new(path), host).unwrap();
        assert_eq!(own("/DATA/Media/Books", &host), root("Media/Books"));
        host.data_root = dir.0.join("gone");
        assert_eq!(own("/DATA/AppData/demo/redis/data", &host), "./redis/data");
        assert_eq!(own("/DATA/Media/Books", &host), "./Media/Books");
        assert_eq!(own("/DATA/AppData/demo", &host), "./demo");
    }

    #[test]
    fn a_port_is_in_the_file_twice_only_when_both_would_start() {
        let (_dir, host) = server("twice");
        let twice = |ports: &str, other: &str| {
            let text = format!("services:\n  a:\n    image: x\n    ports: [{ports}]\n  b:\n    image: x\n{other}");
            let found = settings(&text, &host).iter().any(|s| s.problem.contains("twice"));
            // The page and the install agree.
            assert_eq!(preflight::check(&text, &host).is_err_and(|e| e.contains("twice")), found, "{text}");
            found
        };
        assert!(twice("\"7000:1\", \"7000:2\"", ""));
        assert!(twice("\"7000:1\"", "    ports: [\"7000:1\"]\n"));
        assert!(twice("\"127.0.0.1:7000:1\", \"7000:2\"", ""));
        assert!(twice("\"7000-7002:1-3\", \"7001:9\"", ""));
        // Docker makes one of these.
        assert!(!twice("\"7000:1\", \"7000:1/tcp\"", ""));
        assert!(!twice("\"127.0.0.1:7000:1\", \"127.0.0.2:7000:2\"", ""));
        assert!(!twice("\"7000:1\", \"7000:2/udp\"", ""));
        assert!(!twice("\"7000:1\"", "    profiles: [gpu]\n    ports: [\"7000:1\"]\n"));
    }

    #[test]
    fn a_range_is_written_the_way_docker_reads_it() {
        let (_dir, host) = server("range");
        let text = "services:\n  a:\n    image: x\n    ports:\n      - 7000-7002:80-82\n";
        let new = changed(text, &host, &[to("a/port/80-82/tcp", " 7100 - 7102 ")]);
        assert_eq!(new, text.replace("7000-7002:80-82", "\"7100-7102:80-82\""));
    }

    #[test]
    fn a_file_that_is_not_one_is_an_error() {
        let (_dir, host) = server("broken");
        assert!(read("a: [b", &host).is_err());
        assert!(read("", &host).is_err());
        assert_eq!(read("services:\n  - web\n", &host), Ok(Vec::new()));
        assert_eq!(settings("services:\n  web:\n", &host), []);
    }
}
