//! Turns Docker's containers into the apps the UI shows.
//!
//! An app is a Compose project with all its containers, or a container that
//! belongs to none. Apps whose compose file lives in Hearth's stacks folder
//! are "managed": Hearth can edit, update and remove them. The folder layout
//! is one directory per app holding a plain compose file, the same layout
//! Dockge uses, so the files work without Hearth.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use hearth_proto::{App, AppDetail, AppState, Container, ContainerDetail};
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
    pub port: Option<u16>,
}

impl Meta {
    pub fn parse(compose: &str) -> Meta {
        #[derive(Deserialize)]
        struct File {
            #[serde(rename = "x-casaos")]
            casaos: Option<Block>,
        }
        #[derive(Deserialize)]
        struct Block {
            title: Option<Text>,
            tagline: Option<Text>,
            description: Option<Text>,
            icon: Option<String>,
            category: Option<String>,
            port_map: Option<serde_yaml_ng::Value>,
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
                    Text::Localised(map) => ["en_us", "en_US", "en_GB", "custom"]
                        .iter()
                        .find_map(|key| map.get(*key).cloned())
                        .or_else(|| map.into_values().next()),
                }
                .map(|text| text.trim().to_owned())
                .filter(|text| !text.is_empty())
            }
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
            // Only web addresses: the value ends up in an <img src>.
            icon: block
                .icon
                .filter(|url| url.starts_with("https://") || url.starts_with("http://")),
            category: block.category.filter(|c| !c.trim().is_empty()),
            port: block.port_map.and_then(|value| match value {
                serde_yaml_ng::Value::Number(n) => n.as_u64().and_then(|n| u16::try_from(n).ok()),
                serde_yaml_ng::Value::String(s) => s.trim().parse().ok(),
                _ => None,
            }),
        }
    }
}

/// A folder in the stacks directory with a compose file in it.
#[derive(Clone, Debug, PartialEq)]
pub struct Stack {
    pub id: String,
    pub file: PathBuf,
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
            let meta = Meta::parse(&std::fs::read_to_string(&file).unwrap_or_default());
            Some(Stack { id, file, meta })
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

/// Builds the app list. Pure, so the grouping rules can be tested.
pub fn assemble(
    containers: &[Inspected],
    stacks: &[Stack],
    usage: &HashMap<String, Usage>,
    pins: &HashSet<String>,
    updatable: &HashSet<String>,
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
            App {
                name: meta.title.unwrap_or_else(|| display_name(&id)),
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
                update: images.iter().any(|image| updatable.contains(*image)),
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

/// "home-assistant" becomes "Home assistant"; other names keep their spelling.
pub fn display_name(raw: &str) -> String {
    let spaced = raw.replace(['-', '_'], " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "Unnamed".into(),
    }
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
        let apps = assemble(&containers, &[], &usage, &pins, &updatable);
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
        );
        assert_eq!(apps.len(), 1);
        assert_eq!(
            (apps[0].state, apps[0].managed, apps[0].port),
            (AppState::Stopped, true, Some(8096))
        );
        assert!(apps[0].containers.is_empty() && !apps[0].running());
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
}
