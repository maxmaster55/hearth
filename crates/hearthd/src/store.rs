//! The app catalog: a folder of compose files in the CasaOS app store
//! layout, `Apps/<Name>/docker-compose.yml`, each with an `x-casaos` block.
//! Hearth ships a small one and `--catalog` can point at any other.

use std::path::{Path, PathBuf};

use hearth_proto::StoreApp;

use crate::apps::{self, Meta};

/// The id an entry installs as: its folder name in Compose-project form.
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

fn entries(catalog: &Path) -> Vec<(String, PathBuf)> {
    let Ok(folders) = std::fs::read_dir(catalog.join("Apps")) else {
        return Vec::new();
    };
    folders
        .flatten()
        .filter_map(|folder| {
            let id = entry_id(folder.file_name().to_str()?)?;
            Some((id, apps::compose_file(&folder.path())?))
        })
        .collect()
}

pub fn list(catalog: &Path, installed: &[String]) -> Vec<StoreApp> {
    let mut list: Vec<StoreApp> = entries(catalog)
        .into_iter()
        .map(|(id, file)| {
            let meta = Meta::parse(&std::fs::read_to_string(&file).unwrap_or_default());
            StoreApp {
                name: meta.title.unwrap_or_else(|| apps::display_name(&id)),
                tagline: meta.tagline.unwrap_or_default(),
                description: meta.description.unwrap_or_default(),
                category: meta
                    .category
                    .unwrap_or_else(|| apps::category(&id).to_owned()),
                icon: meta.icon,
                port: meta.port,
                installed: installed.contains(&id),
                id,
            }
        })
        .collect();
    list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    list
}

/// The compose text of one catalog entry.
pub fn compose(catalog: &Path, id: &str) -> Option<String> {
    let (_, file) = entries(catalog)
        .into_iter()
        .find(|(entry, _)| entry == id)?;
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
            assert!(
                !app.tagline.is_empty() && app.port.is_some(),
                "{} lacks a tagline or port",
                app.id
            );
            assert_eq!(app.installed, app.id == "jellyfin");
        }
    }
}
