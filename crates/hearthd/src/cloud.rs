//! Cloud drives: Dropbox, Google Drive and OneDrive, signed in to from
//! Hearth and mounted by rclone (decision 19).
//!
//! Connecting sends the browser to the provider with a one-time `state`,
//! which only the session that asked has. The provider sends it back to
//! `/api/cloud/<provider>/callback` with a code, which hearthd trades for a
//! token with `ureq`. The token, and the client id and secret the admin
//! pasted for their own app, go only into `<data>/rclone.conf` (mode
//! 0600), never into SQLite, a log line or the WebSocket. SQLite keeps the
//! drive's name and provider. The helper then mounts it with
//! `rclone@<name>.service` at `/mnt/hearth/cloud/<name>`.
//!
//! The callback carries no cookie: the session cookie is `SameSite=Strict`
//! and the provider's redirect comes from another site. The `state` is
//! what proves the browser came back from a sign-in this server started.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Path as UrlPath, Query, State as AxumState};
use axum::response::{IntoResponse, Redirect, Response};
use hearth_kit::auth::new_token;
use hearth_kit::host::find;
use hearth_kit::{now, places, rfc3339};
use hearth_proto::{CloudDrive, ServerMsg};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::db::Store;
use crate::privileged::ask;
use crate::Shared;

type Reply = Result<Vec<ServerMsg>, String>;

/// How long a sign-in may take before its `state` is forgotten.
const SIGN_IN: Duration = Duration::from_secs(10 * 60);

/// A provider: rclone's name for it, and its OAuth endpoints and scope,
/// the read/write ones rclone documents for that backend.
struct Provider {
    id: &'static str,
    title: &'static str,
    authorize: &'static str,
    token: &'static str,
    scope: &'static str,
    /// More query parameters for the authorize URL, so a refresh token
    /// comes back.
    extra: &'static [(&'static str, &'static str)],
}

const PROVIDERS: [Provider; 3] = [
    Provider {
        id: "dropbox",
        title: "Dropbox",
        authorize: "https://www.dropbox.com/oauth2/authorize",
        token: "https://api.dropboxapi.com/oauth2/token",
        scope: "files.metadata.write files.content.write files.content.read sharing.write account_info.read",
        extra: &[("token_access_type", "offline")],
    },
    Provider {
        id: "drive",
        title: "Google Drive",
        authorize: "https://accounts.google.com/o/oauth2/auth",
        token: "https://oauth2.googleapis.com/token",
        scope: "https://www.googleapis.com/auth/drive",
        extra: &[("access_type", "offline"), ("prompt", "consent")],
    },
    Provider {
        id: "onedrive",
        title: "OneDrive",
        authorize: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
        token: "https://login.microsoftonline.com/common/oauth2/v2.0/token",
        scope: "Files.Read Files.ReadWrite Files.Read.All Files.ReadWrite.All Sites.Read.All offline_access",
        extra: &[],
    },
];

/// Microsoft Graph, where OneDrive's drive id comes from.
const GRAPH: &str = "https://graph.microsoft.com/v1.0";

fn provider(id: &str) -> Option<&'static Provider> {
    PROVIDERS.iter().find(|p| p.id == id)
}

/// A sign-in under way, until the provider sends the browser back.
struct Pending {
    provider: &'static Provider,
    name: String,
    client_id: String,
    client_secret: String,
    redirect: String,
    started: Instant,
}

/// Sign-ins under way, by their `state`.
#[derive(Default)]
pub struct State {
    pending: Mutex<HashMap<String, Pending>>,
}

/// `HEARTH_CLOUD_TOKEN_URL` and `HEARTH_CLOUD_GRAPH_URL` point the token
/// exchange and OneDrive's drive lookup at a stand-in, for tests.
fn token_url(provider: &Provider) -> String {
    std::env::var("HEARTH_CLOUD_TOKEN_URL").unwrap_or_else(|_| provider.token.to_owned())
}

fn graph_url() -> String {
    std::env::var("HEARTH_CLOUD_GRAPH_URL").unwrap_or_else(|_| GRAPH.to_owned())
}

/// Where drives are mounted. `HEARTH_CLOUD_BASE` moves it, for tests.
pub fn base() -> PathBuf {
    std::env::var_os("HEARTH_CLOUD_BASE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(places::CLOUD_BASE))
}

fn conf_path(shared: &Shared) -> PathBuf {
    shared.config.data.join("rclone.conf")
}

/// The folder a connected drive shows as in the file browser, if `name`
/// is one.
pub fn folder(shared: &Shared, name: &str) -> Option<PathBuf> {
    shared
        .db
        .clouds()
        .iter()
        .any(|(have, _)| have == name)
        .then(|| base().join(name))
}

/// A connected drive's folder, only while rclone has it mounted: unmounted,
/// it is a plain folder on the system disk that must not be written to.
pub fn mounted_folder(shared: &Shared, name: &str) -> Option<PathBuf> {
    let path = folder(shared, name)?;
    mount_targets()
        .contains(&path.display().to_string())
        .then_some(path)
}

/// The targets in `/proc/self/mounts`, with its `\040`-style escapes read.
fn mount_targets() -> Vec<String> {
    let text = std::fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    text.lines()
        .filter_map(|line| line.split(' ').nth(1))
        .map(|target| {
            target
                .replace("\\040", " ")
                .replace("\\011", "\t")
                .replace("\\012", "\n")
                .replace("\\134", "\\")
        })
        .collect()
}

fn state(shared: &Shared) -> ServerMsg {
    let mounts = mount_targets();
    let drives = shared
        .db
        .clouds()
        .into_iter()
        .map(|(name, provider)| {
            let path = base().join(&name).display().to_string();
            CloudDrive {
                mounted: mounts.contains(&path),
                name,
                provider,
                path,
            }
        })
        .collect();
    ServerMsg::Cloud {
        rclone: find("rclone").is_some(),
        drives,
    }
}

pub fn page(shared: &Shared) -> Reply {
    Ok(vec![state(shared)])
}

fn broadcast(shared: &Shared) {
    let _ = shared.wire.send(state(shared));
}

/// A value that becomes one line of rclone.conf.
fn one_line(what: &str, value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > 1024
        || value.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(format!(
            "That {what} is not one: it is empty, too long, or has spaces."
        ));
    }
    Ok(())
}

/// `https://host[:port]` or `http://host[:port]`, nothing after it.
fn valid_origin(origin: &str) -> bool {
    let Some(rest) = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
    else {
        return false;
    };
    !rest.is_empty()
        && rest
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
}

/// Starts a sign-in: answers with the provider's address to send the
/// browser to.
pub fn connect(
    shared: &Arc<Shared>,
    provider_id: String,
    name: String,
    client_id: String,
    client_secret: String,
    origin: String,
) -> Reply {
    let provider = provider(&provider_id).ok_or("That is not a cloud provider Hearth knows.")?;
    if find("rclone").is_none() {
        return Err(
            "Cloud drives need rclone. Install the rclone and fuse3 packages, then connect again."
                .into(),
        );
    }
    let name = name.trim().to_owned();
    if !places::account_name(&name) {
        return Err("A drive's name is up to 31 lowercase letters, digits, - and _, starting with a letter.".into());
    }
    if folder(shared, &name).is_some() || rclone_conf::has(&conf_path(shared), &name) {
        return Err(format!("There is already a drive called {name}."));
    }
    let (client_id, client_secret) = (client_id.trim().to_owned(), client_secret.trim().to_owned());
    one_line("client id", &client_id)?;
    one_line("client secret", &client_secret)?;
    if !valid_origin(&origin) {
        return Err("The page's address could not be used as the return address.".into());
    }
    let redirect = format!("{origin}/api/cloud/{}/callback", provider.id);
    let state = new_token();
    let url = authorize_url(provider, &client_id, &redirect, &state);
    let mut pending = shared.cloud.pending.lock().unwrap();
    pending.retain(|_, p| p.started.elapsed() < SIGN_IN);
    pending.insert(
        state,
        Pending {
            provider,
            name,
            client_id,
            client_secret,
            redirect,
            started: Instant::now(),
        },
    );
    Ok(vec![ServerMsg::CloudAuthorize { url }])
}

fn authorize_url(provider: &Provider, client_id: &str, redirect: &str, state: &str) -> String {
    let mut params = vec![
        ("client_id", client_id),
        ("redirect_uri", redirect),
        ("response_type", "code"),
        ("scope", provider.scope),
        ("state", state),
    ];
    params.extend(provider.extra.iter().copied());
    let query: Vec<String> = params
        .iter()
        .map(|(key, value)| format!("{key}={}", encode(value)))
        .collect();
    format!("{}?{}", provider.authorize, query.join("&"))
}

/// Percent-encoding for a query value.
fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[derive(Deserialize)]
pub struct Callback {
    #[serde(default)]
    code: String,
    #[serde(default)]
    state: String,
    #[serde(default)]
    error: String,
}

/// The provider sends the browser back here. Whatever happens, the
/// browser goes on to the Storage page, where the event says how it went.
pub async fn callback(
    AxumState(shared): AxumState<Arc<Shared>>,
    UrlPath(provider_id): UrlPath<String>,
    Query(back): Query<Callback>,
) -> Response {
    let pending = shared.cloud.pending.lock().unwrap().remove(&back.state);
    let said = match pending {
        Some(p) if p.provider.id == provider_id && p.started.elapsed() < SIGN_IN => {
            let title = p.provider.title;
            let name = p.name.clone();
            match finish(&shared, p, back).await {
                Ok(()) => format!("{title} is connected as {name}."),
                Err(e) => format!("{title} was not connected: {e}"),
            }
        }
        // Unknown, used or stale: nothing is done, and nothing is said
        // that another site could learn from.
        _ => "A cloud sign-in came back that this server did not start, or that took too long. Connect again.".to_owned(),
    };
    shared.emit(None, said);
    broadcast(&shared);
    Redirect::to("/#storage").into_response()
}

async fn finish(shared: &Arc<Shared>, pending: Pending, back: Callback) -> Result<(), String> {
    if !back.error.is_empty() || back.code.is_empty() {
        return Err("the provider did not allow it".into());
    }
    let name = pending.name.clone();
    let conf = conf_path(shared);
    let section = tokio::task::spawn_blocking(move || login(&pending, &back.code))
        .await
        .map_err(|_| "the server was interrupted".to_owned())??;
    rclone_conf::add(&conf, &name, &section)?;
    let provider = section[0].1.clone();
    if !shared.db.add_cloud(&name, &provider) {
        rclone_conf::remove(&conf, &name)?;
        return Err("the database could not be written".into());
    }
    mount(shared, &name, true)
        .await
        .map_err(|e| format!("it is connected, but not mounted: {e}"))
}

/// Trades the code for a token, and returns the rclone.conf section.
/// Blocking.
fn login(pending: &Pending, code: &str) -> Result<Vec<(String, String)>, String> {
    let provider = pending.provider;
    let agent = agent_for(&token_url(provider));
    let mut response = agent
        .post(&token_url(provider))
        .send_form([
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", pending.redirect.as_str()),
            ("client_id", pending.client_id.as_str()),
            ("client_secret", pending.client_secret.as_str()),
        ])
        .map_err(|e| format!("the provider's token address answered: {e}"))?;
    let answer =
        json_body(response.body_mut()).ok_or("the provider's token answer was not understood")?;
    let field = |key: &str| answer[key].as_str().unwrap_or_default().to_owned();
    let (access, refresh) = (field("access_token"), field("refresh_token"));
    if access.is_empty() || refresh.is_empty() {
        return Err(
            "the provider gave no lasting token; allow offline access and try again".into(),
        );
    }
    let expires = answer["expires_in"].as_u64().unwrap_or(3600);
    // The shape rclone keeps, from Go's oauth2 package.
    let token = json!({
        "access_token": access,
        "token_type": if field("token_type").is_empty() { "Bearer".to_owned() } else { field("token_type") },
        "refresh_token": refresh,
        "expiry": rfc3339(now() + expires),
    })
    .to_string();
    let mut section = vec![
        ("type".to_owned(), provider.id.to_owned()),
        ("client_id".to_owned(), pending.client_id.clone()),
        ("client_secret".to_owned(), pending.client_secret.clone()),
        ("token".to_owned(), token),
    ];
    if provider.id == "onedrive" {
        // rclone asks which drive interactively; this answers it.
        let url = format!("{}/me/drive", graph_url());
        let mut answer = agent_for(&url)
            .get(&url)
            .header("Authorization", &format!("Bearer {access}"))
            .call()
            .map_err(|e| format!("OneDrive's drive could not be read: {e}"))?;
        let drive = json_body(answer.body_mut()).ok_or("OneDrive's drive was not understood")?;
        let (id, kind) = (
            drive["id"].as_str().unwrap_or(""),
            drive["driveType"].as_str().unwrap_or(""),
        );
        one_line("drive id", id)?;
        one_line("drive type", kind)?;
        section.push(("drive_id".to_owned(), id.to_owned()));
        section.push(("drive_type".to_owned(), kind.to_owned()));
    }
    Ok(section)
}

/// A JSON answer, up to 1 MB.
fn json_body(body: &mut ureq::Body) -> Option<Value> {
    let text = body
        .with_config()
        .limit(1024 * 1024)
        .read_to_string()
        .ok()?;
    serde_json::from_str(&text).ok()
}

fn agent_for(url: &str) -> ureq::Agent {
    // Plain http only to this machine, where tests stand in for providers.
    let local = url.starts_with("http://127.0.0.1:");
    ureq::Agent::config_builder()
        .https_only(!local)
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into()
}

/// Mounts or unmounts a drive through its unit. Mounting first lets other
/// users read FUSE mounts, so Samba and containers see the drive.
async fn mount(shared: &Arc<Shared>, name: &str, on: bool) -> Result<(), String> {
    if on {
        ask(json!({ "op": "fuse_allow_other" })).await?;
    }
    ask(json!({ "op": "cloud_mount", "name": name, "mount": on })).await?;
    broadcast(shared);
    Ok(())
}

pub async fn set_mounted(shared: &Arc<Shared>, name: String, on: bool) -> Reply {
    folder(shared, &name).ok_or_else(|| format!("There is no drive called {name}."))?;
    mount(shared, &name, on).await.map_err(|e| {
        format!(
            "{name} was not {}: {e}",
            if on { "mounted" } else { "unmounted" }
        )
    })?;
    shared.emit(
        None,
        format!("{name} is {}.", if on { "mounted" } else { "unmounted" }),
    );
    page(shared)
}

/// Unmounts a drive and forgets it and its login.
pub async fn remove(shared: &Arc<Shared>, name: String) -> Reply {
    folder(shared, &name).ok_or_else(|| format!("There is no drive called {name}."))?;
    mount(shared, &name, false)
        .await
        .map_err(|e| format!("{name} was not removed, because it could not be unmounted: {e}"))?;
    rclone_conf::remove(&conf_path(shared), &name)?;
    shared.db.remove_cloud(&name);
    shared.emit(
        None,
        format!("{name} is disconnected, and its login is forgotten."),
    );
    let message = state(shared);
    broadcast(shared);
    Ok(vec![message])
}

/// rclone's config: `[name]` sections of `key = value` lines, written whole
/// with mode 0600, since it holds tokens and app secrets.
mod rclone_conf {
    use super::*;

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap_or_default()
    }

    pub fn has(path: &Path, name: &str) -> bool {
        let header = format!("[{name}]");
        read(path).lines().any(|l| l.trim() == header)
    }

    pub fn add(path: &Path, name: &str, section: &[(String, String)]) -> Result<(), String> {
        if has(path, name) {
            return Err(format!("rclone already has a remote called {name}"));
        }
        let mut text = read(path);
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&format!("[{name}]\n"));
        for (key, value) in section {
            text.push_str(&format!("{key} = {value}\n"));
        }
        write(path, &text)
    }

    pub fn remove(path: &Path, name: &str) -> Result<(), String> {
        let header = format!("[{name}]");
        let mut inside = false;
        let text = read(path);
        let kept: Vec<&str> = text
            .lines()
            .filter(|line| {
                let trimmed = line.trim();
                if trimmed.starts_with('[') {
                    inside = trimmed == header;
                }
                !inside
            })
            .collect();
        let mut text = kept.join("\n").trim().to_owned();
        if !text.is_empty() {
            text.push('\n');
        }
        write(path, &text)
    }

    /// Mode 0600 from the start: the secret is never readable by others,
    /// not even for a moment.
    fn write(path: &Path, text: &str) -> Result<(), String> {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let temp = path.with_extension("conf.new");
        let _ = std::fs::remove_file(&temp);
        let written = (|| {
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp)?;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            std::fs::rename(&temp, path)
        })();
        written.map_err(|e| {
            let _ = std::fs::remove_file(&temp);
            format!("rclone's config could not be written: {e}")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_authorize_url_asks_for_a_lasting_token() {
        let url = authorize_url(
            provider("dropbox").unwrap(),
            "id 1",
            "http://box:8787/api/cloud/dropbox/callback",
            "s",
        );
        assert!(url.starts_with("https://www.dropbox.com/oauth2/authorize?client_id=id%201&"));
        assert!(
            url.contains("redirect_uri=http%3A%2F%2Fbox%3A8787%2Fapi%2Fcloud%2Fdropbox%2Fcallback")
        );
        assert!(url.contains("&state=s") && url.contains("token_access_type=offline"));
        let google = authorize_url(provider("drive").unwrap(), "x", "r", "s");
        assert!(google.contains("access_type=offline") && google.contains("prompt=consent"));
    }

    #[test]
    fn origins_are_scheme_and_host_only() {
        assert!(valid_origin("http://192.168.1.5:8787") && valid_origin("https://hearth.home"));
        for bad in [
            "",
            "ftp://x",
            "http://",
            "http://x/y",
            "http://x?y",
            "javascript:alert(1)",
        ] {
            assert!(!valid_origin(bad), "{bad}");
        }
    }

    #[test]
    fn rclone_conf_sections_are_added_and_removed_whole() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("hearth-rclone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rclone.conf");
        let pair = |k: &str, v: &str| (k.to_owned(), v.to_owned());
        rclone_conf::add(
            &path,
            "photos",
            &[pair("type", "dropbox"), pair("token", "{\"a\":1}")],
        )
        .unwrap();
        rclone_conf::add(&path, "work", &[pair("type", "drive")]).unwrap();
        assert!(rclone_conf::add(&path, "work", &[]).is_err());
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        rclone_conf::remove(&path, "photos").unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[work]\ntype = drive\n"
        );
        assert!(!rclone_conf::has(&path, "photos") && rclone_conf::has(&path, "work"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
