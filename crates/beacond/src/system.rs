//! The machine underneath: either the real one, changed through
//! systemd-networkd, nftables and the programs Beacon runs, or a simulated
//! one for trying Beacon out.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

pub use hearth_kit::host::is_root;
use hearth_kit::host::{find, output, write};

use hearth_proto::net::{
    Band, Config, Medium, Probe, Tool, GUEST_BRIDGE, LAN_BRIDGE, TUNNEL_IFACE, VPN_IFACE,
};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;

use crate::demo::Demo;
use crate::observe::{self, Observed};
use crate::render::{self, Rendered, TABLE};
use crate::tunnel;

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
            System::Real(real) => {
                real.shape().await;
                real.steer().await;
                real.supervise().await
            }
            System::Demo(_) => Vec::new(),
        }
    }

    /// Programs of ours that stop again soon after each start.
    pub async fn failing(&self) -> Vec<&'static str> {
        match self {
            System::Real(real) => real.failing().await,
            System::Demo(_) => Vec::new(),
        }
    }

    /// Sends a lookup through the remote server and times it.
    pub async fn probe_tunnel(&self) -> Option<f32> {
        match self {
            System::Real(_) => tunnel::probe().await,
            System::Demo(demo) => demo.ping().map(|ms| ms + 137.0),
        }
    }

    /// Lets traffic meant for the remote server out the normal way, or
    /// stops that again. True when something changed.
    pub async fn bypass_tunnel(&self, config: &Config, bypass: bool) -> Result<bool, String> {
        match self {
            System::Real(real) => real.bypass_tunnel(config, bypass).await,
            System::Demo(_) => Ok(false),
        }
    }

    /// Whether it may change the network at all.
    pub fn can_apply(&self) -> bool {
        match self {
            System::Real(real) => real.root,
            System::Demo(_) => true,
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

const TOOLS: [(&str, &str); 8] = [
    ("networkctl", "setting up network ports (systemd-networkd)"),
    ("nft", "the firewall and sharing the internet connection"),
    ("dnsmasq", "handing out addresses, DNS and blocking"),
    ("hostapd", "Wi-Fi"),
    ("iw", "listing Wi-Fi devices and their signal"),
    ("wg", "showing which VPN devices are connected"),
    ("tc", "fair sharing"),
    ("sing-box", "the remote server"),
];

/// A program Beacon keeps running, and the settings it was started with.
#[derive(Default)]
struct Service {
    child: Option<Child>,
    /// What to start: program and arguments. Empty when it should not run.
    wanted: Vec<String>,
    /// The settings file's text, to tell whether a restart is needed.
    settings: String,
    started: Option<Instant>,
    /// How many times in a row it stopped soon after it was started.
    quick_stops: usize,
    /// Not to be started again before this.
    not_before: Option<Instant>,
}

/// A program that stops sooner than this did not really start.
const SOON: Duration = Duration::from_secs(30);
/// Seconds to wait before starting a program again that keeps stopping.
const WAITS: [u64; 5] = [0, 5, 15, 60, 300];
/// Quick stops in a row that make it a problem to show.
const FAILING_AFTER: usize = 3;

impl Service {
    /// Asks it to stop, and makes it after a few seconds. pppd in particular
    /// has to say goodbye: a provider that still sees the old session can
    /// refuse a new one for minutes.
    async fn stop(&mut self) {
        self.not_before = None;
        let Some(mut child) = self.child.take() else {
            return;
        };
        if let Some(pid) = child.id() {
            // SAFETY: plain system call. The child has not been waited for,
            // so the number is still its own.
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        }
        if tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .is_err()
        {
            let _ = child.kill().await;
        }
    }

    fn running(&mut self) -> bool {
        match &mut self.child {
            Some(child) => matches!(child.try_wait(), Ok(None)),
            None => false,
        }
    }

    /// Takes note that it stopped by itself after running for `lived`.
    fn stopped(&mut self, lived: Duration, now: Instant) {
        self.child = None;
        self.quick_stops = if lived < SOON { self.quick_stops + 1 } else { 0 };
        let wait = WAITS[self.quick_stops.min(WAITS.len() - 1)];
        self.not_before = Some(now + Duration::from_secs(wait));
    }

    /// Starts it if it should run and does not. True when it was started.
    fn ensure(&mut self) -> Result<bool, String> {
        if self.wanted.is_empty() {
            return Ok(false);
        }
        let now = Instant::now();
        let lived = self.started.map_or(SOON, |at| now - at);
        if self.running() {
            if lived >= SOON {
                self.quick_stops = 0;
            }
            return Ok(false);
        }
        if self.child.is_some() {
            self.stopped(lived, now);
        }
        if self.not_before.is_some_and(|at| at > now) {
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
        self.started = Some(now);
        self.not_before = None;
        Ok(true)
    }

    /// Sets what should run. Restarts only when something changed.
    async fn want(&mut self, wanted: Vec<String>, settings: String) -> Result<bool, String> {
        if wanted != self.wanted || settings != self.settings {
            self.stop().await;
            self.wanted = wanted;
            self.settings = settings;
            self.quick_stops = 0;
        }
        self.ensure()
    }
}

#[derive(Default)]
struct Children {
    dnsmasq: Service,
    hostapd: Service,
    pppd: Service,
    sing_box: Service,
    /// Traffic for the remote server goes out the normal way for now.
    bypassed: bool,
    /// The number of the tunnel's port when it was last given its route.
    steered: Option<u32>,
    /// The queues to have on the ports, and the number of the interface each
    /// was last put on: ppp0 is a new one after every reconnect.
    tc: Vec<Vec<String>>,
    shaped: HashMap<String, u32>,
    /// Whether programs an earlier beacond left running were looked for.
    cleared: bool,
}

/// The device a `tc` line is about.
fn tc_dev(line: &[String]) -> &str {
    let at = line.iter().position(|word| word == "dev");
    at.and_then(|i| line.get(i + 1)).map_or("", String::as_str)
}

/// The kernel's number for an interface, if it exists.
fn ifindex(dev: &str) -> Option<u32> {
    std::fs::read_to_string(format!("/sys/class/net/{dev}/ifindex"))
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Whether a command line is one of the programs Beacon runs, using a file
/// in its own folder `run`.
fn is_ours(cmdline: &[u8], run: &str) -> bool {
    let words: Vec<_> = cmdline
        .split(|b| *b == 0)
        .map(String::from_utf8_lossy)
        .collect();
    let program = words[0].rsplit('/').next().unwrap_or_default();
    matches!(program, "dnsmasq" | "hostapd" | "pppd" | "sing-box")
        && words[1..].iter().any(|word| {
            let file = word.rsplit('=').next().unwrap_or_default();
            file.strip_prefix(run).is_some_and(|rest| rest.starts_with('/'))
        })
}

/// Stops programs an earlier beacond started and did not live to stop. They
/// hold the ports and the card, so new ones could not run.
async fn clear_leftovers(run: &Path) {
    let run = run.to_string_lossy();
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<libc::pid_t>().ok())
        else {
            continue;
        };
        if std::fs::read(entry.path().join("cmdline")).is_ok_and(|line| is_ours(&line, &run)) {
            // SAFETY: plain system call.
            unsafe { libc::kill(pid, libc::SIGTERM) };
            found.push(entry.path());
        }
    }
    for _ in 0..50 {
        if !found.iter().any(|path| path.exists()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

pub struct Real {
    /// Beacon's own folder for generated files, leases and the DNS log.
    run: PathBuf,
    root: bool,
    children: Mutex<Children>,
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
        let mut neighbours = observe::parse_neigh(&neighbours);
        neighbours.retain(|n| n.dev == LAN_BRIDGE || n.dev == GUEST_BRIDGE);
        seen.hosts = observe::hosts(&neighbours, &leases, &stations, wifi);
        for host in &mut seen.hosts {
            host.down_total = down.get(&host.ip).copied().unwrap_or(0);
            host.up_total = up.get(&host.ip).copied().unwrap_or(0);
        }
        // Speaking to each known address keeps the kernel's view fresh, so a
        // device that has left, or an address it no longer uses, is noticed.
        // Port 9 discards what it gets.
        if let Ok(socket) = std::net::UdpSocket::bind("0.0.0.0:0") {
            let _ = socket.set_nonblocking(true);
            let known = neighbours.iter().map(|n| n.ip.as_str());
            for ip in known.chain(leases.iter().map(|(_, ip, _)| ip.as_str())) {
                let _ = socket.send_to(&[0], (ip, 9));
            }
        }
        seen
    }

    async fn apply(&self, config: &Config) -> Result<Vec<String>, String> {
        if !self.root {
            return Err("beacond is not running as root, so it cannot change the network. Run it with sudo, or as a system service.".into());
        }
        let mut log = Vec::new();
        let rendered = render::all(config, &self.run);
        let active = render::active(config);
        {
            let mut children = self.children.lock().await;
            if !children.cleared {
                clear_leftovers(&self.run).await;
                children.cleared = true;
            }
        }

        if active {
            // The firewall goes first, before the machine passes anything on.
            // It names ports, which need not exist yet, and rules that do not
            // load leave everything else untouched.
            let rules = self.run.join("beacon.nft");
            write(&rules, &rendered.nftables, false)?;
            let rules = rules.to_string_lossy();
            output("nft", &["-c", "-f", &rules]).await?;
            output("nft", &["-f", &rules]).await?;
            log.push(format!("nft -f {rules}"));
        }
        self.drop_changed_vpn(&rendered, &mut log).await;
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
                sing_box,
                ..
            } = &mut *children;
            for service in [dnsmasq, hostapd, pppd, sing_box] {
                service.stop().await;
                service.wanted.clear();
                service.quick_stops = 0;
            }
            children.tc.clear();
            children.shaped.clear();
            children.steered = None;
            let _ = tunnel::steer(false, false).await;
            log.push("Nothing to run until an internet port and a home port are chosen.".into());
            return Ok(log);
        }

        // What is ours must exist before anything binds to it.
        let mut ours = vec![LAN_BRIDGE];
        if render::guest_on(config) {
            ours.push(GUEST_BRIDGE);
        }
        if config.vpn.enabled {
            ours.push(VPN_IFACE);
        }
        for step in 1..=50 {
            if ours.iter().all(|dev| ifindex(dev).is_some()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            // A port that was just deleted may have been so after networkd
            // read the units.
            if step % 15 == 0 {
                let _ = output("networkctl", &["reload"]).await;
            }
        }
        if ifindex(LAN_BRIDGE).is_none() {
            return Err(format!("systemd-networkd did not make {LAN_BRIDGE}. Check that it is running: systemctl status systemd-networkd."));
        }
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
        children.bypassed = false;
        if self.start_dnsmasq(&mut children, &rendered.dnsmasq).await? {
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
            Some(text) => {
                // In a file, since every user can read a command line.
                let conf = self.run.join("pppd.conf");
                write(&conf, text, true)?;
                let wanted = vec![
                    "pppd".to_owned(),
                    "file".to_owned(),
                    conf.to_string_lossy().into_owned(),
                ];
                if children.pppd.want(wanted, text.clone()).await? {
                    log.push("Started pppd.".into());
                }
            }
            None => {
                children.pppd.want(Vec::new(), String::new()).await?;
            }
        }
        match &rendered.tunnel {
            Some(text) => {
                let conf = self.run.join("sing-box.json");
                write(&conf, text, true)?;
                let conf = conf.to_string_lossy().into_owned();
                if find("sing-box").is_some() {
                    output("sing-box", &["--disable-color", "check", "-c", &conf]).await?;
                }
                let wanted = ["sing-box", "--disable-color", "run", "-c", &conf];
                let wanted = wanted.map(str::to_owned).to_vec();
                if children.sing_box.want(wanted, text.clone()).await? {
                    log.push("Started sing-box.".into());
                }
            }
            None => {
                children.sing_box.want(Vec::new(), String::new()).await?;
                let _ = std::fs::remove_file(self.run.join("sing-box.json"));
                let _ = tunnel::steer(false, false).await;
            }
        }
        // `steer` sends traffic there as soon as its port exists.
        children.steered = None;
        children.tc.clone_from(&rendered.tc);
        children.shaped.clear();
        for line in &rendered.tc {
            // ppp0 is not there until the provider has answered. `shape` does
            // it then.
            let dev = tc_dev(line);
            let Some(index) = ifindex(dev) else {
                continue;
            };
            let args: Vec<&str> = line.iter().map(String::as_str).collect();
            match output("tc", &args).await {
                Ok(_) => {
                    children.shaped.insert(dev.to_owned(), index);
                    log.push(format!("tc {}", args.join(" ")));
                }
                // Removing a queue that is not there is fine.
                Err(_) if args.get(1) == Some(&"del") => {}
                Err(e) => return Err(e),
            }
        }
        drop(children);
        // networkd's reload took our routing rules away.
        self.steer().await;
        Ok(log)
    }

    /// Writes dnsmasq's settings and starts it with them, if they are new.
    async fn start_dnsmasq(&self, children: &mut Children, text: &str) -> Result<bool, String> {
        let conf = self.run.join("dnsmasq.conf");
        write(&conf, text, false)?;
        let wanted = vec![
            "dnsmasq".to_owned(),
            "--keep-in-foreground".to_owned(),
            format!("--conf-file={}", conf.display()),
            format!("--pid-file={}", self.run.join("dnsmasq.pid").display()),
        ];
        children.dnsmasq.want(wanted, text.to_owned()).await
    }

    /// Keeps marked traffic going into the tunnel: its port is a new one
    /// each time sing-box starts, and others can take our rules away.
    async fn steer(&self) {
        let mut children = self.children.lock().await;
        if children.sing_box.wanted.is_empty() || children.bypassed {
            return;
        }
        let Some(index) = ifindex(TUNNEL_IFACE) else {
            children.steered = None;
            return;
        };
        let new = children.steered != Some(index);
        match tunnel::steer(true, new).await {
            Ok(()) => children.steered = Some(index),
            // Without its route, marked traffic is refused or goes the
            // normal way, as was chosen. Tried again in two seconds.
            Err(e) => hearth_kit::log!("{e}"),
        }
    }

    async fn bypass_tunnel(&self, config: &Config, bypass: bool) -> Result<bool, String> {
        let mut children = self.children.lock().await;
        if children.bypassed == bypass || children.sing_box.wanted.is_empty() {
            return Ok(false);
        }
        if bypass {
            tunnel::steer(false, false).await?;
        }
        children.bypassed = bypass;
        children.steered = None;
        let far = !bypass && tunnel::carries_dns(config);
        let text = render::dnsmasq(config, &self.run, far);
        self.start_dnsmasq(&mut children, &text).await?;
        drop(children);
        self.steer().await;
        Ok(true)
    }

    /// Puts the queues on a port that came, or came back, since they were
    /// last set: ppp0 when the provider reconnects, a USB network card.
    async fn shape(&self) {
        let mut children = self.children.lock().await;
        for line in children.tc.clone() {
            let dev = tc_dev(&line);
            let index = ifindex(dev);
            if index.is_none() || index == children.shaped.get(dev).copied() {
                continue;
            }
            let args: Vec<&str> = line.iter().map(String::as_str).collect();
            if let Err(e) = output("tc", &args).await {
                if args.get(1) != Some(&"del") {
                    hearth_kit::log!("{e}");
                }
            }
            // Also after a failure, or it would be tried every two seconds.
            children.shaped.insert(dev.to_owned(), index.unwrap_or(0));
        }
    }

    /// Removes the VPN's port when its settings changed, so networkd makes
    /// it again with the new ones. A reload does not touch a port of this
    /// kind that exists, so a device added to the VPN could never connect.
    async fn drop_changed_vpn(&self, rendered: &Rendered, log: &mut Vec<String>) {
        let differs = rendered.networkd.iter().any(|(name, text)| {
            render::secret_file(name)
                && std::fs::read_to_string(Path::new(NETWORKD_DIR).join(name))
                    .is_ok_and(|old| old != *text)
        });
        if differs && ifindex(VPN_IFACE).is_some() {
            let _ = output("ip", &["link", "delete", VPN_IFACE]).await;
            log.push(format!("Removed {VPN_IFACE}, to make it again."));
        }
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
        // networkd runs as its own user and must read the keys.
        hearth_kit::host::sync_units(
            dir,
            UNIT_PREFIX,
            &rendered.networkd,
            render::secret_file,
            Some("systemd-network"),
            log,
        )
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
            sing_box,
            ..
        } = &mut *children;
        for (name, service) in [
            ("dnsmasq", dnsmasq),
            ("hostapd", hostapd),
            ("pppd", pppd),
            ("sing-box", sing_box),
        ] {
            // One that keeps stopping is an alert, not news every time.
            if matches!(service.ensure(), Ok(true)) && service.quick_stops < FAILING_AFTER {
                restarted.push(name);
            }
        }
        restarted
    }

    async fn failing(&self) -> Vec<&'static str> {
        let children = self.children.lock().await;
        [
            ("dnsmasq", &children.dnsmasq),
            ("hostapd", &children.hostapd),
            ("pppd", &children.pppd),
            ("sing-box", &children.sing_box),
        ]
        .into_iter()
        .filter(|(_, service)| service.quick_stops >= FAILING_AFTER)
        .map(|(name, _)| name)
        .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_that_keeps_stopping_is_started_less_and_less_often() {
        let mut service = Service::default();
        let now = Instant::now();
        let mut wait = |lived: u64| {
            service.stopped(Duration::from_secs(lived), now);
            (service.not_before.unwrap() - now).as_secs()
        };
        assert_eq!([wait(1), wait(1), wait(1), wait(1), wait(1)], [5, 15, 60, 300, 300]);
        // One that ran for a while is started again at once.
        assert_eq!(wait(3600), 0);
        assert_eq!(service.quick_stops, 0);
    }

    #[test]
    fn only_programs_on_our_own_files_are_ours() {
        let run = "/var/lib/beacon/run";
        let line = |words: &[&str]| words.join("\0").into_bytes();
        assert!(is_ours(
            &line(&["/usr/sbin/dnsmasq", "-k", "--conf-file=/var/lib/beacon/run/dnsmasq.conf"]),
            run
        ));
        assert!(is_ours(&line(&["hostapd", "/var/lib/beacon/run/hostapd.conf"]), run));
        for other in [
            line(&["dnsmasq", "--conf-file=/var/lib/libvirt/dnsmasq/default.conf"]),
            line(&["hostapd", "/var/lib/beacon/runner/hostapd.conf"]),
            line(&["cat", "/var/lib/beacon/run/dnsmasq.conf"]),
            Vec::new(),
        ] {
            assert!(!is_ours(&other, run));
        }
    }

    #[test]
    fn a_queue_knows_its_port() {
        let line = |text: &str| text.split(' ').map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(tc_dev(&line("qdisc replace dev ppp0 root cake")), "ppp0");
        assert_eq!(tc_dev(&line("qdisc show")), "");
    }
}
