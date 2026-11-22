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
use serde_json::{json, Value};

use crate::privileged::ask;
use crate::Shared;

/// This repository's releases.
const RELEASES: &str = "https://api.github.com/repos/maxmaster55/hearth/releases";
/// Where the installer puts things; an update replaces them there.
const INSTALLED_BIN: &str = "/usr/local/bin/hearthd";
const INSTALLED_DATA: &str = "/var/lib/hearth";
/// Where the helper takes a checked tarball from: `update/` in the data
/// folder, which is `hearth`'s home.
const STAGED: &str = "update/hearth.tar.gz";
const MAX_TARBALL: u64 = 256 * 1024 * 1024;
/// How often a running install looks for a new release.
const EVERY: Duration = Duration::from_secs(24 * 3600);

/// What is known now, and the one check that may run at a time.
#[derive(Default)]
pub struct State {
    known: Mutex<HearthRelease>,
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

/// Whether `bytes` hash to the first word of a `sha256sum` line.
fn checksum_matches(bytes: &[u8], published: &str) -> bool {
    let want = published.split_whitespace().next().unwrap_or("");
    want.len() == 64 && sha256_hex(bytes).eq_ignore_ascii_case(want)
}

fn get(url: &str, limit: u64) -> Result<Vec<u8>, String> {
    // Plain http only to this machine, where tests serve fake releases.
    let local = url.starts_with("http://127.0.0.1:") || url.starts_with("http://localhost:");
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(!local)
        .timeout_global(Some(Duration::from_secs(300)))
        .user_agent(format!("hearth/{}", current()))
        .build()
        .into();
    let mut response = agent
        .get(url)
        .header("Accept", "application/vnd.github+json")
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
    let layout = exe.as_deref() == Some(Path::new(INSTALLED_BIN))
        && data.canonicalize().ok().as_deref() == Some(Path::new(INSTALLED_DATA));
    if !systemd {
        Some("Hearth was not started by systemd, so there is no unit to restart into the new version.".into())
    } else if !layout {
        Some(format!(
            "This Hearth does not run from {INSTALLED_BIN} with its data in {INSTALLED_DATA}, where scripts/install.sh puts it, so it is not replaced from here."
        ))
    } else {
        None
    }
}

fn staged(data: &Path) -> PathBuf {
    data.join(STAGED)
}

/// Looks for a newer release and downloads it. Blocking: run it off the
/// async threads.
fn check(data: &Path) -> HearthRelease {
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
        return found;
    };
    let releases = get(&releases_url(), 4 * 1024 * 1024)
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).map_err(|e| e.to_string()))
        .and_then(|list| newest(&list, current(), arch));
    let release = match releases {
        Ok(Some(release)) => release,
        Ok(None) => {
            let _ = std::fs::remove_file(staged(data));
            found.text = format!("Hearth {} is the newest release.", current());
            return found;
        }
        Err(e) => {
            found.text = format!("Could not look for a new Hearth: {e}");
            return found;
        }
    };
    found.latest = Some(release.version.clone());
    let downloaded = get(&release.tarball, MAX_TARBALL).and_then(|bytes| {
        let published = get(&release.checksum, 4096)?;
        Ok((bytes, published))
    });
    let (bytes, published) = match downloaded {
        Ok(pair) => pair,
        Err(e) => {
            found.text = format!("Hearth {} is out, but it could not be downloaded: {e}", release.version);
            return found;
        }
    };
    if !checksum_matches(&bytes, &String::from_utf8_lossy(&published)) {
        let _ = std::fs::remove_file(staged(data));
        found.text = format!(
            "Hearth {} was downloaded, but it does not match its published checksum, so it was thrown away.",
            release.version
        );
        return found;
    }
    if let Err(e) = keep(&staged(data), &bytes) {
        found.text = format!("Hearth {} could not be kept: {e}", release.version);
        return found;
    }
    found.ready = true;
    found.text = match cannot_apply(data) {
        None => format!("Hearth {} is ready to install. Hearth restarts into it, which takes a few seconds.", release.version),
        Some(why) => format!("Hearth {} is out. {why} Run scripts/install.sh again to update.", release.version),
    };
    found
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
    let found = tokio::task::spawn_blocking(move || check(&data))
        .await
        .map_err(|_| "The server was interrupted.".to_owned())?;
    if found.ready && !shared.release.known.lock().unwrap().ready {
        shared.emit(None, format!("Hearth {} is out.", found.latest.clone().unwrap_or_default()));
    }
    *shared.release.known.lock().unwrap() = found.clone();
    let _ = shared.wire.send(ServerMsg::HearthRelease(found));
    Ok(Vec::new())
}

/// Has the helper install the checked release and restart the unit.
pub async fn apply(shared: &Arc<Shared>) -> Result<Vec<ServerMsg>, String> {
    let known = known(shared);
    let (true, Some(version)) = (known.ready, known.latest) else {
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
    if !staged(&shared.config.data).is_file() {
        return Err("The downloaded Hearth is gone. Check for it again.".into());
    }
    ask(json!({ "op": "update_hearth" }))
        .await
        .map_err(|e| format!("Hearth {version} was not installed: {e}"))?;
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
        assert!(checksum_matches(b"hearth", &format!("{sum}  hearth-linux-amd64.tar.gz\n")));
        assert!(!checksum_matches(b"hearth!", &format!("{sum}  x")));
        assert!(!checksum_matches(b"hearth", ""));
    }
}
