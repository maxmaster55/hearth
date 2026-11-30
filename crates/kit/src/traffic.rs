//! Counting each app's data with the internet: one rule for `hearthd`,
//! which says what it wants, and `hearth-priv`, which checks it again as
//! root and loads it.
//!
//! Everything lives in one nftables table of Hearth's own, hooked only on
//! `forward`, after the firewall's own chains have accepted a packet. It
//! sorts forwarded packets by container address into one chain per app and
//! direction, each with a named counter `up_<id>` or `dn_<id>`, so the
//! counts belong to the kernel and outlive a restart of `hearthd`. Only
//! traffic between an app and an address outside [`LOCAL4`] and
//! [`LOCAL6`] is seen: other apps, the home network and the server itself
//! never are.

use std::collections::HashSet;
use std::net::IpAddr;

use serde::{Deserialize, Serialize};

/// The nftables table, in the `inet` family.
pub const TABLE: &str = "hearth_traffic";
/// At most this many apps, and addresses, in one request.
pub const MAX_APPS: usize = 500;
pub const MAX_ADDRS: usize = 2_000;
/// The slowest and fastest limit, in kbit/s.
pub const RATES: std::ops::RangeInclusive<u32> = 64..=10_000_000;
/// The smallest burst a limit allows, in bytes: four 64 KiB packets, the
/// most a network card hands over at once with segmentation offload, so a
/// limited app always gets some data through.
pub const MIN_BURST: u64 = 256 * 1024;

/// Addresses that are not the internet: private networks, carrier-grade
/// NAT (Tailscale), loopback, link-local and multicast.
pub const LOCAL4: [&str; 8] = [
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "224.0.0.0/3",
];
pub const LOCAL6: [&str; 4] = ["::1", "fc00::/7", "fe80::/10", "ff00::/8"];

/// One app as `hearthd` wants it counted and, when a speed or block is set,
/// held back.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct App {
    pub id: String,
    /// Its containers' addresses on Docker networks.
    pub addrs: Vec<IpAddr>,
    /// Speed limits, in kbit/s.
    #[serde(default)]
    pub down_kbit: Option<u32>,
    #[serde(default)]
    pub up_kbit: Option<u32>,
    /// Whether it may not reach the internet at all.
    #[serde(default)]
    pub blocked: bool,
}

/// Bytes an app exchanged with the internet since the counters were last
/// read.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub id: String,
    pub down: u64,
    pub up: u64,
}

/// Whether `id` can name an app's chains and counters: what Docker allows
/// in a container name, which also covers Compose project names.
pub fn valid_id(id: &str) -> bool {
    let mut chars = id.chars();
    id.len() <= 128
        && chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

/// Whether `addr` is one host's own address, as a container has.
fn single_host(addr: &IpAddr) -> bool {
    match addr {
        IpAddr::V4(v4) => {
            !(v4.is_unspecified() || v4.is_loopback() || v4.is_multicast() || v4.is_broadcast())
        }
        IpAddr::V6(v6) => {
            !(v6.is_unspecified()
                || v6.is_loopback()
                || v6.is_multicast()
                || v6.to_ipv4_mapped().is_some())
        }
    }
}

/// Refuses a request [`render`] should not load.
pub fn check(apps: &[App]) -> Result<(), String> {
    if apps.len() > MAX_APPS {
        return Err(format!("At most {MAX_APPS} apps can be counted."));
    }
    if apps.iter().map(|a| a.addrs.len()).sum::<usize>() > MAX_ADDRS {
        return Err(format!("At most {MAX_ADDRS} addresses can be counted."));
    }
    let mut ids = HashSet::new();
    let mut addrs = HashSet::new();
    for app in apps {
        if !valid_id(&app.id) {
            return Err(format!("{:?} is not an app name Hearth counts.", app.id));
        }
        if !ids.insert(app.id.as_str()) {
            return Err(format!("{} is listed twice.", app.id));
        }
        for addr in &app.addrs {
            if !single_host(addr) {
                return Err(format!("{addr} is not a container's address."));
            }
            if !addrs.insert(addr) {
                return Err(format!("{addr} is listed twice."));
            }
        }
        for rate in [app.down_kbit, app.up_kbit].into_iter().flatten() {
            if !RATES.contains(&rate) {
                return Err(format!(
                    "{} kbit/s is not a speed limit Hearth sets ({} to {}).",
                    rate,
                    RATES.start(),
                    RATES.end()
                ));
            }
        }
    }
    Ok(())
}

/// The rule that holds a direction back: none, a speed limit, or a block.
fn hold(app: &App, kbit: Option<u32>) -> Option<String> {
    if app.blocked {
        return Some("drop".into());
    }
    kbit.map(|kbit| {
        let rate = u64::from(kbit) * 125;
        let burst = rate.max(MIN_BURST);
        format!("limit rate over {rate} bytes/second burst {burst} bytes drop")
    })
}

/// The `nft -f` text that replaces the table with exactly `apps`, in one
/// transaction. With no apps it only removes the table.
pub fn render(apps: &[App]) -> String {
    let mut out = format!("table inet {TABLE}\ndelete table inet {TABLE}\n");
    if apps.is_empty() {
        return out;
    }
    let mut apps: Vec<&App> = apps.iter().collect();
    apps.sort_by(|a, b| a.id.cmp(&b.id));
    out += &format!("table inet {TABLE} {{\n");
    out += &format!(
        "\tset local4 {{\n\t\ttype ipv4_addr; flags interval\n\t\telements = {{ {} }}\n\t}}\n",
        LOCAL4.join(", ")
    );
    out += &format!(
        "\tset local6 {{\n\t\ttype ipv6_addr; flags interval\n\t\telements = {{ {} }}\n\t}}\n",
        LOCAL6.join(", ")
    );
    for app in &apps {
        let id = &app.id;
        out += &format!("\tcounter up_{id} {{ packets 0 bytes 0 }}\n\tcounter dn_{id} {{ packets 0 bytes 0 }}\n");
        // An upload counts once it got past the limit: dropped, it never
        // left. A download counts before: dropped, it already came in.
        let counter = |dir: &str| format!("\t\tcounter name \"{dir}_{id}\"\n");
        let held = |kbit| {
            hold(app, kbit)
                .map(|rule| format!("\t\t{rule}\n"))
                .unwrap_or_default()
        };
        out += &format!(
            "\tchain up_{id} {{\n{}{}\t}}\n",
            held(app.up_kbit),
            counter("up")
        );
        out += &format!(
            "\tchain dn_{id} {{\n{}{}\t}}\n",
            counter("dn"),
            held(app.down_kbit)
        );
    }
    out += "\tchain forward {\n\t\ttype filter hook forward priority 10; policy accept;\n";
    for (family, local) in [("ip", "local4"), ("ip6", "local6")] {
        let mut pairs: Vec<(IpAddr, &str)> = apps
            .iter()
            .flat_map(|app| app.addrs.iter().map(|addr| (*addr, app.id.as_str())))
            .filter(|(addr, _)| addr.is_ipv4() == (family == "ip"))
            .collect();
        // An empty map is not valid nft: a family no app has stays out.
        if pairs.is_empty() {
            continue;
        }
        pairs.sort();
        let map = |dir: &str| {
            pairs
                .iter()
                .map(|(addr, id)| format!("{addr} : jump {dir}_{id}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        out += &format!(
            "\t\t{family} daddr != @{local} {family} saddr vmap {{ {} }}\n",
            map("up")
        );
        out += &format!(
            "\t\t{family} saddr != @{local} {family} daddr vmap {{ {} }}\n",
            map("dn")
        );
    }
    out + "\t}\n}\n"
}

/// The counts in `nft -j reset counters table inet hearth_traffic`'s
/// output, by app, sorted by id. Anything else in it is skipped.
pub fn parse_counters(json: &str) -> Result<Vec<Usage>, String> {
    let root: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("nft printed something unexpected: {e}"))?;
    let mut usage: Vec<Usage> = Vec::new();
    let items = root["nftables"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    for counter in items.iter().filter_map(|item| item.get("counter")) {
        let (Some(name), Some(bytes)) = (counter["name"].as_str(), counter["bytes"].as_u64())
        else {
            continue;
        };
        let (id, up) = match (name.strip_prefix("up_"), name.strip_prefix("dn_")) {
            (Some(id), _) => (id, true),
            (_, Some(id)) => (id, false),
            _ => continue,
        };
        let at = match usage.binary_search_by(|u| u.id.as_str().cmp(id)) {
            Ok(at) => at,
            Err(at) => {
                usage.insert(
                    at,
                    Usage {
                        id: id.to_owned(),
                        ..Usage::default()
                    },
                );
                at
            }
        };
        *(if up {
            &mut usage[at].up
        } else {
            &mut usage[at].down
        }) += bytes;
    }
    Ok(usage)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sample both fixtures were made from, and `scripts/check-traffic.py`
    /// loads into a real kernel.
    pub fn sample() -> Vec<App> {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        vec![
            App {
                id: "nextcloud".into(),
                addrs: vec![ip("172.20.0.2"), ip("172.18.0.3")],
                ..App::default()
            },
            App {
                id: "jellyfin".into(),
                addrs: vec![ip("172.18.0.2"), ip("2001:db8:18::2")],
                down_kbit: Some(10_000),
                up_kbit: Some(1_000),
                blocked: false,
            },
            App {
                id: "My.app-1_x".into(),
                addrs: vec![ip("172.19.0.3")],
                up_kbit: Some(64),
                blocked: true,
                ..App::default()
            },
        ]
    }

    #[test]
    fn renders_the_fixture() {
        let fixture = include_str!("../tests/fixtures/traffic.nft");
        assert_eq!(render(&sample()), fixture);
        let mut reversed = sample();
        reversed.reverse();
        assert_eq!(
            render(&reversed),
            fixture,
            "the order of the request does not matter"
        );
    }

    #[test]
    fn renders_what_is_there() {
        assert_eq!(
            render(&[]),
            "table inet hearth_traffic\ndelete table inet hearth_traffic\n",
            "no apps: the table goes"
        );
        let v4_only = render(&sample()[..1]);
        assert!(v4_only.contains("ip daddr != @local4"));
        assert!(
            !v4_only.contains("ip6 "),
            "no empty map for a family nobody has"
        );
        assert!(!v4_only.contains("limit") && !v4_only.contains("drop"));
        let slow = App {
            id: "a".into(),
            addrs: vec!["172.18.0.9".parse().unwrap()],
            down_kbit: Some(100_000),
            ..App::default()
        };
        assert!(
            render(&[slow])
                .contains("limit rate over 12500000 bytes/second burst 12500000 bytes drop"),
            "the burst is a second of the rate once that is more than the floor"
        );
    }

    #[test]
    fn reads_the_counters_nft_printed() {
        let usage = parse_counters(include_str!("../tests/fixtures/traffic-reset.json")).unwrap();
        let ids: Vec<&str> = usage.iter().map(|u| u.id.as_str()).collect();
        assert_eq!(ids, ["My.app-1_x", "jellyfin", "nextcloud"]);
        assert!(usage.iter().all(|u| u.down > 0), "{usage:?}");
        assert_eq!(usage[0].up, 0, "a blocked app sends nothing out");
        assert!(usage[1].up > 0 && usage[2].up > 0, "{usage:?}");
        assert_eq!(parse_counters(r#"{"nftables":[]}"#).unwrap(), []);
        assert!(parse_counters("Error: nope").is_err());
    }

    #[test]
    fn accepts_the_sample() {
        assert_eq!(check(&sample()), Ok(()));
        assert_eq!(check(&[]), Ok(()));
        for id in ["a", "My.app-1_x", "2fauth", &"a".repeat(128)] {
            assert!(valid_id(id), "{id}");
        }
    }

    #[test]
    fn refuses_what_it_should_not_load() {
        let refused = |change: &dyn Fn(&mut Vec<App>)| {
            let mut apps = sample();
            change(&mut apps);
            check(&apps).is_err()
        };
        for id in [
            "",
            "-a",
            ".a",
            "_a",
            "a b",
            "a;b",
            "a\"b",
            "a/b",
            &"a".repeat(129),
        ] {
            assert!(refused(&|apps| apps[0].id = id.into()), "{id:?}");
        }
        assert!(refused(&|apps| apps[1].id = "nextcloud".into()), "twice");
        for addr in [
            "0.0.0.0",
            "127.0.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "ff02::1",
            "::ffff:172.18.0.9",
        ] {
            assert!(
                refused(&|apps| apps[0].addrs.push(addr.parse().unwrap())),
                "{addr}"
            );
        }
        assert!(
            refused(&|apps| apps[0].addrs.push("172.18.0.2".parse().unwrap())),
            "another app's"
        );
        assert!(refused(&|apps| apps[1].down_kbit = Some(63)));
        assert!(refused(&|apps| apps[1].up_kbit = Some(10_000_001)));
        assert!(refused(&|apps| {
            *apps = (0..=MAX_APPS)
                .map(|i| App {
                    id: format!("a{i}"),
                    ..App::default()
                })
                .collect()
        }));
        assert!(refused(&|apps| {
            apps[0].addrs = (0..=MAX_ADDRS as u32)
                .map(|i| IpAddr::from(std::net::Ipv4Addr::from(0xAC12_0000 + i)))
                .collect()
        }));
        let request = r#"{"id":"a","addrs":["172.18.0.2"],"tc":true}"#;
        assert!(
            serde_json::from_str::<App>(request).is_err(),
            "unknown fields are refused"
        );
        let request = r#"{"id":"a","addrs":["172.18.0.2"]}"#;
        assert_eq!(
            serde_json::from_str::<App>(request).unwrap().down_kbit,
            None
        );
    }
}
