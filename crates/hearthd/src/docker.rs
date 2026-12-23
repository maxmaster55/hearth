//! The only place that runs the `docker` command and reads its output.
//!
//! Hearth drives the Docker CLI instead of the engine's socket API: it is
//! the interface people already know, so every action here is a command
//! they could run themselves. `--demo` points this at `fake-docker`, which
//! keeps the same code path.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hearth_proto::{Mount, PortMap};
use serde::Deserialize;
use tokio::process::{Child, Command};

use crate::engine::{self, Kind, Side};

#[derive(Clone)]
pub struct Docker {
    bin: PathBuf,
    /// Extra environment for every command; `fake-docker` finds its state here.
    env: Vec<(String, String)>,
    /// Set once the engine has answered with a new enough API. Empty means
    /// the last look failed, so the next call looks again: the same retry as
    /// a daemon that is not answering yet.
    ready: Arc<Mutex<Option<String>>>,
    /// What answered last, and when. Unlike `ready` this is asked again
    /// after [`KIND_TTL`]: the engine behind a socket can change while
    /// Hearth runs (Docker Engine replacing Kiri's `/var/run/docker.sock`
    /// link), and the fallback can stop answering.
    kind: Arc<Mutex<Option<(Kind, Instant)>>>,
}

/// One container, as `docker inspect` describes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inspected {
    pub id: String,
    pub name: String,
    pub image: String,
    /// The id of the image it was made from. The name can point at a newer
    /// image since.
    pub image_id: String,
    /// "running", "exited", "restarting", "created", "paused", "dead".
    pub state: String,
    pub exit_code: i32,
    pub started_at: String,
    pub restart_policy: String,
    pub restart_count: u32,
    pub labels: HashMap<String, String>,
    pub ports: Vec<PortMap>,
    pub mounts: Vec<Mount>,
    pub env: Vec<(String, String)>,
    pub networks: Vec<String>,
    /// Which socket listed it. Set by the caller that asked.
    pub side: Side,
}

impl Inspected {
    /// What says whether this container's image is out of date: the image
    /// it was made from, not the name, which another app's update can have
    /// moved to a newer one.
    pub fn update_key(&self) -> &str {
        if self.image_id.is_empty() {
            &self.image
        } else {
            &self.image_id
        }
    }

    pub fn label(&self, key: &str) -> Option<&str> {
        self.labels
            .get(key)
            .map(String::as_str)
            .filter(|v| !v.is_empty())
    }
}

/// CPU as a percentage of one core, and memory in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    pub cpu: f32,
    pub mem: u64,
}

/// How long a docker call that only asks a question (version, ps, inspect,
/// stats, a digest) may take: well above a healthy engine's slowest answer.
const RUN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// How long starting, stopping or restarting containers may take. A stop
/// waits out the longest `stop_grace_period` among them, which a database
/// can set to minutes, and giving up early would leave a restore half done.
const ACT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15 * 60);

impl Docker {
    pub fn new(bin: PathBuf, env: Vec<(String, String)>) -> Docker {
        Docker {
            bin,
            env,
            ready: Arc::new(Mutex::new(None)),
            kind: Arc::new(Mutex::new(None)),
        }
    }

    /// The same CLI pointed at another engine with `DOCKER_HOST`.
    pub fn with_host(mut self, host: &str) -> Docker {
        self.env.retain(|(key, _)| key != "DOCKER_HOST");
        self.env.push(("DOCKER_HOST".into(), host.to_owned()));
        self
    }

    /// The `DOCKER_HOST` this CLI is pointed at, if one is set.
    pub fn host(&self) -> Option<String> {
        self.env
            .iter()
            .find(|(key, _)| key == "DOCKER_HOST")
            .map(|(_, value)| value.clone())
            .or_else(|| std::env::var("DOCKER_HOST").ok())
    }

    /// Which engine answers, once one with a new enough API has.
    /// `None` when it is not answering now; a failed look is not kept.
    pub async fn kind(&self) -> Option<Kind> {
        if let Some((kind, at)) = *self.kind.lock().unwrap() {
            if at.elapsed() < KIND_TTL {
                return Some(kind);
            }
        }
        let looked = self.look_kind().await;
        *self.kind.lock().unwrap() = looked.map(|kind| (kind, Instant::now()));
        looked
    }

    async fn look_kind(&self) -> Option<Kind> {
        self.api_version().await.ok()?;
        let text = self
            .run(&["version", "--format", "{{json .}}"])
            .await
            .ok()?;
        let answer: serde_json::Value = serde_json::from_str(text.trim()).ok()?;
        Some(engine::classify(&answer["Server"], self.host().as_deref()))
    }

    pub fn bin(&self) -> &Path {
        &self.bin
    }

    pub fn env(&self) -> &[(String, String)] {
        &self.env
    }

    /// A command ready to run, for callers that stream its output.
    pub fn command(&self, args: &[&str], dir: Option<&Path>) -> Command {
        let mut command = Command::new(&self.bin);
        command
            .args(args)
            .envs(self.env.iter().cloned())
            .stdin(Stdio::null());
        if let Some(dir) = dir {
            command.current_dir(dir);
        }
        command
    }

    /// Runs to completion and returns stdout, or the last line of stderr.
    ///
    /// An engine that accepts the connection and then says nothing (a stuck
    /// shim, a daemon still starting) would otherwise hold the caller for
    /// ever: the app list would stay as it was, with no word that it is old.
    async fn run(&self, args: &[&str]) -> Result<String, String> {
        self.run_within(args, RUN_TIMEOUT).await
    }

    /// `run`, with the deadline the call needs.
    async fn run_within(
        &self,
        args: &[&str],
        limit: std::time::Duration,
    ) -> Result<String, String> {
        let mut command = self.command(args, None);
        command.kill_on_drop(true);
        let out = tokio::time::timeout(limit, command.output())
            .await
            .map_err(|_| format!("docker did not answer in {} seconds", limit.as_secs()))?
            .map_err(|e| format!("cannot run {}: {e}", self.bin.display()))?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(reason(&String::from_utf8_lossy(&out.stderr)).to_owned())
        }
    }

    /// The API version, when the engine is new enough to drive.
    ///
    /// A version that cleared the floor is kept until this process exits, so
    /// a later downgrade of the engine is not noticed. A failed look is not
    /// remembered: the next call tries again, which is how an engine that was
    /// down or too old starts working without restarting Hearth.
    pub async fn api_version(&self) -> Result<String, Engine> {
        if let Some(api) = self.ready.lock().unwrap().clone() {
            return Ok(api);
        }
        let text = self
            .run(&["version", "--format", "{{.Server.APIVersion}}"])
            .await
            .map_err(Engine::Down)?;
        let api = text.trim();
        if api.is_empty() {
            return Err(Engine::Down(
                "the engine returned an empty API version".into(),
            ));
        }
        if !api_at_least(api, MIN_API_VERSION) {
            return Err(Engine::TooOld {
                api: api.to_owned(),
            });
        }
        let api = api.to_owned();
        *self.ready.lock().unwrap() = Some(api.clone());
        Ok(api)
    }

    /// Every container, running or not.
    pub async fn containers(&self) -> Result<Vec<Inspected>, String> {
        self.api_version().await.map_err(|err| err.to_string())?;
        // A container removed between the two calls fails the whole inspect,
        // so that is tried once more before it counts as a failure.
        match self.list().await {
            // "No such object", or "no such object" from Docker 29 on.
            Err(e) if e.to_lowercase().contains("no such") => self.list().await,
            done => done,
        }
    }

    async fn list(&self) -> Result<Vec<Inspected>, String> {
        let ids = self.run(&["ps", "--all", "--quiet", "--no-trunc"]).await?;
        let ids: Vec<&str> = ids.split_whitespace().collect();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut args = vec!["inspect"];
        args.extend(&ids);
        parse_inspect(&self.run(&args).await?)
    }

    pub async fn start(&self, ids: &[String]) -> Result<(), String> {
        self.act("start", ids).await
    }

    pub async fn stop(&self, ids: &[String]) -> Result<(), String> {
        self.act("stop", ids).await
    }

    pub async fn restart(&self, ids: &[String]) -> Result<(), String> {
        self.act("restart", ids).await
    }

    async fn act(&self, verb: &str, ids: &[String]) -> Result<(), String> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut args = vec![verb];
        args.extend(ids.iter().map(String::as_str));
        self.run_within(&args, ACT_TIMEOUT).await.map(drop)
    }

    /// Current use per running container, keyed by full id.
    pub async fn stats(&self) -> Result<HashMap<String, Usage>, String> {
        let out = self
            .run(&[
                "stats",
                "--no-stream",
                "--no-trunc",
                "--format",
                "{{json .}}",
            ])
            .await?;
        Ok(out.lines().filter_map(parse_stats_line).collect())
    }

    /// `docker logs --follow`: stdout and stderr are both the app's output.
    /// `since` leaves out what was printed before that time.
    pub fn follow_logs(
        &self,
        id: &str,
        tail: usize,
        since: Option<&str>,
    ) -> std::io::Result<Child> {
        let tail = tail.to_string();
        let mut args = vec!["logs", "--follow", "--timestamps", "--tail", &tail];
        if let Some(since) = since {
            args.extend(["--since", since]);
        }
        args.push(id);
        self.command(&args, None)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
    }

    /// The registry digests the local copy of `image` was pulled as.
    pub async fn local_digests(&self, image: &str) -> Vec<String> {
        let Ok(out) = self
            .run(&[
                "image",
                "inspect",
                "--format",
                "{{json .RepoDigests}}",
                image,
            ])
            .await
        else {
            return Vec::new();
        };
        let entries: Vec<String> = serde_json::from_str(out.trim()).unwrap_or_default();
        entries
            .into_iter()
            .filter_map(|entry| entry.rsplit_once('@').map(|(_, digest)| digest.to_owned()))
            .collect()
    }

    /// The digest the registry serves for `image` right now. This asks the
    /// registry for the manifest only; nothing is pulled.
    pub async fn remote_digest(&self, image: &str) -> Result<String, String> {
        let out = self
            .run(&[
                "buildx",
                "imagetools",
                "inspect",
                image,
                "--format",
                "{{json .Manifest}}",
            ])
            .await?;
        #[derive(Deserialize)]
        struct Manifest {
            digest: String,
        }
        serde_json::from_str::<Manifest>(out.trim())
            .map(|m| m.digest)
            .map_err(|e| format!("unexpected answer from the registry: {e}"))
    }
}

/// Why a docker command failed, from what it printed to stderr: the last
/// line that says something, since the CLI ends some errors with a
/// "See 'docker --help'" hint after the reason.
pub fn reason(stderr: &str) -> &str {
    stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("See '"))
        .unwrap_or("docker failed without saying why")
}

/// Whether a CLI error means the buildx plugin is not installed, as the
/// docker CLI words it (`'buildx' is not a docker command`) or as a shim
/// that knows no such command would.
pub fn missing_buildx(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    error.contains("buildx")
        && (error.contains("not a docker command") || error.contains("unknown command"))
}

// ---- Parsing ---------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawContainer {
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    image: String,
    #[serde(default)]
    restart_count: u32,
    #[serde(default)]
    state: RawState,
    #[serde(default)]
    config: RawConfig,
    #[serde(default)]
    host_config: RawHostConfig,
    #[serde(default)]
    network_settings: RawNetwork,
    #[serde(default)]
    mounts: Vec<RawMount>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct RawState {
    status: String,
    exit_code: i32,
    started_at: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct RawConfig {
    image: String,
    labels: Option<HashMap<String, String>>,
    env: Option<Vec<String>>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct RawHostConfig {
    restart_policy: RawRestartPolicy,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct RawRestartPolicy {
    name: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct RawNetwork {
    ports: Option<HashMap<String, Option<Vec<RawBinding>>>>,
    networks: Option<HashMap<String, serde_json::Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawBinding {
    #[serde(default)]
    host_port: String,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct RawMount {
    source: String,
    destination: String,
    name: String,
}

/// Variable names whose values are hidden before they leave the server.
const SECRET_HINTS: &[&str] = &["PASS", "SECRET", "TOKEN", "KEY", "CREDENTIAL", "AUTH"];

fn parse_inspect(json: &str) -> Result<Vec<Inspected>, String> {
    let raw: Vec<RawContainer> = serde_json::from_str(json)
        .map_err(|e| format!("cannot read docker inspect output: {e}"))?;
    Ok(raw.into_iter().map(convert).collect())
}

fn convert(raw: RawContainer) -> Inspected {
    let mut ports: Vec<PortMap> = raw
        .network_settings
        .ports
        .unwrap_or_default()
        .into_iter()
        .flat_map(|(key, bindings)| {
            // The key is "8096/tcp"; each binding publishes it on a host port.
            let (container, proto) = key.split_once('/').unwrap_or((&key, "tcp"));
            let container: u16 = container.parse().unwrap_or(0);
            let proto = proto.to_owned();
            bindings
                .unwrap_or_default()
                .into_iter()
                .filter_map(move |binding| {
                    let host = binding.host_port.parse().ok()?;
                    Some(PortMap {
                        host,
                        container,
                        proto: proto.clone(),
                    })
                })
        })
        .collect();
    // IPv4 and IPv6 bindings repeat the same mapping.
    ports.sort_by(|a, b| (a.host, &a.proto).cmp(&(b.host, &b.proto)));
    ports.dedup();

    let env = raw
        .config
        .env
        .unwrap_or_default()
        .into_iter()
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            let upper = key.to_uppercase();
            let secret = SECRET_HINTS.iter().any(|hint| upper.contains(hint));
            let shown = if secret && !value.is_empty() {
                "••••••••".to_owned()
            } else {
                value.to_owned()
            };
            Some((key.to_owned(), shown))
        })
        .collect();

    let mut networks: Vec<String> = raw
        .network_settings
        .networks
        .unwrap_or_default()
        .into_keys()
        .collect();
    networks.sort();

    Inspected {
        id: raw.id,
        name: raw.name.trim_start_matches('/').to_owned(),
        image: raw.config.image,
        image_id: raw.image,
        state: raw.state.status,
        exit_code: raw.state.exit_code,
        started_at: raw.state.started_at,
        restart_policy: raw.host_config.restart_policy.name,
        restart_count: raw.restart_count,
        labels: raw.config.labels.unwrap_or_default(),
        ports,
        mounts: raw
            .mounts
            .into_iter()
            .map(|m| Mount {
                // A named volume is better known by its name than its path.
                source: if m.name.is_empty() { m.source } else { m.name },
                target: m.destination,
            })
            .collect(),
        env,
        networks,
        side: Side::Main,
    }
}

/// How long [`Docker::kind`] trusts its last look.
const KIND_TTL: Duration = Duration::from_secs(30);

/// Oldest Engine API Hearth will drive (`Server.APIVersion`).
///
/// Docker 20.10 is API 1.41. The installer refuses anything older (phase 13,
/// the same line CasaOS draws), and 1.41 is where the inspect, stats, and
/// compose output Hearth reads settled into the shape it parses. Kiri 0.2.1
/// answers 1.47, so it clears the floor.
pub const MIN_API_VERSION: &str = "1.41";

/// Why the engine cannot be driven right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Engine {
    /// The daemon is not there, or did not answer. The string is its own words.
    Down(String),
    /// It answered, and the API is older than [`MIN_API_VERSION`].
    TooOld { api: String },
}

impl std::fmt::Display for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Engine::Down(reason) => f.write_str(reason),
            Engine::TooOld { api } => write!(
                f,
                "Docker API {api} is too old; Hearth needs {MIN_API_VERSION} or newer."
            ),
        }
    }
}

/// `got` is at least `min`. Both are `major.minor`, compared as numbers,
/// so `1.100` is newer than `1.47`.
fn api_at_least(got: &str, min: &str) -> bool {
    fn parts(version: &str) -> Option<(u64, u64)> {
        let (major, minor) = version.split_once('.')?;
        Some((major.parse().ok()?, minor.parse().ok()?))
    }
    match (parts(got), parts(min)) {
        (Some(got), Some(min)) => got >= min,
        _ => false,
    }
}

/// One line of `docker stats --format '{{json .}}'`.
fn parse_stats_line(line: &str) -> Option<(String, Usage)> {
    #[derive(Deserialize)]
    struct Raw {
        #[serde(rename = "ID")]
        id: String,
        #[serde(rename = "CPUPerc", default)]
        cpu: String,
        #[serde(rename = "MemUsage", default)]
        mem: String,
    }
    let raw: Raw = serde_json::from_str(line).ok()?;
    let cpu = raw.cpu.trim_end_matches('%').trim().parse().unwrap_or(0.0);
    // "50.3MiB / 15.6GiB": the part before the slash is what is in use.
    // Memory is binary (KiB). An unknown unit, or "--", is not zero.
    let mem = parse_size(raw.mem.split('/').next().unwrap_or(""))?;
    Some((raw.id, Usage { cpu, mem }))
}

/// "50.3MiB", "1.2GiB", "812kB" or "0B" as bytes.
///
/// `KiB`/`MiB`/`GiB` are binary and `kB`/`MB`/`GB` are decimal, which is how
/// `docker stats` prints memory versus network and block IO. A unit this
/// does not know, including `--`, is [`None`] so a container is left out of
/// the sample instead of recorded as a made-up size.
fn parse_size(text: &str) -> Option<u64> {
    let text = text.trim();
    let split = text.find(|c: char| !(c.is_ascii_digit() || c == '.'))?;
    if split == 0 {
        return None;
    }
    let number: f64 = text[..split].parse().ok()?;
    let factor = match text[split..].trim() {
        "B" => 1.0,
        "kB" | "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        "KiB" => 1024.0,
        "MiB" => 1024.0 * 1024.0,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        "TiB" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((number * factor) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    const INSPECT: &str = r#"[{
        "Id": "3f2a9c", "Name": "/jellyfin", "Image": "sha256:77", "RestartCount": 2,
        "State": {"Status": "running", "ExitCode": 0, "StartedAt": "2026-11-14T20:00:00Z"},
        "Config": {
            "Image": "jellyfin/jellyfin:latest",
            "Labels": {"com.docker.compose.project": "media"},
            "Env": ["TZ=Africa/Cairo", "API_KEY=abc123", "EMPTY_TOKEN=", "NOEQUALS"]
        },
        "HostConfig": {"RestartPolicy": {"Name": "unless-stopped"}},
        "NetworkSettings": {
            "Ports": {
                "8096/tcp": [{"HostIp": "0.0.0.0", "HostPort": "8096"}, {"HostIp": "::", "HostPort": "8096"}],
                "1900/udp": null
            },
            "Networks": {"media_default": {}}
        },
        "Mounts": [
            {"Type": "bind", "Source": "/srv/media", "Destination": "/media"},
            {"Type": "volume", "Name": "jf_config", "Source": "/var/lib/docker/volumes/jf_config/_data", "Destination": "/config"}
        ]
    }, {"Id": "bare"}]"#;

    #[test]
    fn a_missing_buildx_plugin_is_recognised() {
        assert!(super::missing_buildx(
            "docker: 'buildx' is not a docker command.\nSee 'docker --help'"
        ));
        assert!(super::missing_buildx(
            "unknown command \"buildx\" for \"docker\""
        ));
        assert!(!super::missing_buildx("manifest unknown"));
    }

    #[test]
    fn inspect_output_is_understood() {
        let list = parse_inspect(INSPECT).unwrap();
        let c = &list[0];
        assert_eq!(
            (c.name.as_str(), c.state.as_str(), c.restart_count),
            ("jellyfin", "running", 2)
        );
        assert_eq!(c.label("com.docker.compose.project"), Some("media"));
        assert_eq!((c.image.as_str(), c.update_key()), ("jellyfin/jellyfin:latest", "sha256:77"));
        assert_eq!(
            c.ports,
            [PortMap {
                host: 8096,
                container: 8096,
                proto: "tcp".into()
            }]
        );
        assert_eq!(
            c.mounts[1],
            Mount {
                source: "jf_config".into(),
                target: "/config".into()
            }
        );
        assert_eq!(c.restart_policy, "unless-stopped");
        assert_eq!(c.networks, ["media_default"]);
        // A container with almost nothing set still parses.
        assert_eq!(list[1].id, "bare");
        assert!(list[1].ports.is_empty() && list[1].labels.is_empty());
    }

    #[test]
    fn secrets_in_the_environment_are_masked() {
        let list = parse_inspect(INSPECT).unwrap();
        let env: HashMap<_, _> = list[0].env.iter().cloned().collect();
        assert_eq!(env["TZ"], "Africa/Cairo");
        assert_eq!(env["API_KEY"], "••••••••");
        assert_eq!(env["EMPTY_TOKEN"], "");
        assert!(!env.contains_key("NOEQUALS"));
    }

    #[test]
    fn stats_lines_are_understood() {
        let line = r#"{"BlockIO":"0B / 0B","CPUPerc":"12.50%","Container":"3f2a9c","ID":"3f2a9c","MemPerc":"1.2%","MemUsage":"50.5MiB / 15.6GiB","Name":"jellyfin","NetIO":"1kB / 2kB","PIDs":"12"}"#;
        let (id, usage) = parse_stats_line(line).unwrap();
        assert_eq!(id, "3f2a9c");
        assert_eq!(usage.cpu, 12.5);
        assert_eq!(usage.mem, (50.5 * 1024.0 * 1024.0) as u64);
        assert!(parse_stats_line("not json").is_none());
        assert!(parse_stats_line(r#"{"ID":"x","CPUPerc":"0%","MemUsage":"-- / --"}"#).is_none());
    }

    #[test]
    fn sizes() {
        assert_eq!(parse_size("0B"), Some(0));
        assert_eq!(parse_size("812kB"), Some(812_000));
        assert_eq!(parse_size("456KiB"), Some(456 * 1024));
        assert_eq!(parse_size(" 1.5GiB "), Some(1_610_612_736));
        assert_eq!(parse_size("garbage"), None);
        assert_eq!(parse_size("--"), None);
        assert_eq!(parse_size("1.5XB"), None);
        assert_eq!(parse_size("12"), None);
    }

    #[test]
    fn api_versions_compare_numerically() {
        assert!(api_at_least("1.47", MIN_API_VERSION));
        assert!(api_at_least("1.41", "1.41"));
        assert!(api_at_least("1.100", "1.47"));
        assert!(api_at_least("1.57", "1.47"));
        assert!(!api_at_least("1.40", MIN_API_VERSION));
        assert!(!api_at_least("1.9", "1.41"));
        assert!(!api_at_least("nope", "1.41"));
    }
}
