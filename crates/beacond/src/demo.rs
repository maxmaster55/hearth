//! A pretend home network, so Beacon can be tried on any machine. It
//! reacts to the settings: blocked devices go quiet, switching Wi-Fi off
//! takes the wireless devices away.

use std::sync::Mutex;

use hearth_proto::net::{
    Action, Config, Forward, Link, Medium, Peer, Proto, Record, Rule, Tunnel, Zone,
    LAN_BRIDGE, VPN_IFACE,
};

use crate::keys;
use crate::observe::{Host, Observed, PeerSeen};

/// Seconds between two observations; traffic is simulated for that long.
const STEP_SECS: f64 = 2.0;

struct Sim {
    host: Host,
    /// Typical download in bytes per second.
    rate: f64,
    /// The observation at which it first shows up.
    joins: u64,
    away: bool,
}

struct State {
    tick: u64,
    sims: Vec<Sim>,
    wan_rx: u64,
    wan_tx: u64,
    dropped: u64,
    asleep: Vec<String>,
}

pub struct Demo {
    state: Mutex<State>,
}

/// A number from 0 to 1 that looks random but is the same every run.
fn noise(tick: u64, salt: u64) -> f64 {
    ((tick
        .wrapping_mul(7919)
        .wrapping_add(salt.wrapping_mul(104_729)))
        % 1000) as f64
        / 1000.0
}

fn sim(
    mac: &str,
    ip: &str,
    name: &str,
    vendor: &str,
    medium: Medium,
    mbit: f64,
    joins: u64,
) -> Sim {
    Sim {
        host: Host {
            mac: mac.into(),
            ip: ip.into(),
            hostname: name.into(),
            vendor: vendor.into(),
            medium,
            signal: match medium {
                Medium::Wifi5 => Some(-52),
                Medium::Wifi2 => Some(-67),
                _ => None,
            },
            ..Host::default()
        },
        rate: mbit * 125_000.0,
        joins,
        away: false,
    }
}

impl Demo {
    pub fn new() -> Demo {
        let mut sims = vec![
            sim(
                "a8:23:fe:91:0c:5e",
                "192.168.1.42",
                "lgwebostv",
                "LG Electronics",
                Medium::Wifi5,
                38.0,
                0,
            ),
            sim(
                "54:e1:ad:7c:22:10",
                "192.168.1.20",
                "thinkpad",
                "Lenovo",
                Medium::Cable,
                14.0,
                0,
            ),
            sim(
                "d4:5d:64:1a:90:10",
                "192.168.1.10",
                "homeserver",
                "ASUSTek Computer",
                Medium::Cable,
                9.0,
                0,
            ),
            sim(
                "3c:28:6d:12:9f:01",
                "192.168.1.61",
                "Pixel-9",
                "Google",
                Medium::Wifi5,
                3.0,
                0,
            ),
            sim(
                "44:17:93:5a:be:80",
                "192.168.1.80",
                "doorcam",
                "Hangzhou Hikvision",
                Medium::Wifi2,
                1.5,
                0,
            ),
            sim(
                "00:1b:a9:44:07:30",
                "192.168.1.30",
                "BRN001BA9440730",
                "Brother Industries",
                Medium::Cable,
                0.01,
                0,
            ),
            sim(
                "48:b0:2d:66:31:77",
                "192.168.1.77",
                "kitchen-speaker",
                "Sonos",
                Medium::Wifi2,
                0.4,
                0,
            ),
            sim(
                "f0:18:98:0a:55:c2",
                "192.168.1.63",
                "iPad",
                "Apple",
                Medium::Wifi5,
                0.0,
                0,
            ),
            sim(
                "98:b6:e9:21:d0:4f",
                "192.168.1.64",
                "Switch",
                "Nintendo",
                Medium::Wifi5,
                0.0,
                0,
            ),
            // Arrives a little after start, to show what a new device looks like.
            sim(
                "24:6f:28:3f:a2:c8",
                "192.168.1.93",
                "espressif-3fa2",
                "Espressif",
                Medium::Wifi2,
                0.05,
                12,
            ),
        ];
        sims[7].away = true;
        sims[8].away = true;
        Demo {
            state: Mutex::new(State {
                tick: 0,
                sims,
                wan_rx: 0,
                wan_tx: 0,
                dropped: 290,
                asleep: Vec::new(),
            }),
        }
    }

    pub fn observe(&self, config: &Config) -> Observed {
        let mut state = self.state.lock().unwrap();
        state.tick += 1;
        let tick = state.tick;
        let asleep = state.asleep.clone();
        let (mut rx, mut tx) = (0u64, 0u64);
        let mut hosts = Vec::new();
        for (index, sim) in state.sims.iter_mut().enumerate() {
            if sim.joins > tick {
                continue;
            }
            let wireless = matches!(sim.host.medium, Medium::Wifi2 | Medium::Wifi5);
            let rule = config.rule_for(&sim.host.mac);
            sim.host.online = !sim.away && (!wireless || config.wifi.enabled);
            if let Some(ip) = rule
                .map(|r| r.fixed_ip.as_str())
                .filter(|ip| !ip.is_empty())
            {
                sim.host.ip = ip.to_owned();
            }
            let cut = rule.is_some_and(|r| r.blocked) || asleep.contains(&sim.host.mac);
            if sim.host.online && !cut {
                let mut rate = sim.rate * (0.55 + 0.9 * noise(tick, index as u64));
                if let Some(limit) = rule.map(|r| r.limit_mbit).filter(|limit| *limit > 0) {
                    rate = rate.min(limit as f64 * 125_000.0);
                }
                let down = (rate * STEP_SECS) as u64;
                sim.host.down_total += down;
                sim.host.up_total += down / 8;
                rx += down;
                tx += down / 8;
            }
            hosts.push(sim.host.clone());
        }
        state.wan_rx += rx;
        state.wan_tx += tx;
        if tick % 4 == 0 {
            state.dropped += 1 + (noise(tick, 99) * 3.0) as u64;
        }

        let link = |name: &str, up: bool, wireless: bool, speed: Option<u32>, address: &str| Link {
            name: name.into(),
            up,
            wireless,
            speed_mbit: speed,
            mac: format!("d4:5d:64:1a:90:{:02x}", name.len()),
            address: address.into(),
            ..Link::default()
        };
        let mut links = vec![
            link("enp1s0", true, false, Some(1000), "203.0.113.7/24"),
            link("enp2s0", true, false, Some(1000), ""),
            link("enp3s0", false, false, None, ""),
            link("wlan0", config.wifi.enabled, true, None, ""),
            link(
                LAN_BRIDGE,
                true,
                false,
                None,
                &format!("{}/{}", config.lan.address, config.lan.prefix),
            ),
        ];
        let mut peers = Vec::new();
        if config.vpn.enabled {
            links.push(link(
                VPN_IFACE,
                true,
                false,
                None,
                &format!("{}/24", config.vpn.address),
            ));
            // The first device is out and about; the others are at rest.
            for (index, peer) in config.vpn.peers.iter().filter(|p| p.enabled).enumerate() {
                let connected = index == 0;
                peers.push(PeerSeen {
                    public_key: peer.public_key.clone(),
                    endpoint: if connected {
                        "198.51.100.80".into()
                    } else {
                        String::new()
                    },
                    last_seen: if connected {
                        hearth_kit::now() - tick % 90
                    } else {
                        hearth_kit::now().saturating_sub(3 * 86_400)
                    },
                    rx: if connected { tick * 40_000 } else { 0 },
                    tx: if connected { tick * 310_000 } else { 0 },
                });
            }
        }
        Observed {
            links,
            hosts,
            wan_rx: state.wan_rx,
            wan_tx: state.wan_tx,
            connections: 1100 + (noise(tick, 7) * 300.0) as u64,
            dropped: state.dropped,
            peers,
        }
    }

    pub fn apply(&self, _config: &Config) -> Vec<String> {
        vec!["Demo mode: the settings were checked and saved. Nothing real was changed.".into()]
    }

    pub fn set_asleep(&self, macs: &[String]) {
        self.state.lock().unwrap().asleep = macs.to_vec();
    }

    pub fn ping(&self) -> Option<f32> {
        let tick = self.state.lock().unwrap().tick;
        Some(10.5 + (noise(tick, 3) * 4.0) as f32)
    }
}

/// Settings for the pretend network, so the demo opens on a working router.
pub fn sample_config() -> Config {
    let mut config = Config::default();
    config.wan.iface = "enp1s0".into();
    config.lan.ifaces = vec!["enp2s0".into(), "enp3s0".into()];
    config.wifi.enabled = true;
    config.wifi.iface = "wlan0".into();
    config.wifi.password = "correct-horse-battery".into();
    config.wifi.country = "DE".into();
    config.dns.block_ads = true;
    config.dns.records = vec![
        Record {
            name: "nas.lan".into(),
            ip: "192.168.1.10".into(),
        },
        Record {
            name: "jellyfin.lan".into(),
            ip: "192.168.1.10".into(),
        },
    ];
    config.firewall.forwards = vec![
        Forward {
            id: 1,
            name: "Web, to the home server".into(),
            proto: Proto::Tcp,
            port: 443,
            to: "192.168.1.10".into(),
            to_port: 443,
            enabled: true,
        },
        Forward {
            id: 2,
            name: "Game console".into(),
            proto: Proto::Both,
            port: 3074,
            to: "192.168.1.64".into(),
            to_port: 3074,
            enabled: true,
        },
    ];
    config.firewall.rules = vec![Rule {
        id: 3,
        name: "Door camera stays home".into(),
        action: Action::Drop,
        from: Zone::Home,
        to: Zone::Internet,
        source: "192.168.1.80".into(),
        enabled: true,
        ..Rule::default()
    }];
    let (private_key, public_key) = keys::pair();
    config.vpn.enabled = true;
    config.vpn.private_key = private_key;
    config.vpn.public_key = public_key;
    config.vpn.endpoint = "myhome.example.org".into();
    config.vpn.peers = vec![
        Peer {
            id: 4,
            name: "Pixel 9".into(),
            public_key: keys::pair().1,
            address: "10.8.0.2".into(),
            enabled: true,
        },
        Peer {
            id: 5,
            name: "Work laptop".into(),
            public_key: keys::pair().1,
            address: "10.8.0.3".into(),
            enabled: true,
        },
    ];
    // Filled in, and left off: the demo opens on an ordinary home.
    config.tunnel = Tunnel {
        name: "Dubai".into(),
        host: "203.0.113.24".into(),
        sni: "www.example.com".into(),
        id: "b831381d-6324-4d53-ad4f-8cda48b30811".into(),
        public_key: "jNXHt1yRo0vDuchQlIP6Z0ZvjT3KtzVI-T4E7RoLJS0".into(),
        short_id: "0123abcd".into(),
        ..Tunnel::default()
    };
    config.rule_mut("d4:5d:64:1a:90:10").fixed_ip = "192.168.1.10".into();
    config.rule_mut("a8:23:fe:91:0c:5e").fixed_ip = "192.168.1.42".into();
    crate::validate::check(config).expect("the sample settings are valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sample_configuration_is_valid() {
        let config = sample_config();
        assert_eq!(crate::validate::check(config.clone()).unwrap(), config);
    }

    #[test]
    fn blocking_a_device_stops_its_traffic() {
        let demo = Demo::new();
        let mut config = sample_config();
        let tv = "a8:23:fe:91:0c:5e";
        let total = |seen: &Observed| seen.hosts.iter().find(|h| h.mac == tv).unwrap().down_total;
        let first = total(&demo.observe(&config));
        let second = total(&demo.observe(&config));
        assert!(second > first);
        config.rule_mut(tv).blocked = true;
        assert_eq!(total(&demo.observe(&config)), second);
    }

    #[test]
    fn a_new_device_joins_later_and_wifi_off_takes_wireless_away() {
        let demo = Demo::new();
        let mut config = sample_config();
        assert_eq!(demo.observe(&config).hosts.len(), 9);
        for _ in 0..12 {
            demo.observe(&config);
        }
        let seen = demo.observe(&config);
        assert_eq!(seen.hosts.len(), 10);
        assert_eq!(seen.hosts.iter().filter(|h| h.online).count(), 8);
        config.wifi.enabled = false;
        // Only the three cabled devices stay.
        assert_eq!(
            demo.observe(&config)
                .hosts
                .iter()
                .filter(|h| h.online)
                .count(),
            3
        );
    }
}
