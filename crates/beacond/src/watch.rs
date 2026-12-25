//! The loops that keep Beacon's picture of the network current, and the
//! chores that run by the clock: bedtimes, blocklists, the dynamic name.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{Datelike, Local, Timelike};
use hearth_proto::net::{
    Config, Ddns, Fallback, FirewallStats, HistoryPoint, Internet, Link, PeerStatus, Role,
    Snapshot, Tool, TunnelState, TunnelStatus, GUEST_BRIDGE, LAN_BRIDGE, VPN_IFACE,
};
use hearth_proto::{Alert, Level};

use crate::db::Store;
use crate::observe::Observed;
use crate::{blocklist, render, validate, Shared};

const OBSERVE_EVERY: Duration = Duration::from_secs(2);
/// A history point is stored every this many observations.
const SAMPLE_EVERY: u64 = 5;
const PING_EVERY: Duration = Duration::from_secs(5);
/// Pings remembered for the loss figure: an hour's worth.
const PINGS_KEPT: usize = 720;
const LISTS_EVERY: Duration = Duration::from_secs(24 * 3600);
/// How soon to try again when no list could be reached.
const LISTS_RETRY: Duration = Duration::from_secs(900);
const DDNS_EVERY: Duration = Duration::from_secs(300);
/// Devices that turn up this soon after the very first start are not news.
const SETTLE_SECS: u64 = 120;
const BORN_KEY: &str = "born";
const LISTED_KEY: &str = "lists_names";
const LISTS_UPDATED_KEY: &str = "lists_updated";
const DDNS_KEY: &str = "ddns_address";

/// How the internet connection has been answering.
#[derive(Default)]
pub struct Line {
    pub latency_ms: Option<f32>,
    answered: VecDeque<bool>,
    /// What is pinged. A server that never answers says nothing.
    target: String,
    answers: bool,
    lost_in_a_row: usize,
}

/// Pings lost in a row that mean nothing gets through: about half a minute.
const OUTAGE: usize = 6;

impl Line {
    fn note(&mut self, target: &str, reply: Option<f32>) {
        if self.target != target {
            *self = Line {
                target: target.to_owned(),
                ..Line::default()
            };
        }
        self.latency_ms = reply;
        if reply.is_some() {
            if self.out() {
                // An outage is over, not an hour of a bad connection.
                let kept = self.answered.len() - self.lost_in_a_row.min(self.answered.len());
                self.answered.truncate(kept);
            }
            self.answers = true;
            self.lost_in_a_row = 0;
        } else {
            self.lost_in_a_row += 1;
        }
        if self.answered.len() == PINGS_KEPT {
            self.answered.pop_front();
        }
        self.answered.push_back(reply.is_some());
    }

    /// Whether nothing gets through any more. The port can be up, with an
    /// address, while the provider behind it is not there.
    pub fn out(&self) -> bool {
        self.answers && self.lost_in_a_row >= OUTAGE
    }

    /// Pings lost, 0 to 100.
    pub fn loss(&self) -> f32 {
        if self.answered.is_empty() {
            return 0.0;
        }
        let lost = self.answered.iter().filter(|ok| !**ok).count();
        lost as f32 * 100.0 / self.answered.len() as f32
    }
}

/// Asks something through the remote server every few seconds, and lets
/// traffic out the normal way while it does not answer, if that was chosen.
pub async fn tunnel_loop(shared: Arc<Shared>) {
    loop {
        let config = shared.stage.lock().unwrap().applied().clone();
        if config.tunnel.enabled && render::active(&config) {
            let reply = shared.system.probe_tunnel().await;
            let _guard = shared.applying.lock().await;
            // Other settings can have come in while the answer was awaited.
            let same = shared.stage.lock().unwrap().applied().tunnel == config.tunnel;
            if same {
                let bypass = {
                    let mut health = shared.tunnel.lock().unwrap();
                    health.note(&config.tunnel, reply);
                    health.bypass(&config.tunnel)
                };
                if let Err(message) = shared.system.bypass_tunnel(&config, bypass).await {
                    hearth_kit::log!("{message}");
                }
            }
        }
        tokio::time::sleep(PING_EVERY).await;
    }
}

/// Counts since midnight from a counter that only grows, or restarts.
#[derive(Default)]
struct Daily {
    last: u64,
    today: u64,
}

impl Daily {
    fn take(&mut self, total: u64, primed: bool) -> u64 {
        let delta = if total >= self.last {
            total - self.last
        } else {
            total
        };
        self.last = total;
        if primed {
            self.today += delta;
        }
        delta
    }
}

/// Which part each interface plays, according to the settings.
pub fn roles(links: &mut [Link], config: &Config) {
    for link in links {
        link.role = if link.name == render::wan_dev(config) || link.name == config.wan.iface {
            Role::Internet
        } else if link.name == LAN_BRIDGE || config.lan.ifaces.contains(&link.name) {
            Role::Home
        } else if link.name == GUEST_BRIDGE || link.name == render::GUEST_AP {
            Role::Guest
        } else if link.name == VPN_IFACE {
            Role::Vpn
        } else if config.wifi.enabled && link.name == config.wifi.iface {
            Role::Wifi
        } else {
            Role::Other
        };
    }
}

/// The devices whose bedtime includes `minutes` after midnight.
pub fn asleep(config: &Config, minutes: u32) -> Vec<String> {
    config
        .devices
        .iter()
        .filter(|rule| rule.bedtime)
        .filter(|rule| {
            let (Some(from), Some(to)) = (
                validate::clock_minutes(&rule.bed_from),
                validate::clock_minutes(&rule.bed_to),
            ) else {
                return false;
            };
            if from <= to {
                (from..to).contains(&minutes)
            } else {
                // Over midnight.
                minutes >= from || minutes < to
            }
        })
        .map(|rule| rule.mac.clone())
        .collect()
}

/// What Beacon itself has trouble with.
#[derive(Default)]
pub struct Trouble {
    /// Why the settings are not on the machine.
    pub apply: Option<String>,
    /// Programs that stop again after every start.
    pub failing: Vec<&'static str>,
}

/// The problems that are true now, worst first.
pub fn evaluate(
    snapshot: &Snapshot,
    config: &Config,
    tools: &[Tool],
    demo: bool,
    root: bool,
    trouble: &Trouble,
) -> Vec<Alert> {
    let mut found = Vec::new();
    let mut add = |key: String, level: Level, text: String| {
        found.push(Alert {
            key,
            level,
            text,
            since: 0,
        })
    };
    let active = render::active(config);
    if !active {
        add(
            "setup".into(),
            Level::Info,
            "Beacon is only watching. Choose the internet port and a home port in Settings to start routing.".into(),
        );
    } else if !snapshot.internet.up {
        add(
            "internet".into(),
            Level::Critical,
            "The internet connection is down.".into(),
        );
    } else if snapshot.internet.loss >= 20.0 {
        add(
            "loss".into(),
            Level::Warn,
            format!(
                "The internet connection is losing {:.0}% of what is sent.",
                snapshot.internet.loss
            ),
        );
    }
    if active && snapshot.tunnel.state == TunnelState::Down {
        let title = config.tunnel.title();
        let (level, text) = match config.tunnel.fallback {
            Fallback::Block => (
                Level::Critical,
                format!("{title} is not answering, so the devices that use it have no internet. Beacon keeps trying."),
            ),
            Fallback::Direct => (
                Level::Warn,
                format!("{title} is not answering, so traffic goes out the normal way and your own address shows. Beacon keeps trying."),
            ),
        };
        // While the internet is down there is no more to say.
        if snapshot.internet.up {
            add("tunnel".into(), level, text);
        }
    }
    if let Some(message) = trouble.apply.as_ref().filter(|_| demo || root) {
        add(
            "apply".into(),
            Level::Critical,
            format!("Beacon's settings could not be put on this machine. {message}"),
        );
    }
    for name in &trouble.failing {
        add(
            format!("failing:{name}"),
            Level::Critical,
            format!("{name} stops again each time it is started. The system log says why: journalctl -u beacond."),
        );
    }
    if !demo && !root {
        add(
            "root".into(),
            Level::Warn,
            "beacond is not running as root: it can show the network but not change it.".into(),
        );
    }
    let missing = |name: &str| tools.iter().any(|tool| tool.name == name && !tool.found);
    let wanted = [
        ("networkctl", active),
        ("nft", active),
        ("dnsmasq", active),
        ("hostapd", config.wifi.enabled),
        ("tc", config.qos.enabled),
        ("sing-box", config.tunnel.enabled),
    ];
    for (name, needed) in wanted {
        if needed && missing(name) {
            let what = tools
                .iter()
                .find(|tool| tool.name == name)
                .map_or("", |tool| &tool.needed_for);
            add(
                format!("tool:{name}"),
                Level::Critical,
                format!("{name} is not installed. It is needed for {what}."),
            );
        }
    }
    for device in snapshot.devices.iter().filter(|device| device.is_new) {
        add(
            format!("new:{}", device.mac),
            Level::Warn,
            format!("A new device joined: {}.", device.name),
        );
    }
    found.sort_by(|a, b| b.level.cmp(&a.level));
    found
}

/// Seconds a problem stays after it was last seen. The loss is counted over
/// an hour and can hover around its limit for minutes.
fn hold(alert: &Alert) -> u64 {
    if alert.key == "loss" {
        600
    } else {
        0
    }
}

fn megabits(bytes_per_second: f64) -> f32 {
    (bytes_per_second * 8.0 / 1_000_000.0) as f32
}

/// Watches the network: every two seconds, what is connected and how much
/// is flowing.
pub async fn observe_loop(shared: Arc<Shared>) {
    let born = match shared.db.get(BORN_KEY).and_then(|v| v.parse::<u64>().ok()) {
        Some(born) => born,
        None => {
            let now = hearth_kit::now();
            shared.db.set(BORN_KEY, &now.to_string());
            now
        }
    };
    let started = Instant::now();
    let tools = shared.system.tools();
    let (mut rx, mut tx, mut dropped) = (Daily::default(), Daily::default(), Daily::default());
    let mut day = 0;
    let mut tick: u64 = 0;
    let mut last = Instant::now();
    let mut was_up: Option<bool> = None;
    let mut connected: Vec<u32> = Vec::new();
    let mut counted = String::new();
    loop {
        let config = shared.stage.lock().unwrap().applied().clone();
        let mut seen: Observed = shared.system.observe(&config).await;
        let dt = last.elapsed().as_secs_f64().max(0.001);
        last = Instant::now();
        let now = hearth_kit::now();
        let local = Local::now();
        let today = local.ordinal();
        if today != day {
            day = today;
            (rx.today, tx.today, dropped.today) = (0, 0, 0);
        }
        roles(&mut seen.links, &config);

        // Devices.
        // The pretend network is complete at once; a real one takes a while
        // to show everything that was already there.
        let settle = if shared.system.is_demo() {
            8
        } else {
            SETTLE_SECS
        };
        let settling = now.saturating_sub(born) < settle;
        let (devices, update) = {
            let mut registry = shared.registry.lock().unwrap();
            let update = registry.update(&seen.hosts, now, dt, today, settling);
            (registry.list(), update)
        };
        for stored in &update.save {
            shared.db.save_device(stored);
        }
        for name in &update.joined {
            shared.emit(format!("{name} joined the network for the first time."));
        }

        // The internet connection.
        // Another port has other totals.
        let same = counted == render::wan_dev(&config);
        if !same {
            counted = render::wan_dev(&config).to_owned();
        }
        let primed = tick > 0 && same;
        let down = rx.take(seen.wan_rx, primed) as f64 / dt;
        let up = tx.take(seen.wan_tx, primed) as f64 / dt;
        dropped.take(seen.dropped, tick > 0);
        let wan = seen
            .links
            .iter()
            .find(|link| link.name == render::wan_dev(&config));
        let address = wan
            .map(|link| link.address.split('/').next().unwrap_or("").to_owned())
            .unwrap_or_default();
        let (latency_ms, loss, out) = {
            let line = shared.line.lock().unwrap();
            (line.latency_ms, line.loss(), line.out())
        };
        let internet = Internet {
            up: wan.is_some_and(|link| link.up) && !address.is_empty() && !out,
            address,
            gateway: String::new(),
            latency_ms,
            loss,
            down: if primed { down } else { 0.0 },
            up_rate: if primed { up } else { 0.0 },
            today_down: rx.today,
            today_up: tx.today,
        };
        if render::active(&config) && was_up.is_some_and(|was| was != internet.up) {
            shared.emit(if internet.up {
                "The internet connection is back."
            } else {
                "The internet connection went down."
            });
        }
        was_up = Some(internet.up);

        // VPN devices, matched to their settings by key.
        let peers: Vec<PeerStatus> = config
            .vpn
            .peers
            .iter()
            .filter_map(|peer| {
                let live = seen
                    .peers
                    .iter()
                    .find(|p| p.public_key == peer.public_key)?;
                Some(PeerStatus {
                    id: peer.id,
                    endpoint: live.endpoint.clone(),
                    last_seen: live.last_seen,
                    today: live.rx + live.tx,
                })
            })
            .collect();
        let now_connected: Vec<u32> = peers
            .iter()
            .filter(|p| now.saturating_sub(p.last_seen) < 180)
            .map(|p| p.id)
            .collect();
        if primed {
            for id in now_connected.iter().filter(|id| !connected.contains(id)) {
                if let (Some(peer), Some(status)) = (
                    config.vpn.peers.iter().find(|p| p.id == *id),
                    peers.iter().find(|p| p.id == *id),
                ) {
                    shared.emit(format!(
                        "{} connected to the VPN from {}.",
                        peer.name, status.endpoint
                    ));
                }
            }
        }
        connected = now_connected;

        // Names looked up.
        let dns = {
            let names: std::collections::HashMap<&str, &str> = devices
                .iter()
                .map(|device| (device.ip.as_str(), device.name.as_str()))
                .collect();
            let name_of = |ip: &str| names.get(ip).map_or(ip, |name| name).to_owned();
            let mut dns = shared.dns.lock().unwrap();
            dns.roll(today);
            if shared.system.is_demo() {
                demo_lookups(&mut dns, tick, now);
            } else {
                dns.read(&shared.run.join("dns.log"), now, &name_of);
            }
            hearth_proto::net::DnsStats {
                queries: dns.queries,
                blocked: dns.blocked,
                listed: shared
                    .db
                    .get(LISTED_KEY)
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0),
                lists_updated: shared
                    .db
                    .get(LISTS_UPDATED_KEY)
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0),
            }
        };

        // Bedtimes, by the clock.
        let sleeping = asleep(&config, local.hour() * 60 + local.minute());
        let changed = shared.asleep_sent.lock().unwrap().as_ref() != Some(&sleeping);
        if changed {
            shared.system.set_asleep(&sleeping).await;
            *shared.asleep_sent.lock().unwrap() = Some(sleeping);
        }

        for name in shared.system.supervise().await {
            shared.emit(format!("{name} had stopped and was started again."));
        }

        let tunnel = {
            let health = shared.tunnel.lock().unwrap();
            let state = health.state(&config.tunnel);
            TunnelStatus {
                state,
                latency_ms: health.latency_ms.filter(|_| state == TunnelState::Up),
            }
        };
        let mut snapshot = Snapshot {
            host: std::fs::read_to_string("/proc/sys/kernel/hostname")
                .map(|s| s.trim().to_owned())
                .unwrap_or_default(),
            uptime_secs: started.elapsed().as_secs(),
            internet,
            links: seen.links,
            devices,
            dns,
            firewall: FirewallStats {
                dropped: dropped.today,
                connections: seen.connections,
            },
            peers,
            tunnel,
            alerts: Vec::new(),
        };
        let root = match &shared.system {
            crate::system::System::Real(real) => real.is_root(),
            crate::system::System::Demo(_) => true,
        };
        let failing = shared.system.failing().await;
        let apply = shared.stage.lock().unwrap().trouble.clone();
        let trouble = Trouble { apply, failing };
        let demo = shared.system.is_demo();
        let found = evaluate(&snapshot, &config, &tools, demo, root, &trouble);
        let (current, change) = shared.alerts.apply(found, now, hold);
        for alert in &change.raised {
            // A new device already made an event when it joined.
            if !alert.key.starts_with("new:") {
                shared.emit(alert.text.clone());
            }
            shared.notify("Beacon alert", &alert.text, alert.level);
        }
        for alert in change
            .resolved
            .iter()
            .filter(|a| !a.key.starts_with("new:"))
        {
            shared.emit(format!("Resolved: {}", alert.text));
        }
        snapshot.alerts = current;

        if tick % SAMPLE_EVERY == 0 && primed {
            shared.db.add_sample(&HistoryPoint {
                time: now,
                down: megabits(snapshot.internet.down),
                up: megabits(snapshot.internet.up_rate),
                latency_ms: snapshot.internet.latency_ms,
                devices: snapshot.devices.iter().filter(|d| d.online).count() as f32,
            });
        }
        shared.snapshot.send_replace(snapshot);
        tick += 1;
        tokio::time::sleep(OBSERVE_EVERY).await;
    }
}

/// Pretend lookups, so the demo's DNS figures move.
fn demo_lookups(dns: &mut crate::dnslog::DnsLog, tick: u64, now: u64) {
    const NAMES: [(&str, bool); 8] = [
        ("api.lgtvsdp.com", false),
        ("doubleclick.net", true),
        ("github.com", false),
        ("google-analytics.com", true),
        ("jellyfin.lan", false),
        ("time.cloudflare.com", false),
        ("graph.facebook.com", true),
        ("fonts.gstatic.com", false),
    ];
    const CLIENTS: [&str; 4] = [
        "192.168.1.42",
        "192.168.1.20",
        "192.168.1.61",
        "192.168.1.77",
    ];
    let mut text = String::new();
    for step in 0..4 {
        let (name, blocked) = NAMES[((tick * 5 + step * 3) % 8) as usize];
        let client = CLIENTS[((tick + step) % 4) as usize];
        text.push_str(&format!(
            "Nov 15 09:00:00 dnsmasq[1]: query[A] {name} from {client}\n"
        ));
        if blocked {
            text.push_str(&format!(
                "Nov 15 09:00:00 dnsmasq[1]: config {name} is 0.0.0.0\n"
            ));
        }
    }
    dns.feed(&text, now, &|ip| ip.to_owned());
}

/// Times the round trip to the internet every few seconds.
pub async fn latency_loop(shared: Arc<Shared>) {
    loop {
        let (active, target) = {
            let stage = shared.stage.lock().unwrap();
            let target = stage
                .applied()
                .dns
                .upstream
                .iter()
                .find(|server| server.parse::<std::net::Ipv4Addr>().is_ok())
                .cloned()
                .unwrap_or_else(|| "1.1.1.1".into());
            (render::active(stage.applied()), target)
        };
        if active {
            let reply = shared.system.ping(&target).await;
            shared.line.lock().unwrap().note(&target, reply);
        }
        tokio::time::sleep(PING_EVERY).await;
    }
}

/// Fetches the blocklists now. Says what happened as an event; when nothing
/// did, only if somebody `asked`. Failures are not said when this is `again`
/// after one. Returns whether any list was reached.
pub async fn update_lists(shared: &Arc<Shared>, asked: bool, again: bool) -> bool {
    let config = shared.stage.lock().unwrap().applied().clone();
    let file = shared.run.join("blocklist.conf");
    let kept = shared.lists.clone();
    let lists = blocklist::sources(&config).len();
    let wanted = lists > 0;
    if shared.system.is_demo() {
        let names = if wanted { "214880" } else { "0" };
        shared.db.set(LISTED_KEY, names);
        shared
            .db
            .set(LISTS_UPDATED_KEY, &hearth_kit::now().to_string());
        return true;
    }
    let built = tokio::task::spawn_blocking(move || blocklist::build(&config, &file, &kept)).await;
    match built {
        Ok(Ok(built)) => {
            let reached = !wanted || built.failed.len() < lists;
            shared.db.set(LISTED_KEY, &built.count.to_string());
            if reached {
                shared
                    .db
                    .set(LISTS_UPDATED_KEY, &hearth_kit::now().to_string());
            }
            // With the same names as before the DNS server is left running.
            if built.changed {
                shared.system.reload_dns().await;
            }
            if wanted && reached && (built.changed || asked) {
                shared.emit(format!("Blocklists updated: {} names.", built.count));
            }
            if reached || !again {
                for message in built.failed {
                    shared.emit(format!(
                        "A blocklist could not be fetched. Its last copy is used, if there is one. {message}"
                    ));
                }
            }
            reached
        }
        Ok(Err(message)) => {
            if !again {
                shared.emit(format!(
                    "The blocklists could not be fetched, so the earlier ones stay. {message}"
                ));
            }
            false
        }
        Err(_) => false,
    }
}

/// Refreshes the blocklists daily, and at once when the choice of lists changes.
pub async fn lists_loop(shared: Arc<Shared>) {
    // Give the network a moment after start.
    tokio::time::sleep(Duration::from_secs(5)).await;
    let mut again = false;
    loop {
        // No list reached at all is the connection, not the lists: a router
        // that just started may take minutes to get online.
        again = !update_lists(&shared, false, again).await;
        let next = if again { LISTS_RETRY } else { LISTS_EVERY };
        tokio::select! {
            () = tokio::time::sleep(next) => {}
            () = shared.lists_changed.notified() => {}
        }
    }
}

/// What was last told to the dynamic-name provider: the internet address, and
/// where it was sent, so a new provider or name is told as well. Hashed,
/// since the update address can hold a token.
fn ddns_sent(ddns: &Ddns, address: &str) -> String {
    let text = format!("{}\n{}\n{address}", ddns.hostname, ddns.url);
    hearth_kit::auth::sha256_hex(text.as_bytes())
}

/// Tells the dynamic-name provider when the internet address changes.
pub async fn ddns_loop(shared: Arc<Shared>) {
    // What could not be sent, so that it is said once and not at every try.
    let mut failed = None;
    loop {
        tokio::time::sleep(Duration::from_secs(20)).await;
        let ddns = shared.stage.lock().unwrap().applied().ddns.clone();
        let address = shared.snapshot.borrow().internet.address.clone();
        let key = ddns_sent(&ddns, &address);
        let stale = shared.db.get(DDNS_KEY).as_deref() != Some(key.as_str());
        if ddns.enabled && !address.is_empty() && stale && !shared.system.is_demo() {
            let url = ddns.url.replace("{ip}", &address);
            let sent = tokio::task::spawn_blocking(move || {
                let agent: ureq::Agent = ureq::Agent::config_builder()
                    .timeout_global(Some(Duration::from_secs(20)))
                    .build()
                    .into();
                agent.get(&url).call().is_ok()
            })
            .await;
            match sent {
                Ok(true) => {
                    failed = None;
                    shared.db.set(DDNS_KEY, &key);
                    shared.emit(format!("{} now points at {address}.", ddns.hostname));
                }
                // The error may hold the update address with its token, so it
                // is not shown.
                Ok(false) if failed.as_ref() != Some(&key) => {
                    failed = Some(key);
                    shared.emit(format!(
                        "{} could not be updated. Check the update address. Beacon keeps trying.",
                        ddns.hostname
                    ));
                }
                _ => {}
            }
        }
        tokio::time::sleep(DDNS_EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearth_proto::net::Device;

    fn router() -> Config {
        let mut config = Config::default();
        config.wan.iface = "enp1s0".into();
        config.lan.ifaces = vec!["enp2s0".into()];
        config
    }

    #[test]
    fn bedtime_can_cross_midnight() {
        let mut config = router();
        let rule = config.rule_mut("aa:bb:cc:00:11:22");
        rule.bedtime = true;
        let at = |h: u32, m: u32| asleep(&config, h * 60 + m).len();
        assert_eq!(
            [at(22, 59), at(23, 0), at(3, 0), at(6, 59), at(7, 0)],
            [0, 1, 1, 1, 0]
        );

        let mut config = router();
        let rule = config.rule_mut("aa:bb:cc:00:11:22");
        rule.bedtime = true;
        rule.bed_from = "13:00".into();
        rule.bed_to = "14:30".into();
        assert_eq!(asleep(&config, 13 * 60 + 15).len(), 1);
        assert!(asleep(&config, 15 * 60).is_empty());
        // Without the switch the times mean nothing.
        config.devices[0].bedtime = false;
        assert!(asleep(&config, 13 * 60 + 15).is_empty());
    }

    #[test]
    fn interfaces_get_their_roles() {
        let mut config = router();
        config.wifi.enabled = true;
        config.wifi.iface = "wlan0".into();
        let mut links: Vec<Link> = ["enp1s0", "enp2s0", "br-lan", "wlan0", "wg0", "docker0"]
            .iter()
            .map(|name| Link {
                name: name.to_string(),
                ..Link::default()
            })
            .collect();
        roles(&mut links, &config);
        let got: Vec<Role> = links.iter().map(|l| l.role).collect();
        assert_eq!(
            got,
            [
                Role::Internet,
                Role::Home,
                Role::Home,
                Role::Wifi,
                Role::Vpn,
                Role::Other
            ]
        );
    }

    #[test]
    fn alerts_say_what_needs_attention() {
        let tools = vec![Tool {
            name: "hostapd".into(),
            needed_for: "Wi-Fi".into(),
            found: false,
        }];
        let none = Trouble::default();
        // Not set up yet: one calm note, no alarm about the internet.
        let found = evaluate(&Snapshot::default(), &Config::default(), &tools, true, true, &none);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].key.as_str(), found[0].level),
            ("setup", Level::Info)
        );

        let mut config = router();
        config.wifi.enabled = true;
        let trouble = Trouble {
            apply: Some("no card".into()),
            failing: vec!["dnsmasq"],
        };
        let found = evaluate(&Snapshot::default(), &config, &[], false, true, &trouble);
        let keys: Vec<&str> = found.iter().map(|a| a.key.as_str()).collect();
        assert_eq!(keys, ["internet", "apply", "failing:dnsmasq"]);

        let mut snapshot = Snapshot::default();
        snapshot.devices.push(Device {
            mac: "24:6f:28:3f:a2:c8".into(),
            name: "espressif-3fa2".into(),
            is_new: true,
            ..Device::default()
        });
        let found = evaluate(&snapshot, &config, &tools, false, false, &none);
        let keys: Vec<&str> = found.iter().map(|a| a.key.as_str()).collect();
        // Worst first.
        assert_eq!(
            keys,
            ["internet", "tool:hostapd", "root", "new:24:6f:28:3f:a2:c8"]
        );

        snapshot.internet.up = true;
        snapshot.internet.loss = 35.0;
        let found = evaluate(&snapshot, &config, &[], true, true, &none);
        assert!(found
            .iter()
            .any(|a| a.key == "loss" && a.text.contains("35%")));
    }

    #[test]
    fn daily_sums_survive_counter_resets() {
        let mut daily = Daily::default();
        // The first reading only sets the starting point.
        assert_eq!(daily.take(1000, false), 1000);
        assert_eq!(daily.today, 0);
        daily.take(1500, true);
        daily.take(200, true);
        assert_eq!(daily.today, 700);
    }

    #[test]
    fn loss_is_a_share_of_recent_pings() {
        let mut line = Line::default();
        assert_eq!(line.loss(), 0.0);
        for reply in [Some(10.0), None, Some(12.0), Some(11.0)] {
            line.note("1.1.1.1", reply);
        }
        assert_eq!(line.loss(), 25.0);
        assert_eq!(line.latency_ms, Some(11.0));
        // Half a minute without an answer is an outage. Once it is over it
        // does not count as a connection that loses things.
        for _ in 0..OUTAGE - 1 {
            line.note("1.1.1.1", None);
        }
        assert!(!line.out());
        line.note("1.1.1.1", None);
        assert!(line.out());
        line.note("1.1.1.1", Some(9.0));
        assert!(!line.out());
        assert_eq!(line.loss(), 20.0);
        // A server that never answers is not an outage.
        for _ in 0..20 {
            line.note("10.0.0.53", None);
        }
        assert!(!line.out());
    }
}
