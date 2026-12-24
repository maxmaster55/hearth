//! A stand-in for the `docker` command. It answers the subcommands Hearth
//! uses, in Docker's own output formats, and keeps its containers in
//! `$FAKE_DOCKER_STATE/state.json`. `hearthd --demo` runs against it, so the
//! demo and the tests exercise the same code path as a real server.
//!
//! An image whose name contains "fail" cannot be started, to show what a
//! failed install looks like.
//!
//! `FAKE_DOCKER_ENGINE=kiri` answers as Kiri: `version` names Kiri and lists
//! no containerd, and `compose up` refuses a GPU with Kiri's own wording.
//! `hearthd --demo` runs a second copy as the fallback engine with
//! `FAKE_DOCKER_ROLE=fallback`; that copy is always Docker Engine, and
//! `FAKE_DOCKER_FALLBACK_DOWN=1` makes it the one that is not answering.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hearth_kit::rfc3339;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Clone, Serialize, Deserialize)]
struct Container {
    id: String,
    name: String,
    image: String,
    running: bool,
    exit_code: i32,
    started_at: u64,
    labels: BTreeMap<String, String>,
    /// (host, container)
    ports: Vec<(u16, u16)>,
    env: Vec<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct State {
    containers: Vec<Container>,
    /// Images the pretend registry has a newer build of.
    outdated: Vec<String>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A stable 64-hex-digit string for `text`, standing in for ids and digests.
fn hex(text: &str) -> String {
    let mut out = String::new();
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for round in 0..4u8 {
        for byte in text.bytes().chain([round]) {
            h = (h ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
        }
        out.push_str(&format!("{h:016x}"));
    }
    out
}

fn state_path() -> PathBuf {
    let dir = std::env::var_os("FAKE_DOCKER_STATE")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("fake-docker"));
    let _ = std::fs::create_dir_all(&dir);
    dir.join("state.json")
}

fn load() -> State {
    match std::fs::read_to_string(state_path()) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
        Err(_) => {
            // The fallback starts empty: it only runs what Kiri refused.
            let state = if fallback() { State::default() } else { seed() };
            save(&state);
            state
        }
    }
}

fn save(state: &State) {
    let path = state_path();
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    if std::fs::write(&temp, serde_json::to_vec_pretty(state).unwrap()).is_ok() {
        let _ = std::fs::rename(temp, path);
    }
}

fn lone(name: &str, image: &str, port: u16, running: bool) -> Container {
    Container {
        id: hex(name),
        name: name.into(),
        image: image.into(),
        running,
        exit_code: 0,
        started_at: now() - 86_400,
        labels: BTreeMap::new(),
        ports: vec![(port, port)],
        env: vec!["TZ=Etc/UTC".into(), "PUID=1000".into()],
    }
}

/// What a home server might already be running when Hearth first looks.
fn seed() -> State {
    let mut containers = vec![
        lone("jellyfin", "jellyfin/jellyfin:latest", 8096, true),
        lone("nextcloud", "nextcloud:30", 8080, true),
        lone(
            "home-assistant",
            "homeassistant/home-assistant:stable",
            8123,
            true,
        ),
        lone("pihole", "pihole/pihole:latest", 8053, true),
        lone(
            "qbittorrent",
            "lscr.io/linuxserver/qbittorrent:latest",
            8090,
            false,
        ),
        lone("vaultwarden", "vaultwarden/server:latest", 8222, true),
        lone("syncthing", "syncthing/syncthing:latest", 8384, true),
    ];
    // One Compose project with two containers, made somewhere else.
    for (service, image, port) in [
        (
            "server",
            "ghcr.io/immich-app/immich-server:release",
            Some(2283),
        ),
        ("database", "postgres:16", None),
    ] {
        let mut c = lone(
            &format!("immich-{service}-1"),
            image,
            port.unwrap_or(0),
            true,
        );
        if port.is_none() {
            c.ports.clear();
            c.env.push("POSTGRES_PASSWORD=not-a-real-secret".into());
        }
        c.labels
            .insert("com.docker.compose.project".into(), "immich".into());
        c.labels
            .insert("com.docker.compose.service".into(), service.into());
        c.labels.insert(
            "com.docker.compose.project.working_dir".into(),
            "/opt/immich".into(),
        );
        containers.push(c);
    }
    State {
        containers,
        outdated: vec!["pihole/pihole:latest".into(), "nextcloud:30".into()],
    }
}

fn inspect(c: &Container) -> Value {
    let ports: serde_json::Map<String, Value> = c
        .ports
        .iter()
        .map(|(host, inside)| {
            (
                format!("{inside}/tcp"),
                json!([{ "HostIp": "0.0.0.0", "HostPort": host.to_string() }]),
            )
        })
        .collect();
    json!({
        "Id": c.id,
        "Name": format!("/{}", c.name),
        "RestartCount": 0,
        "State": {
            "Status": if c.running { "running" } else { "exited" },
            "Running": c.running,
            "ExitCode": c.exit_code,
            "StartedAt": rfc3339(c.started_at),
        },
        "Config": { "Image": c.image, "Labels": c.labels, "Env": c.env },
        "HostConfig": { "RestartPolicy": { "Name": "unless-stopped" } },
        "NetworkSettings": { "Ports": ports, "Networks": { "bridge": {} } },
        "Mounts": [{ "Type": "bind", "Source": format!("/srv/{}", c.name), "Destination": "/config" }],
    })
}

fn fail(message: &str) -> ! {
    fail_code(1, message)
}

fn fail_code(code: i32, message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(code);
}

fn pause(ms: u64) {
    let _ = std::io::stdout().flush();
    std::thread::sleep(Duration::from_millis(ms));
}

/// Docker 27.2 speaks API 1.47. 27.0.0 would be 1.46, so the two stay paired.
const ENGINE_VERSION: &str = "27.2.0";
const API_VERSION: &str = "1.47";

/// `FAKE_DOCKER_API`, or the file `$FAKE_DOCKER_STATE/api` when that exists,
/// so a test can raise the reported version while Hearth is still running.
fn reported_api() -> String {
    if let Some(dir) = std::env::var_os("FAKE_DOCKER_STATE") {
        if let Ok(text) = std::fs::read_to_string(std::path::Path::new(&dir).join("api")) {
            let text = text.trim();
            if !text.is_empty() {
                return text.to_owned();
            }
        }
    }
    std::env::var("FAKE_DOCKER_API").unwrap_or_else(|_| API_VERSION.to_owned())
}

/// `docker version --format` / `-f`, for the few templates Hearth asks.
///
/// This is not a Go template engine. It fills the fields above, prints
/// `{{json .}}` as one object, and otherwise copies the failures Docker 29
/// prints: an unclosed `{{` exits 64, and an unknown field exits 1 with
/// `can't evaluate field … in type system.versionInfo`.
fn version_output(format: Option<&str>) -> Result<String, (i32, String)> {
    let Some(format) = format else {
        return Ok(ENGINE_VERSION.to_owned());
    };
    let trimmed = format.trim();
    if trimmed == "{{json .}}" || trimmed == "{{ json . }}" {
        return Ok(serde_json::json!({
            "Client": {"Version": ENGINE_VERSION, "ApiVersion": reported_api()},
            "Server": server_version(),
        })
        .to_string());
    }
    let mut rendered = String::new();
    let mut rest = format;
    while let Some(start) = rest.find("{{") {
        rendered.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            return Err((
                64,
                "template parsing error: template: version:1: unclosed action".into(),
            ));
        };
        let field = after[..end].trim();
        // Column of the field in the whole template. `start` is this `{{`
        // inside `rest`; the field text begins at the first non-space after it.
        let field_at =
            format.len() - rest.len() + start + 2 + after.len() - after.trim_start().len();
        rendered.push_str(&version_field(field, field_at)?);
        rest = &after[end + 2..];
    }
    rendered.push_str(rest);
    Ok(rendered)
}

/// One `.Server.APIVersion`-style field. `ApiVersion` is not a field; the
/// template name is `APIVersion`. The error names the segment that failed
/// (`.Server.Nope` reports `Nope`) and the column of the `.` before it,
/// which is what Docker 29 prints (`1:2` for `{{.Nope}}`, `1:9` for
/// `{{.Server.Nope}}`).
fn version_field(field: &str, field_at: usize) -> Result<String, (i32, String)> {
    let segments: Vec<&str> = field
        .trim()
        .trim_start_matches('.')
        .split('.')
        .filter(|part| !part.is_empty())
        .collect();
    let fail = |segment: &str, ty: &str| {
        let column = field_at + field.rfind(&format!(".{segment}")).unwrap_or(0);
        (
            1,
            format!(
                "template: version:1:{column}: executing \"version\" at <{field}>: can't evaluate field {segment} in type {ty}"
            ),
        )
    };
    let (root, rest) = match segments.split_first() {
        Some((root, rest)) => (*root, rest),
        None => return Err(fail(field, "system.versionInfo")),
    };
    let parent = match root {
        "Server" => "*system.serverVersion",
        // No pointer star: that is how Docker prints the client type.
        "Client" => "system.clientVersion",
        _ => return Err(fail(root, "system.versionInfo")),
    };
    match rest {
        ["APIVersion"] => Ok(reported_api()),
        ["Version"] => Ok(ENGINE_VERSION.to_owned()),
        [segment, ..] => Err(fail(segment, parent)),
        [] => Err(fail(root, "system.versionInfo")),
    }
}

/// The value after `flag` in `args`.
fn option<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter()
        .position(|a| a == flag)
        .and_then(|i| args.get(i + 1))
        .map(String::as_str)
}

/// Arguments that are neither flags nor the value of one of `valued` flags.
fn positional<'a>(args: &'a [String], valued: &[&str]) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut skip = false;
    for arg in args {
        if skip {
            skip = false;
        } else if valued.contains(&arg.as_str()) {
            skip = true;
        } else if !arg.starts_with('-') {
            out.push(arg.as_str());
        }
    }
    out
}

fn find<'a>(state: &'a mut State, reference: &str) -> &'a mut Container {
    match state
        .containers
        .iter_mut()
        .find(|c| c.id == reference || c.name == reference)
    {
        Some(container) => container,
        None => fail(&format!(
            "Error response from daemon: No such container: {reference}"
        )),
    }
}

fn main() {
    // A daemon that is not there fails every subcommand the same way.
    // The file `$FAKE_DOCKER_STATE/down` does it for as long as it is there.
    if env_is("FAKE_DOCKER_DOWN", "1")
        || state_path().with_file_name("down").exists()
        || (fallback() && env_is("FAKE_DOCKER_FALLBACK_DOWN", "1"))
    {
        fail("Cannot connect to the Docker daemon at unix:///var/run/docker.sock. Is the docker daemon running?");
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or_default();
    let mut state = load();
    match args.first().map(String::as_str) {
        Some("version") => {
            let format = option(rest, "--format").or_else(|| option(rest, "-f"));
            match version_output(format) {
                Ok(line) => println!("{line}"),
                Err((code, message)) => fail_code(code, &message),
            }
        }
        Some("ps") => {
            for c in &state.containers {
                println!("{}", c.id);
            }
        }
        Some("inspect") => {
            let found: Vec<Value> = positional(rest, &[])
                .iter()
                .map(|r| inspect(find(&mut state, r)))
                .collect();
            println!("{}", serde_json::to_string(&found).unwrap());
        }
        Some(verb @ ("start" | "stop" | "restart")) => {
            for reference in positional(rest, &[]) {
                pause(250);
                let c = find(&mut state, reference);
                if verb != "start" && c.image.contains("stubborn") {
                    fail(&format!("Error response from daemon: cannot {verb} container {reference}: permission denied"));
                }
                c.running = verb != "stop";
                if c.running {
                    c.started_at = now();
                }
                c.exit_code = 0;
                println!("{reference}");
            }
            save(&state);
        }
        Some("stats") => {
            let tick = now() / 5;
            for c in state.containers.iter().filter(|c| c.running) {
                // Wanders, but stays recognisably the same app.
                let seed =
                    u64::from_str_radix(&hex(&format!("{}{tick}", c.id))[..8], 16).unwrap_or(0);
                let base = u64::from_str_radix(&c.id[..4], 16).unwrap_or(0);
                let cpu = (base % 9) as f64 + (seed % 300) as f64 / 100.0;
                let mem = 40.0 + (base % 500) as f64 + (seed % 40) as f64 / 10.0;
                let line = json!({
                    "ID": c.id, "Container": c.id, "Name": c.name,
                    "CPUPerc": format!("{cpu:.2}%"), "MemUsage": format!("{mem:.1}MiB / 15.6GiB"),
                    "MemPerc": "1.00%", "NetIO": "1.2MB / 800kB", "BlockIO": "0B / 0B", "PIDs": "12",
                });
                println!("{line}");
            }
        }
        Some("logs") => {
            let reference = positional(rest, &["--tail", "--since"])
                .first()
                .copied()
                .unwrap_or_else(|| fail("\"docker logs\" requires exactly 1 argument."));
            let tail: u64 = option(rest, "--tail")
                .and_then(|t| t.parse().ok())
                .unwrap_or(20)
                .min(40);
            let c = find(&mut state, reference).clone();
            const LINES: [&str; 6] = [
                "request handled in 12 ms",
                "health check passed",
                "scheduled task finished",
                "cache refreshed",
                "connection accepted from 192.168.1.42",
                "configuration reloaded",
            ];
            let line = |i: u64, at: u64| {
                println!("{} [{}] {}", rfc3339(at), c.name, LINES[(i % 6) as usize])
            };
            for i in 0..tail {
                line(i, now() - (tail - i) * 30);
            }
            if !c.running {
                println!(
                    "{} [{}] received stop signal, shutting down",
                    rfc3339(now()),
                    c.name
                );
                return;
            }
            // Follow: one line every two seconds until Hearth stops listening.
            for i in tail.. {
                pause(2_000);
                line(i, now());
                if std::io::stdout().flush().is_err() {
                    return;
                }
            }
        }
        Some("image") => {
            let image = rest.last().map(String::as_str).unwrap_or_default();
            let repo = image.rsplit_once(':').map_or(image, |(repo, _)| repo);
            println!("{}", json!([format!("{repo}@sha256:{}", hex(image))]));
        }
        // `FAKE_DOCKER_NO_BUILDX=1` acts out a CLI without the plugin.
        Some("buildx") if std::env::var_os("FAKE_DOCKER_NO_BUILDX").is_some() => {
            fail("docker: 'buildx' is not a docker command.\nSee 'docker --help'")
        }
        Some("buildx") => {
            let image = positional(rest, &["--format"])
                .get(2)
                .copied()
                .unwrap_or_default();
            let seed = if state.outdated.iter().any(|i| i == image) {
                format!("{image}-newer")
            } else {
                image.to_owned()
            };
            println!(
                "{}",
                json!({ "mediaType": "application/vnd.oci.image.index.v1+json", "digest": format!("sha256:{}", hex(&seed)), "size": 1609 })
            );
        }
        Some("compose") => compose(rest, &mut state),
        Some("run") => run_container(rest),
        Some("exec") => {
            let reference = positional(rest, &[]).first().copied().unwrap_or_default();
            let name = find(&mut state, reference).name.clone();
            println!("This is a simulated container ({name}). The shell below runs on the host.");
            use std::os::unix::process::CommandExt;
            let error = std::process::Command::new("sh").exec();
            fail(&format!("cannot start a shell: {error}"));
        }
        other => fail(&format!("fake-docker: unsupported command {other:?}")),
    }
}

/// `docker run --rm --network none --volume HOST:IN[:ro]... IMAGE CMD...`,
/// the throwaway containers hearthd does root's file work in.
///
/// The command runs here, in a user namespace where this user is root
/// (`unshare --map-root-user`). That gets past permission bits on this
/// user's own files the way root gets past them on anyone's, and the
/// checks make files refuse hearthd with chmod. Paths under a volume are
/// put back to the host's, this user's `uid:gid` becomes the namespace's
/// `0:0`, and BusyBox runs the command when it is installed, as in the
/// real image. A volume's `:ro` is not enforced.
///
/// The file `$FAKE_DOCKER_STATE/no-image` acts out an image that is not
/// there and cannot be pulled.
fn run_container(args: &[String]) -> ! {
    let mut volumes = Vec::new();
    let mut at = 0;
    while let Some(flag) = args.get(at).filter(|a| a.starts_with('-')) {
        match flag.as_str() {
            "--volume" | "-v" => {
                let spec = args
                    .get(at + 1)
                    .unwrap_or_else(|| fail("flag needs an argument: --volume"));
                let mut parts = spec.split(':');
                match (parts.next(), parts.next()) {
                    (Some(host), Some(inside)) => {
                        volumes.push((host.to_owned(), inside.to_owned()))
                    }
                    _ => fail_code(125, &format!("docker: invalid spec: {spec}")),
                }
                at += 2;
            }
            "--network" => at += 2,
            _ => at += 1,
        }
    }
    let image = args
        .get(at)
        .unwrap_or_else(|| fail("\"docker run\" requires at least 1 argument."));
    let no_image = state_path().with_file_name("no-image");
    if no_image.exists() {
        eprintln!("Unable to find image '{image}' locally");
        fail_code(125, "docker: Error response from daemon: Get \"https://registry-1.docker.io/v2/\": dial tcp: lookup registry-1.docker.io: no such host.\nSee 'docker run --help'.");
    }
    let own = {
        use std::os::unix::fs::MetadataExt;
        let me = std::fs::metadata("/proc/self").unwrap_or_else(|e| fail(&e.to_string()));
        format!("{}:{}", me.uid(), me.gid())
    };
    let host_path = |arg: &String| {
        volumes
            .iter()
            .filter_map(|(host, inside)| {
                let rest = arg.strip_prefix(inside.as_str())?;
                (rest.is_empty() || rest.starts_with('/'))
                    .then(|| (inside.len(), format!("{host}{rest}")))
            })
            .max()
            .map(|(_, path)| path)
    };
    let command: Vec<String> = args[at + 1..]
        .iter()
        .map(|arg| match host_path(arg) {
            Some(path) => path,
            None if *arg == own => "0:0".to_owned(),
            None => arg.clone(),
        })
        .collect();
    let mut run = std::process::Command::new("unshare");
    run.arg("--map-root-user");
    if std::process::Command::new("busybox")
        .arg("true")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        run.arg("busybox");
    }
    let status = run
        .args(&command)
        .status()
        .unwrap_or_else(|e| fail_code(125, &format!("docker: cannot start unshare: {e}")));
    std::process::exit(status.code().unwrap_or(1));
}

#[derive(Deserialize)]
struct ComposeFile {
    #[serde(default)]
    services: BTreeMap<String, Service>,
}

#[derive(Deserialize)]
struct Service {
    image: Option<String>,
    container_name: Option<String>,
    #[serde(default)]
    ports: Vec<Value>,
    #[serde(default)]
    environment: Value,
    #[serde(default)]
    gpus: Value,
    #[serde(default)]
    deploy: Value,
}

impl Service {
    /// `gpus:`, or a device reservation, which Kiri refuses.
    fn device_request(&self) -> bool {
        !self.gpus.is_null()
            || self.deploy["resources"]["reservations"]["devices"]
                .as_array()
                .is_some_and(|devices| !devices.is_empty())
    }
}

fn env_is(name: &str, value: &str) -> bool {
    std::env::var(name).ok().as_deref() == Some(value)
}

/// Whether this copy is hearthd's fallback engine.
fn fallback() -> bool {
    env_is("FAKE_DOCKER_ROLE", "fallback")
}

/// Whether this fake answers as Kiri. The fallback never does.
fn kiri() -> bool {
    env_is("FAKE_DOCKER_ENGINE", "kiri") && !fallback()
}

/// The `Server` part of `docker version`, as each engine describes itself.
fn server_version() -> Value {
    if kiri() {
        json!({
            "Version": "0.2.1", "ApiVersion": reported_api(),
            "Platform": {"Name": "Kiri"},
            "Components": [{"Name": "kiri", "Version": "0.2.1"}],
        })
    } else {
        json!({
            "Version": ENGINE_VERSION, "ApiVersion": reported_api(),
            "Platform": {"Name": "Docker Engine - Community"},
            "Components": [
                {"Name": "Engine", "Version": ENGINE_VERSION},
                {"Name": "containerd", "Version": "1.7.22"},
                {"Name": "runc", "Version": "1.1.14"},
            ],
        })
    }
}

/// "8096:8096", "127.0.0.1:53:53/udp" or 8096 as (host, container).
fn port(value: &Value) -> Option<(u16, u16)> {
    let text = match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Object(map) => format!(
            "{}:{}",
            map.get("published")?.to_string().trim_matches('"'),
            map.get("target")?
        ),
        _ => return None,
    };
    let text = text.split('/').next()?;
    let mut parts = text.rsplit(':');
    let inside = parts.next()?.parse().ok()?;
    let host = parts.next().and_then(|h| h.parse().ok()).unwrap_or(inside);
    Some((host, inside))
}

fn compose(args: &[String], state: &mut State) {
    let project = option(args, "--project-name")
        .unwrap_or_else(|| fail("fake-docker: compose needs --project-name"));
    let file = option(args, "--file").unwrap_or_else(|| fail("fake-docker: compose needs --file"));
    let verb = positional(args, &["--project-name", "--file"])
        .first()
        .copied()
        .unwrap_or_default();
    let text = std::fs::read_to_string(file).unwrap_or_else(|e| fail(&format!("open {file}: {e}")));
    let parsed: ComposeFile =
        serde_yaml_ng::from_str(&text).unwrap_or_else(|e| fail(&format!("yaml: {e}")));
    let belongs = |c: &Container| {
        c.labels
            .get("com.docker.compose.project")
            .map(String::as_str)
            == Some(project)
    };
    match verb {
        "pull" => {
            for (name, service) in &parsed.services {
                let image = service.image.clone().unwrap_or_default();
                println!(" {name} Pulling");
                pause(500);
                for layer in ["a1b2c3d4e5f6", "0f9e8d7c6b5a"] {
                    println!(" {layer} Download complete");
                    pause(350);
                }
                println!(" {name} Pulled");
                state.outdated.retain(|i| *i != image);
            }
        }
        "up" => {
            if kiri() {
                if let Some(name) = parsed
                    .services
                    .iter()
                    .find(|(_, s)| s.device_request())
                    .map(|(n, _)| n)
                {
                    fail(&format!("Error response from daemon: Kiri does not support device requests yet (service {name})"));
                }
            }
            state.containers.retain(|c| !belongs(c));
            for (name, service) in &parsed.services {
                let image = service.image.clone().unwrap_or_else(|| {
                    fail(&format!(
                        "service \"{name}\" has neither an image nor a build context specified"
                    ))
                });
                let container = service
                    .container_name
                    .clone()
                    .unwrap_or_else(|| format!("{project}-{name}-1"));
                println!(" Container {container}  Creating");
                pause(500);
                if image.contains("fail") {
                    save(state);
                    fail(&format!("Error response from daemon: pull access denied for {image}, repository does not exist"));
                }
                let env = match &service.environment {
                    Value::Array(list) => list
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect(),
                    Value::Object(map) => map
                        .iter()
                        .map(|(k, v)| {
                            format!("{k}={}", v.as_str().map_or(v.to_string(), str::to_owned))
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                let sick = image.contains("unhealthy");
                let labels = BTreeMap::from([
                    ("com.docker.compose.project".to_owned(), project.to_owned()),
                    ("com.docker.compose.service".to_owned(), name.clone()),
                    (
                        "com.docker.compose.project.config_files".to_owned(),
                        file.to_owned(),
                    ),
                ]);
                state.containers.push(Container {
                    id: hex(&format!("{container}{}", now())),
                    name: container.clone(),
                    image,
                    running: true,
                    exit_code: 0,
                    started_at: now(),
                    labels,
                    ports: service.ports.iter().filter_map(port).collect(),
                    env,
                });
                println!(" Container {container}  Started");
                // `up --wait` gives up on a container whose health check fails.
                if sick && args.iter().any(|a| a == "--wait") {
                    save(state);
                    fail(&format!("container {container} is unhealthy"));
                }
            }
        }
        "down" => {
            for c in state.containers.iter().filter(|c| belongs(c)) {
                println!(" Container {}  Removed", c.name);
                pause(300);
            }
            state.containers.retain(|c| !belongs(c));
        }
        other => fail(&format!(
            "fake-docker: unsupported compose command {other:?}"
        )),
    }
    save(state);
}

#[cfg(test)]
mod tests {
    use super::version_output;

    #[test]
    fn version_format_matches_the_cli() {
        assert_eq!(version_output(None).unwrap(), "27.2.0");
        assert_eq!(
            version_output(Some("{{.Server.APIVersion}}")).unwrap(),
            "1.47"
        );
        assert_eq!(
            version_output(Some("{{ .Server.APIVersion }}")).unwrap(),
            "1.47"
        );
        assert_eq!(
            version_output(Some("{{.Server.Version}}")).unwrap(),
            "27.2.0"
        );
        let json: serde_json::Value =
            serde_json::from_str(&version_output(Some("{{json .}}")).unwrap()).unwrap();
        assert_eq!(json["Server"]["Version"], "27.2.0");
        assert_eq!(json["Server"]["ApiVersion"], "1.47");
        let (code, message) = version_output(Some("{{.Nope}}")).unwrap_err();
        assert_eq!(code, 1);
        assert!(message.contains("version:1:2:"));
        assert!(message.contains("at <.Nope>"));
        assert!(message.contains("can't evaluate field Nope"));
        assert!(message.contains("system.versionInfo"));
        let (code, message) = version_output(Some("{{.Server.ApiVersion}}")).unwrap_err();
        assert_eq!(code, 1);
        assert!(message.contains("version:1:9:"));
        assert!(message.contains("can't evaluate field ApiVersion"));
        assert!(message.contains("*system.serverVersion"));
        assert!(!message.contains("field Server"));
        let (code, message) = version_output(Some("{{.Client.Nope}}")).unwrap_err();
        assert_eq!(code, 1);
        assert!(message.contains("version:1:9:"));
        assert!(message.contains("type system.clientVersion"));
        assert!(!message.contains("*system.clientVersion"));
        let (code, message) = version_output(Some("{{.Server.APIVersion")).unwrap_err();
        assert_eq!(code, 64);
        assert!(message.starts_with("template parsing error"));
        // Go's text/template prints a stray closer as text.
        assert_eq!(version_output(Some("}}")).unwrap(), "}}");
    }
}
