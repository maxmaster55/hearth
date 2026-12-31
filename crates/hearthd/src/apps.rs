//! Turns Docker's containers into the apps the UI shows.
//!
//! An app is a Compose project with all its containers, or a container that
//! belongs to none. Apps whose compose file lives in Hearth's stacks folder
//! are "managed": Hearth can edit, update and remove them. The folder layout
//! is one directory per app holding a plain compose file, the same layout
//! Dockge uses, so the files work without Hearth.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use hearth_proto::{open_index, open_scheme, App, AppDetail, AppState, Container, ContainerDetail};
use serde::Deserialize;

use crate::docker::{Inspected, Usage};

const PROJECT: &str = "com.docker.compose.project";
const WORKING_DIR: &str = "com.docker.compose.project.working_dir";
const CONFIG_FILES: &str = "com.docker.compose.project.config_files";
/// File names Compose itself looks for, in its order of preference.
pub const COMPOSE_NAMES: [&str; 4] = [
    "compose.yaml",
    "compose.yml",
    "docker-compose.yml",
    "docker-compose.yaml",
];

/// App ids become folder names and command arguments, so they are held to
/// what a Compose project name may be: lower-case letters, digits, dashes
/// and underscores, starting with a letter or digit.
pub fn valid_id(id: &str) -> bool {
    let mut chars = id.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    first_ok
        && id.len() <= 63
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// The compose file in a stack folder, if there is one.
pub fn compose_file(dir: &Path) -> Option<PathBuf> {
    COMPOSE_NAMES
        .iter()
        .map(|name| dir.join(name))
        .find(|path| path.is_file())
}

/// What a compose file says about how to present its app. Read from the
/// `x-casaos` block, the format of the CasaOS app store, so its catalog
/// entries work unchanged.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Meta {
    pub title: Option<String>,
    pub tagline: Option<String>,
    pub description: Option<String>,
    pub icon: Option<String>,
    pub category: Option<String>,
    /// Web UI port from `port_map`. Empty or missing hides the Open link.
    pub port: Option<u16>,
    /// `x-casaos.id`, the store's stable key. Not the install id.
    pub store_id: Option<String>,
    /// The service that serves the web UI.
    pub main: Option<String>,
    /// Path appended when opening the app. Missing means the port alone.
    pub index: Option<String>,
    /// `http` or `https`. Missing means http. A `hostname` in `x-casaos` is
    /// ignored: the link uses the machine the page was opened on.
    pub scheme: Option<String>,
    /// CPU architectures the app runs on. Empty, including an explicit
    /// `architectures: []`, means every architecture. CasaOS hides that app.
    pub architectures: Vec<String>,
    pub version: Option<String>,
    /// Guidance shown before install, as the store wrote it: often Markdown.
    pub tips: Option<String>,
    /// Who makes the app, or else who packaged it.
    pub developer: Option<String>,
    /// Its website and the like: a word for each, and a web address.
    pub links: Vec<(String, String)>,
    /// Web addresses of pictures.
    pub screenshots: Vec<String>,
}

/// The locales a store's text is taken from, the first that is there.
pub const ENGLISH: [&str; 4] = ["en_us", "en_US", "en_GB", "custom"];

/// Only web addresses: the value ends up in an `<img src>` or a link.
fn web_address(url: &str) -> Option<String> {
    let url = url.trim();
    let web = url.starts_with("https://") || url.starts_with("http://");
    web.then(|| url.to_owned())
}

/// The architecture name CasaOS lists for this machine (`amd64`, `arm64`, …).
pub fn host_arch() -> String {
    canon_arch(std::env::consts::ARCH).unwrap_or_else(|| std::env::consts::ARCH.to_owned())
}

/// The compose project `name`, when it is a legal install id.
pub fn project_name(compose: &str) -> Option<String> {
    let value: serde_yaml_ng::Value = serde_yaml_ng::from_str(compose).ok()?;
    let name = value.get("name")?.as_str()?.trim();
    valid_id(name).then(|| name.to_owned())
}

impl Meta {
    /// The scheme an open link uses. A missing or unknown scheme is http.
    pub fn scheme_or_http(&self) -> String {
        hearth_proto::scheme_or_http(self.scheme.as_deref().unwrap_or("")).to_owned()
    }

    /// Why this app cannot be installed here, when its architecture list
    /// leaves this machine out. An empty list means it runs everywhere.
    pub fn unavailable_reason(&self) -> Option<String> {
        self.reason_for(&host_arch())
    }

    fn reason_for(&self, host: &str) -> Option<String> {
        if self.architectures.is_empty() || self.architectures.iter().any(|arch| arch == host) {
            return None;
        }
        Some(format!(
            "This machine is {host}, and this app only runs on {}.",
            english_list(&self.architectures)
        ))
    }

    pub fn parse(compose: &str) -> Meta {
        #[derive(Deserialize)]
        struct File {
            #[serde(rename = "x-casaos")]
            casaos: Option<Block>,
        }
        #[derive(Deserialize)]
        struct Block {
            #[serde(default, deserialize_with = "lossy")]
            title: Option<Text>,
            #[serde(default, deserialize_with = "lossy")]
            tagline: Option<Text>,
            #[serde(default, deserialize_with = "lossy")]
            description: Option<Text>,
            #[serde(default, deserialize_with = "lossy")]
            icon: Option<String>,
            #[serde(default, deserialize_with = "lossy")]
            category: Option<String>,
            #[serde(default)]
            port_map: Option<serde_yaml_ng::Value>,
            #[serde(default, deserialize_with = "lossy")]
            id: String,
            #[serde(default, deserialize_with = "lossy")]
            main: String,
            #[serde(default, deserialize_with = "lossy")]
            index: String,
            #[serde(default, deserialize_with = "lossy")]
            scheme: String,
            #[serde(default)]
            architectures: Option<serde_yaml_ng::Value>,
            #[serde(default, deserialize_with = "lossy")]
            version: String,
            #[serde(default)]
            tips: Option<serde_yaml_ng::Value>,
            #[serde(default, deserialize_with = "lossy")]
            developer: String,
            #[serde(default, deserialize_with = "lossy")]
            author: String,
            #[serde(default, deserialize_with = "lossy")]
            website: String,
            #[serde(default, deserialize_with = "lossy")]
            docs: String,
            #[serde(default, deserialize_with = "lossy")]
            repo: String,
            #[serde(default, deserialize_with = "lossy")]
            support: String,
            #[serde(default, deserialize_with = "lossy")]
            screenshot_link: Vec<String>,
        }
        let Some(block) = serde_yaml_ng::from_str::<File>(compose)
            .ok()
            .and_then(|file| file.casaos)
        else {
            return Meta::default();
        };
        Meta {
            title: block.title.and_then(Text::english),
            tagline: block.tagline.and_then(Text::english),
            description: block.description.and_then(Text::english),
            icon: block.icon.as_deref().and_then(web_address),
            category: block.category.filter(|c| !c.trim().is_empty()),
            port: block.port_map.and_then(|value| match value {
                serde_yaml_ng::Value::Number(n) => n.as_u64().and_then(|n| u16::try_from(n).ok()),
                serde_yaml_ng::Value::String(s) => s.trim().parse().ok(),
                _ => None,
            }),
            store_id: clean_store_id(&block.id),
            main: clean_main(&block.main),
            index: open_index(&block.index).map(str::to_owned),
            scheme: open_scheme(&block.scheme).map(str::to_owned),
            architectures: read_arches(block.architectures),
            version: clean_version(&block.version),
            tips: block.tips.as_ref().and_then(tips_of),
            developer: [block.developer, block.author]
                .into_iter()
                .map(|name| name.trim().to_owned())
                .find(|name| !name.is_empty()),
            links: [
                ("Website", block.website),
                ("Documentation", block.docs),
                ("Source code", block.repo),
                ("Support", block.support),
            ]
            .into_iter()
            .filter_map(|(word, url)| Some((word.to_owned(), web_address(&url)?)))
            .collect(),
            screenshots: block
                .screenshot_link
                .iter()
                .filter_map(|url| web_address(url))
                .collect(),
        }
    }
}

// Either one string or a map of locale to string.
#[derive(Deserialize)]
#[serde(untagged)]
enum Text {
    Plain(String),
    Localised(BTreeMap<String, String>),
}

impl Text {
    fn english(self) -> Option<String> {
        match self {
            Text::Plain(text) => Some(text),
            Text::Localised(map) => ENGLISH
                .iter()
                .find_map(|key| map.get(*key).cloned())
                .or_else(|| map.into_values().next()),
        }
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
    }
}

/// A field of the wrong shape becomes `T`'s default, so one odd value cannot
/// drop the rest of the block.
fn lossy<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned + Default,
{
    let value = serde_yaml_ng::Value::deserialize(deserializer)?;
    Ok(serde_yaml_ng::from_value(value).unwrap_or_default())
}

pub(crate) fn clean_store_id(raw: &str) -> Option<String> {
    let id = raw.trim().to_ascii_lowercase();
    let ok = (1..=128).contains(&id.len())
        && !id.starts_with('.')
        && !id.ends_with('.')
        && !id.contains("..")
        && id.split('.').all(|part| !part.is_empty())
        && id.chars().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '_' || c == '-'
        });
    ok.then_some(id)
}

fn clean_main(raw: &str) -> Option<String> {
    let name = raw.trim();
    let ok = (1..=63).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    ok.then(|| name.to_owned())
}

fn clean_version(raw: &str) -> Option<String> {
    let version = raw.trim();
    let ok = (1..=64).contains(&version.len())
        && version
            .chars()
            .all(|c| !c.is_control() && !c.is_whitespace());
    ok.then(|| version.to_owned())
}

fn canon_arch(raw: &str) -> Option<String> {
    let raw = raw.trim().to_ascii_lowercase();
    if raw.is_empty() {
        return None;
    }
    Some(match raw.as_str() {
        "x86_64" | "x86-64" => "amd64".into(),
        "aarch64" => "arm64".into(),
        "armhf" | "armv7" | "arm/v7" | "arm32" => "arm".into(),
        "i386" | "i686" | "x86" => "386".into(),
        // Little-endian only. `powerpc64` is the big-endian machine.
        "powerpc64le" => "ppc64le".into(),
        other => other.to_owned(),
    })
}

/// One architecture token. A number such as an unquoted `386` is kept.
/// Anything that is not a string or a number is dropped.
fn arch_token(value: &serde_yaml_ng::Value) -> Option<String> {
    if let Some(text) = value.as_str() {
        return Some(text.to_owned());
    }
    value
        .as_i64()
        .map(|n| n.to_string())
        .or_else(|| value.as_u64().map(|n| n.to_string()))
}

/// A list, or one bare string or number. Bad entries are skipped; the rest stay.
fn read_arches(value: Option<serde_yaml_ng::Value>) -> Vec<String> {
    let Some(value) = value else {
        return Vec::new();
    };
    let raw: Vec<String> = match value.as_sequence() {
        Some(items) => items.iter().filter_map(arch_token).collect(),
        None => arch_token(&value).into_iter().collect(),
    };
    canon_arches(&raw)
}

fn canon_arches(list: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for arch in list {
        if let Some(arch) = canon_arch(arch) {
            if !out.contains(&arch) {
                out.push(arch);
            }
        }
    }
    out
}

fn english_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [a, b] => format!("{a} and {b}"),
        [rest @ .., last] => format!("{}, and {last}", rest.join(", ")),
    }
}

fn text_of(value: &serde_yaml_ng::Value) -> Option<String> {
    serde_yaml_ng::from_value(value.clone())
        .ok()
        .and_then(Text::english)
}

/// `before_install` is the tip shown before install. A locale map written
/// directly under `tips` is accepted too, which is how some files spell it.
fn tips_of(value: &serde_yaml_ng::Value) -> Option<String> {
    if let Some(before) = value.get("before_install") {
        if let Some(text) = text_of(before) {
            return Some(text);
        }
    }
    text_of(value)
}

/// A folder in the stacks directory with a compose file in it.
#[derive(Clone, Debug, PartialEq)]
pub struct Stack {
    pub id: String,
    pub file: PathBuf,
    /// Compose project `name`, when the file has a legal one.
    pub name: Option<String>,
    pub meta: Meta,
}

/// Every managed stack, whether or not it has containers right now.
pub fn scan_stacks(dir: &Path) -> Vec<Stack> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut stacks: Vec<Stack> = entries
        .flatten()
        .filter_map(|entry| {
            let id = entry
                .file_name()
                .into_string()
                .ok()
                .filter(|name| valid_id(name))?;
            let file = compose_file(&entry.path())?;
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            let name = project_name(&text);
            let meta = Meta::parse(&text);
            Some(Stack {
                id,
                file,
                name,
                meta,
            })
        })
        .collect();
    stacks.sort_by(|a, b| a.id.cmp(&b.id));
    stacks
}

/// The id of the app a container belongs to.
pub fn app_id(container: &Inspected) -> String {
    container
        .label(PROJECT)
        .unwrap_or(&container.name)
        .to_owned()
}

fn state_of(containers: &[&Inspected]) -> AppState {
    let running = containers.iter().filter(|c| c.state == "running").count();
    if containers.iter().any(|c| c.state == "restarting") {
        AppState::Restarting
    } else if running == 0 {
        AppState::Stopped
    } else if running == containers.len() {
        AppState::Running
    } else {
        AppState::Partial
    }
}

/// Builds the app list. Pure, so the grouping rules can be tested. `name_of`
/// names an app that does not say its own name.
pub fn assemble(
    containers: &[Inspected],
    stacks: &[Stack],
    usage: &HashMap<String, Usage>,
    pins: &HashSet<String>,
    updatable: &HashSet<String>,
    name_of: impl Fn(&str) -> String,
) -> Vec<App> {
    let mut groups: BTreeMap<String, Vec<&Inspected>> = BTreeMap::new();
    for container in containers {
        groups.entry(app_id(container)).or_default().push(container);
    }
    // A managed stack that is down has no containers, but is still an app.
    for stack in stacks {
        groups.entry(stack.id.clone()).or_default();
    }

    let mut apps: Vec<App> = groups
        .into_iter()
        .map(|(id, mut members)| {
            members.sort_by(|a, b| a.name.cmp(&b.name));
            let stack = stacks.iter().find(|s| s.id == id);
            let meta = stack.map(|s| s.meta.clone()).unwrap_or_default();
            let images: Vec<&str> = members.iter().map(|c| c.image.as_str()).collect();
            let published = members
                .iter()
                .flat_map(|c| &c.ports)
                .filter(|p| p.proto == "tcp")
                .map(|p| p.host);
            let hint = format!("{id} {}", images.join(" "));
            let total =
                members
                    .iter()
                    .filter_map(|c| usage.get(&c.id))
                    .fold(Usage::default(), |sum, u| Usage {
                        cpu: sum.cpu + u.cpu,
                        mem: sum.mem + u.mem,
                    });
            let scheme = meta.scheme_or_http();
            let index = meta.index.clone().unwrap_or_default();
            App {
                name: meta.title.unwrap_or_else(|| name_of(&id)),
                category: meta.category.unwrap_or_else(|| category(&hint).to_owned()),
                // CasaOS puts the icon on the container as a label.
                icon: meta.icon.or_else(|| {
                    members
                        .iter()
                        .find_map(|c| c.label("icon"))
                        .filter(|url| url.starts_with("http"))
                        .map(str::to_owned)
                }),
                state: state_of(&members),
                port: meta.port.or_else(|| published.min()),
                scheme,
                index,
                // Filled in by the caller, which knows what answers on each socket.
                engine: String::new(),
                containers: members
                    .iter()
                    .map(|c| Container {
                        id: c.id.clone(),
                        name: c.name.clone(),
                        image: c.image.clone(),
                        state: c.state.clone(),
                    })
                    .collect(),
                stack: stack.is_some() || members.iter().any(|c| c.label(PROJECT).is_some()),
                managed: stack.is_some(),
                update: members.iter().any(|c| updatable.contains(c.update_key())),
                cpu: total.cpu,
                mem: total.mem,
                pinned: pins.contains(&id),
                id,
            }
        })
        .collect();
    apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    apps
}

/// Where an app's compose file is: Hearth's own folder first, otherwise
/// wherever Compose recorded it when the project was created elsewhere.
pub fn compose_path(id: &str, containers: &[Inspected], stacks_dir: &Path) -> Option<PathBuf> {
    if valid_id(id) {
        if let Some(file) = compose_file(&stacks_dir.join(id)) {
            return Some(file);
        }
    }
    let member = containers.iter().find(|c| c.label(PROJECT) == Some(id))?;
    let listed = member
        .label(CONFIG_FILES)
        .and_then(|files| files.split(',').next())
        .map(PathBuf::from);
    let from_dir = member
        .label(WORKING_DIR)
        .and_then(|dir| compose_file(Path::new(dir)));
    listed.filter(|path| path.is_file()).or(from_dir)
}

/// Every compose file an app is made of. An app started elsewhere can have
/// several (`-f compose.yml -f compose.prod.yml`, or an override file):
/// Compose recorded them all, and recreating the app from the first alone
/// would drop the ports, folders and settings the others add.
pub fn compose_files(
    id: &str,
    containers: &[Inspected],
    stacks_dir: &Path,
) -> Result<Vec<PathBuf>, String> {
    let first = compose_path(id, containers, stacks_dir).ok_or("no compose file")?;
    if first.starts_with(stacks_dir) {
        return Ok(vec![first]);
    }
    let listed: Vec<PathBuf> = containers
        .iter()
        .find(|c| c.label(PROJECT) == Some(id))
        .and_then(|c| c.label(CONFIG_FILES))
        .into_iter()
        .flat_map(|files| files.split(','))
        .map(PathBuf::from)
        .collect();
    if listed.len() < 2 {
        return Ok(vec![first]);
    }
    match listed.iter().find(|file| !file.is_file()) {
        Some(missing) => Err(format!(
            "it was started from several compose files, and {} is not there any more",
            missing.display()
        )),
        None => Ok(listed),
    }
}

/// Which of `names` the `.env` file beside a compose file sets. Compose
/// lets the environment win over that file, so Hearth's own value for one
/// of these must not be passed.
pub fn set_in_env_file<'a>(dir: &Path, names: &[&'a str]) -> Vec<&'a str> {
    let text = std::fs::read_to_string(dir.join(".env")).unwrap_or_default();
    let set: HashSet<&str> = text
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, _)| key.trim().trim_start_matches("export ").trim())
        .collect();
    names.iter().copied().filter(|n| set.contains(n)).collect()
}

pub fn detail(id: &str, containers: &[Inspected], stacks_dir: &Path) -> AppDetail {
    let mut members: Vec<&Inspected> = containers.iter().filter(|c| app_id(c) == id).collect();
    members.sort_by(|a, b| a.name.cmp(&b.name));
    AppDetail {
        id: id.to_owned(),
        compose_path: compose_path(id, containers, stacks_dir).map(|p| p.display().to_string()),
        containers: members
            .into_iter()
            .map(|c| ContainerDetail {
                id: c.id.clone(),
                name: c.name.clone(),
                image: c.image.clone(),
                state: c.state.clone(),
                started_at: c.started_at.clone(),
                restart_policy: c.restart_policy.clone(),
                restart_count: c.restart_count,
                exit_code: c.exit_code,
                ports: c.ports.clone(),
                mounts: c.mounts.clone(),
                env: c.env.clone(),
                networks: c.networks.clone(),
            })
            .collect(),
    }
}

/// "home-assistant" becomes "Home Assistant"; other letters keep their case.
pub fn display_name(raw: &str) -> String {
    let words = raw.split(['-', '_', ' ']).filter(|word| !word.is_empty());
    let raised = words.map(|word| {
        let mut chars = word.chars();
        let first = chars.next().into_iter().flat_map(char::to_uppercase);
        first.chain(chars).collect::<String>()
    });
    let name = raised.collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        "Unnamed".into()
    } else {
        name
    }
}

/// An id as it is compared with a store's: "pihole" is its "Pi-hole".
pub fn squashed(id: &str) -> String {
    let kept = id.chars().filter(|c| !matches!(c, '-' | '_' | ' '));
    kept.flat_map(char::to_lowercase).collect()
}

/// A guess at what kind of app this is, from its name and images.
pub fn category(text: &str) -> &'static str {
    let text = text.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| text.contains(w));
    if has(&[
        "jellyfin",
        "plex",
        "emby",
        "immich",
        "photoprism",
        "navidrome",
        "sonarr",
        "radarr",
        "lidarr",
        "prowlarr",
        "bazarr",
        "torrent",
        "transmission",
        "deluge",
        "sabnzbd",
        "kavita",
        "audiobookshelf",
        "jellyseerr",
        "overseerr",
    ]) {
        "Media"
    } else if has(&[
        "nextcloud",
        "syncthing",
        "vaultwarden",
        "bitwarden",
        "seafile",
        "filebrowser",
        "paperless",
        "gitea",
        "forgejo",
        "minio",
        "owncloud",
        "duplicati",
    ]) {
        "Cloud"
    } else if has(&[
        "homeassistant",
        "home-assistant",
        "home_assistant",
        "pihole",
        "pi-hole",
        "adguard",
        "mosquitto",
        "zigbee",
        "esphome",
        "node-red",
        "nodered",
        "frigate",
        "homebridge",
    ]) {
        "Home"
    } else {
        "Tools"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn container(name: &str, image: &str, state: &str, project: Option<&str>) -> Inspected {
        let mut c = Inspected {
            id: format!("id-{name}"),
            name: name.into(),
            image: image.into(),
            state: state.into(),
            ..Inspected::default()
        };
        if let Some(project) = project {
            c.labels.insert(PROJECT.into(), project.into());
        }
        c
    }

    #[test]
    fn ids_are_held_to_compose_project_names() {
        assert!(valid_id("jellyfin") && valid_id("home-assistant_2") && valid_id("7zip"));
        for bad in ["", "-x", "Jellyfin", "a/b", "..", "a b", "a;rm"] {
            assert!(!valid_id(bad), "{bad:?} must be refused");
        }
    }

    #[test]
    fn an_app_made_of_several_files_keeps_them_all() {
        let dir = std::env::temp_dir().join(format!("hearth-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("stacks")).unwrap();
        let (base, over) = (dir.join("compose.yml"), dir.join("prod.yml"));
        std::fs::write(&base, "").unwrap();
        std::fs::write(&over, "").unwrap();
        let mut c = container("web", "nginx", "running", Some("site"));
        c.labels.insert(
            CONFIG_FILES.into(),
            format!("{},{}", base.display(), over.display()),
        );
        let list = [c];
        let stacks = dir.join("stacks");
        assert_eq!(
            compose_files("site", &list, &stacks),
            Ok(vec![base.clone(), over.clone()])
        );
        std::fs::remove_file(&over).unwrap();
        let missing = compose_files("site", &list, &stacks).unwrap_err();
        assert!(missing.contains("prod.yml"), "{missing}");
        // One Hearth manages is its one file, whatever the label says.
        std::fs::create_dir_all(stacks.join("site")).unwrap();
        let own = stacks.join("site/compose.yaml");
        std::fs::write(&own, "").unwrap();
        assert_eq!(compose_files("site", &list, &stacks), Ok(vec![own]));

        std::fs::write(dir.join(".env"), "# PGID=1\nPUID=1000\nexport TZ = UTC\n").unwrap();
        assert_eq!(set_in_env_file(&dir, &["PUID", "PGID", "TZ"]), ["PUID", "TZ"]);
        assert!(set_in_env_file(&stacks, &["PUID"]).is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_update_is_marked_by_the_image_a_container_runs() {
        // Two apps on one name; the first was updated and runs the new image.
        let mut new = container("a", "redis:7", "running", Some("a"));
        new.image_id = "sha256:new".into();
        let mut old = container("b", "redis:7", "running", Some("b"));
        old.image_id = "sha256:old".into();
        let updatable = HashSet::from(["sha256:old".to_owned()]);
        let apps = assemble(&[new, old], &[], &HashMap::new(), &HashSet::new(), &updatable, display_name);
        assert_eq!(
            apps.iter().map(|a| a.update).collect::<Vec<_>>(),
            [false, true]
        );
    }

    #[test]
    fn compose_projects_group_and_lone_containers_stand_alone() {
        let containers = [
            container(
                "immich-server",
                "ghcr.io/immich-app/immich-server",
                "running",
                Some("immich"),
            ),
            container("immich-db", "postgres:16", "exited", Some("immich")),
            container("pihole", "pihole/pihole", "running", None),
        ];
        let usage = HashMap::from([
            ("id-immich-server".to_owned(), Usage { cpu: 3.0, mem: 100 }),
            ("id-immich-db".to_owned(), Usage { cpu: 1.5, mem: 50 }),
        ]);
        let pins = HashSet::from(["pihole".to_owned()]);
        let updatable = HashSet::from(["postgres:16".to_owned()]);
        let apps = assemble(&containers, &[], &usage, &pins, &updatable, display_name);
        assert_eq!(apps.len(), 2);
        let immich = &apps[0];
        assert_eq!(
            (immich.id.as_str(), immich.state, immich.stack),
            ("immich", AppState::Partial, true)
        );
        assert_eq!(
            (immich.cpu, immich.mem, immich.update, immich.managed),
            (4.5, 150, true, false)
        );
        assert_eq!(immich.category, "Media");
        let pihole = &apps[1];
        assert_eq!(
            (pihole.state, pihole.stack, pihole.pinned),
            (AppState::Running, false, true)
        );
        assert_eq!(pihole.category, "Home");
    }

    #[test]
    fn a_managed_stack_that_is_down_is_still_listed() {
        let stack = Stack {
            id: "jellyfin".into(),
            file: "/stacks/jellyfin/compose.yaml".into(),
            name: Some("jellyfin".into()),
            meta: Meta {
                title: Some("Jellyfin".into()),
                port: Some(8096),
                ..Meta::default()
            },
        };
        let apps = assemble(
            &[],
            &[stack],
            &HashMap::new(),
            &HashSet::new(),
            &HashSet::new(),
            display_name,
        );
        assert_eq!(apps.len(), 1);
        assert_eq!(
            (apps[0].state, apps[0].managed, apps[0].port),
            (AppState::Stopped, true, Some(8096))
        );
        assert!(apps[0].containers.is_empty() && !apps[0].running());
    }

    #[test]
    fn names_are_made_from_ids() {
        for (id, name) in [
            ("home-assistant", "Home Assistant"),
            ("uptime_kuma", "Uptime Kuma"),
            ("qBittorrent", "QBittorrent"),
            ("élan--vital-", "Élan Vital"),
            ("", "Unnamed"),
            ("--", "Unnamed"),
        ] {
            assert_eq!(display_name(id), name, "{id}");
        }
        assert_eq!(squashed("Home-Assistant"), squashed("homeassistant"));
        assert_ne!(squashed("pihole"), squashed("pihole2"));
    }

    #[test]
    fn a_restart_loop_is_its_own_state() {
        let containers = [container("flaky", "x", "restarting", None)];
        let apps = assemble(
            &containers,
            &[],
            &HashMap::new(),
            &HashSet::new(),
            &HashSet::new(),
            display_name,
        );
        assert_eq!(apps[0].state, AppState::Restarting);
    }

    #[test]
    fn casaos_metadata_is_read() {
        let meta = Meta::parse(
            "services:\n  app:\n    image: jellyfin/jellyfin\nx-casaos:\n  title:\n    en_us: Jellyfin\n  tagline:\n    en_us: Your media\n  icon: https://example.org/j.png\n  category: Media\n  port_map: \"8096\"\n",
        );
        assert_eq!(meta.title.as_deref(), Some("Jellyfin"));
        assert_eq!(meta.tagline.as_deref(), Some("Your media"));
        assert_eq!(
            (meta.category.as_deref(), meta.port),
            (Some("Media"), Some(8096))
        );
        assert_eq!(meta.icon.as_deref(), Some("https://example.org/j.png"));
    }

    #[test]
    fn odd_metadata_is_ignored_not_fatal() {
        assert_eq!(Meta::parse("not: [valid"), Meta::default());
        assert_eq!(Meta::parse("services: {}"), Meta::default());
        let meta = Meta::parse(
            "x-casaos:\n  icon: javascript:alert(1)\n  title: Plain\n  port_map: nope\n",
        );
        assert_eq!(
            (meta.icon, meta.port, meta.title.as_deref()),
            (None, None, Some("Plain"))
        );
    }

    #[test]
    fn the_compose_name_is_used_only_when_it_is_a_legal_id() {
        assert_eq!(
            project_name("name: jellyfin\nservices: {}\n").as_deref(),
            Some("jellyfin")
        );
        assert_eq!(project_name("name: Not Legal\nservices: {}\n"), None);
        assert_eq!(project_name("services: {}\n"), None);
    }

    #[test]
    fn the_official_sample_keeps_its_identity_and_open_path() {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.docker-compose.yaml");
        let text = std::fs::read_to_string(path).unwrap();
        let meta = Meta::parse(&text);
        assert_eq!(project_name(&text).as_deref(), Some("syncthing"));
        assert_eq!(meta.title.as_deref(), Some("Syncthing"));
        assert_eq!(meta.category.as_deref(), Some("Backup"));
        assert_eq!(meta.store_id, None);
        assert_eq!(meta.main.as_deref(), Some("syncthing"));
        assert_eq!(meta.index.as_deref(), Some("/"));
        assert_eq!(meta.scheme, None);
        assert_eq!(meta.port, Some(8384));
        assert_eq!(meta.architectures, ["amd64", "arm", "arm64"]);
        assert_eq!(meta.version, None);
        assert_eq!(meta.tips, None);
        let host = host_arch();
        let fits = meta.architectures.iter().any(|arch| arch == &host);
        assert_eq!(meta.unavailable_reason().is_none(), fits);
        assert_eq!(host, canon_arch(std::env::consts::ARCH).unwrap());
    }

    #[test]
    fn store_identity_scheme_and_tips_are_read() {
        let meta = Meta::parse(
            "name: exampleapp\nservices:\n  web:\n    image: example/app:1\nx-casaos:\n  id: Com.Example.MyApp\n  main: web\n  index: /admin\n  port_map: \"8443\"\n  scheme: HTTPS\n  title: Example\n  version: \"1.2.3\"\n  architectures:\n    - arm64\n    - aarch64\n  tips:\n    before_install:\n      en_US: Use a strong password.\n",
        );
        assert_eq!(meta.store_id.as_deref(), Some("com.example.myapp"));
        assert_eq!(meta.main.as_deref(), Some("web"));
        assert_eq!(meta.index.as_deref(), Some("/admin"));
        assert_eq!(meta.scheme.as_deref(), Some("https"));
        assert_eq!(meta.port, Some(8443));
        assert_eq!(meta.version.as_deref(), Some("1.2.3"));
        assert_eq!(meta.tips.as_deref(), Some("Use a strong password."));
        assert_eq!(meta.architectures, ["arm64"]);
        assert_eq!(
            meta.reason_for("amd64").as_deref(),
            Some("This machine is amd64, and this app only runs on arm64.")
        );
        assert_eq!(meta.reason_for("arm64"), None);
        let several = Meta {
            architectures: vec!["amd64".into(), "arm".into(), "arm64".into()],
            ..Meta::default()
        };
        assert_eq!(
            several.reason_for("s390x").as_deref(),
            Some("This machine is s390x, and this app only runs on amd64, arm, and arm64.")
        );
        assert_eq!(Meta::default().reason_for("amd64"), None);
    }

    #[test]
    fn an_unquoted_architecture_number_stays_in_the_list() {
        let meta =
            Meta::parse("x-casaos:\n  architectures:\n    - arm64\n    - 386\n    - {bad: true}\n");
        assert_eq!(meta.architectures, ["arm64", "386"]);
        let one = Meta::parse("x-casaos:\n  architectures: arm64\n");
        assert_eq!(one.architectures, ["arm64"]);
        assert!(Meta::parse("x-casaos:\n  architectures: []\n")
            .architectures
            .is_empty());
    }

    #[test]
    fn powerpc64_is_not_treated_as_little_endian() {
        assert_eq!(canon_arch("powerpc64").as_deref(), Some("powerpc64"));
        assert_eq!(canon_arch("powerpc64le").as_deref(), Some("ppc64le"));
        assert_eq!(canon_arch("ppc64le").as_deref(), Some("ppc64le"));
    }

    #[test]
    fn a_bad_open_field_does_not_drop_the_rest() {
        let meta = Meta::parse(
            "x-casaos:\n  title: Plain\n  tagline: 3\n  icon: 4\n  category: []\n  id: ../x\n  scheme: javascript\n  index: //evil.example\n  port_map: \"80\"\n  architectures: nope\n  tips: {}\n  main: \"has space\"\n",
        );
        assert_eq!(meta.title.as_deref(), Some("Plain"));
        assert_eq!(meta.tagline, None);
        assert_eq!(meta.icon, None);
        assert_eq!(meta.category, None);
        assert_eq!(meta.port, Some(80));
        assert_eq!(meta.store_id, None);
        assert_eq!(meta.scheme, None);
        assert_eq!(meta.index, None);
        assert_eq!(meta.main, None);
        // A bare string is one architecture, not a reason to drop the list.
        assert_eq!(meta.architectures, ["nope"]);
        assert_eq!(meta.tips, None);
    }

    #[test]
    fn an_installed_app_opens_with_its_scheme_and_index() {
        let stack = Stack {
            id: "exampleapp".into(),
            file: "/stacks/exampleapp/compose.yaml".into(),
            name: Some("exampleapp".into()),
            meta: Meta {
                title: Some("Example".into()),
                port: Some(8443),
                scheme: Some("https".into()),
                index: Some("/admin".into()),
                ..Meta::default()
            },
        };
        let apps = assemble(
            &[],
            &[stack],
            &HashMap::new(),
            &HashSet::new(),
            &HashSet::new(),
            display_name,
        );
        assert_eq!(
            (
                apps[0].scheme.as_str(),
                apps[0].port,
                apps[0].index.as_str()
            ),
            ("https", Some(8443), "/admin")
        );
        assert_eq!(
            hearth_proto::open_url(
                &apps[0].scheme,
                "box",
                apps[0].port.unwrap(),
                &apps[0].index
            ),
            "https://box:8443/admin"
        );
    }
}
