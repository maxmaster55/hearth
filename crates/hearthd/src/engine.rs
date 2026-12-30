//! Which container engine is behind a socket, and which compose files Kiri
//! would refuse.
//!
//! Hearth drives one `docker` CLI (decision 3 of `docs/casaos-parity.md`).
//! The engine behind it is picked with `DOCKER_HOST`. When that engine is
//! Kiri, a file that needs something Kiri refuses goes to Docker Engine on
//! the fallback socket instead (decision 22). The refusals below are the
//! "Not supported" lists of Kiri's docs as published on 17 November 2026:
//!
//! - <https://docs.runkiri.com/docker/containers/>: GPUs and other device
//!   requests; mount types other than bind, volume and tmpfs.
//! - <https://docs.runkiri.com/docker/network/>: network drivers other than
//!   `bridge`; port protocols other than TCP and UDP.
//! - <https://docs.runkiri.com/docker/storage/>: volume drivers other than
//!   `local`.
//!
//! When Kiri's docs drop a row, delete the matching check here. A refusal is
//! never learned by trying the create and reading the error, because that
//! would leave a half-started app behind.

use std::sync::RwLock;
use std::time::Instant;

use serde_yaml_ng::Value;

use crate::docker::{Docker, Inspected};

/// What answers on a socket.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Kind {
    /// Docker Engine: dockerd with containerd underneath.
    Docker,
    /// Kiri, which runs containers without dockerd or containerd.
    Kiri,
    /// Something else that speaks the Engine API, or not known yet.
    /// Treated like Docker Engine for installs, never used as the fallback.
    #[default]
    Other,
}

impl Kind {
    /// The word stored with an app and shown on its page.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Kiri => "kiri",
            Kind::Docker | Kind::Other => "docker",
        }
    }

    /// The engine's name in a sentence.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Kiri => "Kiri",
            Kind::Docker => "Docker Engine",
            Kind::Other => "the container engine",
        }
    }
}

/// Which of the two sockets a container or app is on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Side {
    /// `--docker-host`, where everything goes unless it cannot.
    #[default]
    Main,
    /// `--docker-fallback-host`: Docker Engine, for what Kiri refuses.
    Fallback,
}

/// What is known about the two engines, refreshed with the app list.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct State {
    pub main: Kind,
    /// The main engine is Kiri and the fallback answers as Docker Engine,
    /// so the fallback is listed and can take installs.
    pub fallback_live: bool,
}

impl State {
    /// The side an app stored as `label` runs on. An app sent to Docker
    /// stays there while the main engine is Kiri, even when Docker is not
    /// answering right now: starting it on Kiri instead would run it twice.
    pub fn side_for(self, label: &str) -> Side {
        if label == Kind::Docker.label() && self.main == Kind::Kiri {
            Side::Fallback
        } else {
            Side::Main
        }
    }

    /// The label of the engine on `side`.
    pub fn label(self, side: Side) -> &'static str {
        match side {
            Side::Main => self.main.label(),
            Side::Fallback => Kind::Docker.label(),
        }
    }

    /// Where a compose file would be installed, with the sentence the store
    /// shows when that is not the main engine. An error is a file no engine
    /// here can take.
    pub fn place(self, text: &str) -> Result<Placement, String> {
        let refusal = if self.main == Kind::Kiri {
            kiri_refusal(text)
        } else {
            None
        };
        match refusal {
            None => Ok(Placement {
                side: Side::Main,
                note: None,
            }),
            Some(reason) if self.fallback_live => Ok(Placement {
                side: Side::Fallback,
                note: Some(format!("{reason} Docker Engine will run it instead.")),
            }),
            Some(reason) => Err(format!(
                "{reason} Docker Engine is not answering on the fallback socket, so it cannot be installed here."
            )),
        }
    }
}

/// Where a file goes, and why when that is not the main engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Placement {
    pub side: Side,
    pub note: Option<String>,
}

/// The CLI pointed at each socket, and what answered on them.
pub struct Engines {
    pub main: Docker,
    pub fallback: Docker,
    state: RwLock<State>,
}

impl Engines {
    pub fn new(main: Docker, fallback: Docker) -> Engines {
        Engines {
            main,
            fallback,
            state: RwLock::default(),
        }
    }

    pub fn get(&self, side: Side) -> &Docker {
        match side {
            Side::Main => &self.main,
            Side::Fallback => &self.fallback,
        }
    }

    /// As of the last [`Engines::refresh`].
    pub fn state(&self) -> State {
        *self.state.read().unwrap()
    }

    /// Asks both sockets what they are. The fallback is only asked when the
    /// main engine is Kiri: with Docker Engine as the main engine, every file
    /// installs there and the fallback socket is never used.
    pub async fn refresh(&self) -> State {
        // A main engine that does not answer this time keeps what it was
        // last seen as. Forgetting Kiri would send an app stored on Docker
        // Engine to the main socket, and start it on both.
        let main = match self.main.kind().await {
            Some(kind) => kind,
            None => self.state().main,
        };
        let fallback_live = main == Kind::Kiri && self.fallback.kind().await == Some(Kind::Docker);
        let state = State {
            main,
            fallback_live,
        };
        *self.state.write().unwrap() = state;
        state
    }
}

/// What the fallback engine runs: what it `listed`, or while it does not
/// answer what it `last` ran, so that one missed answer does not remove its
/// apps and add them again. `failing` is set while its apps are old news.
pub fn fallback_containers(
    listed: Option<Vec<Inspected>>,
    last: &[Inspected],
    failing: &mut Option<Instant>,
) -> Vec<Inspected> {
    if let Some(mut listed) = listed {
        *failing = None;
        for container in &mut listed {
            container.side = Side::Fallback;
        }
        return listed;
    }
    let kept: Vec<Inspected> = last.iter().filter(|c| c.side == Side::Fallback).cloned().collect();
    if !kept.is_empty() {
        failing.get_or_insert_with(Instant::now);
    }
    kept
}

/// Classifies the `Server` part of `docker version --format '{{json .}}'`.
///
/// Kiri's docs publish no identity field, so this goes by what each engine
/// is made of. Docker Engine lists a `containerd` component (or names
/// itself "Docker Engine" in `Platform.Name`); Kiri has "no dockerd,
/// containerd, shim or runc" (<https://docs.runkiri.com/linux/>). Kiri is
/// recognised when its name appears in the answer or the socket is Kiri's
/// own path. Anything else is [`Kind::Other`].
pub fn classify(server: &serde_json::Value, host: Option<&str>) -> Kind {
    let platform = server["Platform"]["Name"].as_str().unwrap_or_default();
    let components: Vec<&str> = server["Components"]
        .as_array()
        .map(|list| list.iter().filter_map(|c| c["Name"].as_str()).collect())
        .unwrap_or_default();
    let has = |name: &str| components.iter().any(|c| c.eq_ignore_ascii_case(name));
    if has("containerd") || platform.contains("Docker Engine") {
        return Kind::Docker;
    }
    let says_kiri = platform.to_lowercase().contains("kiri") || has("kiri");
    let kiri_socket = host.is_some_and(|host| host.contains("/run/kiri/"));
    if says_kiri || kiri_socket {
        Kind::Kiri
    } else {
        Kind::Other
    }
}

/// The first thing in `text` that Kiri refuses, as a sentence, or nothing.
/// A file that is not YAML is nothing here; the install check reports that.
pub fn kiri_refusal(text: &str) -> Option<String> {
    let doc: Value = serde_yaml_ng::from_str(text).ok()?;
    if let Some(networks) = doc.get("networks").and_then(Value::as_mapping) {
        for (name, network) in networks {
            if let Some(driver) = network.get("driver").and_then(Value::as_str) {
                if driver != "bridge" {
                    return Some(format!(
                        "Network {} uses the {driver} driver; Kiri only runs bridge networks.",
                        key(name)
                    ));
                }
            }
        }
    }
    if let Some(volumes) = doc.get("volumes").and_then(Value::as_mapping) {
        for (name, volume) in volumes {
            if let Some(driver) = volume.get("driver").and_then(Value::as_str) {
                if driver != "local" {
                    return Some(format!(
                        "Volume {} uses the {driver} driver; Kiri only has local volumes.",
                        key(name)
                    ));
                }
            }
        }
    }
    let services = doc.get("services").and_then(Value::as_mapping)?;
    for (name, service) in services {
        if let Some(reason) = service_refusal(service) {
            return Some(format!("Service {}: {reason}", key(name)));
        }
    }
    None
}

fn service_refusal(service: &Value) -> Option<String> {
    if service.get("gpus").is_some() || wants_gpu(service) {
        return Some("it asks for a GPU, which Kiri refuses.".into());
    }
    for port in service
        .get("ports")
        .and_then(Value::as_sequence)
        .into_iter()
        .flatten()
    {
        let protocol = match port {
            Value::String(short) => short.rsplit_once('/').map(|(_, p)| p.to_owned()),
            Value::Mapping(_) => port
                .get("protocol")
                .and_then(Value::as_str)
                .map(str::to_owned),
            _ => None,
        };
        if let Some(protocol) = protocol {
            if !protocol.eq_ignore_ascii_case("tcp") && !protocol.eq_ignore_ascii_case("udp") {
                return Some(format!(
                    "a port uses {protocol}; Kiri only publishes TCP and UDP."
                ));
            }
        }
    }
    for volume in service
        .get("volumes")
        .and_then(Value::as_sequence)
        .into_iter()
        .flatten()
    {
        if let Some(kind) = volume.get("type").and_then(Value::as_str) {
            if !matches!(kind, "bind" | "volume" | "tmpfs") {
                return Some(format!(
                    "a {kind} mount; Kiri only mounts bind, volume and tmpfs."
                ));
            }
        }
    }
    None
}

/// A device reservation for a GPU: `capabilities` naming `gpu`, or an
/// `nvidia` driver, under `deploy.resources.reservations.devices`.
fn wants_gpu(service: &Value) -> bool {
    let devices = service
        .get("deploy")
        .and_then(|d| d.get("resources"))
        .and_then(|r| r.get("reservations"))
        .and_then(|r| r.get("devices"))
        .and_then(Value::as_sequence);
    devices.into_iter().flatten().any(|device| {
        let gpu_capability = device
            .get("capabilities")
            .and_then(Value::as_sequence)
            .into_iter()
            .flatten()
            .any(|c| c.as_str() == Some("gpu"));
        let nvidia = device.get("driver").and_then(Value::as_str) == Some("nvidia");
        gpu_capability || nvidia
    })
}

fn key(value: &Value) -> String {
    value.as_str().map_or_else(|| "?".into(), str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn app(body: &str) -> String {
        format!("services:\n  app:\n    image: example/app\n{body}")
    }

    #[test]
    fn a_missed_answer_does_not_remove_the_fallback_apps() {
        let on = |id: &str, side| Inspected {
            id: id.into(),
            side,
            ..Inspected::default()
        };
        let ids = |list: &[Inspected]| list.iter().map(|c| c.id.clone()).collect::<Vec<_>>();
        let mut failing = None;
        let listed = fallback_containers(Some(vec![on("gpu", Side::Main)]), &[], &mut failing);
        assert_eq!((listed[0].side, failing), (Side::Fallback, None));

        let last = [on("plain", Side::Main), on("gpu", Side::Fallback)];
        assert_eq!(ids(&fallback_containers(None, &last, &mut failing)), ["gpu"]);
        // It has been away since the first miss, not the last.
        let since = failing.expect("noted");
        fallback_containers(None, &last, &mut failing);
        assert_eq!(failing, Some(since));
        // Its answer is what counts, even when that is nothing.
        assert!(fallback_containers(Some(Vec::new()), &last, &mut failing).is_empty());
        assert_eq!(failing, None);
        // Away with nothing on it is no problem.
        fallback_containers(None, &last[..1], &mut failing);
        assert_eq!(failing, None);
    }

    #[test]
    fn a_plain_file_runs_on_kiri() {
        let text = app("    ports:\n      - \"8080:80\"\n      - \"53:53/udp\"\n    volumes:\n      - ./data:/data\n      - type: tmpfs\n        target: /tmp\n    network_mode: host\n");
        assert_eq!(kiri_refusal(&text), None);
    }

    #[test]
    fn a_bridge_with_ipv6_is_allowed() {
        let text = format!(
            "{}networks:\n  inner:\n    driver: bridge\n    enable_ipv6: true\n  plain: {{}}\n",
            app("    networks: [inner, plain]\n")
        );
        assert_eq!(kiri_refusal(&text), None);
    }

    #[test]
    fn macvlan_is_refused() {
        let text = format!(
            "{}networks:\n  lan:\n    driver: macvlan\n",
            app("    networks: [lan]\n")
        );
        let reason = kiri_refusal(&text).unwrap();
        assert!(
            reason.contains("macvlan") && reason.contains("lan"),
            "{reason}"
        );
    }

    #[test]
    fn a_gpu_reservation_is_refused() {
        let text = app("    deploy:\n      resources:\n        reservations:\n          devices:\n            - driver: nvidia\n              count: 1\n              capabilities: [gpu]\n");
        assert!(kiri_refusal(&text).unwrap().contains("GPU"));
        assert!(kiri_refusal(&app("    gpus: all\n"))
            .unwrap()
            .contains("GPU"));
    }

    #[test]
    fn a_tmpfs_mount_is_not_refused_but_npipe_is() {
        assert_eq!(
            kiri_refusal(&app(
                "    volumes:\n      - type: tmpfs\n        target: /x\n"
            )),
            None
        );
        let reason = kiri_refusal(&app(
            "    volumes:\n      - type: npipe\n        source: a\n        target: /x\n",
        ))
        .unwrap();
        assert!(reason.contains("npipe"), "{reason}");
    }

    #[test]
    fn a_volume_driver_other_than_local_is_refused() {
        let ok = format!("{}volumes:\n  data:\n    driver: local\n", app(""));
        assert_eq!(kiri_refusal(&ok), None);
        let text = format!("{}volumes:\n  data:\n    driver: rexray\n", app(""));
        assert!(kiri_refusal(&text).unwrap().contains("rexray"));
    }

    #[test]
    fn sctp_ports_are_refused() {
        assert!(kiri_refusal(&app("    ports:\n      - \"9:9/sctp\"\n"))
            .unwrap()
            .contains("sctp"));
        let long =
            app("    ports:\n      - target: 9\n        published: 9\n        protocol: sctp\n");
        assert!(kiri_refusal(&long).unwrap().contains("sctp"));
    }

    fn kiri(fallback_live: bool) -> State {
        State {
            main: Kind::Kiri,
            fallback_live,
        }
    }

    #[test]
    fn a_refused_file_goes_to_docker_only_when_it_answers() {
        let gpu = app("    gpus: all\n");
        let placed = kiri(true).place(&gpu).unwrap();
        assert_eq!(placed.side, Side::Fallback);
        assert!(placed.note.unwrap().contains("Docker Engine will run it"));
        let refused = kiri(false).place(&gpu).unwrap_err();
        assert!(
            refused.contains("GPU") && refused.contains("not answering"),
            "{refused}"
        );
        // Docker Engine as the main engine takes every file.
        let docker = State {
            main: Kind::Docker,
            fallback_live: false,
        };
        assert_eq!(docker.place(&gpu).unwrap().side, Side::Main);
        assert_eq!(kiri(true).place(&app("")).unwrap().side, Side::Main);
    }

    #[test]
    fn a_stored_engine_picks_the_side() {
        assert_eq!(kiri(false).side_for("docker"), Side::Fallback);
        assert_eq!(kiri(true).side_for("kiri"), Side::Main);
        assert_eq!(State::default().side_for("docker"), Side::Main);
        assert_eq!(kiri(true).label(Side::Fallback), "docker");
        assert_eq!(kiri(true).label(Side::Main), "kiri");
    }

    #[test]
    fn engines_are_told_apart() {
        let docker = json!({
            "Platform": {"Name": "Docker Engine - Community"},
            "Components": [{"Name": "Engine"}, {"Name": "containerd"}, {"Name": "runc"}]
        });
        assert_eq!(classify(&docker, None), Kind::Docker);
        // Docker's own socket path does not make Kiri Docker, or the reverse.
        assert_eq!(
            classify(&docker, Some("unix:///run/kiri/docker.sock")),
            Kind::Docker
        );
        let bare = json!({"Version": "0.2.1", "ApiVersion": "1.47"});
        assert_eq!(
            classify(&bare, Some("unix:///run/kiri/docker.sock")),
            Kind::Kiri
        );
        assert_eq!(
            classify(&bare, Some("unix:///var/run/docker.sock")),
            Kind::Other
        );
        let named = json!({"Platform": {"Name": "Kiri"}, "Components": [{"Name": "kiri"}]});
        assert_eq!(classify(&named, None), Kind::Kiri);
    }
}
