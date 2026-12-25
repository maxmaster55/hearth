//! Carries out what the page asks for.

use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::sync::Arc;

use hearth_kit::notify;
use hearth_proto::net::{ClientMsg, Config, FileKind, Peer, Probe, ServerMsg};
use hearth_proto::Level;

use crate::db::Store;
use crate::validate::{mac_norm, name_ok, vpn_net};
use crate::{keys, render, stage, tunnel, watch, Shared, NOTIFY_KEY};

fn notice(text: impl Into<String>) -> Vec<ServerMsg> {
    vec![ServerMsg::Notice { text: text.into() }]
}

pub async fn handle(shared: &Arc<Shared>, msg: ClientMsg) -> Result<Vec<ServerMsg>, String> {
    match msg {
        ClientMsg::SetDraft { config } => stage::set_draft(shared, *config).map(|()| Vec::new()),
        ClientMsg::Discard => {
            stage::discard(shared);
            Ok(Vec::new())
        }
        ClientMsg::Apply => stage::apply(shared).await.map(|()| Vec::new()),
        ClientMsg::Keep => stage::keep(shared).await.map(|()| Vec::new()),
        ClientMsg::Revert => stage::revert(shared, "The earlier settings were put back.")
            .await
            .map(|()| Vec::new()),

        ClientMsg::RenameDevice { mac, name } => {
            let name = name.trim().to_owned();
            if name.chars().count() > 40 || name.chars().any(char::is_control) {
                return Err("Use a name of up to 40 characters.".into());
            }
            edit_device(shared, &mac, |stored| {
                stored.name = name;
                stored.seen = true;
            })
        }
        ClientMsg::SeenDevice { mac } => edit_device(shared, &mac, |stored| stored.seen = true),
        ClientMsg::ForgetDevice { mac } => {
            if !shared.registry.lock().unwrap().forget(&mac) {
                return Err("Only a device that is away can be forgotten.".into());
            }
            shared.db.forget_device(&mac);
            publish_devices(shared);
            Ok(Vec::new())
        }
        ClientMsg::Wake { mac } => wake(shared, &mac),

        ClientMsg::AddPeer { name } => add_peer(shared, name),
        ClientMsg::TunnelLink { link } => {
            let mut config = shared.stage.lock().unwrap().draft.clone();
            config.tunnel = tunnel::read_link(&config.tunnel, &link)?;
            let missing = config.tunnel.missing();
            stage::set_draft(shared, config)?;
            Ok(notice(match missing {
                Some(what) => format!("Filled in from the link. It does not say {what}: add that."),
                None => "Filled in from the link. Test the connection, then switch it on.".into(),
            }))
        }
        ClientMsg::TestTunnel => test_tunnel(shared).await,
        ClientMsg::Diagnose { probe, target } => diagnose(shared, probe, target),
        ClientMsg::History { range } => {
            let db = shared.db.clone();
            let points = tokio::task::spawn_blocking(move || db.history(range, hearth_kit::now()))
                .await
                .unwrap_or_default();
            Ok(vec![ServerMsg::History { range, points }])
        }
        ClientMsg::ShowFile { kind, draft } => {
            let config = {
                let stage = shared.stage.lock().unwrap();
                if draft {
                    stage.draft.clone()
                } else {
                    stage.applied().clone()
                }
            };
            let (name, text) = file(&config, kind, &shared.run);
            Ok(vec![ServerMsg::File { kind, name, text }])
        }
        ClientMsg::Revisions => Ok(vec![ServerMsg::Revisions {
            list: shared.db.revisions(),
        }]),
        ClientMsg::Restore { id } => {
            let json = shared
                .db
                .revision(id)
                .ok_or("That version is no longer kept.")?;
            load(shared, &json)?;
            Ok(notice(
                "The earlier settings are loaded as a draft. Apply to use them.",
            ))
        }
        ClientMsg::Import { json } => {
            load(shared, &json)?;
            Ok(notice(
                "The settings are loaded as a draft. Look them over, then apply.",
            ))
        }
        ClientMsg::Lookups => Ok(vec![ServerMsg::Lookups {
            list: shared.dns.lock().unwrap().recent(),
        }]),
        ClientMsg::UpdateLists => {
            let shared = shared.clone();
            tokio::spawn(async move { watch::update_lists(&shared, true, false).await });
            Ok(notice(
                "Fetching the blocklists. Activity will say when it is done.",
            ))
        }
        ClientMsg::SetNotify { url } => {
            let url = notify::check_url(&url)?;
            if !shared.db.set(NOTIFY_KEY, &url) {
                return Err("The address was not saved: the database could not be written.".into());
            }
            Ok(vec![ServerMsg::Settings { notify_url: url }])
        }
        ClientMsg::TestNotify => {
            let url = shared
                .db
                .get(NOTIFY_KEY)
                .filter(|u| !u.is_empty())
                .ok_or("Save an address first.")?;
            let sent = tokio::task::spawn_blocking(move || {
                notify::send(
                    &url,
                    "Beacon",
                    "This is a test. Alerts from your router will arrive like this.",
                    Level::Info,
                )
            })
            .await
            .map_err(|_| "The test was interrupted.".to_owned())?;
            sent.map(|()| notice("Test notification sent."))
        }
    }
}

/// Puts the registry's current list into the snapshot, without waiting for
/// the next observation.
fn publish_devices(shared: &Shared) {
    let devices = shared.registry.lock().unwrap().list();
    shared.snapshot.send_modify(|snapshot| {
        snapshot.alerts.retain(|alert| {
            // A device that has been looked at no longer needs attention.
            alert
                .key
                .strip_prefix("new:")
                .is_none_or(|mac| devices.iter().any(|d| d.mac == mac && d.is_new))
        });
        snapshot.devices = devices;
    });
}

fn edit_device(
    shared: &Shared,
    mac: &str,
    f: impl FnOnce(&mut crate::db::Stored),
) -> Result<Vec<ServerMsg>, String> {
    let stored = shared
        .registry
        .lock()
        .unwrap()
        .edit(mac, f)
        .ok_or("That device is not known any more.")?;
    shared.db.save_device(&stored);
    publish_devices(shared);
    // Names appear in the list of changes.
    let _ = shared.wire.send(stage::message(shared));
    Ok(Vec::new())
}

/// The packet that wakes a sleeping machine: six bytes of ones, then its
/// hardware address sixteen times.
fn magic_packet(mac: &str) -> Option<Vec<u8>> {
    let bytes: Vec<u8> = mac_norm(mac)?
        .split(':')
        .filter_map(|part| u8::from_str_radix(part, 16).ok())
        .collect();
    let mut packet = vec![0xff; 6];
    for _ in 0..16 {
        packet.extend_from_slice(&bytes);
    }
    Some(packet)
}

fn wake(shared: &Shared, mac: &str) -> Result<Vec<ServerMsg>, String> {
    let packet = magic_packet(mac).ok_or("That is not a hardware address.")?;
    let name = shared.registry.lock().unwrap().name_of(mac);
    if !shared.system.is_demo() {
        // Sent from the router's home address so it leaves on the home side.
        let from: Ipv4Addr = shared
            .stage
            .lock()
            .unwrap()
            .applied()
            .lan
            .address
            .parse()
            .unwrap_or(Ipv4Addr::UNSPECIFIED);
        let socket = UdpSocket::bind((from, 0))
            .or_else(|_| UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)))
            .map_err(|e| format!("The wake-up call could not be sent: {e}"))?;
        socket
            .set_broadcast(true)
            .and_then(|()| socket.send_to(&packet, (Ipv4Addr::BROADCAST, 9)))
            .map_err(|e| format!("The wake-up call could not be sent: {e}"))?;
    }
    Ok(notice(format!(
        "Wake-up call sent to {name}. It only works if the device has wake-on-LAN switched on."
    )))
}

/// Tries the remote server in the draft. Nothing at home is changed.
async fn test_tunnel(shared: &Shared) -> Result<Vec<ServerMsg>, String> {
    let mut config = shared.stage.lock().unwrap().draft.clone();
    // Checked as if it were used, which is what the test does.
    config.tunnel.enabled = true;
    let config = crate::validate::check(config)?;
    let _one_at_a_time = shared
        .testing
        .try_lock()
        .map_err(|_| "A test is already running.")?;
    let took = if shared.system.is_demo() {
        148.0
    } else {
        tunnel::test(&config, &shared.run).await?
    };
    Ok(notice(format!(
        "{} answers. A lookup through it takes {took:.0} ms.",
        config.tunnel.title()
    )))
}

/// Adds a VPN device to the draft and returns the settings it must import.
fn add_peer(shared: &Shared, name: String) -> Result<Vec<ServerMsg>, String> {
    let name = name.trim().to_owned();
    let (mut config, running) = {
        let stage = shared.stage.lock().unwrap();
        (stage.draft.clone(), stage.applied().clone())
    };
    if config.vpn.private_key.is_empty() {
        config.vpn.private_key = keys::pair().0;
    }
    config.vpn.public_key = keys::public_of(&config.vpn.private_key).unwrap_or_default();
    config.vpn.enabled = true;

    // Where the device will dial: the name given, the dynamic name, or the
    // address the internet side has right now.
    let endpoint = [
        config.vpn.endpoint.clone(),
        if running.ddns.enabled { running.ddns.hostname.clone() } else { String::new() },
        shared.snapshot.borrow().internet.address.clone(),
    ]
    .into_iter()
    .find(|candidate| !candidate.is_empty())
    .ok_or("Enter the address devices should dial under VPN first: the router has no internet address yet.")?;

    let net = vpn_net(&config);
    let taken: Vec<&str> = config
        .vpn
        .peers
        .iter()
        .map(|p| p.address.as_str())
        .collect();
    let address = (2..255u32)
        .map(|host| Ipv4Addr::from(u32::from(net.base()) + host).to_string())
        .find(|candidate| *candidate != config.vpn.address && !taken.contains(&candidate.as_str()))
        .ok_or("The VPN has no free address left.")?;
    let (private_key, public_key) = keys::pair();
    let peer = Peer {
        id: config.next_id(),
        name,
        public_key,
        address,
        enabled: true,
    };
    let text = keys::client_file(&config, &peer, &private_key, &endpoint);
    let qr_svg = keys::qr_svg(&text)?;
    let name = peer.name.clone();
    config.vpn.peers.push(peer);
    stage::set_draft(shared, config)?;
    Ok(vec![ServerMsg::PeerAdded {
        name,
        config: text,
        qr_svg,
    }])
}

fn diagnose(shared: &Arc<Shared>, probe: Probe, target: String) -> Result<Vec<ServerMsg>, String> {
    let target = target.trim().to_owned();
    // The target becomes a command argument: only a name or an address.
    if !name_ok(&target) && target.parse::<IpAddr>().is_err() {
        return Err("Enter a name like example.com or an address like 1.1.1.1.".into());
    }
    let title = match probe {
        Probe::Ping => format!("Ping {target}"),
        Probe::Trace => format!("Route to {target}"),
        Probe::Lookup => format!("Look up {target}"),
    };
    let command = shared.system.probe(probe, &target);
    let shared = shared.clone();
    tokio::spawn(async move {
        shared.jobs.run(title, vec![command]).await;
    });
    Ok(Vec::new())
}

/// Loads a configuration from JSON into the draft.
fn load(shared: &Shared, json: &str) -> Result<(), String> {
    let config: Config =
        serde_json::from_str(json).map_err(|e| format!("Those are not Beacon settings: {e}"))?;
    stage::set_draft(shared, config)
}

/// A generated file's name and text. Keys are left out, except from the
/// export, which exists to be a complete copy.
fn file(config: &Config, kind: FileKind, run: &std::path::Path) -> (String, String) {
    const IDLE: &str = "Nothing is generated until an internet port and a home port are chosen.";
    if kind == FileKind::Export {
        let text = serde_json::to_string_pretty(config).expect("configurations serialise");
        return ("beacon-settings.json".into(), text);
    }
    if !render::active(config) {
        return (String::new(), IDLE.into());
    }
    let hide_key = |text: &str| {
        text.lines()
            .map(|line| {
                if line.starts_with("PrivateKey=") {
                    "PrivateKey=(hidden)"
                } else {
                    line
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let rendered = render::all(config, run);
    match kind {
        FileKind::Nftables => ("beacon.nft".into(), rendered.nftables),
        FileKind::Dnsmasq => ("dnsmasq.conf".into(), rendered.dnsmasq),
        FileKind::Hostapd => (
            "hostapd.conf".into(),
            rendered
                .hostapd
                .unwrap_or_else(|| "Wi-Fi is switched off, so there is no hostapd file.".into()),
        ),
        FileKind::Networkd => {
            let text: String = rendered
                .networkd
                .iter()
                .filter(|(name, _)| !render::secret_file(name))
                .map(|(name, text)| format!("# ---- {name} ----\n{text}\n"))
                .collect();
            ("/run/systemd/network".into(), text)
        }
        FileKind::Wireguard => {
            let text = rendered
                .networkd
                .iter()
                .find(|(name, _)| render::secret_file(name))
                .map(|(_, text)| hide_key(text))
                .unwrap_or_else(|| {
                    "The VPN is switched off, so there is no WireGuard file.".into()
                });
            ("10-beacon-vpn.netdev".into(), text)
        }
        FileKind::Tunnel => (
            "sing-box.json".into(),
            if config.tunnel.enabled {
                tunnel::settings(&tunnel::without_secrets(config))
            } else {
                "The remote server is switched off, so there is no sing-box file.".into()
            },
        ),
        FileKind::Export => unreachable!("handled above"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demo;

    #[test]
    fn the_wake_packet_repeats_the_address_sixteen_times() {
        let packet = magic_packet("AA:BB:CC:00:11:22").unwrap();
        assert_eq!(packet.len(), 102);
        assert_eq!(packet[..6], [0xff; 6]);
        assert_eq!(packet[6..12], [0xaa, 0xbb, 0xcc, 0x00, 0x11, 0x22]);
        assert_eq!(packet[96..], [0xaa, 0xbb, 0xcc, 0x00, 0x11, 0x22]);
        assert!(magic_packet("not a mac").is_none());
    }

    #[test]
    fn shown_files_hide_the_vpn_key_but_the_export_is_complete() {
        let mut config = demo::sample_config();
        config.tunnel.enabled = true;
        config.tunnel.password = "remote-secret".into();
        let login = [config.tunnel.id.clone(), config.tunnel.password.clone()];
        let key = config.vpn.private_key.clone();
        let run = std::path::Path::new("/run/beacon");
        for kind in [
            FileKind::Nftables,
            FileKind::Dnsmasq,
            FileKind::Hostapd,
            FileKind::Networkd,
            FileKind::Wireguard,
            FileKind::Tunnel,
        ] {
            let (_, text) = file(&config, kind, run);
            assert!(!text.is_empty() && !text.contains(&key), "{kind:?}");
            assert!(!login.iter().any(|word| text.contains(word)), "{kind:?}");
        }
        assert!(file(&config, FileKind::Wireguard, run)
            .1
            .contains("PrivateKey=(hidden)"));
        let (name, text) = file(&config, FileKind::Export, run);
        assert_eq!(name, "beacon-settings.json");
        assert_eq!(serde_json::from_str::<Config>(&text).unwrap(), config);
        // Before setup there is nothing to show, and it says so.
        assert!(file(&Config::default(), FileKind::Nftables, run)
            .1
            .contains("Nothing is generated"));
    }
}
