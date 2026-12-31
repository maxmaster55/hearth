//! The app catalog: folders of compose files in the CasaOS app store
//! layout, `Apps/<Name>/docker-compose.yml`, each with an `x-casaos` block.
//! Hearth ships a small one (`--catalog`); `sources.rs` adds more, and the
//! store lists all of them as one.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use hearth_proto::StoreApp;

use crate::apps::{self, Meta};
use crate::engine;

/// The id an entry installs as when its compose file has no legal `name`:
/// the folder name in Compose-project form.
pub fn entry_id(folder: &str) -> Option<String> {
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

/// One store on disk: a directory holding `Apps/`, and the name it is
/// shown under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Catalog {
    pub name: String,
    pub root: PathBuf,
}

/// One catalog app. `id` is the compose `name` when that is a legal install
/// id, otherwise the folder id.
#[derive(Clone)]
pub struct Entry {
    pub id: String,
    /// Every catalog that offers this id, the one installs use first.
    pub sources: Vec<String>,
    /// Listed in its first catalog's `recommend-list.json`.
    pub recommended: bool,
    /// The folder id when an older Hearth would have installed under it
    /// and that name differs from `id`.
    pub legacy_id: Option<String>,
    pub meta: Meta,
    pub text: String,
}

/// Every app in every catalog. The same install id in a later catalog adds
/// that catalog's name to the first row instead of a second row.
fn entries(catalogs: &[Catalog]) -> Vec<Entry> {
    let mut out: Vec<Entry> = Vec::new();
    for catalog in catalogs {
        for entry in catalog_entries(catalog) {
            match out.iter_mut().find(|have| have.id == entry.id) {
                Some(have) => have.sources.push(catalog.name.clone()),
                None => out.push(entry),
            }
        }
    }
    out
}

/// The app ids `recommend-list.json` names: `[{"appid": "..."}]`. The ids
/// are compared without case with the install id and the folder id.
fn recommended(root: &Path) -> HashSet<String> {
    #[derive(serde::Deserialize)]
    struct Pick {
        appid: String,
    }
    std::fs::read_to_string(root.join("recommend-list.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Vec<Pick>>(&text).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|pick| pick.appid.to_lowercase())
        .collect()
}

/// The category names `category-list.json` spells:
/// `[{"name": "Media", ...}]`. A file's own category is shown in that
/// spelling when the two differ only by case.
fn category_names(root: &Path) -> Vec<String> {
    #[derive(serde::Deserialize)]
    struct Category {
        name: String,
    }
    std::fs::read_to_string(root.join("category-list.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Vec<Category>>(&text).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|category| category.name)
        .collect()
}

/// A CasaOS v2 store build (`docs/specs/build-output.md` in
/// IceWhaleTech/CasaOS-AppStore): `store.json` beside `apps/<id>/`, where
/// each app has its `docker-compose.yml` and a `meta.json`.
pub fn is_v2(root: &Path) -> bool {
    root.join("store.json").is_file() && root.join("apps").is_dir()
}

/// The `store_id` a v2 store's `store.json` gives itself.
pub fn v2_store_id(root: &Path) -> Option<String> {
    if !is_v2(root) {
        return None;
    }
    let text = std::fs::read_to_string(root.join("store.json")).ok()?;
    let json: serde_json::Value = serde_json::from_str(&text).ok()?;
    // The same rule as an app's `x-casaos` id: short, lowercase, no
    // markup or control characters to show as a store's name.
    json["store_id"]
        .as_str()
        .and_then(crate::apps::clean_store_id)
}

/// The compose text with a v2 `meta.json` folded into its `x-casaos` block,
/// for reading only. The v2 build moves the descriptive fields (tagline,
/// description, category, architectures, version, tips and so on) out of
/// the compose file into `meta.json`; a field the compose file still has
/// wins. What gets installed is the store's file, never this.
fn with_meta(compose: &str, meta: &Path) -> String {
    let Ok(text) = std::fs::read_to_string(meta) else {
        return compose.to_owned();
    };
    let parsed = serde_json::from_str::<serde_json::Value>(text.trim_start_matches('\u{feff}'))
        .map_err(|e| e.to_string())
        .and_then(|json| serde_yaml_ng::to_value(json).map_err(|e| e.to_string()));
    let fields = match parsed {
        Ok(serde_yaml_ng::Value::Mapping(fields)) => fields,
        Ok(_) => {
            eprintln!(
                "hearthd: {} is not a JSON object; ignoring it.",
                meta.display()
            );
            return compose.to_owned();
        }
        Err(e) => {
            eprintln!(
                "hearthd: {} is not valid JSON ({e}); ignoring it.",
                meta.display()
            );
            return compose.to_owned();
        }
    };
    let Ok(mut doc) = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(compose) else {
        return compose.to_owned();
    };
    let Some(root) = doc.as_mapping_mut() else {
        return compose.to_owned();
    };
    let block = root
        .entry("x-casaos".into())
        .or_insert(serde_yaml_ng::Value::Null);
    // `x-casaos:` with nothing after it is null, not a mapping.
    if block.is_null() {
        *block = serde_yaml_ng::Value::Mapping(Default::default());
    }
    if let Some(block) = block.as_mapping_mut() {
        for (key, value) in fields {
            block.entry(key).or_insert(value);
        }
    }
    serde_yaml_ng::to_string(&doc).unwrap_or_else(|_| compose.to_owned())
}

/// The compose `name` and the details of an app's file, beside a hash of
/// what they were read from.
type Known = (u64, Option<String>, Meta);
/// Every page of the store needs every file, and parsing them is nearly all
/// of that work, so each is parsed again only once it has changed.
static KNOWN: LazyLock<Mutex<HashMap<PathBuf, Known>>> = LazyLock::new(Mutex::default);
/// More files than all stores have together; past it, start afresh.
const KNOWN_MAX: usize = 20_000;

/// What `text`, the compose file at `file`, and a v2 store's `meta.json`
/// beside it say.
fn parsed(file: &Path, text: &str, meta: Option<&Path>) -> (Option<String>, Meta) {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    meta.map(|meta| std::fs::read(meta).unwrap_or_default()).hash(&mut hasher);
    let hash = hasher.finish();
    if let Some((of, name, meta)) = KNOWN.lock().unwrap().get(file) {
        if *of == hash {
            return (name.clone(), meta.clone());
        }
    }
    let name = apps::project_name(text);
    let meta = match meta {
        Some(meta) => Meta::parse(&with_meta(text, meta)),
        None => Meta::parse(text),
    };
    let mut known = KNOWN.lock().unwrap();
    if known.len() >= KNOWN_MAX {
        known.clear();
    }
    known.insert(file.to_owned(), (hash, name.clone(), meta.clone()));
    (name, meta)
}

/// Forgets the files of stores that were replaced by a newer copy or removed.
pub fn forget_gone() {
    KNOWN.lock().unwrap().retain(|file, _| file.exists());
}

fn catalog_entries(catalog: &Catalog) -> Vec<Entry> {
    let v2 = is_v2(&catalog.root);
    let apps_dir = catalog.root.join(if v2 { "apps" } else { "Apps" });
    let Ok(folders) = std::fs::read_dir(apps_dir) else {
        return Vec::new();
    };
    let picks = recommended(&catalog.root);
    let categories = category_names(&catalog.root);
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
        let folder_id = entry_id(&folder);
        let about = path.join("meta.json");
        let (name, mut meta) = parsed(&file, &text, v2.then_some(&about));
        let Some(id) = name.or(folder_id.clone()) else {
            continue;
        };
        if !seen.insert(id.clone()) {
            continue;
        }
        let recommended = picks.contains(&id)
            || folder_id
                .as_ref()
                .is_some_and(|folder| picks.contains(folder));
        // Only a v1 folder name was ever an install id in an older Hearth.
        let legacy_id = folder_id.filter(|folder| !v2 && folder != &id);
        if let Some(category) = &meta.category {
            if let Some(known) = categories.iter().find(|c| c.eq_ignore_ascii_case(category)) {
                meta.category = Some(known.clone());
            }
        }
        out.push(Entry {
            id,
            sources: vec![catalog.name.clone()],
            recommended,
            legacy_id,
            meta,
            text,
        });
    }
    out
}

/// Whether `stack` is this catalog app. The install-id folder is this app
/// even when its `name:` was edited, so the store does not offer a second
/// copy. An older folder counts only when the file's compose name is the new
/// id: a different app that reused the folder is not this one.
pub(crate) fn stack_is_app(entry: &Entry, stack: &apps::Stack) -> bool {
    if stack.id == entry.id {
        return true;
    }
    entry.legacy_id.as_deref() == Some(stack.id.as_str())
        && stack.name.as_deref() == Some(entry.id.as_str())
}

/// The catalog app this stack is. An older folder whose compose name is a
/// catalog id is that app, which wins when the folder is also some other
/// app's install id. Otherwise the folder is the install id.
fn matched_entry<'a>(all: &'a [Entry], stack: &apps::Stack) -> Option<&'a Entry> {
    if let Some(found) = all.iter().find(|entry| {
        entry.legacy_id.as_deref() == Some(stack.id.as_str()) && stack_is_app(entry, stack)
    }) {
        return Some(found);
    }
    all.iter().find(|entry| stack_is_app(entry, stack))
}

/// The installed stack this row belongs to. The install-id folder wins when
/// both it and the older folder are present.
fn installed_stack<'a>(
    entry: &Entry,
    installed: &'a [apps::Stack],
    all: &[Entry],
) -> Option<&'a apps::Stack> {
    let mut legacy = None;
    for stack in installed {
        if matched_entry(all, stack).map(|found| found.id.as_str()) != Some(entry.id.as_str()) {
            continue;
        }
        if stack.id == entry.id {
            return Some(stack);
        }
        if legacy.is_none() {
            legacy = Some(stack);
        }
    }
    legacy
}

/// The id the store row is shown under. An older install keeps its folder
/// name, so the row points at that stack. That folder is used only when no
/// other row already has it as an install id, so the list never shows two
/// rows with the same id.
fn published_id(entry: &Entry, stack: Option<&apps::Stack>, exact: &HashSet<String>) -> String {
    let Some(stack) = stack else {
        return entry.id.clone();
    };
    if entry.legacy_id.as_deref() != Some(stack.id.as_str()) || exact.contains(&stack.id) {
        return entry.id.clone();
    }
    stack.id.clone()
}

fn to_store_app(
    entry: &Entry,
    id: String,
    installed_here: bool,
    engines: engine::State,
) -> StoreApp {
    let Entry {
        meta,
        text,
        sources,
        recommended,
        ..
    } = entry.clone();
    // Which engine would run it. An app already installed stays where it is.
    let (engine_note, refused) = match engines.place(&text) {
        Ok(placement) => (placement.note.unwrap_or_default(), None),
        Err(reason) => (String::new(), Some(reason)),
    };
    let unavailable = meta
        .unavailable_reason()
        .or(refused.filter(|_| !installed_here))
        .unwrap_or_default();
    let engine_note = if installed_here {
        String::new()
    } else {
        engine_note
    };
    let scheme = meta.scheme_or_http();
    let index = meta.index.clone().unwrap_or_default();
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
        installed: installed_here,
        store_id: meta.store_id,
        unavailable,
        tips: meta.tips.unwrap_or_default(),
        engine_note,
        sources,
        recommended,
        id,
    }
}

/// The catalog app an installed stack belongs to. Same rule as
/// [`stack_is_app`], and an older folder whose compose name is a catalog id
/// wins over a different app that merely shares that folder name. The update
/// check and `take_store_file` both use this, so a stack installed under an
/// old folder is not given another app's compose file.
pub fn entry_for_stack(catalogs: &[Catalog], stack: &apps::Stack) -> Option<Entry> {
    let all = entries(catalogs);
    matched_entry(&all, stack).cloned()
}

/// Every installed stack's store compose text, keyed by the stack folder.
/// The value is [`entry_for_stack`]'s file, so a folder id that is also some
/// other app's install id still maps to the app the stack actually is.
pub fn files(
    catalogs: &[Catalog],
    stacks: &[apps::Stack],
) -> std::collections::HashMap<String, String> {
    let all = entries(catalogs);
    let mut out = std::collections::HashMap::new();
    for stack in stacks {
        if let Some(entry) = matched_entry(&all, stack) {
            out.insert(stack.id.clone(), entry.text.clone());
        }
    }
    out
}

/// The catalog app `id` names. An install id matches before any older folder
/// id, and the folder is used only when nothing's install id is `id`. A v1
/// folder called `beta` therefore cannot hide the app whose compose name is
/// `beta`.
pub fn entry(catalogs: &[Catalog], id: &str) -> Option<Entry> {
    let mut all = entries(catalogs);
    let index = all.iter().position(|entry| entry.id == id).or_else(|| {
        all.iter()
            .position(|entry| entry.legacy_id.as_deref() == Some(id))
    })?;
    Some(all.swap_remove(index))
}

/// Every catalog app as the store lists it, beside the entry it is made from.
fn rows(
    catalogs: &[Catalog],
    installed: &[apps::Stack],
    engines: engine::State,
) -> Vec<(StoreApp, Entry)> {
    let all = entries(catalogs);
    let exact: HashSet<String> = all.iter().map(|entry| entry.id.clone()).collect();
    let rows: Vec<(String, bool)> = all
        .iter()
        .map(|entry| {
            let stack = installed_stack(entry, installed, &all);
            let id = published_id(entry, stack, &exact);
            let installed_here = stack.is_some_and(|stack| stack.id == id);
            (id, installed_here)
        })
        .collect();
    all.into_iter()
        .zip(rows)
        .map(|(entry, (id, installed_here))| {
            (to_store_app(&entry, id, installed_here, engines), entry)
        })
        .collect()
}

pub fn list(
    catalogs: &[Catalog],
    installed: &[apps::Stack],
    engines: engine::State,
) -> Vec<StoreApp> {
    let rows = rows(catalogs, installed, engines);
    let mut list: Vec<StoreApp> = rows.into_iter().map(|(app, _)| app).collect();
    list.sort_by_key(|a| a.name.to_lowercase());
    list
}

/// The one app the store lists as `id`, and its entry.
pub fn offer(
    catalogs: &[Catalog],
    installed: &[apps::Stack],
    engines: engine::State,
    id: &str,
) -> Option<(StoreApp, Entry)> {
    let rows = rows(catalogs, installed, engines);
    rows.into_iter().find(|(app, _)| app.id == id)
}

/// What the stores call their apps, by [`apps::squashed`] id.
pub fn titles(catalogs: &[Catalog]) -> HashMap<String, String> {
    let mut titles = HashMap::new();
    for entry in entries(catalogs) {
        let Some(title) = entry.meta.title else { continue };
        for id in [Some(entry.id), entry.legacy_id].into_iter().flatten() {
            titles.entry(apps::squashed(&id)).or_insert_with(|| title.clone());
        }
    }
    titles
}

/// The compose text of one catalog entry.
pub fn compose(catalogs: &[Catalog], id: &str) -> Option<String> {
    entry(catalogs, id).map(|found| found.text)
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

    fn stack(id: &str, name: Option<&str>) -> apps::Stack {
        apps::Stack {
            id: id.to_owned(),
            file: PathBuf::new(),
            name: name.map(str::to_owned),
            meta: Meta::default(),
        }
    }

    /// One catalog, under a fixed name.
    fn one(root: &Path) -> Vec<Catalog> {
        vec![Catalog {
            name: "Test".into(),
            root: root.to_owned(),
        }]
    }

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
    fn a_store_names_an_app_however_its_id_is_written() {
        let bundled = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../catalog");
        let titles = titles(&one(&bundled));
        for (id, title) in [("pihole", "Pi-hole"), ("home-assistant", "Home Assistant"), ("qBittorrent", "qBittorrent")] {
            assert_eq!(titles.get(&apps::squashed(id)).map(String::as_str), Some(title), "{id}");
        }
        assert!(!titles.contains_key("pihole2"));
    }

    #[test]
    fn the_bundled_catalog_is_well_formed() {
        let catalog = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../catalog");
        let list = list(
            &one(&catalog),
            &[stack("jellyfin", None)],
            engine::State::default(),
        );
        assert!(list.len() >= 8, "only {} entries", list.len());
        for app in &list {
            let text = compose(&one(&catalog), &app.id).unwrap();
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
        let apps = list(&one(dir.path()), &[], engine::State::default());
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
        let text = compose(&one(dir.path()), "syncthing").unwrap();
        assert!(text.contains("linuxserver/syncthing"));
        let legacy = entry(&one(dir.path()), "notthename").unwrap();
        assert_eq!(legacy.id, "syncthing");
        assert_eq!(legacy.legacy_id.as_deref(), Some("notthename"));
    }

    #[test]
    fn a_v2_store_reads_meta_json_and_installs_its_compose_unchanged() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/v2-store");
        assert!(is_v2(&root));
        assert_eq!(v2_store_id(&root).as_deref(), Some("example-apps"));
        let apps = list(&one(&root), &[], engine::State::default());
        assert_eq!(apps.len(), 1);
        let app = &apps[0];
        assert_eq!(app.id, "demoapp");
        assert_eq!(app.name, "Demo App");
        assert_eq!(app.store_id.as_deref(), Some("com.example.demoapp"));
        // From meta.json.
        assert_eq!(app.tagline, "A small app to show a v2 store.");
        assert_eq!(app.category, "Developer");
        assert_eq!(app.tips, "Change the password after the first login.");
        // The compose file's own field wins over meta.json.
        assert_eq!(app.port, Some(8080));
        let file = root.join("apps/com.example.demoapp/docker-compose.yml");
        assert_eq!(
            compose(&one(&root), "demoapp"),
            std::fs::read_to_string(file).ok()
        );
    }

    #[test]
    fn meta_json_fills_an_empty_block_and_a_bad_one_is_skipped() {
        let dir = scratch(&[]);
        let root = dir.path();
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(
            root.join("store.json"),
            "{\"store_id\": \"Bad\\nName <b>\"}",
        )
        .unwrap();
        for (app, meta) in [("one", "{\"tagline\": \"Filled\"}"), ("two", "not json")] {
            let folder = root.join("apps").join(app);
            std::fs::create_dir_all(&folder).unwrap();
            let compose =
                format!("name: {app}\nservices:\n  web:\n    image: example/{app}\nx-casaos:\n");
            std::fs::write(folder.join("docker-compose.yml"), compose).unwrap();
            std::fs::write(folder.join("meta.json"), meta).unwrap();
        }
        // A store_id that is not a clean id is not used as a name.
        assert_eq!(v2_store_id(root), None);
        let apps = list(&one(root), &[], engine::State::default());
        let by_id = |id: &str| apps.iter().find(|a| a.id == id).unwrap();
        assert_eq!(by_id("one").tagline, "Filled");
        assert_eq!(by_id("two").tagline, "");
    }

    #[test]
    fn an_older_folder_install_is_the_same_app() {
        let text = "name: syncthing\nservices:\n  web:\n    image: example/s\nx-casaos:\n  title: Syncthing\n  port_map: \"1\"\n";
        let dir = scratch(&[("NotTheName", text)]);
        let fresh = list(&one(dir.path()), &[], engine::State::default());
        assert_eq!(fresh[0].id, "syncthing");
        assert!(!fresh[0].installed);
        let kept = list(
            &one(dir.path()),
            &[stack("notthename", Some("syncthing"))],
            engine::State::default(),
        );
        assert_eq!(kept[0].id, "notthename");
        assert!(kept[0].installed);
        assert_eq!(kept[0].name, "Syncthing");
        // The folder name alone is not enough: a different compose name is
        // a different app, and so is a file that does not name one.
        let unrelated = list(
            &one(dir.path()),
            &[stack("notthename", Some("other"))],
            engine::State::default(),
        );
        assert_eq!(unrelated[0].id, "syncthing");
        assert!(!unrelated[0].installed);
        let nameless = list(
            &one(dir.path()),
            &[stack("notthename", None)],
            engine::State::default(),
        );
        assert_eq!(nameless[0].id, "syncthing");
        assert!(!nameless[0].installed);
    }

    #[test]
    fn an_older_folder_does_not_hide_another_apps_install_id() {
        // Folder Beta sorts first and its old id is `beta`, which is also
        // folder Zed's compose name. Looking up `beta` has to return Zed.
        let alpha = "name: alpha-new\nservices:\n  web:\n    image: example/alpha\nx-casaos:\n  title: Alpha\n  port_map: \"1\"\n";
        let beta = "name: beta\nservices:\n  web:\n    image: example/beta\nx-casaos:\n  title: Beta\n  port_map: \"2\"\n";
        let dir = scratch(&[("Beta", alpha), ("Zed", beta)]);
        let catalogs = one(dir.path());
        let found = entry(&catalogs, "beta").unwrap();
        assert_eq!(found.id, "beta");
        assert_eq!(found.legacy_id.as_deref(), Some("zed"));
        assert_eq!(found.meta.title.as_deref(), Some("Beta"));
        assert!(found.text.contains("example/beta"));
        let by_folder = entry(&catalogs, "zed").unwrap();
        assert_eq!(by_folder.id, "beta");
        let alpha_app = entry(&catalogs, "alpha-new").unwrap();
        assert_eq!(alpha_app.legacy_id.as_deref(), Some("beta"));

        // The update check and take_store_file key the store file by the
        // stack, not by the folder string. Alpha lives in folder `beta`, so
        // that stack is Alpha's file and never Beta's.
        let alpha_stack = stack("beta", Some("alpha-new"));
        let for_alpha = entry_for_stack(&catalogs, &alpha_stack).unwrap();
        assert_eq!(for_alpha.id, "alpha-new");
        assert!(for_alpha.text.contains("example/alpha"));
        assert!(!for_alpha.text.contains("example/beta"));
        let by_stack = files(&catalogs, &[alpha_stack]);
        assert!(by_stack["beta"].contains("example/alpha"));
        assert!(!by_stack["beta"].contains("example/beta"));
        let beta_stack = stack("zed", Some("beta"));
        let for_beta = entry_for_stack(&catalogs, &beta_stack).unwrap();
        assert_eq!(for_beta.id, "beta");
        assert!(for_beta.text.contains("example/beta"));
        let beta_files = files(&catalogs, &[beta_stack]);
        assert!(beta_files["zed"].contains("example/beta"));

        let fresh = list(&catalogs, &[], engine::State::default());
        assert_unique_ids(&fresh);
        assert_eq!(fresh.len(), 2);

        let installed = list(
            &catalogs,
            &[stack("beta", Some("beta"))],
            engine::State::default(),
        );
        assert_unique_ids(&installed);
        assert_eq!(installed.len(), 2);
        let beta_row = installed.iter().find(|app| app.id == "beta").unwrap();
        assert!(beta_row.installed);
        assert_eq!(beta_row.name, "Beta");
        let alpha_row = installed.iter().find(|app| app.id == "alpha-new").unwrap();
        assert!(!alpha_row.installed);

        // The folder `beta` is Alpha's old install. Beta's install id is the
        // same string, so Alpha cannot take that row; Beta is not installed
        // either, because the file's compose name is alpha-new.
        let collided = list(
            &catalogs,
            &[stack("beta", Some("alpha-new"))],
            engine::State::default(),
        );
        assert_unique_ids(&collided);
        assert_eq!(collided.len(), 2);
        assert!(collided.iter().all(|app| !app.installed));
        let mut ids: Vec<&str> = collided.iter().map(|app| app.id.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["alpha-new", "beta"]);
    }

    #[test]
    fn an_edited_name_in_the_install_folder_stays_that_app() {
        let text = "name: jellyfin\nservices:\n  web:\n    image: example/j\nx-casaos:\n  title: Jellyfin\n  port_map: \"1\"\n";
        let dir = scratch(&[("jellyfin", text)]);
        let kept = stack("jellyfin", Some("renamed"));
        let apps = list(
            &one(dir.path()),
            std::slice::from_ref(&kept),
            engine::State::default(),
        );
        assert_eq!(apps[0].id, "jellyfin");
        assert!(apps[0].installed);
        let found = entry_for_stack(&one(dir.path()), &kept).unwrap();
        assert_eq!(found.id, "jellyfin");
        assert!(found.text.contains("example/j"));
    }

    fn assert_unique_ids(apps: &[hearth_proto::StoreApp]) {
        let mut ids: Vec<&str> = apps.iter().map(|app| app.id.as_str()).collect();
        let count = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), count, "{ids:?}");
    }

    #[test]
    fn an_illegal_compose_name_falls_back_to_the_folder() {
        let text = "name: Not Legal\nservices:\n  web:\n    image: example/app\nx-casaos:\n  title: Named\n  port_map: \"9\"\n";
        let dir = scratch(&[("My App", text)]);
        let apps = list(&one(dir.path()), &[], engine::State::default());
        assert_eq!(apps[0].id, "my-app");
        assert_eq!(compose(&one(dir.path()), "my-app").as_deref(), Some(text));
    }

    #[test]
    fn the_first_folder_keeps_a_repeated_compose_name() {
        let a = "name: jellyfin\nservices:\n  web:\n    image: example/a\nx-casaos:\n  title: From A\n  port_map: \"1\"\n";
        let b = "name: jellyfin\nservices:\n  web:\n    image: example/b\nx-casaos:\n  title: From B\n  port_map: \"2\"\n";
        let dir = scratch(&[("B", b), ("A", a)]);
        let apps = list(&one(dir.path()), &[], engine::State::default());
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
        let hidden = list(&one(dir.path()), &[], engine::State::default());
        assert_eq!(hidden.len(), 1);
        assert!(!hidden[0].installed);
        let apps = list(
            &one(dir.path()),
            &[stack("otherarch", None)],
            engine::State::default(),
        );
        assert_eq!(apps.len(), 1);
        let app = &apps[0];
        assert!(app.installed);
        assert_eq!(app.store_id.as_deref(), Some("com.example.other"));
        assert!(
            app.unavailable.contains(host.as_str()),
            "{}",
            app.unavailable
        );
        assert!(app.unavailable.contains(other), "{}", app.unavailable);
        assert_eq!(app.unavailable, hidden[0].unavailable);
        assert_eq!(
            entry(&one(dir.path()), "otherarch")
                .unwrap()
                .meta
                .unavailable_reason()
                .as_deref(),
            Some(app.unavailable.as_str())
        );
    }
}
