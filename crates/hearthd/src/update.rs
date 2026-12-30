//! Hearth's own updates, from this repository's GitHub releases
//! (decision 21).
//!
//! A check reads the releases, skips drafts and pre-releases, and takes the
//! newest one whose version is above this build's. It downloads that
//! release's tarball for this machine and the sha256 published beside it,
//! and keeps the tarball only when they match. Installing it is the
//! helper's (`update_hearth`): it unpacks the tarball where only root goes,
//! swaps hearthd, the web assets and the catalog into place, keeping each
//! old copy as `.prev`, and restarts the unit. That needs the installer's
//! layout and systemd, so anything else is told why it cannot.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hearth_kit::auth::sha256_hex;
use hearth_proto::{HearthRelease, ServerMsg};
use hearth_kit::places::{INSTALL_BIN, INSTALL_DATA, MAX_RELEASE, UPDATE_FILE};
use serde_json::{json, Value};

use crate::privileged::ask;
use crate::Shared;

/// Where the last release that was said to be out is kept.
const SAID_KEY: &str = "release_said";

/// This repository's releases.
const RELEASES: &str = "https://api.github.com/repos/maxmaster55/hearth/releases";
/// How often a running install looks for a new release.
const EVERY: Duration = Duration::from_secs(24 * 3600);

/// What is known now, and the one check that may run at a time.
#[derive(Default)]
pub struct State {
    known: Mutex<HearthRelease>,
    /// The published sha256 of the release kept in `UPDATE_FILE`; apply
    /// checks the file against it again, since `hearth` owns the folder.
    sum: Mutex<Option<String>>,
    checking: tokio::sync::Mutex<()>,
}

pub fn current() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// The releases API. `HEARTH_RELEASES_URL` points it elsewhere, for tests.
fn releases_url() -> String {
    std::env::var("HEARTH_RELEASES_URL").unwrap_or_else(|_| RELEASES.to_owned())
}

/// The release tarball's architecture name for this build (decision 16).
fn arch() -> Option<&'static str> {
    match std::env::consts::ARCH {
        "x86_64" => Some("amd64"),
        "aarch64" => Some("arm64"),
        _ => None,
    }
}

/// The asset a release carries for `arch`. `scripts/release.sh` makes it.
pub fn asset(arch: &str) -> String {
    format!("hearth-linux-{arch}.tar.gz")
}

/// `v1.2.3` or `1.2.3` as numbers. A suffix such as `-rc1` is not a
/// stable version and is refused.
fn version(tag: &str) -> Option<Vec<u64>> {
    let parts: Option<Vec<u64>> = tag
        .strip_prefix('v')
        .unwrap_or(tag)
        .split('.')
        .map(|p| p.parse().ok())
        .collect();
    parts.filter(|p| !p.is_empty())
}

/// A release to download: its version and where its two files are.
#[derive(Debug, PartialEq)]
struct Found {
    version: String,
    tarball: String,
    checksum: String,
}

/// The newest stable release above `current` that has a tarball for
/// `arch`, from the releases API's answer.
fn newest(releases: &Value, current: &str, arch: &str) -> Result<Option<Found>, String> {
    let list = releases
        .as_array()
        .ok_or("the releases list was not a list")?;
    let have = version(current).unwrap_or_default();
    let name = asset(arch);
    let mut best: Option<(Vec<u64>, Found)> = None;
    for release in list {
        let flag = |key: &str| release[key].as_bool().unwrap_or(true);
        if flag("draft") || flag("prerelease") {
            continue;
        }
        let Some(tag) = release["tag_name"].as_str() else {
            continue;
        };
        let Some(number) = version(tag).filter(|v| *v > have) else {
            continue;
        };
        if best.as_ref().is_some_and(|(b, _)| *b >= number) {
            continue;
        }
        let url = |file: &str| {
            release["assets"].as_array().and_then(|assets| {
                assets
                    .iter()
                    .find(|a| a["name"].as_str() == Some(file))
                    .and_then(|a| a["browser_download_url"].as_str())
                    .map(str::to_owned)
            })
        };
        let (Some(tarball), Some(checksum)) = (url(&name), url(&format!("{name}.sha256"))) else {
            continue;
        };
        let version = tag.strip_prefix('v').unwrap_or(tag).to_owned();
        best = Some((number, Found { version, tarball, checksum }));
    }
    Ok(best.map(|(_, found)| found))
}

/// `url`'s body, up to `limit` bytes. `api` asks GitHub's API for JSON.
fn get(url: &str, limit: u64, api: bool) -> Result<Vec<u8>, String> {
    // Plain http only to this machine, where tests serve fake releases.
    let local = url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:");
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(!local)
        .timeout_global(Some(Duration::from_secs(300)))
        .user_agent(format!("hearth/{}", current()))
        .build()
        .into();
    let mut request = agent.get(url);
    if api {
        request = request.header("Accept", "application/vnd.github+json");
    }
    let mut response = request
        .call()
        .map_err(|e| format!("{url}: {e}"))?;
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{url}: {e}"))?;
    if bytes.len() as u64 > limit {
        return Err(format!("{url} is larger than {} MB", limit / 1024 / 1024));
    }
    Ok(bytes)
}

/// Why this process cannot replace itself, if it cannot.
fn cannot_apply(data: &Path) -> Option<String> {
    let systemd = std::env::var_os("INVOCATION_ID").is_some();
    let exe = std::env::current_exe().ok();
    let layout = exe.as_deref() == Some(Path::new(INSTALL_BIN))
        && data.canonicalize().ok().as_deref() == Some(Path::new(INSTALL_DATA));
    if !systemd {
        Some("Hearth was not started by systemd, so there is no unit to restart into the new version.".into())
    } else if !layout {
        Some(format!(
            "This Hearth does not run from {INSTALL_BIN} with its data in {INSTALL_DATA}, where the installer puts it, so it is not replaced from here."
        ))
    } else {
        None
    }
}

fn staged(data: &Path) -> PathBuf {
    data.join(UPDATE_FILE)
}

/// The first word of a `sha256sum` line, when it is a sha256.
fn published_sum(text: &[u8]) -> Option<String> {
    let word = String::from_utf8_lossy(text).split_whitespace().next()?.to_ascii_lowercase();
    (word.len() == 64 && word.bytes().all(|b| b.is_ascii_hexdigit())).then_some(word)
}

/// Whether the file at `path` hashes to `sum`.
fn file_matches(path: &Path, sum: &str) -> bool {
    std::fs::read(path).is_ok_and(|bytes| sha256_hex(&bytes) == sum)
}

/// Looks for a newer release and downloads it, unless the copy kept from
/// an earlier check still matches. Returns what to show, and the sha256 of
/// the release kept. Blocking: run it off the async threads.
fn check(data: &Path) -> (HearthRelease, Option<String>) {
    let mut found = HearthRelease {
        current: current().to_owned(),
        can_apply: cannot_apply(data).is_none(),
        ..Default::default()
    };
    let Some(arch) = arch() else {
        found.text = format!(
            "Hearth publishes releases for amd64 and arm64; this machine is {}.",
            std::env::consts::ARCH
        );
        return (found, None);
    };
    let releases = get(&releases_url(), 4 * 1024 * 1024, true)
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).map_err(|e| e.to_string()))
        .and_then(|list| newest(&list, current(), arch));
    let release = match releases {
        Ok(Some(release)) => release,
        Ok(None) => {
            let _ = std::fs::remove_file(staged(data));
            found.text = format!("Hearth {} is the newest release.", current());
            return (found, None);
        }
        Err(e) => {
            found.text = format!("Could not look for a new Hearth: {e}");
            return (found, None);
        }
    };
    let version = release.version.clone();
    found.latest = Some(version.clone());
    let sum = match get(&release.checksum, 4096, false).map(|text| published_sum(&text)) {
        Ok(Some(sum)) => sum,
        Ok(None) => {
            found.text = format!("Hearth {version} is out, but its checksum file holds no sha256.");
            return (found, None);
        }
        Err(e) => {
            found.text = format!("Hearth {version} is out, but its checksum could not be downloaded: {e}");
            return (found, None);
        }
    };
    // Kept from an earlier check: no need to download it again.
    if !file_matches(&staged(data), &sum) {
        let bytes = match get(&release.tarball, MAX_RELEASE, false) {
            Ok(bytes) => bytes,
            Err(e) => {
                found.text = format!("Hearth {version} is out, but it could not be downloaded: {e}");
                return (found, None);
            }
        };
        if sha256_hex(&bytes) != sum {
            let _ = std::fs::remove_file(staged(data));
            found.text = format!(
                "Hearth {version} was downloaded, but it does not match its published checksum, so it was thrown away."
            );
            return (found, None);
        }
        if let Err(e) = keep(&staged(data), &bytes) {
            found.text = format!("Hearth {version} could not be kept: {e}");
            return (found, None);
        }
    }
    found.ready = true;
    found.text = match cannot_apply(data) {
        None => format!("Hearth {version} is ready to install. Hearth restarts into it, which takes a few seconds."),
        Some(why) => format!("Hearth {version} is out. {why} Run the installer again to update."),
    };
    (found, Some(sum))
}

/// Writes the tarball whole, then renames it into place.
fn keep(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let folder = path.parent().ok_or("no folder")?;
    std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    let temp = path.with_extension("part");
    std::fs::write(&temp, bytes)
        .and_then(|()| std::fs::rename(&temp, path))
        .map_err(|e| {
            let _ = std::fs::remove_file(&temp);
            e.to_string()
        })
}

fn known(shared: &Shared) -> HearthRelease {
    let mut known = shared.release.known.lock().unwrap().clone();
    if known.current.is_empty() {
        known.current = current().to_owned();
        known.can_apply = cannot_apply(&shared.config.data).is_none();
    }
    known
}

pub fn page(shared: &Shared) -> Result<Vec<ServerMsg>, String> {
    Ok(vec![ServerMsg::HearthRelease(known(shared))])
}

/// Checks now and tells every open page.
pub async fn check_now(shared: &Arc<Shared>) -> Result<Vec<ServerMsg>, String> {
    let Ok(_one) = shared.release.checking.try_lock() else {
        return Err("Hearth is already looking for a new release.".into());
    };
    let data = shared.config.data.clone();
    let (found, sum) = tokio::task::spawn_blocking(move || check(&data))
        .await
        .map_err(|_| "The server was interrupted.".to_owned())?;
    *shared.release.sum.lock().unwrap() = sum;
    let version = found.latest.clone().unwrap_or_default();
    // Said once, not after each restart until it is installed.
    if found.ready && shared.db.get(SAID_KEY).as_ref() != Some(&version) {
        shared.db.set(SAID_KEY, &version);
        shared.emit(None, format!("Hearth {version} is out."));
    }
    *shared.release.known.lock().unwrap() = found.clone();
    let _ = shared.wire.send(ServerMsg::HearthRelease(found));
    Ok(Vec::new())
}

/// Has the helper install the checked release and restart the unit.
pub async fn apply(shared: &Arc<Shared>) -> Result<Vec<ServerMsg>, String> {
    let known = known(shared);
    let (true, Some(version)) = (known.ready, known.latest.clone()) else {
        return Err("There is no new Hearth downloaded. Check for one first.".into());
    };
    if let Some(why) = cannot_apply(&shared.config.data) {
        return Err(why);
    }
    let _one = shared
        .release
        .checking
        .try_lock()
        .map_err(|_| "Hearth is still looking for a new release.".to_owned())?;
    let sum = shared.release.sum.lock().unwrap().clone().unwrap_or_default();
    let path = staged(&shared.config.data);
    let checked = path.clone();
    let intact = tokio::task::spawn_blocking(move || file_matches(&checked, &sum))
        .await
        .unwrap_or(false);
    if !intact {
        return Err(format!("The downloaded Hearth {version} is gone or changed. Check for it again."));
    }
    ask(json!({ "op": "update_hearth" }))
        .await
        .map_err(|e| format!("Hearth {version} was not installed: {e}"))?;
    // Installed: a second click must not install it again over the
    // `.prev` copies of the version that worked.
    let _ = std::fs::remove_file(&path);
    *shared.release.sum.lock().unwrap() = None;
    let installing = HearthRelease {
        ready: false,
        text: format!("Installing Hearth {version}. Hearth restarts into it now."),
        ..known
    };
    *shared.release.known.lock().unwrap() = installing.clone();
    let _ = shared.wire.send(ServerMsg::HearthRelease(installing));
    shared.emit(None, format!("Installing Hearth {version}. Hearth restarts into it now."));
    Ok(Vec::new())
}

/// Looks once a day, when systemd runs this install.
pub async fn check_loop(shared: Arc<Shared>) {
    if shared.config.demo || std::env::var_os("INVOCATION_ID").is_none() {
        return;
    }
    loop {
        let _ = check_now(&shared).await;
        tokio::time::sleep(EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, prerelease: bool, draft: bool) -> Value {
        let file = asset("amd64");
        json!({
            "tag_name": tag, "prerelease": prerelease, "draft": draft,
            "assets": [
                { "name": file, "browser_download_url": format!("https://x/{tag}/{file}") },
                { "name": format!("{file}.sha256"), "browser_download_url": format!("https://x/{tag}/{file}.sha256") },
            ],
        })
    }

    #[test]
    fn the_newest_stable_release_above_this_one() {
        let list = json!([
            release("v0.9.0", true, false),
            release("v0.8.0", false, true),
            release("v0.3.0", false, false),
            release("v0.10.0-rc1", false, false),
            release("v0.4.1", false, false),
            release("v0.1.0", false, false),
        ]);
        let found = newest(&list, "0.1.0", "amd64").unwrap().unwrap();
        assert_eq!(found.version, "0.4.1");
        assert_eq!(found.tarball, "https://x/v0.4.1/hearth-linux-amd64.tar.gz");
        assert!(newest(&list, "0.4.1", "amd64").unwrap().is_none(), "nothing newer");
        assert!(newest(&list, "0.1.0", "arm64").unwrap().is_none(), "no arm64 tarball");
        assert!(newest(&json!({}), "0.1.0", "amd64").is_err());
    }

    #[test]
    fn versions_compare_as_numbers() {
        assert!(version("v0.10.0") > version("0.9.3"));
        assert_eq!(version("1.2"), Some(vec![1, 2]));
        assert!(version("1.2.0-beta").is_none() && version("latest").is_none());
    }

    #[test]
    fn the_checksum_is_the_first_word() {
        let sum = sha256_hex(b"hearth");
        let line = format!("{}  hearth-linux-amd64.tar.gz\n", sum.to_uppercase());
        assert_eq!(published_sum(line.as_bytes()), Some(sum));
        assert!(published_sum(b"").is_none() && published_sum(b"abc  x").is_none());
        assert!(published_sum(&[b'g'; 64]).is_none());
    }
}
