//! The app catalog: a folder of compose files in the CasaOS app store
//! layout, `Apps/<Name>/docker-compose.yml`, each with an `x-casaos` block.
//! Hearth ships a small one and `--catalog` can point at any other.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use hearth_proto::StoreApp;

use crate::apps::{self, Meta};

/// The id an entry installs as when its compose file has no legal `name`:
/// the folder name in Compose-project form.
fn entry_id(folder: &str) -> Option<String> {
    let id: String = folder
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let id = id.trim_matches(|c| c == '-' || c == '_').to_owned();
    apps::valid_id(&id).then_some(id)
}

struct Entry {
    id: String,
    file: PathBuf,
    meta: Meta,
}

fn entries(catalog: &Path) -> Vec<Entry> {
    let Ok(folders) = std::fs::read_dir(catalog.join("Apps")) else {
        return Vec::new();
    };
    let mut folders: Vec<(String, PathBuf)> = folders
        .flatten()
        .filter_map(|folder| {
            let name = folder.file_name().into_string().ok()?;
            Some((name, folder.path()))
        })
        .collect();
    folders.sort_by(|a, b| a.0.cmp(&b.0));
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (folder, path) in folders {
        let Some(file) = apps::compose_file(&path) else {
            continue;
        };
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        // The compose project name is the install id. The folder is only
        // the fallback, which is what a file with no legal `name` still needs.
        let Some(id) = apps::project_name(&text).or_else(|| entry_id(&folder)) else {
            continue;
        };
        if !seen.insert(id.clone()) {
            continue;
        }
        out.push(Entry {
            id,
            file,
            meta: Meta::parse(&text),
        });
    }
    out
}

fn to_store_app(entry: Entry, installed: &[String]) -> StoreApp {
    let Entry { id, meta, .. } = entry;
    let unavailable = meta.unavailable_reason().unwrap_or_default();
    let scheme = meta.open_scheme().to_owned();
    let index = meta.open_index().to_owned();
    StoreApp {
        name: meta.title.unwrap_or_else(|| apps::display_name(&id)),
        tagline: meta.tagline.unwrap_or_default(),
        description: meta.description.unwrap_or_default(),
        category: meta
            .category
            .unwrap_or_else(|| apps::category(&id).to_owned()),
        icon: meta.icon,
        port: meta.port,
        scheme,
        index,
        // A list that leaves this machine out stays visible, and is not
        // marked installed.
        installed: unavailable.is_empty() && installed.contains(&id),
        store_id: meta.store_id,
        unavailable,
        tips: meta.tips.unwrap_or_default(),
        id,
    }
}

pub fn list(catalog: &Path, installed: &[String]) -> Vec<StoreApp> {
    let mut list: Vec<StoreApp> = entries(catalog)
        .into_iter()
        .map(|entry| to_store_app(entry, installed))
        .collect();
    list.sort_by_key(|a| a.name.to_lowercase());
    list
}

/// Why `id` cannot be installed on this machine.
pub fn unavailable(catalog: &Path, id: &str) -> Option<String> {
    let reason = entries(catalog)
        .into_iter()
        .find(|entry| entry.id == id)?
        .meta
        .unavailable_reason()?;
    Some(reason)
}

/// The compose text of one catalog entry.
pub fn compose(catalog: &Path, id: &str) -> Option<String> {
    let file = entries(catalog)
        .into_iter()
        .find(|entry| entry.id == id)?
        .file;
    std::fs::read_to_string(file).ok()
}

/// Checks that `text` is a compose file with at least one service, and
/// returns why not otherwise.
pub fn check_compose(text: &str) -> Result<(), String> {
    let value: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(text).map_err(|e| format!("This is not valid YAML: {e}"))?;
    match value.get("services").and_then(|s| s.as_mapping()) {
        Some(services) if !services.is_empty() => Ok(()),
        _ => Err("A compose file needs a `services:` section with at least one service.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_names_become_ids() {
        assert_eq!(entry_id("Jellyfin").as_deref(), Some("jellyfin"));
        assert_eq!(
            entry_id("Home Assistant").as_deref(),
            Some("home-assistant")
        );
        assert_eq!(entry_id("AdGuard.Home").as_deref(), Some("adguard-home"));
        assert_eq!(entry_id("..").as_deref(), None);
    }

    #[test]
    fn compose_text_is_checked() {
        assert!(check_compose("services:\n  web:\n    image: nginx\n").is_ok());
        assert!(check_compose("services: {}")
            .unwrap_err()
            .contains("services"));
        assert!(check_compose("image: nginx").is_err());
        assert!(check_compose("a: [b").unwrap_err().contains("YAML"));
    }

    #[test]
    fn the_bundled_catalog_is_well_formed() {
        let catalog = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../catalog");
        let list = list(&catalog, &["jellyfin".to_owned()]);
        assert!(list.len() >= 8, "only {} entries", list.len());
        for app in &list {
            let text = compose(&catalog, &app.id).unwrap();
            check_compose(&text).unwrap_or_else(|e| panic!("{}: {e}", app.id));
            // Bundled folder names and compose `name` values already match.
            assert_eq!(
                apps::project_name(&text).as_deref(),
                Some(app.id.as_str()),
                "{}",
                app.id
            );
            assert!(
                !app.tagline.is_empty() && app.port.is_some(),
                "{} lacks a tagline or port",
                app.id
            );
            assert_eq!(app.installed, app.id == "jellyfin");
            assert_eq!(app.store_id, None);
            assert_eq!(app.scheme, "http");
            assert!(app.index.is_empty(), "{}", app.id);
            assert!(app.unavailable.is_empty() && app.tips.is_empty());
        }
    }

    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn scratch(files: &[(&str, &str)]) -> Scratch {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "hearth-catalog-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        for (folder, text) in files {
            let path = dir.join("Apps").join(folder);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(path.join("docker-compose.yml"), text).unwrap();
        }
        Scratch(dir)
    }

    #[test]
    fn the_official_sample_installs_as_its_compose_name() {
        let sample = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.docker-compose.yaml"),
        )
        .unwrap();
        let dir = scratch(&[("NotTheName", &sample)]);
        let apps = list(dir.path(), &[]);
        assert_eq!(apps.len(), 1);
        let app = &apps[0];
        assert_eq!(app.id, "syncthing");
        assert_eq!(app.store_id, None);
        assert_eq!(app.name, "Syncthing");
        assert_eq!(app.port, Some(8384));
        assert_eq!(app.scheme, "http");
        assert_eq!(app.index, "/");
        assert!(app.tips.is_empty());
        assert_eq!(
            hearth_proto::open_url(&app.scheme, "box", app.port.unwrap(), &app.index),
            "http://box:8384/"
        );
        let text = compose(dir.path(), "syncthing").unwrap();
        assert!(text.contains("linuxserver/syncthing"));
        assert!(compose(dir.path(), "notthename").is_none());
    }

    #[test]
    fn an_illegal_compose_name_falls_back_to_the_folder() {
        let text = "name: Not Legal\nservices:\n  web:\n    image: example/app\nx-casaos:\n  title: Named\n  port_map: \"9\"\n";
        let dir = scratch(&[("My App", text)]);
        let apps = list(dir.path(), &[]);
        assert_eq!(apps[0].id, "my-app");
        assert_eq!(compose(dir.path(), "my-app").as_deref(), Some(text));
    }

    #[test]
    fn the_first_folder_keeps_a_repeated_compose_name() {
        let a = "name: jellyfin\nservices:\n  web:\n    image: example/a\nx-casaos:\n  title: From A\n  port_map: \"1\"\n";
        let b = "name: jellyfin\nservices:\n  web:\n    image: example/b\nx-casaos:\n  title: From B\n  port_map: \"2\"\n";
        let dir = scratch(&[("B", b), ("A", a)]);
        let apps = list(dir.path(), &[]);
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].name, "From A");
        assert_eq!(apps[0].port, Some(1));
    }

    #[test]
    fn another_architecture_stays_listed_and_is_not_installed() {
        let host = apps::host_arch();
        let other = if host == "amd64" { "arm64" } else { "amd64" };
        let text = format!(
            "name: otherarch\nservices:\n  web:\n    image: example/other\nx-casaos:\n  id: com.example.other\n  title: Other\n  tagline: Wrong machine.\n  port_map: \"9\"\n  architectures:\n    - {other}\n"
        );
        let dir = scratch(&[("Elsewhere", &text)]);
        let apps = list(dir.path(), &["otherarch".to_owned()]);
        assert_eq!(apps.len(), 1);
        let app = &apps[0];
        assert!(!app.installed);
        assert_eq!(app.store_id.as_deref(), Some("com.example.other"));
        assert!(app.unavailable.contains(host), "{}", app.unavailable);
        assert!(app.unavailable.contains(other), "{}", app.unavailable);
        assert_eq!(
            unavailable(dir.path(), "otherarch").as_deref(),
            Some(app.unavailable.as_str())
        );
    }
}
