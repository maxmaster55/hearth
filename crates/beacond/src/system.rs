//! The machine underneath: either the real one, changed through
//! systemd-networkd, nftables and the programs Beacon runs, or a simulated
//! one for trying Beacon out.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use hearth_proto::net::{Band, Config, Medium, Probe, Tool, GUEST_BRIDGE, LAN_BRIDGE, VPN_IFACE};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use crate::demo::Demo;
use crate::observe::{self, Host, Observed};
use crate::render::{self, Rendered, TABLE};

/// Where systemd-networkd reads units that last until the next boot. Using
/// it means removing Beacon and rebooting gives the machine back untouched.
const NETWORKD_DIR: &str = "/run/systemd/network";
const UNIT_PREFIX: &str = "10-beacon-";

pub enum System {
    Real(Real),
    Demo(Demo),
}

impl System {
    pub fn is_demo(&self) -> bool {
        matches!(self, System::Demo(_))
    }

    pub async fn observe(&self, config: &Config) -> Observed {
        match self {
            System::Real(real) => real.observe(config).await,
            System::Demo(demo) => demo.observe(config),
        }
    }

    /// Makes the system match `config`. Returns what was done, line by line.
    pub async fn apply(&self, config: &Config) -> Result<Vec<String>, String> {
        match self {
            System::Real(real) => real.apply(config).await,
            System::Demo(demo) => Ok(demo.apply(config)),
        }
    }

    /// Replaces the set of devices that are in their bedtime.
    pub async fn set_asleep(&self, macs: &[String]) {
        match self {
            System::Real(real) => real.set_asleep(macs).await,
            System::Demo(demo) => demo.set_asleep(macs),
        }
    }

    /// Round trip to `target` in milliseconds, if a ping came back.
    pub async fn ping(&self, target: &str) -> Option<f32> {
        match self {
            System::Real(_) => {
                let out = output("ping", &["-n", "-c", "1", "-W", "1", target])
                    .await
                    .ok()?;
                observe::parse_ping(&out)
            }
            System::Demo(demo) => demo.ping(),
        }
    }

    /// Restarts the DNS server so it reads a new blocklist.
    pub async fn reload_dns(&self) {
        if let System::Real(real) = self {
            real.children.lock().await.dnsmasq.stop().await;
            real.supervise().await;
        }
    }

    /// Restarts any program of ours that has died. Returns their names.
    pub async fn supervise(&self) -> Vec<&'static str> {
        match self {
            System::Real(real) => real.supervise().await,
            System::Demo(_) => Vec::new(),
        }
    }

    pub fn tools(&self) -> Vec<Tool> {
        let demo = self.is_demo();
        TOOLS
            .iter()
            .map(|(name, needed_for)| Tool {
                name: (*name).to_owned(),
                needed_for: (*needed_for).to_owned(),
                found: demo || find(name).is_some(),
            })
            .collect()
    }

    /// The command a diagnostic runs.
    pub fn probe(&self, probe: Probe, target: &str) -> Command {
        if self.is_demo() {
            let script = match probe {
                Probe::Ping => format!("for i in 1 2 3 4; do echo \"64 bytes from {target}: icmp_seq=$i ttl=57 time=1$i.2 ms\"; sleep 0.3; done; echo; echo \"4 packets transmitted, 4 received, 0% packet loss\""),
                Probe::Trace => format!("echo \" 1  192.168.1.1  0.4 ms\"; sleep 0.3; echo \" 2  10.20.0.1  3.1 ms\"; sleep 0.3; echo \" 3  {target}  12.2 ms\""),
                Probe::Lookup => format!("echo \"93.184.215.14  {target}\""),
            };
            let mut command = Command::new("sh");
            command.args(["-c", &script]);
            return command;
        }
        let (program, args): (&str, Vec<&str>) = match probe {
            Probe::Ping => ("ping", vec!["-n", "-c", "5", target]),
            Probe::Trace if find("traceroute").is_some() => ("traceroute", vec!["-n", target]),
            Probe::Trace => ("tracepath", vec!["-n", target]),
            Probe::Lookup => ("getent", vec!["ahosts", target]),
        };
        let mut command = Command::new(program);
        command.args(args);
        command
    }
}

const TOOLS: [(&str, &str); 7] = [
    ("networkctl", "setting up network ports (systemd-networkd)"),
    ("nft", "the firewall and sharing the internet connection"),
    ("dnsmasq", "handing out addresses, DNS and blocking"),
    ("hostapd", "Wi-Fi"),
    ("iw", "listing Wi-Fi devices and their signal"),
    ("wg", "showing which VPN devices are connected"),
    ("tc", "fair sharing"),
];

/// The full path of a program on `PATH`.
fn find(program: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .chain([PathBuf::from("/usr/sbin"), PathBuf::from("/sbin")])
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}

/// Runs a program and returns what it printed, or why it failed.
async fn output(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(find(program).unwrap_or_else(|| program.into()))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(format!("{program} {}: {}", args.join(" "), err.trim()))
    }
}

/// A program Beacon keeps running, and the settings it was started with.
#[derive(Default)]
struct Service {
    child: Option<Child>,
    /// What to start: program and arguments. Empty when it should not run.
    wanted: Vec<String>,
    /// The settings file's text, to tell whether a restart is needed.
    settings: String,
}

impl Service {
    async fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill().await;
        }
    }

    fn running(&mut self) -> bool {
        match &mut self.child {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }

    /// Starts it if it should run and does not. True when it was started.
    fn ensure(&mut self) -> Result<bool, String> {
        if self.wanted.is_empty() || self.running() {
            return Ok(false);
        }
        let program = find(&self.wanted[0]).ok_or_else(|| {
            format!(
                "{} is not installed. Install it, then apply again.",
                self.wanted[0]
            )
        })?;
        let child = Command::new(program)
            .args(&self.wanted[1..])
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", self.wanted[0]))?;
        self.child = Some(child);
        Ok(true)
    }

    /// Sets what should run. Restarts only when something changed.
    async fn want(&mut self, wanted: Vec<String>, settings: String) -> Result<bool, String> {
        if wanted != self.wanted || settings != self.settings {
            self.stop().await;
            self.wanted = wanted;
            self.settings = settings;
        }
        self.ensure()
    }
}

#[derive(Default)]
struct Children {
    dnsmasq: Service,
    hostapd: Service,
    pppd: Service,
}

/// Whether this process may change the network.
pub fn is_root() -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self")
        .map(|m| m.uid() == 0)
        .unwrap_or(false)
}

pub struct Real {
    /// Beacon's own folder for generated files, leases and the DNS log.
    run: PathBuf,
    root: bool,
    children: Mutex<Children>,
}

fn write(path: &Path, text: &str, secret: bool) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let describe = |e: std::io::Error| format!("cannot write {}: {e}", path.display());
    std::fs::write(path, text).map_err(describe)?;
    let mode = if secret { 0o640 } else { 0o644 };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).map_err(describe)
}

impl Real {
    pub fn new(run: PathBuf) -> Real {
        Real {
            run,
            root: is_root(),
            children: Mutex::default(),
        }
    }

    pub fn is_root(&self) -> bool {
        self.root
    }

    async fn observe(&self, config: &Config) -> Observed {
        let mut seen = Observed::default();
        if let Ok(json) = output("ip", &["-j", "addr"]).await {
            seen.links = observe::parse_links(&json);
        }
        for link in &mut seen.links {
            let sys = Path::new("/sys/class/net").join(&link.name);
            link.wireless = sys.join("wireless").exists() || sys.join("phy80211").exists();
            link.speed_mbit = std::fs::read_to_string(sys.join("speed"))
                .ok()
                .and_then(|s| s.trim().parse::<i64>().ok())
                .filter(|speed| *speed > 0)
                .map(|speed| speed as u32);
        }
        let counter = |dev: &str, name: &str| {
            std::fs::read_to_string(format!("/sys/class/net/{dev}/statistics/{name}"))
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(0)
        };
        let wan = render::wan_dev(config);
        if !wan.is_empty() {
            seen.wan_rx = counter(wan, "rx_bytes");
            seen.wan_tx = counter(wan, "tx_bytes");
        }
        seen.connections = std::fs::read_to_string("/proc/sys/net/netfilter/nf_conntrack_count")
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or(0);
        if !render::active(config) {
            return seen;
        }

        // Devices: everything the kernel has heard from on the home side,
        // named from the leases, with Wi-Fi details from the access point.
        let leases = std::fs::read_to_string(self.run.join("leases")).unwrap_or_default();
        let leases = observe::parse_leases(&leases);
        let mut stations = HashMap::new();
        if config.wifi.enabled {
            for card in [config.wifi.iface.as_str(), render::GUEST_AP] {
                if let Ok(text) = output("iw", &["dev", card, "station", "dump"]).await {
                    stations.extend(observe::parse_stations(&text));
                }
            }
        }
        let wifi = match config.wifi.band {
            Band::G2 => Medium::Wifi2,
            Band::G5 => Medium::Wifi5,
        };
        let (mut down, mut up) = (HashMap::new(), HashMap::new());
        if self.root {
            if let Ok(json) =
                output("nft", &["-j", "list", "set", "inet", TABLE, "acct_down"]).await
            {
                down = observe::parse_acct(&json);
            }
            if let Ok(json) = output("nft", &["-j", "list", "set", "inet", TABLE, "acct_up"]).await
            {
                up = observe::parse_acct(&json);
            }
            if let Ok(json) = output(
                "nft",
                &["-j", "list", "counter", "inet", TABLE, "wan_dropped"],
            )
            .await
            {
                seen.dropped = observe::parse_counter(&json);
            }
            if config.vpn.enabled {
                if let Ok(text) = output("wg", &["show", VPN_IFACE, "dump"]).await {
                    seen.peers = observe::parse_wg(&text);
                }
            }
        }
        let neighbours = output("ip", &["-j", "-4", "neigh"])
            .await
            .unwrap_or_default();
        let mut hosts: HashMap<String, Host> = HashMap::new();
        for n in observe::parse_neigh(&neighbours) {
            if n.dev != LAN_BRIDGE && n.dev != GUEST_BRIDGE {
                continue;
            }
            let station = stations.get(&n.mac);
            hosts.insert(
                n.mac.clone(),
                Host {
                    down_total: down.get(&n.ip).copied().unwrap_or(0),
                    up_total: up.get(&n.ip).copied().unwrap_or(0),
                    medium: if station.is_some() {
                        wifi
                    } else {
                        Medium::Cable
                    },
                    signal: station.copied().flatten(),
                    online: n.present,
                    mac: n.mac,
                    ip: n.ip,
                    ..Host::default()
                },
            );
        }
        for (mac, ip, name) in leases {
            let host = hosts.entry(mac.clone()).or_insert_with(|| Host {
                mac,
                ip: ip.clone(),
                ..Host::default()
            });
            host.hostname = name;
        }
        // Speaking to each known address keeps the kernel's view fresh, so a
        // device that has left is noticed. Port 9 discards what it gets.
        if let Ok(socket) = std::net::UdpSocket::bind("0.0.0.0:0") {
            let _ = socket.set_nonblocking(true);
            for host in hosts.values() {
                let _ = socket.send_to(&[0], (host.ip.as_str(), 9));
            }
        }
        seen.hosts = hosts.into_values().collect();
        seen
    }

    async fn apply(&self, config: &Config) -> Result<Vec<String>, String> {
        if !self.root {
            return Err("beacond is not running as root, so it cannot change the network. Run it with sudo, or as a system service.".into());
        }
        let mut log = Vec::new();
        let rendered = render::all(config, &self.run);
        let active = render::active(config);

        self.sync_units(&rendered, &mut log)?;
        if active {
            for knob in ["net/ipv4/ip_forward", "net/ipv6/conf/all/forwarding"] {
                let _ = std::fs::write(Path::new("/proc/sys").join(knob), "1");
            }
        }
        output("networkctl", &["reload"]).await?;
        log.push("networkctl reload".into());
        self.settle_ports(config, &mut log).await;

        if !active {
            // Not a router (any more): take our rules and programs away.
            let _ = output("nft", &["delete", "table", "inet", TABLE]).await;
            let mut children = self.children.lock().await;
            let Children {
                dnsmasq,
                hostapd,
                pppd,
            } = &mut *children;
            for service in [dnsmasq, hostapd, pppd] {
                service.stop().await;
                service.wanted.clear();
            }
            log.push("Nothing to run until an internet port and a home port are chosen.".into());
            return Ok(log);
        }

        // The bridge must exist before anything binds to it.
        for _ in 0..50 {
            if Path::new("/sys/class/net").join(LAN_BRIDGE).exists() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }

        let rules = self.run.join("beacon.nft");
        write(&rules, &rendered.nftables, false)?;
        let rules = rules.to_string_lossy();
        // Check first: a file that does not parse must not half-load.
        output("nft", &["-c", "-f", &rules]).await?;
        output("nft", &["-f", &rules]).await?;
        log.push(format!("nft -f {rules}"));
        if output("nft", &["list", "chain", "ip", "filter", "DOCKER-USER"])
            .await
            .is_ok()
        {
            let file = self.run.join("docker.nft");
            write(&file, &rendered.docker, false)?;
            output("nft", &["-f", &file.to_string_lossy()]).await?;
            let chain = output("nft", &["list", "chain", "ip", "filter", "DOCKER-USER"]).await?;
            if !chain.contains("jump BEACON") {
                output(
                    "nft",
                    &[
                        "insert",
                        "rule",
                        "ip",
                        "filter",
                        "DOCKER-USER",
                        "jump",
                        "BEACON",
                    ],
                )
                .await?;
            }
            log.push("Let home traffic past Docker's forwarding policy.".into());
        }

        let mut children = self.children.lock().await;
        let blocklist = self.run.join("blocklist.conf");
        if !blocklist.exists() {
            write(&blocklist, "", false)?;
        }
        let conf = self.run.join("dnsmasq.conf");
        write(&conf, &rendered.dnsmasq, false)?;
        let wanted = vec![
            "dnsmasq".to_owned(),
            "--keep-in-foreground".to_owned(),
            format!("--conf-file={}", conf.display()),
            format!("--pid-file={}", self.run.join("dnsmasq.pid").display()),
        ];
        if children
            .dnsmasq
            .want(wanted, rendered.dnsmasq.clone())
            .await?
        {
            log.push("Started dnsmasq.".into());
        }
        match &rendered.hostapd {
            Some(text) => {
                let conf = self.run.join("hostapd.conf");
                write(&conf, text, true)?;
                let wanted = vec!["hostapd".to_owned(), conf.to_string_lossy().into_owned()];
                if children.hostapd.want(wanted, text.clone()).await? {
                    log.push("Started hostapd.".into());
                }
            }
            None => {
                children.hostapd.want(Vec::new(), String::new()).await?;
            }
        }
        match &rendered.pppd {
            Some(args) => {
                let mut wanted = vec!["pppd".to_owned()];
                wanted.extend(args.iter().cloned());
                if children.pppd.want(wanted, String::new()).await? {
                    log.push("Started pppd.".into());
                }
            }
            None => {
                children.pppd.want(Vec::new(), String::new()).await?;
            }
        }
        drop(children);

        for args in &rendered.tc {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            match output("tc", &args).await {
                Ok(_) => log.push(format!("tc {}", args.join(" "))),
                // Removing a queue that is not there is fine.
                Err(_) if args.get(1) == Some(&"del") => {}
                Err(e) => return Err(e),
            }
        }
        Ok(log)
    }

    /// Makes every port this or the last configuration used take up its
    /// current settings, and removes interfaces of ours that are no longer
    /// wanted. A reload alone leaves a port as it was, which after going
    /// back would leave it in a bridge that should not exist any more.
    async fn settle_ports(&self, config: &Config, log: &mut Vec<String>) {
        let active = render::active(config);
        let ours = [
            (LAN_BRIDGE, active),
            (GUEST_BRIDGE, active && render::guest_on(config)),
            (VPN_IFACE, active && config.vpn.enabled),
        ];
        let exists = |dev: &str| Path::new("/sys/class/net").join(dev).exists();
        for (dev, wanted) in ours {
            if !wanted && exists(dev) {
                let _ = output("ip", &["link", "delete", dev]).await;
                log.push(format!("Removed {dev}."));
            }
        }
        let list = self.run.join("ports");
        let mut ports: Vec<String> = std::fs::read_to_string(&list)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        let mut now: Vec<String> = Vec::new();
        if active {
            now.push(config.wan.iface.clone());
            now.extend(config.lan.ifaces.iter().cloned());
        }
        for port in &now {
            if !ports.contains(port) {
                ports.push(port.clone());
            }
        }
        for port in ports
            .iter()
            .filter(|port| crate::validate::iface_ok(port) && exists(port))
        {
            // Fails for a port networkd does not manage; that is fine.
            let _ = output("networkctl", &["reconfigure", port]).await;
        }
        let _ = std::fs::write(&list, now.join("\n"));
    }

    /// Writes this configuration's networkd units and removes ours that it
    /// no longer has.
    fn sync_units(&self, rendered: &Rendered, log: &mut Vec<String>) -> Result<(), String> {
        let dir = Path::new(NETWORKD_DIR);
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {NETWORKD_DIR}: {e}"))?;
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let ours = name.starts_with(UNIT_PREFIX);
                if ours && !rendered.networkd.iter().any(|(wanted, _)| *wanted == name) {
                    let _ = std::fs::remove_file(entry.path());
                    log.push(format!("Removed {name}."));
                }
            }
        }
        for (name, text) in &rendered.networkd {
            let path = dir.join(name);
            let secret = render::secret_file(name);
            write(&path, text, secret)?;
            if secret {
                // networkd runs as its own user and must read the key.
                let _ = std::process::Command::new("chgrp")
                    .args(["systemd-network", &path.to_string_lossy()])
                    .status();
            }
        }
        log.push(format!(
            "Wrote {} units to {NETWORKD_DIR}.",
            rendered.networkd.len()
        ));
        Ok(())
    }

    async fn set_asleep(&self, macs: &[String]) {
        if !self.root {
            return;
        }
        let mut script = format!("flush set inet {TABLE} asleep\n");
        if !macs.is_empty() {
            script.push_str(&format!(
                "add element inet {TABLE} asleep {{ {} }}\n",
                macs.join(", ")
            ));
        }
        let file = self.run.join("asleep.nft");
        if write(&file, &script, false).is_ok() {
            // Fails harmlessly while the table does not exist.
            let _ = output("nft", &["-f", &file.to_string_lossy()]).await;
        }
    }

    async fn supervise(&self) -> Vec<&'static str> {
        let mut children = self.children.lock().await;
        let mut restarted = Vec::new();
        let Children {
            dnsmasq,
            hostapd,
            pppd,
        } = &mut *children;
        for (name, service) in [("dnsmasq", dnsmasq), ("hostapd", hostapd), ("pppd", pppd)] {
            if matches!(service.ensure(), Ok(true)) {
                restarted.push(name);
            }
        }
        restarted
    }
}
