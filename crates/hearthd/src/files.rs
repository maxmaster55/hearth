//! The file browser's HTTP side. It is off unless `--files DIR` is given,
//! and every path is confined to that folder.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::header::{CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;

use crate::Shared;

fn fail(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(json!({ "error": message.into() }))).into_response()
}

/// The root folder, after checking the feature is on and the caller is
/// logged in from our own page.
fn root<'a>(shared: &'a Shared, headers: &HeaderMap) -> Result<&'a Path, Response> {
    shared.auth.guard(headers)?;
    shared.config.files.as_deref().ok_or_else(|| {
        fail(
            StatusCode::FORBIDDEN,
            "The file browser is off. Start hearthd with --files DIR to enable it.",
        )
    })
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
    Query(query): Query<PathQuery>,
) -> Response {
    let root = match root(&shared, &headers) {
        Ok(root) => root,
        Err(refusal) => return refusal,
    };
    let dir = match resolve(root, &query.path, true) {
        Ok(dir) => dir,
        Err(message) => return fail(StatusCode::BAD_REQUEST, message),
    };
    let Ok(read) = std::fs::read_dir(&dir) else {
        return fail(
            StatusCode::BAD_REQUEST,
            "That is not a folder Hearth can read.",
        );
    };
    let mut entries: Vec<Entry> = read
        .flatten()
        .filter_map(|entry| {
            // Follow links, so a link to a folder opens as one.
            let meta = std::fs::metadata(entry.path()).ok()?;
            Some(Entry {
                name: entry.file_name().into_string().ok()?,
                dir: meta.is_dir(),
                size: if meta.is_dir() { 0 } else { meta.len() },
                modified: meta
                    .modified()
                    .ok()?
                    .duration_since(UNIX_EPOCH)
                    .ok()?
                    .as_secs(),
            })
        })
        .collect();
    entries.sort_by(|a, b| {
        b.dir
            .cmp(&a.dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    let shown = dir
        .strip_prefix(root)
        .unwrap_or(Path::new(""))
        .to_string_lossy()
        .into_owned();
    Json(json!({ "path": shown, "root": root.display().to_string(), "entries": entries }))
        .into_response()
}

pub async fn download(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(query): Query<PathQuery>,
) -> Response {
    let root = match root(&shared, &headers) {
        Ok(root) => root,
        Err(refusal) => return refusal,
    };
    let path = match resolve(root, &query.path, true) {
        Ok(path) => path,
        Err(message) => return fail(StatusCode::BAD_REQUEST, message),
    };
    let (Ok(file), Ok(meta)) = (
        tokio::fs::File::open(&path).await,
        tokio::fs::metadata(&path).await,
    ) else {
        return fail(StatusCode::BAD_REQUEST, "That file cannot be read.");
    };
    if meta.is_dir() {
        return fail(
            StatusCode::BAD_REQUEST,
            "Folders cannot be downloaded. Open it and download its files.",
        );
    }
    // Keep the name to characters that are safe inside a quoted header.
    let name: String = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() && c != '"' && c != '\\' || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    (
        [
            (CONTENT_TYPE, "application/octet-stream".to_owned()),
            (CONTENT_LENGTH, meta.len().to_string()),
            (
                CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
        ],
        Body::from_stream(ReaderStream::new(file)),
    )
        .into_response()
}

/// Receives one file as the request body and writes it at `path`.
pub async fn upload(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(query): Query<PathQuery>,
    body: Body,
) -> Response {
    let root = match root(&shared, &headers) {
        Ok(root) => root,
        Err(refusal) => return refusal,
    };
    let path = match resolve(root, &query.path, false) {
        Ok(path) => path,
        Err(message) => return fail(StatusCode::BAD_REQUEST, message),
    };
    if path.exists() {
        return fail(
            StatusCode::CONFLICT,
            "Something with that name is already there. Rename or delete it first.",
        );
    }
    // Write under a temporary name, so a broken upload leaves no half file.
    let temp = path.with_file_name(format!(
        ".{}.uploading",
        path.file_name().unwrap_or_default().to_string_lossy()
    ));
    let written = async {
        let mut file = tokio::fs::File::create(&temp).await?;
        let mut stream = body.into_data_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(std::io::Error::other)?;
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        tokio::fs::rename(&temp, &path).await
    }
    .await;
    match written {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(e) => {
            let _ = tokio::fs::remove_file(&temp).await;
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("The upload was not saved: {e}"),
            )
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Action {
    Mkdir { path: String },
    Rename { path: String, to: String },
    Delete { path: String },
}

pub async fn act(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Json(action): Json<Action>,
) -> Response {
    let root = match root(&shared, &headers) {
        Ok(root) => root,
        Err(refusal) => return refusal,
    };
    let done = match action {
        Action::Mkdir { path } => resolve(root, &path, false).and_then(|path| {
            std::fs::create_dir(&path).map_err(|e| format!("The folder was not created: {e}"))
        }),
        Action::Rename { path, to } => resolve(root, &path, true).and_then(|from| {
            let to = resolve(root, &to, false)?;
            if to.exists() {
                return Err("Something with that name is already there.".into());
            }
            std::fs::rename(&from, &to).map_err(|e| format!("It was not renamed: {e}"))
        }),
        Action::Delete { path } => resolve(root, &path, true).and_then(|path| {
            if path == root {
                return Err("The shared folder itself cannot be deleted.".into());
            }
            let deleted = if path.is_dir() {
                std::fs::remove_dir_all(&path)
            } else {
                std::fs::remove_file(&path)
            };
            deleted.map_err(|e| format!("It was not deleted: {e}"))
        }),
    };
    match done {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(message) => fail(StatusCode::BAD_REQUEST, message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
