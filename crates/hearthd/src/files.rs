//! The file browser's HTTP side. It is off unless `--files DIR` is given,
//! and every path is confined to that folder. What is done to the files
//! themselves lives in `fileops`; this module checks paths and answers.
//!
//! Share links (`/s/<token>`) are the one way in without a login: the
//! token is 32 random bytes, only its hash is stored, and the shared path
//! is resolved again on every request.

use std::io::{Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use axum::body::Body;
use axum::extract::{Form, Query, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE, REFERRER_POLICY,
    X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::StreamExt;
use hearth_kit::auth::{hash_token, new_token};
use hearth_kit::now;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::io::ReaderStream;

use crate::db::Store;
use crate::{fileops, Shared};

/// The largest file the text editor opens or saves.
const MAX_TEXT: u64 = 1024 * 1024;
/// How long a share link lives unless asked otherwise, and at most, in days.
const SHARE_DAYS: u64 = 1;
const MAX_SHARE_DAYS: u64 = 7;

fn fail(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

/// Which root a request is in: the shared folder, or a cloud drive
/// (`?place=cloud/<name>`).
#[derive(Default, Deserialize)]
pub struct Place {
    #[serde(default)]
    place: String,
}

/// The root folder, after checking the feature is on and the caller is
/// logged in from our own page. A cloud drive is a root of its own, there
/// while it is connected and mounted.
fn root(shared: &Shared, headers: &HeaderMap, at: &Place) -> Result<PathBuf, Response> {
    shared.auth.guard(headers)?;
    let files = shared.config.files.clone().ok_or_else(|| {
        fail(
            StatusCode::FORBIDDEN,
            "The file browser is off. Start hearthd with --files DIR to enable it.",
        )
    })?;
    if at.place.is_empty() {
        return Ok(files);
    }
    let name = at.place.strip_prefix("cloud/").unwrap_or_default();
    crate::cloud::folder(shared, name)
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "There is no such cloud drive."))?;
    let drive = crate::cloud::mounted_folder(shared, name);
    // A mount whose remote went away fails to read: say so too.
    match drive.and_then(|d| d.canonicalize().ok()) {
        Some(real) if real.is_dir() && std::fs::read_dir(&real).is_ok() => Ok(real),
        _ => Err(fail(
            StatusCode::CONFLICT,
            "That cloud drive is not mounted. Mount it on the Storage page.",
        )),
    }
}

/// Turns a path the browser sent into a real one inside `root`. With
/// `must_exist` false the last part may be new, but its folder must exist.
/// Links that lead outside the root are refused along with `..`.
fn resolve(root: &Path, relative: &str, must_exist: bool) -> Result<PathBuf, String> {
    let relative = Path::new(relative.trim_start_matches('/'));
    if relative
        .components()
        .any(|part| !matches!(part, Component::Normal(_)))
    {
        return Err("That path is not allowed.".into());
    }
    let joined = root.join(relative);
    let outside = || "That path leads outside the shared folder.".to_owned();
    if must_exist {
        let real = joined
            .canonicalize()
            .map_err(|_| "That file or folder does not exist.".to_owned())?;
        return if real.starts_with(root) {
            Ok(real)
        } else {
            Err(outside())
        };
    }
    let name = joined.file_name().ok_or("That needs a name.")?.to_owned();
    let parent = joined
        .parent()
        .unwrap_or(root)
        .canonicalize()
        .map_err(|_| "That folder does not exist.".to_owned())?;
    if parent.starts_with(root) {
        Ok(parent.join(name))
    } else {
        Err(outside())
    }
}

/// Like `resolve` for an entry that exists, except that a link as the last
/// part is the link itself, not where it leads. Renaming, copying, or
/// deleting a link then acts on the link.
fn resolve_entry(root: &Path, relative: &str) -> Result<PathBuf, String> {
    let path = resolve(root, relative, false).or_else(|e| {
        // The root itself has no name to keep.
        if relative.trim_matches('/').is_empty() {
            Ok(root.to_owned())
        } else {
            Err(e)
        }
    })?;
    std::fs::symlink_metadata(&path)
        .map(|_| path)
        .map_err(|_| "That file or folder does not exist.".to_owned())
}

/// `path` relative to `root`, as the browser names it.
fn shown(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(Path::new(""))
        .to_string_lossy()
        .into_owned()
}

/// The name a download of `path` gets.
fn name_of(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| "files".into(), |n| n.to_string_lossy().into_owned())
}

/// The header that has a browser save a download as `name`. The plain name
/// can only be ASCII; one that is not follows in full (RFC 6266), and
/// browsers prefer that one.
fn disposition(name: &str) -> String {
    let plain: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let mut header = format!("attachment; filename=\"{plain}\"");
    if plain != name {
        header.push_str("; filename*=UTF-8''");
        for byte in name.bytes() {
            if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                header.push(char::from(byte));
            } else {
                header.push_str(&format!("%{byte:02X}"));
            }
        }
    }
    header
}

/// The content type for a picture the page shows, by its extension. SVG is
/// left out: it can carry script, and this is Hearth's own origin.
fn image_type(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        _ => return None,
    })
}

/// Runs blocking file work off the async threads.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(work)
        .await
        .expect("file work panicked")
}

#[derive(Deserialize)]
pub struct PathQuery {
    #[serde(default)]
    path: String,
}

#[derive(Serialize)]
struct Entry {
    name: String,
    dir: bool,
    size: u64,
    /// Seconds since the Unix epoch.
    modified: u64,
}

pub async fn list(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(at): Query<Place>,
    Query(query): Query<PathQuery>,
) -> Response {
    let root = match root(&shared, &headers, &at) {
        Ok(root) => root,
        Err(refusal) => return refusal,
    };
    let dir = match resolve(&root, &query.path, true) {
        Ok(dir) => dir,
        Err(message) => return fail(StatusCode::BAD_REQUEST, message),
    };
    let shown = shown(&root, &dir);
    // Off the async threads: a slow disk or cloud drive may take its time.
    let Ok(entries) = blocking(move || entries(&dir)).await else {
        return fail(
            StatusCode::BAD_REQUEST,
            "That is not a folder Hearth can read.",
        );
    };
    Json(json!({
        "path": shown,
        "root": root.display().to_string(),
        "entries": entries,
    }))
    .into_response()
}

/// What is in `dir`, folders first.
fn entries(dir: &Path) -> std::io::Result<Vec<Entry>> {
    let mut entries: Vec<Entry> = std::fs::read_dir(dir)?
        .flatten()
        .filter_map(|entry| {
            // Follow links, so a link to a folder opens as one. A link that
            // leads nowhere is still there to see and delete.
            let meta = std::fs::metadata(entry.path())
                .or_else(|_| entry.metadata())
                .ok()?;
            Some(Entry {
                name: entry.file_name().into_string().ok()?,
                dir: meta.is_dir(),
                size: if meta.is_dir() { 0 } else { meta.len() },
                // A time before 1970, or none, must not hide the file.
                modified: meta
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |time| time.as_secs()),
            })
        })
        .collect();
    entries.sort_by(|a, b| {
        b.dir
            .cmp(&a.dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(entries)
}

pub async fn download(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(at): Query<Place>,
    Query(query): Query<PathQuery>,
) -> Response {
    let root = match root(&shared, &headers, &at) {
        Ok(root) => root,
        Err(refusal) => return refusal,
    };
    match resolve(&root, &query.path, true) {
        Ok(path) => send_file(&path).await,
        Err(message) => fail(StatusCode::BAD_REQUEST, message),
    }
}

/// Streams one file as a download. A picture carries its image type, so the
/// page can show it with an `<img>`.
async fn send_file(path: &Path) -> Response {
    let (Ok(file), Ok(meta)) = (
        tokio::fs::File::open(path).await,
        tokio::fs::metadata(path).await,
    ) else {
        return fail(StatusCode::BAD_REQUEST, "That file cannot be read.");
    };
    if meta.is_dir() {
        return fail(
            StatusCode::BAD_REQUEST,
            "A folder downloads as a zip. Select it and choose Download.",
        );
    }
    let kind = image_type(path).unwrap_or("application/octet-stream");
    download_response(file, meta.len(), kind, &name_of(path))
}

fn download_response(file: tokio::fs::File, length: u64, kind: &str, name: &str) -> Response {
    (
        [
            (CONTENT_TYPE, kind.to_owned()),
            (CONTENT_LENGTH, length.to_string()),
            (CONTENT_DISPOSITION, disposition(name)),
            (X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        ],
        // A file that grows meanwhile, such as a log, must not run past the
        // length that was promised.
        Body::from_stream(ReaderStream::new(file.take(length))),
    )
        .into_response()
}

/// Receives one file as the request body and writes it at `path`.
pub async fn upload(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(at): Query<Place>,
    Query(query): Query<PathQuery>,
    body: Body,
) -> Response {
    let root = match root(&shared, &headers, &at) {
        Ok(root) => root,
        Err(refusal) => return refusal,
    };
    match resolve(&root, &query.path, false) {
        Ok(path) => save_new(&path, body, crate::MAX_UPLOAD).await,
        Err(message) => fail(StatusCode::BAD_REQUEST, message),
    }
}

/// Writes a request body as a new file at `path`, refusing one longer than
/// `limit` bytes. The router's body limit does not count a body read as a
/// stream, so the count is kept here.
async fn save_new(path: &Path, body: Body, limit: usize) -> Response {
    if std::fs::symlink_metadata(path).is_ok() {
        return fail(
            StatusCode::CONFLICT,
            "Something with that name is already there. Rename or delete it first.",
        );
    }
    // Write under a temporary name, so a broken upload leaves no half file.
    let (temp, mut file) = match temp_beside(path, "uploading").await {
        Ok(made) => made,
        Err(e) => {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("The upload was not saved: {e}"),
            )
        }
    };
    let mut left = limit;
    let written = async {
        let mut stream = body.into_data_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(std::io::Error::other)?;
            left = left
                .checked_sub(chunk.len())
                .ok_or(std::io::ErrorKind::FileTooLarge)?;
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        // Never over something that arrived meanwhile.
        if std::fs::symlink_metadata(path).is_ok() {
            return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists));
        }
        tokio::fs::rename(&temp, path).await
    }
    .await;
    match written {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => {
            let _ = tokio::fs::remove_file(&temp).await;
            if e.kind() == std::io::ErrorKind::FileTooLarge {
                return fail(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!(
                        "That file is too large: one upload may be {} GB at most.",
                        limit >> 30
                    ),
                );
            }
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("The upload was not saved: {e}"),
            )
        }
    }
}

/// A new hidden file next to `path` for a file being written. The name is
/// random and the file must not exist, so two writes never share one and a
/// link planted under the name is not followed.
async fn temp_beside(path: &Path, what: &str) -> std::io::Result<(PathBuf, tokio::fs::File)> {
    let temp = path.with_file_name(format!(
        ".{}.{}.{what}",
        path.file_name().unwrap_or_default().to_string_lossy(),
        &new_token()[..8]
    ));
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .await?;
    Ok((temp, file))
}

/// A change to the files. `Rename` and `Copy` take one `path` and the new
/// path in `to`, or a multi-select in `paths` and a folder in `to` that each
/// goes into under its own name. `Delete` takes `path` or `paths`.
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Action {
    Mkdir {
        path: String,
    },
    Rename {
        #[serde(flatten)]
        what: Selection,
        to: String,
    },
    Copy {
        #[serde(flatten)]
        what: Selection,
        to: String,
    },
    Delete {
        #[serde(flatten)]
        what: Selection,
    },
}

#[derive(Deserialize)]
pub struct Selection {
    path: Option<String>,
    #[serde(default)]
    paths: Vec<String>,
}

pub async fn act(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(at): Query<Place>,
    Json(action): Json<Action>,
) -> Response {
    let root = match root(&shared, &headers, &at) {
        Ok(root) => root.to_owned(),
        Err(refusal) => return refusal,
    };
    let (done, gone) = blocking(move || {
        let mut gone = Vec::new();
        (apply(&root, action, &mut gone), gone)
    })
    .await;
    // A link follows what was shared: once that moves or goes, so does the link.
    for path in gone {
        shared.db.remove_shares_under(&path);
    }
    match done {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(message) => fail(StatusCode::BAD_REQUEST, message),
    }
}

/// Applies `action`, adding to `gone` each path (relative to `root`) that
/// was moved away or deleted.
fn apply(root: &Path, action: Action, gone: &mut Vec<String>) -> Result<(), String> {
    match action {
        Action::Mkdir { path } => {
            let path = resolve(root, &path, false)?;
            std::fs::create_dir(&path).map_err(|e| format!("The folder was not created: {e}"))
        }
        Action::Rename { what, to } => each(root, what, Some(&to), gone, |from, to| {
            fileops::move_path(from, to).map_err(|e| format!("it was not moved: {e}"))
        }),
        Action::Copy { what, to } => each(root, what, Some(&to), &mut Vec::new(), |from, to| {
            fileops::copy(from, to).map_err(|e| format!("it was not copied: {e}"))
        }),
        Action::Delete { what } => each(root, what, None, gone, |path, _| {
            fileops::remove(path).map_err(|e| format!("it was not deleted: {e}"))
        }),
    }
}

/// Does `work` for each selected path, with its target when there is a
/// `to`, notes each source that worked in `done`, and reports every one
/// that failed.
fn each(
    root: &Path,
    what: Selection,
    to: Option<&str>,
    done: &mut Vec<String>,
    work: impl Fn(&Path, &Path) -> Result<(), String>,
) -> Result<(), String> {
    let one = what.path.is_some();
    let paths: Vec<String> = what.path.into_iter().chain(what.paths).collect();
    if paths.is_empty() {
        return Err("Nothing was selected.".into());
    }
    if one && paths.len() > 1 {
        return Err("Send either path or paths, not both.".into());
    }
    let into = match (to, one) {
        (Some(to), false) => Some(resolve(root, to, true)?),
        _ => None,
    };
    if into.as_ref().is_some_and(|dir| !dir.is_dir()) {
        return Err("Pick a folder to put them in.".into());
    }
    let mut failed = Vec::new();
    for path in &paths {
        let result = resolve_entry(root, path).and_then(|from| {
            if from == root {
                return Err("the shared folder itself cannot be changed".into());
            }
            let target = match (&into, to) {
                (Some(dir), _) => dir.join(from.file_name().unwrap_or_default()),
                (None, Some(to)) => resolve(root, to, false)?,
                (None, None) => PathBuf::new(),
            };
            work(&from, &target)?;
            done.push(shown(root, &from));
            Ok(())
        });
        if let Err(message) = result {
            failed.push((path, message));
        }
    }
    match failed.as_slice() {
        [] => Ok(()),
        [(_, message)] if one => Err(capitalize(message)),
        _ => Err(format!(
            "{} of {} did not work. {}",
            failed.len(),
            paths.len(),
            failed
                .iter()
                .map(|(path, message)| format!("{path}: {message}"))
                .collect::<Vec<_>>()
                .join("; ")
        )),
    }
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        first.to_uppercase().chain(chars).collect::<String>() + "."
    })
}

// ---- Text files

pub async fn read_text(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(at): Query<Place>,
    Query(query): Query<PathQuery>,
) -> Response {
    let root = match root(&shared, &headers, &at) {
        Ok(root) => root,
        Err(refusal) => return refusal,
    };
    let path = match resolve(&root, &query.path, true) {
        Ok(path) => path,
        Err(message) => return fail(StatusCode::BAD_REQUEST, message),
    };
    match std::fs::metadata(&path) {
        Ok(meta) if meta.is_file() && meta.len() <= MAX_TEXT => {}
        Ok(meta) if meta.is_file() => {
            return fail(
                StatusCode::BAD_REQUEST,
                "That file is over 1 MiB. Download it to edit it.",
            )
        }
        _ => return fail(StatusCode::BAD_REQUEST, "That is not a file."),
    }
    match tokio::fs::read(&path).await.map(String::from_utf8) {
        Ok(Ok(text)) => Json(json!({ "text": text })).into_response(),
        Ok(Err(_)) => fail(
            StatusCode::BAD_REQUEST,
            "That file is not text Hearth can edit.",
        ),
        Err(e) => fail(
            StatusCode::BAD_REQUEST,
            format!("That file cannot be read: {e}"),
        ),
    }
}

#[derive(Deserialize)]
pub struct Text {
    text: String,
    /// Only create the file: refuse if something already has the name.
    #[serde(default)]
    new: bool,
}

/// Writes a text file, new or existing, in one step: the new text goes to a
/// hidden file first and replaces the old one only when it is all written.
pub async fn write_text(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(at): Query<Place>,
    Query(query): Query<PathQuery>,
    Json(body): Json<Text>,
) -> Response {
    let root = match root(&shared, &headers, &at) {
        Ok(root) => root,
        Err(refusal) => return refusal,
    };
    let path = match resolve(&root, &query.path, false) {
        Ok(path) => path,
        Err(message) => return fail(StatusCode::BAD_REQUEST, message),
    };
    if body.text.len() as u64 > MAX_TEXT {
        return fail(StatusCode::BAD_REQUEST, "The text is over 1 MiB.");
    }
    // Writing through a link would change whatever it points at.
    let old = std::fs::symlink_metadata(&path).ok();
    match &old {
        Some(_) if body.new => {
            return fail(
                StatusCode::CONFLICT,
                "Something with that name is already there.",
            )
        }
        Some(meta) if !meta.is_file() => {
            return fail(StatusCode::BAD_REQUEST, "That is not a file.")
        }
        _ => {}
    }
    let (temp, mut file) = match temp_beside(&path, "saving").await {
        Ok(made) => made,
        Err(e) => {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("The file was not saved: {e}"),
            )
        }
    };
    let written = async {
        file.write_all(body.text.as_bytes()).await?;
        file.flush().await?;
        // The edited file keeps the mode it had.
        if let Some(meta) = &old {
            tokio::fs::set_permissions(&temp, meta.permissions()).await?;
        }
        tokio::fs::rename(&temp, &path).await
    }
    .await;
    match written {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => {
            let _ = tokio::fs::remove_file(&temp).await;
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("The file was not saved: {e}"),
            )
        }
    }
}

// ---- Folder size and search

pub async fn size(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(at): Query<Place>,
    Query(query): Query<PathQuery>,
) -> Response {
    let root = match root(&shared, &headers, &at) {
        Ok(root) => root,
        Err(refusal) => return refusal,
    };
    let path = match resolve(&root, &query.path, true) {
        Ok(path) => path,
        Err(message) => return fail(StatusCode::BAD_REQUEST, message),
    };
    let (bytes, complete) = blocking(move || fileops::size(&path)).await;
    Json(json!({ "bytes": bytes, "complete": complete })).into_response()
}

#[derive(Deserialize)]
pub struct SearchQuery {
    #[serde(default)]
    q: String,
    /// The folder to search under; the whole shared folder when empty.
    #[serde(default)]
    path: String,
}

pub async fn search(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(at): Query<Place>,
    Query(query): Query<SearchQuery>,
) -> Response {
    let root = match root(&shared, &headers, &at) {
        Ok(root) => root.to_owned(),
        Err(refusal) => return refusal,
    };
    let q = query.q.trim().to_owned();
    if q.is_empty() {
        return fail(
            StatusCode::BAD_REQUEST,
            "Type part of a name to search for.",
        );
    }
    let start = match resolve(&root, &query.path, true) {
        Ok(start) => start,
        Err(message) => return fail(StatusCode::BAD_REQUEST, message),
    };
    let (found, complete) = blocking(move || {
        let (found, complete) = fileops::search(&start, &q);
        let prefix = shown(&root, &start);
        let found: Vec<_> = found
            .into_iter()
            .map(|(path, dir)| {
                let path = if prefix.is_empty() {
                    path
                } else {
                    format!("{prefix}/{path}")
                };
                json!({ "path": path, "dir": dir })
            })
            .collect();
        (found, complete)
    })
    .await;
    Json(json!({ "results": found, "complete": complete })).into_response()
}

// ---- Zip downloads

/// What a browser form posts to download a selection: `paths` holds a JSON
/// list, since a form cannot send a list of its own. A form, so the browser
/// saves the zip as it arrives instead of holding it in the page.
#[derive(Deserialize)]
pub struct ArchiveForm {
    paths: String,
}

pub async fn archive(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(at): Query<Place>,
    Form(form): Form<ArchiveForm>,
) -> Response {
    let root = match root(&shared, &headers, &at) {
        Ok(root) => root,
        Err(refusal) => return refusal,
    };
    let Ok(paths) = serde_json::from_str::<Vec<String>>(&form.paths) else {
        return fail(StatusCode::BAD_REQUEST, "paths must be a JSON list.");
    };
    if paths.is_empty() {
        return fail(StatusCode::BAD_REQUEST, "Nothing was selected.");
    }
    let resolved: Result<Vec<PathBuf>, String> = paths
        .iter()
        .map(|path| resolve(&root, path, true))
        .collect();
    match resolved {
        Ok(resolved) => {
            let name = match resolved.as_slice() {
                [one] if *one != root => format!("{}.zip", name_of(one)),
                _ => "files.zip".to_owned(),
            };
            send_zip(resolved, &name).await
        }
        Err(message) => fail(StatusCode::BAD_REQUEST, message),
    }
}

/// How many zips are built at once; more wait their turn. A folder link
/// needs no login, so this keeps it from filling the disk with builds.
static ZIP_BUILDS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

/// Builds a zip in a temporary file and streams it. The file is unlinked as
/// soon as it is open, so nothing is left behind however the download ends.
async fn send_zip(paths: Vec<PathBuf>, name: &str) -> Response {
    let Ok(_turn) = ZIP_BUILDS.acquire().await else {
        return fail(StatusCode::SERVICE_UNAVAILABLE, "Try again in a moment.");
    };
    let built = blocking(move || -> Result<(std::fs::File, u64), String> {
        let temp = std::env::temp_dir().join(format!("hearth-zip-{}", &new_token()[..16]));
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|e| e.to_string())?;
        let _ = std::fs::remove_file(&temp);
        fileops::zip(&paths, &mut file).map_err(|e| e.to_string())?;
        let length = file.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
        file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        Ok((file, length))
    })
    .await;
    match built {
        Ok((file, length)) => download_response(
            tokio::fs::File::from_std(file),
            length,
            "application/zip",
            name,
        ),
        Err(e) => fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("The zip was not made: {e}"),
        ),
    }
}

// ---- Share links

#[derive(Deserialize)]
pub struct NewShare {
    path: String,
    /// Days until the link stops working: 1 by default, 7 at most.
    days: Option<u64>,
    /// Whether the link may add files to a shared folder.
    #[serde(default)]
    write: bool,
}

#[derive(Serialize)]
struct ShareInfo {
    id: i64,
    path: String,
    expires: u64,
    write: bool,
}

impl From<crate::db::Share> for ShareInfo {
    fn from(share: crate::db::Share) -> Self {
        ShareInfo {
            id: share.id,
            path: share.path,
            expires: share.expires,
            write: share.write,
        }
    }
}

pub async fn create_share(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Json(request): Json<NewShare>,
) -> Response {
    let root = match root(&shared, &headers, &Place::default()) {
        Ok(root) => root,
        Err(refusal) => return refusal,
    };
    let path = match resolve(&root, &request.path, true) {
        Ok(path) => path,
        Err(message) => return fail(StatusCode::BAD_REQUEST, message),
    };
    let days = request.days.unwrap_or(SHARE_DAYS);
    if !(1..=MAX_SHARE_DAYS).contains(&days) {
        return fail(
            StatusCode::BAD_REQUEST,
            format!("A link lasts from 1 to {MAX_SHARE_DAYS} days."),
        );
    }
    if request.write && !path.is_dir() {
        return fail(
            StatusCode::BAD_REQUEST,
            "Only a folder link can let people add files.",
        );
    }
    let token = new_token();
    let expires = now() + days * 86_400;
    let relative = shown(&root, &path);
    let Some(id) = shared
        .db
        .add_share(&hash_token(&token), &relative, expires, request.write)
    else {
        return fail(StatusCode::INTERNAL_SERVER_ERROR, "The link was not saved.");
    };
    Json(json!({
        "url": format!("/s/{token}"),
        "share": ShareInfo { id, path: relative, expires, write: request.write },
    }))
    .into_response()
}

pub async fn list_shares(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if let Err(refusal) = root(&shared, &headers, &Place::default()) {
        return refusal;
    }
    let shares: Vec<ShareInfo> = shared
        .db
        .shares(now())
        .into_iter()
        .map(Into::into)
        .collect();
    Json(json!({ "shares": shares })).into_response()
}

#[derive(Deserialize)]
pub struct ShareId {
    id: i64,
}

pub async fn revoke_share(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(query): Query<ShareId>,
) -> Response {
    if let Err(refusal) = root(&shared, &headers, &Place::default()) {
        return refusal;
    }
    if shared.db.remove_share(query.id) {
        Json(json!({ "ok": true })).into_response()
    } else {
        fail(StatusCode::NOT_FOUND, "That link is already gone.")
    }
}

#[derive(Deserialize)]
pub struct ShareUpload {
    name: Option<String>,
}

/// `/s/<token>`, with no login. GET downloads the file or a zip of the
/// folder. POST with `?name=` adds a new file to the folder when the link
/// allows writing. Anything else is refused.
pub async fn open_share(
    State(shared): State<Arc<Shared>>,
    axum::extract::Path(token): axum::extract::Path<String>,
    method: Method,
    Query(query): Query<ShareUpload>,
    body: Body,
) -> Response {
    let gone = || {
        fail(
            StatusCode::NOT_FOUND,
            "This link has expired or was revoked.",
        )
    };
    let Some(root) = shared.config.files.as_deref() else {
        return gone();
    };
    let Some(share) = shared.db.share_by_hash(&hash_token(&token), now()) else {
        return gone();
    };
    // The path is checked again: a link swapped in since must not lead out.
    let Ok(path) = resolve(root, &share.path, true) else {
        return gone();
    };
    let mut reply = match method {
        // The size of a zip is only known once it is built.
        Method::HEAD if path.is_dir() => [(CONTENT_TYPE, "application/zip")].into_response(),
        Method::GET if path.is_dir() => {
            let name = format!("{}.zip", name_of(&path));
            send_zip(vec![path], &name).await
        }
        Method::GET | Method::HEAD => send_file(&path).await,
        Method::POST if share.write && path.is_dir() => {
            let name = query.name.unwrap_or_default();
            let mut parts = Path::new(&name).components();
            match (parts.next(), parts.next()) {
                (Some(Component::Normal(_)), None) => save_new(&path.join(&name), body, crate::MAX_UPLOAD).await,
                _ => fail(StatusCode::BAD_REQUEST, "Give the file a plain name."),
            }
        }
        _ => fail(StatusCode::FORBIDDEN, "This link is read-only."),
    };
    let headers = reply.headers_mut();
    headers.insert(CACHE_CONTROL, "no-store".parse().unwrap());
    headers.insert(REFERRER_POLICY, "no-referrer".parse().unwrap());
    reply
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_upload_over_the_limit_is_refused_and_leaves_nothing() {
        let dir = std::env::temp_dir().join(format!("hearth-upload-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fits = save_new(&dir.join("fits"), Body::from("12345"), 5).await;
        assert_eq!(fits.status(), StatusCode::OK);
        let over = save_new(&dir.join("over"), Body::from("123456"), 5).await;
        assert_eq!(over.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left, ["fits"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_download_keeps_a_name_that_is_not_ascii() {
        assert_eq!(disposition("a b.txt"), "attachment; filename=\"a b.txt\"");
        assert_eq!(
            disposition("Größe\".txt"),
            "attachment; filename=\"Gr__e_.txt\"; filename*=UTF-8''Gr%C3%B6%C3%9Fe%22.txt"
        );
    }

    #[test]
    fn old_files_and_broken_links_are_listed() {
        let dir = std::env::temp_dir().join(format!("hearth-list-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let old = std::fs::File::create(dir.join("old")).unwrap();
        old.set_modified(UNIX_EPOCH - std::time::Duration::from_secs(5))
            .unwrap();
        std::os::unix::fs::symlink("nowhere", dir.join("broken")).unwrap();
        let names: Vec<_> = entries(&dir).unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["broken", "old"]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn paths_are_confined_to_the_root() {
        let base = std::env::temp_dir().join(format!("hearth-files-{}", std::process::id()));
        let root = base.join("root");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/a.txt"), "a").unwrap();
        std::fs::write(base.join("secret.txt"), "s").unwrap();
        let root = root.canonicalize().unwrap();

        assert_eq!(
            resolve(&root, "sub/a.txt", true).unwrap(),
            root.join("sub/a.txt")
        );
        assert_eq!(
            resolve(&root, "/sub/a.txt", true).unwrap(),
            root.join("sub/a.txt")
        );
        assert_eq!(resolve(&root, "", true).unwrap(), root);
        assert_eq!(
            resolve(&root, "sub/new.txt", false).unwrap(),
            root.join("sub/new.txt")
        );
        for escape in ["../secret.txt", "sub/../../secret.txt", "sub/../a.txt"] {
            assert!(
                resolve(&root, escape, true).is_err(),
                "{escape} must be refused"
            );
        }
        assert!(resolve(&root, "missing/new.txt", false).is_err());
        assert!(resolve(&root, "missing.txt", true).is_err());

        // A link that points outside the root is refused, both to read and
        // as a folder to write into.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&base, root.join("out")).unwrap();
            assert!(resolve(&root, "out/secret.txt", true).is_err());
            assert!(resolve(&root, "out/new.txt", false).is_err());
        }
        std::fs::remove_dir_all(&base).unwrap();
    }
}
