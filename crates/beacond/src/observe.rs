//! What the network is doing, read from the kernel and the programs Beacon
//! runs. The parsers are pure; `Real::observe` in `system` feeds them.

use std::collections::{BTreeMap, HashMap};

use hearth_proto::net::{Link, Medium};
use serde_json::Value;

/// One device as the system sees it right now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Host {
    pub mac: String,
    pub ip: String,
    pub hostname: String,
    /// Known only in demo mode; otherwise looked up from the hardware address.
    pub vendor: String,
    pub medium: Medium,
    pub signal: Option<i32>,
    pub online: bool,
    /// Bytes from and to the internet since counting began.
    pub down_total: u64,
    pub up_total: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PeerSeen {
    pub public_key: String,
    pub endpoint: String,
    pub last_seen: u64,
    pub rx: u64,
    pub tx: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Observed {
    pub links: Vec<Link>,
    pub hosts: Vec<Host>,
    /// Bytes through the internet port since boot.
    pub wan_rx: u64,
    pub wan_tx: u64,
    pub connections: u64,
    /// Packets from the internet dropped since the rules were loaded.
    pub dropped: u64,
    pub peers: Vec<PeerSeen>,
}

/// `ip -j addr`: every interface except loopback, with its first IPv4 address.
pub fn parse_links(json: &str) -> Vec<Link> {
    let Ok(Value::Array(items)) = serde_json::from_str(json) else {
        return Vec::new();
    };
    items
        .iter()
        .filter(|item| item["link_type"] != "loopback")
        .filter_map(|item| {
            let flags = item["flags"].as_array()?;
            let has = |flag: &str| flags.iter().any(|f| f == flag);
            let address = item["addr_info"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|a| a["family"] == "inet" && a["scope"] == "global")
                .map(|a| format!("{}/{}", a["local"].as_str().unwrap_or(""), a["prefixlen"]))
                .unwrap_or_default();
            Some(Link {
                name: item["ifname"].as_str()?.to_owned(),
                up: has("LOWER_UP"),
                mac: item["address"].as_str().unwrap_or("").to_owned(),
                address,
                ..Link::default()
            })
        })
        .collect()
}

/// One neighbour-table entry.
#[derive(Debug, PartialEq)]
pub struct Neighbour {
    pub ip: String,
    pub dev: String,
    pub mac: String,
    /// The kernel has heard from it, or has not yet given up on it.
    pub present: bool,
}

/// `ip -j -4 neigh`.
pub fn parse_neigh(json: &str) -> Vec<Neighbour> {
    let Ok(Value::Array(items)) = serde_json::from_str(json) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let states = item["state"].as_array()?;
            let present = states
                .iter()
                .any(|s| matches!(s.as_str(), Some("REACHABLE" | "STALE" | "DELAY" | "PROBE")));
            Some(Neighbour {
                ip: item["dst"].as_str()?.to_owned(),
                dev: item["dev"].as_str()?.to_owned(),
                mac: item["lladdr"].as_str()?.to_ascii_lowercase(),
                present,
            })
        })
        .collect()
}

/// dnsmasq's lease file: `expiry mac ip hostname client-id` per line.
/// Returns hardware address, address and name ("" when the device gave none).
pub fn parse_leases(text: &str) -> Vec<(String, String, String)> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let _expiry = fields.next()?;
            let mac = fields.next()?.to_ascii_lowercase();
            let ip = fields.next()?.to_owned();
            let name = fields.next().filter(|n| *n != "*").unwrap_or("").to_owned();
            // IPv6 leases carry an IAID where the hardware address would be.
            (mac.len() == 17 && ip.contains('.')).then_some((mac, ip, name))
        })
        .collect()
}

/// The devices, one per hardware address, from who the kernel has heard
/// (`neighbours`, on the home side), the leases and the Wi-Fi `stations`.
/// A device that changed its address has an entry for each for a while: the
/// leased one counts, or else always the same one, since the address says
/// which traffic is the device's.
pub fn hosts(
    neighbours: &[Neighbour],
    leases: &[(String, String, String)],
    stations: &HashMap<String, Option<i32>>,
    wifi: Medium,
) -> Vec<Host> {
    let mut hosts: BTreeMap<&str, Host> = BTreeMap::new();
    for (mac, ip, name) in leases {
        // The lease that was given last is last in the file.
        hosts.insert(
            mac,
            Host {
                mac: mac.clone(),
                ip: ip.clone(),
                hostname: name.clone(),
                ..Host::default()
            },
        );
    }
    let mut present: Vec<&Neighbour> = neighbours.iter().filter(|n| n.present).collect();
    present.sort_by_key(|n| n.ip.parse::<std::net::Ipv4Addr>().ok());
    for n in &present {
        let station = stations.get(&n.mac);
        let host = hosts.entry(&n.mac).or_default();
        let leased = present.iter().any(|o| o.mac == n.mac && o.ip == host.ip);
        if !host.online && !leased {
            host.ip.clone_from(&n.ip);
        }
        host.mac.clone_from(&n.mac);
        host.online = true;
        host.signal = station.copied().flatten();
        host.medium = if station.is_some() {
            wifi
        } else {
            Medium::Cable
        };
    }
    hosts.into_values().collect()
}

/// `iw dev <card> station dump`: hardware address and signal in dBm.
pub fn parse_stations(text: &str) -> Vec<(String, Option<i32>)> {
    let mut stations: Vec<(String, Option<i32>)> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("Station ") {
            if let Some(mac) = rest.split_whitespace().next() {
                stations.push((mac.to_ascii_lowercase(), None));
            }
        } else if let Some(rest) = line.strip_prefix("signal:") {
            let dbm = rest.split_whitespace().next().and_then(|v| v.parse().ok());
            if let Some(last) = stations.last_mut() {
                last.1 = dbm;
            }
        }
    }
    stations
}

/// `nft -j list set`: bytes counted per address.
pub fn parse_acct(json: &str) -> HashMap<String, u64> {
    let mut totals = HashMap::new();
    let Ok(root) = serde_json::from_str::<Value>(json) else {
        return totals;
    };
    let sets = root["nftables"].as_array().into_iter().flatten();
    for elem in sets.flat_map(|item| item["set"]["elem"].as_array().into_iter().flatten()) {
        let elem = &elem["elem"];
        if let (Some(ip), Some(bytes)) = (elem["val"].as_str(), elem["counter"]["bytes"].as_u64()) {
            totals.insert(ip.to_owned(), bytes);
        }
    }
    totals
}

/// `nft -j list counter`: packets counted.
pub fn parse_counter(json: &str) -> u64 {
    serde_json::from_str::<Value>(json)
        .ok()
        .and_then(|root| {
            root["nftables"]
                .as_array()?
                .iter()
                .find_map(|item| item["counter"]["packets"].as_u64())
        })
        .unwrap_or(0)
}

/// `wg show <iface> dump`: the first line is the interface, the rest peers.
pub fn parse_wg(text: &str) -> Vec<PeerSeen> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let fields: Vec<&str> = line.split('\t').collect();
            (fields.len() >= 7).then(|| PeerSeen {
                public_key: fields[0].to_owned(),
                endpoint: if fields[2] == "(none)" {
                    String::new()
                } else {
                    // Drop the port: `203.0.113.9:51234` or `[2001:db8::1]:51234`.
                    fields[2]
                        .rsplit_once(':')
                        .map_or(fields[2], |(host, _)| host)
                        .trim_matches(['[', ']'])
                        .to_owned()
                },
                last_seen: fields[4].parse().unwrap_or(0),
                rx: fields[5].parse().unwrap_or(0),
                tx: fields[6].parse().unwrap_or(0),
            })
        })
        .collect()
}

/// The round-trip time in a `ping` reply line, in milliseconds.
pub fn parse_ping(text: &str) -> Option<f32> {
    let after = text.split("time=").nth(1)?;
    after.split_whitespace().next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_is_one_host_whatever_addresses_it_had() {
        let near = |mac: &str, ip: &str| Neighbour {
            mac: mac.into(),
            ip: ip.into(),
            dev: "br-lan".into(),
            present: true,
        };
        let lease = |mac: &str, ip: &str| (mac.to_owned(), ip.to_owned(), "name".to_owned());
        let seen = |neighbours: &[Neighbour], leases: &[(String, String, String)]| {
            hosts(neighbours, leases, &HashMap::new(), Medium::Wifi5)
                .into_iter()
                .map(|h| (h.mac, h.ip, h.online))
                .collect::<Vec<_>>()
        };
        let one = |mac: &str, ip: &str, online| vec![(mac.to_owned(), ip.to_owned(), online)];
        // The leased address wins over one it had before, in either order.
        let (old, new) = (near("a", "192.168.1.9"), near("a", "192.168.1.100"));
        let leases = [lease("a", "192.168.1.100")];
        assert_eq!(seen(&[old, new], &leases), one("a", "192.168.1.100", true));
        // A lease the device does not use says nothing about its address.
        let fixed = [near("a", "192.168.1.9")];
        assert_eq!(seen(&fixed, &leases), one("a", "192.168.1.9", true));
        // Without a lease it is always the same one.
        let (x, y) = (near("a", "192.168.1.9"), near("a", "192.168.1.100"));
        assert_eq!(seen(&[y, x], &[]), one("a", "192.168.1.9", true));
        // Away: known from its lease only.
        assert_eq!(seen(&[], &leases), one("a", "192.168.1.100", false));
    }

    #[test]
    fn links_come_from_ip_addr() {
        // Trimmed from a real `ip -j addr`.
        let json = r#"[{"ifindex":1,"ifname":"lo","flags":["LOOPBACK","UP","LOWER_UP"],"link_type":"loopback","address":"00:00:00:00:00:00","addr_info":[{"family":"inet","local":"127.0.0.1","prefixlen":8,"scope":"host"}]},
        {"ifindex":2,"ifname":"enp7s0","flags":["NO-CARRIER","BROADCAST","MULTICAST","UP"],"operstate":"DOWN","link_type":"ether","address":"00:2b:67:ee:de:bd","addr_info":[]},
        {"ifindex":3,"ifname":"wlp0s20f3","flags":["BROADCAST","MULTICAST","UP","LOWER_UP"],"operstate":"UP","link_type":"ether","address":"ac:12:03:8b:ab:23","addr_info":[{"family":"inet","local":"169.254.77.2","prefixlen":16,"scope":"link"},{"family":"inet","local":"192.168.0.133","prefixlen":24,"scope":"global"},{"family":"inet6","local":"fe80::1","prefixlen":64,"scope":"link"}]}]"#;
        let links = parse_links(json);
        assert_eq!(links.len(), 2);
        assert_eq!(
            (
                links[0].name.as_str(),
                links[0].up,
                links[0].address.as_str()
            ),
            ("enp7s0", false, "")
        );
        assert_eq!(links[1].address, "192.168.0.133/24");
        assert!(links[1].up && links[1].mac == "ac:12:03:8b:ab:23");
        assert!(parse_links("not json").is_empty());
    }

    #[test]
    fn neighbours_that_failed_are_absent() {
        let json = r#"[{"dst":"192.168.7.2","dev":"br-lan","lladdr":"76:36:00:04:7B:79","state":["STALE"]},
        {"dst":"192.168.0.1","dev":"br-lan","lladdr":"d8:07:b6:91:a6:66","state":["REACHABLE"]},
        {"dst":"192.168.0.9","dev":"br-lan","state":["FAILED"]}]"#;
        let found = parse_neigh(json);
        // The failed entry has no hardware address and is skipped.
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].mac, "76:36:00:04:7b:79");
        assert!(found[0].present && found[1].present);
    }

    #[test]
    fn leases_keep_names_when_given() {
        let text = "1731662800 a8:23:fe:91:0c:5e 192.168.1.42 lgwebostv 01:a8:23:fe:91:0c:5e\n\
                    1731662801 AA:BB:CC:00:11:22 192.168.1.61 * *\n\
                    duid 00:01:00:01:2c\n\
                    1731662802 123456 fd00::5 phone 00:01\n";
        assert_eq!(
            parse_leases(text),
            [
                (
                    "a8:23:fe:91:0c:5e".to_owned(),
                    "192.168.1.42".to_owned(),
                    "lgwebostv".to_owned()
                ),
                (
                    "aa:bb:cc:00:11:22".to_owned(),
                    "192.168.1.61".to_owned(),
                    String::new()
                ),
            ]
        );
    }

    #[test]
    fn stations_and_their_signal() {
        let text = "Station a8:23:fe:91:0c:5e (on wlan0)\n\tinactive time:\t120 ms\n\tsignal:  \t-52 [-52, -60] dBm\n\ttx bitrate:\t866.7 MBit/s\nStation aa:bb:cc:00:11:22 (on wlan0)\n\trx bytes:\t10\n";
        assert_eq!(
            parse_stations(text),
            [
                ("a8:23:fe:91:0c:5e".to_owned(), Some(-52)),
                ("aa:bb:cc:00:11:22".to_owned(), None)
            ]
        );
    }

    #[test]
    fn wireguard_dump() {
        let text = "privkey\tpubkey\t51820\toff\nPEERKEY=\t(none)\t203.0.113.9:51234\t10.8.0.2/32\t1731662800\t1000\t2000\t25\nOTHER=\t(none)\t(none)\t10.8.0.3/32\t0\t0\t0\toff\n";
        let peers = parse_wg(text);
        assert_eq!(peers.len(), 2);
        assert_eq!(peers[0].endpoint, "203.0.113.9");
        assert_eq!(
            (peers[0].last_seen, peers[0].rx, peers[0].tx),
            (1731662800, 1000, 2000)
        );
        assert_eq!(peers[1].endpoint, "");
    }

    #[test]
    fn ping_time() {
        let text = "64 bytes from 1.1.1.1: icmp_seq=1 ttl=57 time=12.4 ms\n";
        assert_eq!(parse_ping(text), Some(12.4));
        assert_eq!(parse_ping("100% packet loss"), None);
    }
}
