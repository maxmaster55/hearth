//! Where the store's apps come from: the bundled catalog, plus stores the
//! admin adds as an HTTPS zip URL or a folder on the server.
//!
//! A zip is what CasaOS registers as an app store (`POST /appstore` in
//! CasaOS-AppManagement): the official `store/main.zip`, or a GitHub archive
//! of a store repository. It is downloaded with `ureq`, unpacked in Rust,
//! and kept under `<data>/sources/<id>/`. Shelling out to `unzip` is how a
//! hostile store writes outside that folder, so every entry is checked to
//! stay inside it, and the download and the unpacked size are capped.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use hearth_proto::Source;
use rusqlite::params;

use crate::db::Db;
use crate::store::{self, Catalog};

/// Largest zip download.
const MAX_ZIP: u64 = 50 * 1024 * 1024;
/// Largest total size once unpacked, so a small zip cannot fill the disk.
const MAX_UNPACKED: u64 = 500 * 1024 * 1024;
/// Most entries in one zip, so empty files cannot use up the inodes.
const MAX_ENTRIES: usize = 50_000;
/// How many folders down from a store's root `Apps/` may sit. A GitHub
/// archive adds one; the official zip has none.
const ROOT_DEPTH: usize = 3;
/// The bundled catalog's name and id. Added stores start at 1.
const BUNDLED: &str = "Hearth";

/// A store the admin added. The bundled catalog is not a row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub id: i64,
    pub kind: Kind,
    pub location: String,
    pub etag: Option<String>,
    pub fetched_at: Option<u64>,
    pub error: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A folder on the server, read in place.
    Dir,
    /// An HTTPS zip, unpacked into the cache.
    Zip,
}

impl Kind {
    fn as_str(self) -> &'static str {
        match self {
            Kind::Dir => "dir",
            Kind::Zip => "zip",
        }
    }

    fn parse(text: &str) -> Option<Kind> {
        match text {
            "zip" => Some(Kind::Zip),
            "dir" => Some(Kind::Dir),
            _ => None,
        }
    }
}

/// Reads and writes the `sources` table.
pub trait Sources {
    fn sources(&self) -> Vec<Row>;
    fn add_source(&self, kind: Kind, location: &str) -> Option<i64>;
    fn remove_source(&self, id: i64);
    /// Records a refresh: the new etag and time on success, the reason on failure.
    fn source_fetched(&self, id: i64, result: Result<(Option<&str>, u64), &str>);
}

impl Sources for Db {
    fn sources(&self) -> Vec<Row> {
        self.run("read sources", |c| {
            let mut statement = c.prepare(
                "SELECT id, kind, url_or_path, etag, fetched_at, error FROM sources ORDER BY id",
            )?;
            let rows = statement.query_map([], |row| {
                let kind: String = row.get(1)?;
                Ok(Row {
                    id: row.get(0)?,
                    kind: Kind::parse(&kind).ok_or_else(|| {
                        rusqlite::Error::InvalidColumnType(1, kind, rusqlite::types::Type::Text)
                    })?,
                    location: row.get(2)?,
                    etag: row.get(3)?,
                    fetched_at: row.get(4)?,
                    error: row.get(5)?,
                })
            })?;
            rows.collect()
        })
        .unwrap_or_default()
    }

    fn add_source(&self, kind: Kind, location: &str) -> Option<i64> {
        self.run("add source", |c| {
            c.execute(
                "INSERT INTO sources (kind, url_or_path) VALUES (?1, ?2)",
                params![kind.as_str(), location],
            )?;
            Ok(c.last_insert_rowid())
        })
    }

    fn remove_source(&self, id: i64) {
        self.run("remove source", |c| {
            c.execute("DELETE FROM sources WHERE id = ?1", [id])
        });
    }

    fn source_fetched(&self, id: i64, result: Result<(Option<&str>, u64), &str>) {
        self.run("record source refresh", |c| match result {
            Ok((etag, time)) => c.execute(
                "UPDATE sources SET etag = ?2, fetched_at = ?3, error = NULL WHERE id = ?1",
                params![id, etag, time],
            ),
            Err(reason) => c.execute(
                "UPDATE sources SET error = ?2 WHERE id = ?1",
                params![id, reason],
            ),
        });
    }
}

/// What the admin typed, checked: an HTTPS URL is a zip, an absolute path
/// to an existing folder is a folder store. Anything else is refused.
pub fn parse_location(text: &str) -> Result<(Kind, String), String> {
    let text = text.trim();
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("https://") {
        // The location is shown to every open page, so it cannot carry a password.
        let authority = text[8..].split(['/', '?', '#']).next().unwrap_or("");
        if authority.contains('@') {
            return Err("Leave the user name and password out of a store URL.".into());
        }
        return Ok((Kind::Zip, text.to_owned()));
    }
    if lower.starts_with("http://") {
        return Err("A store URL must start with https://.".into());
    }
    let path = Path::new(text);
    if !path.is_absolute() {
        return Err(
            "Give an https:// URL of a store zip, or the full path of a folder on the server."
                .into(),
        );
    }
    let path = path
        .canonicalize()
        .map_err(|e| format!("Cannot open {text}: {e}"))?;
    if store_root(&path).is_none() {
        return Err(format!("{} has no Apps folder.", path.display()));
    }
    Ok((Kind::Dir, path.display().to_string()))
}

/// The folder a zip store's copies live in. Each download is unpacked
/// into its own numbered folder inside it, and the highest number is the one
/// in use, so a refresh never leaves a moment with no copy at all.
pub fn cache_dir(data: &Path, id: i64) -> PathBuf {
    data.join("sources").join(id.to_string())
}

/// The newest complete copy in a zip store's cache folder.
fn current_copy(cache: &Path) -> Option<PathBuf> {
    std::fs::read_dir(cache)
        .ok()?
        .flatten()
        .filter_map(|e| Some((e.file_name().to_str()?.parse::<u128>().ok()?, e.path())))
        .max_by_key(|(n, _)| *n)
        .map(|(_, path)| path)
}

/// The root of the store in `dir`: `dir` itself, or the first one found up
/// to [`ROOT_DEPTH`] folders below it, shallowest first and in name order.
/// This is CasaOS's `StoreRoot` walk, which is how a GitHub archive's top
/// folder is skipped.
///
/// A v2 build output (`store.json` beside `apps/`, see
/// [`store::is_v2`]) wins over a v1 `Apps/` anywhere in the tree: a store
/// repository that publishes both has the same apps in each, and listing
/// both would show every app twice.
pub fn store_root(dir: &Path) -> Option<PathBuf> {
    find_dir(dir, store::is_v2).or_else(|| find_dir(dir, |d| d.join("Apps").is_dir()))
}

/// The first folder, breadth first, that `wanted` accepts.
fn find_dir(dir: &Path, wanted: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let mut level = vec![dir.to_owned()];
    for depth in 0..=ROOT_DEPTH {
        let mut next = Vec::new();
        for dir in level {
            if wanted(&dir) {
                return Some(dir);
            }
            if depth == ROOT_DEPTH {
                continue;
            }
            let Ok(children) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut children: Vec<PathBuf> = children
                .flatten()
                .filter(|c| c.file_type().is_ok_and(|t| t.is_dir()))
                .filter(|c| !c.file_name().to_string_lossy().starts_with('.'))
                .map(|c| c.path())
                .collect();
            children.sort();
            next.extend(children);
        }
        level = next;
    }
    None
}

/// A short name for a store: the URL's host and last path part, or the
/// folder's name.
pub fn display_name(kind: Kind, location: &str) -> String {
    match kind {
        Kind::Zip => {
            let rest = location.split_once("://").map_or(location, |(_, r)| r);
            let host = rest.split('/').next().unwrap_or(rest);
            let file = rest.rsplit('/').next().unwrap_or("");
            if file.is_empty() || file == host {
                host.to_owned()
            } else {
                format!("{host} ({file})")
            }
        }
        Kind::Dir => Path::new(location)
            .file_name()
            .map_or_else(|| location.to_owned(), |n| n.to_string_lossy().into_owned()),
    }
}

/// Every store, the bundled catalog first and then the added ones in the
/// order they were added, each with a name no other store has and the
/// folder holding its `Apps/` (none for a zip not downloaded yet, or a
/// folder that is gone).
fn listed(db: &Db, bundled: &Path, data: &Path) -> Vec<(Source, Option<PathBuf>)> {
    let mut out = vec![(
        Source {
            id: 0,
            name: BUNDLED.into(),
            location: bundled.display().to_string(),
            builtin: true,
            ..Source::default()
        },
        Some(bundled.to_owned()),
    )];
    for row in db.sources() {
        let dir = match row.kind {
            Kind::Dir => Some(PathBuf::from(&row.location)),
            Kind::Zip => current_copy(&cache_dir(data, row.id)),
        };
        let root = dir.and_then(|dir| store_root(&dir));
        // A v2 store names itself; otherwise the URL or folder does.
        let named = root.as_deref().and_then(store::v2_store_id);
        let mut name = named.unwrap_or_else(|| display_name(row.kind, &row.location));
        // Two stores can look alike: two folders named `store`, or one named
        // after the bundled catalog. The id tells them apart.
        if out.iter().any(|(s, _)| s.name == name) {
            name = format!("{name} #{}", row.id);
        }
        out.push((
            Source {
                id: row.id,
                name,
                location: row.location,
                builtin: false,
                fetched_at: row.fetched_at,
                error: row.error.unwrap_or_default(),
                apps: 0,
            },
            root,
        ));
    }
    out
}

/// Every catalog the store lists, in order.
pub fn catalogs(db: &Db, bundled: &Path, data: &Path) -> Vec<Catalog> {
    listed(db, bundled, data)
        .into_iter()
        .filter_map(|(source, root)| {
            Some(Catalog {
                name: source.name,
                root: root?,
            })
        })
        .collect()
}

/// The sources as the page shows them. `count` is how many apps a store,
/// by name, is the first to offer.
pub fn describe(
    db: &Db,
    bundled: &Path,
    data: &Path,
    count: impl Fn(&str) -> usize,
) -> Vec<Source> {
    listed(db, bundled, data)
        .into_iter()
        .map(|(source, _)| Source {
            apps: count(&source.name),
            ..source
        })
        .collect()
}

/// Forgets a store's downloaded copies.
pub fn forget(data: &Path, id: i64) {
    let _ = std::fs::remove_dir_all(cache_dir(data, id));
}

/// Downloads every zip store and unpacks the ones that changed, saying what
/// it does through `say`. A store that fails keeps its previous copy and
/// records why; the others still refresh. The error lists the ones that failed.
pub fn refresh(db: &Db, data: &Path, say: &dyn Fn(String)) -> Result<(), String> {
    let mut failed = Vec::new();
    for row in db.sources().into_iter().filter(|r| r.kind == Kind::Zip) {
        let name = display_name(row.kind, &row.location);
        say(format!("Downloading {}", row.location));
        match refresh_one(db, &row, data) {
            Ok(Some(etag)) => {
                db.source_fetched(row.id, Ok((etag.as_deref(), crate::now())));
                say(format!("{name} is up to date"));
            }
            Ok(None) => {
                db.source_fetched(row.id, Ok((row.etag.as_deref(), crate::now())));
                say(format!("{name} has not changed"));
            }
            Err(reason) => {
                db.source_fetched(row.id, Err(&reason));
                say(format!("{name}: {reason}"));
                failed.push(name);
            }
        }
    }
    if failed.is_empty() {
        Ok(())
    } else {
        Err(format!("Could not refresh {}.", failed.join(", ")))
    }
}

/// A zip as served, with the etag to send next time.
struct Download {
    bytes: Vec<u8>,
    etag: Option<String>,
}

/// After a new copy was unpacked, the etag it came with (which may be
/// none). `None` when the server said nothing changed and the copy on disk
/// is complete.
fn refresh_one(db: &Db, row: &Row, data: &Path) -> Result<Option<Option<String>>, String> {
    let cache = cache_dir(data, row.id);
    // Without a copy on disk, an etag match would leave the store empty.
    let etag = row
        .etag
        .as_deref()
        .filter(|_| current_copy(&cache).is_some());
    let Some(download) = download(&row.location, etag)? else {
        return Ok(None);
    };
    // Removed while it was downloading: write nothing for it.
    if !db.sources().iter().any(|have| have.id == row.id) {
        return Err("it was removed".into());
    }
    install_zip(&download.bytes, &cache)?;
    Ok(Some(download.etag))
}

/// The zip at `url`, or `None` when it still matches `etag`.
fn download(url: &str, etag: Option<&str>) -> Result<Option<Download>, String> {
    let config = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(Duration::from_secs(120)))
        .http_status_as_error(false)
        .build();
    let agent: ureq::Agent = config.into();
    let mut request = agent.get(url);
    if let Some(etag) = etag {
        request = request.header("If-None-Match", etag);
    }
    let mut response = request
        .call()
        .map_err(|e| format!("download failed: {e}"))?;
    let status = response.status().as_u16();
    if status == 304 {
        return Ok(None);
    }
    if !(200..300).contains(&status) {
        return Err(format!("the server answered {status}"));
    }
    let etag = response
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_ZIP + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("download failed: {e}"))?;
    if bytes.len() as u64 > MAX_ZIP {
        return Err(format!(
            "the zip is larger than {} MB",
            MAX_ZIP / 1024 / 1024
        ));
    }
    Ok(Some(Download { bytes, etag }))
}

/// Unpacks `bytes` as a new numbered copy in `cache`, checks it holds a
/// store, and only then drops the older copies. A bad zip leaves the
/// previous copy as it was, and listing always finds one complete copy.
fn install_zip(bytes: &[u8], cache: &Path) -> Result<(), String> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let fresh = cache.join(format!(".unpacking-{stamp}"));
    let result = unpack(bytes, &fresh, MAX_UNPACKED).and_then(|()| {
        store_root(&fresh)
            .map(drop)
            .ok_or_else(|| "the zip has no Apps folder".to_owned())
    });
    if let Err(reason) = result {
        let _ = std::fs::remove_dir_all(&fresh);
        return Err(reason);
    }
    let done = cache.join(stamp.to_string());
    std::fs::rename(&fresh, &done).map_err(|e| {
        let _ = std::fs::remove_dir_all(&fresh);
        format!("cannot write {}: {e}", done.display())
    })?;
    for old in std::fs::read_dir(cache).into_iter().flatten().flatten() {
        if old.path() != done {
            let _ = std::fs::remove_dir_all(old.path());
        }
    }
    Ok(())
}

/// Writes every file of the zip under `dest`. An entry whose path would
/// leave `dest` (`../`, an absolute path) fails the whole zip, and so does a
/// symbolic link: a store has no reason to ship one.
fn unpack(bytes: &[u8], dest: &Path, limit: u64) -> Result<(), String> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
        .map_err(|e| format!("not a zip file: {e}"))?;
    if archive.len() > MAX_ENTRIES {
        return Err(format!("the zip has more than {MAX_ENTRIES} files"));
    }
    let mut written = 0u64;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|e| format!("cannot read the zip: {e}"))?;
        let name = entry.name().map(|n| n.into_owned()).unwrap_or_default();
        let Some(inside) = entry.enclosed_name() else {
            return Err(format!("the zip entry {name} points outside the store"));
        };
        if entry.is_symlink() {
            return Err(format!("the zip entry {name} is a link"));
        }
        let path = dest.join(inside);
        if entry.is_dir() {
            std::fs::create_dir_all(&path)
                .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
            continue;
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot write {}: {e}", parent.display()))?;
        }
        let mut file = std::fs::File::create(&path)
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
        // Counted as it is read, not from the header, which can lie.
        let room = limit - written;
        let copied = std::io::copy(&mut (&mut entry).take(room + 1), &mut file)
            .map_err(|e| format!("cannot unpack {name}: {e}"))?;
        written += copied;
        if written > limit {
            return Err(format!(
                "the zip unpacks to more than {} MB",
                limit / 1024 / 1024
            ));
        }
        file.flush()
            .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("hearth-sources-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn zip_of(files: &[(&str, &str)]) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for (name, text) in files {
            writer
                .start_file(
                    *name,
                    SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
                )
                .unwrap();
            writer.write_all(text.as_bytes()).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    const APP: &str = "name: demoapp\nservices:\n  web:\n    image: example/demo\n";

    #[test]
    fn a_github_archive_is_found_below_its_top_folder() {
        let dir = scratch("prefix");
        let bytes = zip_of(&[
            ("store-main/README.md", "hi"),
            ("store-main/Apps/Demo/docker-compose.yml", APP),
            (
                "store-main/recommend-list.json",
                "[{\"appid\": \"demoapp\"}]",
            ),
        ]);
        let dest = dir.join("1");
        install_zip(&bytes, &dest).unwrap();
        let copy = current_copy(&dest).unwrap();
        assert_eq!(store_root(&copy), Some(copy.join("store-main")));
        assert!(copy
            .join("store-main/Apps/Demo/docker-compose.yml")
            .is_file());
        // A newer copy replaces it, and the older one is gone.
        install_zip(&zip_of(&[("Apps/Demo/docker-compose.yml", APP)]), &dest).unwrap();
        let newer = current_copy(&dest).unwrap();
        assert_ne!(newer, copy);
        assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_store_with_both_layouts_is_read_as_v2_once() {
        let dir = scratch("both");
        let bytes = zip_of(&[
            ("repo-main/Apps/Demo/docker-compose.yml", APP),
            ("repo-main/dist/store.json", "{\"store_id\": \"both\"}"),
            ("repo-main/dist/apps/demoapp/docker-compose.yml", APP),
        ]);
        let dest = dir.join("1");
        install_zip(&bytes, &dest).unwrap();
        let copy = current_copy(&dest).unwrap();
        // The v2 `dist/` wins even though `Apps/` sits higher up.
        assert_eq!(store_root(&copy), Some(copy.join("repo-main/dist")));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_zip_that_escapes_is_refused_and_writes_nothing() {
        let dir = scratch("escape");
        let dest = dir.join("store");
        // An earlier good copy stays.
        install_zip(&zip_of(&[("Apps/Demo/docker-compose.yml", APP)]), &dest).unwrap();
        let bad = zip_of(&[
            ("Apps/Demo/docker-compose.yml", APP),
            ("../escaped.txt", "nope"),
        ]);
        let reason = install_zip(&bad, &dest).unwrap_err();
        assert!(reason.contains("outside"), "{reason}");
        assert!(!dir.join("escaped.txt").exists() && !dest.join("escaped.txt").exists());
        assert!(current_copy(&dest)
            .unwrap()
            .join("Apps/Demo/docker-compose.yml")
            .is_file());
        assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_zip_without_apps_is_not_a_store() {
        let dir = scratch("noapps");
        let reason = install_zip(&zip_of(&[("README.md", "hi")]), &dir.join("s")).unwrap_err();
        assert!(reason.contains("no Apps"), "{reason}");
        assert!(install_zip(b"not a zip", &dir.join("s"))
            .unwrap_err()
            .contains("not a zip"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unpacking_stops_at_the_size_cap() {
        let dir = scratch("cap");
        // Highly compressible, so the zip itself is small. A 2 MB cap
        // stands in for the real one, which is the same code.
        let limit = 2 * 1024 * 1024;
        let big = "0".repeat(limit / 2 + 1);
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for name in ["Apps/A/a.bin", "Apps/A/b.bin"] {
            writer.start_file(name, options).unwrap();
            writer.write_all(big.as_bytes()).unwrap();
        }
        let bytes = writer.finish().unwrap().into_inner();
        assert!(bytes.len() < limit / 10);
        let reason = unpack(&bytes, &dir.join("s"), limit as u64).unwrap_err();
        assert!(reason.contains("more than"), "{reason}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn locations_are_checked() {
        assert_eq!(
            parse_location(" https://example.com/store/main.zip ").unwrap(),
            (Kind::Zip, "https://example.com/store/main.zip".into())
        );
        assert!(parse_location("http://example.com/main.zip")
            .unwrap_err()
            .contains("https"));
        assert!(parse_location("store").is_err());
        assert!(parse_location("https://me:secret@example.com/main.zip")
            .unwrap_err()
            .contains("password"));
        let dir = scratch("folder");
        std::fs::create_dir_all(dir.join("Apps")).unwrap();
        assert_eq!(parse_location(dir.to_str().unwrap()).unwrap().0, Kind::Dir);
        assert!(parse_location("/nonexistent/hearth/store").is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stores_that_look_alike_get_different_names() {
        let db = Db::in_memory(crate::db::MIGRATIONS);
        let dir = scratch("alike");
        for sub in ["a/store", "b/store", "c/Hearth"] {
            std::fs::create_dir_all(dir.join(sub).join("Apps")).unwrap();
            db.add_source(Kind::Dir, dir.join(sub).to_str().unwrap())
                .unwrap();
        }
        let names: Vec<String> = describe(&db, &dir, &dir, |_| 0)
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(names, ["Hearth", "store", "store #2", "Hearth #3"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn names_are_short() {
        assert_eq!(
            display_name(
                Kind::Zip,
                "https://cdn.example.net/gh/x/y@gh-pages/store/main.zip"
            ),
            "cdn.example.net (main.zip)"
        );
        assert_eq!(display_name(Kind::Dir, "/srv/stores/bigbear"), "bigbear");
    }

    #[test]
    fn rows_round_trip() {
        let db = Db::in_memory(crate::db::MIGRATIONS);
        let id = db
            .add_source(Kind::Zip, "https://example.com/main.zip")
            .unwrap();
        db.source_fetched(id, Err("offline"));
        let row = &db.sources()[0];
        assert_eq!(
            (row.kind, row.error.as_deref()),
            (Kind::Zip, Some("offline"))
        );
        db.source_fetched(id, Ok((Some("\"abc\""), 42)));
        let row = &db.sources()[0];
        assert_eq!(
            (row.etag.as_deref(), row.fetched_at, row.error.as_deref()),
            (Some("\"abc\""), Some(42), None)
        );
        db.remove_source(id);
        assert!(db.sources().is_empty());
        // Ids are never reused, so an old cache folder cannot belong to a new store.
        assert!(db.add_source(Kind::Dir, "/srv/store").unwrap() > id);
    }
}
