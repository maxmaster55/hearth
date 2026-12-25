//! The wire protocol between `beacond`, the router manager, and its page.
//!
//! Two kinds of state travel here. [`Config`] is what the person wants the
//! router to do; it is edited as a draft and only reaches the system when
//! applied and then kept. [`Snapshot`] is what the network is doing now.

use serde::{Deserialize, Serialize};

pub use crate::{Alert, Event, Job, JobState, Level, Range};

/// Protocol version. Bump it when a message changes shape.
pub const VERSION: u32 = 2;

/// The bridge every home-network port joins.
pub const LAN_BRIDGE: &str = "br-lan";
pub const GUEST_BRIDGE: &str = "br-guest";
pub const VPN_IFACE: &str = "wg0";
/// The port traffic for the remote server goes into.
pub const TUNNEL_IFACE: &str = "beacon-tun";
/// Stands in for a stored SSH key: the server never sends the key itself,
/// and getting this back means "keep the one stored".
pub const KEY_KEPT: &str = "(kept)";

// ---- Configuration ----------------------------------------------------------

/// Everything the router is told to do.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub wan: Wan,
    pub lan: Lan,
    pub dhcp: Dhcp,
    pub dns: Dns,
    pub wifi: Wifi,
    pub firewall: Firewall,
    pub vpn: Vpn,
    pub tunnel: Tunnel,
    pub qos: Qos,
    pub ddns: Ddns,
    pub routes: Vec<Route>,
    pub devices: Vec<DeviceRule>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WanMode {
    /// The provider hands out the address.
    #[default]
    Dhcp,
    Static,
    Pppoe,
}

/// The connection to the provider.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Wan {
    /// Network port that faces the provider. Empty until one is chosen;
    /// nothing is applied to the system while it is.
    pub iface: String,
    pub mode: WanMode,
    /// For `Static`: address with prefix, such as `203.0.113.7/24`.
    pub address: String,
    pub gateway: String,
    /// For `Pppoe`.
    pub username: String,
    pub password: String,
    pub mtu: u16,
    /// Hardware address to present instead of the port's own. Empty for none.
    pub mac: String,
    pub ipv6: bool,
    /// Answer pings from the internet.
    pub ping: bool,
}

impl Default for Wan {
    fn default() -> Wan {
        Wan {
            iface: String::new(),
            mode: WanMode::Dhcp,
            address: String::new(),
            gateway: String::new(),
            username: String::new(),
            password: String::new(),
            mtu: 1500,
            mac: String::new(),
            ipv6: true,
            ping: false,
        }
    }
}

/// The home network.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Lan {
    /// Wired ports bridged into the home network.
    pub ifaces: Vec<String>,
    /// The router's own address on it.
    pub address: String,
    pub prefix: u8,
    /// Ending for local names: `printer.lan`.
    pub domain: String,
}

impl Default for Lan {
    fn default() -> Lan {
        Lan {
            ifaces: Vec::new(),
            address: "192.168.1.1".into(),
            prefix: 24,
            domain: "lan".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Dhcp {
    pub enabled: bool,
    pub start: String,
    pub end: String,
    pub lease_hours: u32,
}

impl Default for Dhcp {
    fn default() -> Dhcp {
        Dhcp {
            enabled: true,
            start: "192.168.1.50".into(),
            end: "192.168.1.250".into(),
            lease_hours: 12,
        }
    }
}

/// A local name that resolves to an address.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub name: String,
    pub ip: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Dns {
    /// Servers that names are looked up at, as addresses.
    pub upstream: Vec<String>,
    pub block_ads: bool,
    pub block_adult: bool,
    /// Extra blocklists, as URLs of hosts files.
    pub lists: Vec<String>,
    pub records: Vec<Record>,
    /// Names that are never blocked, whatever the lists say.
    pub allow: Vec<String>,
    /// Names that are always blocked.
    pub deny: Vec<String>,
}

impl Default for Dns {
    fn default() -> Dns {
        Dns {
            upstream: vec!["9.9.9.9".into(), "1.1.1.1".into()],
            block_ads: false,
            block_adult: false,
            lists: Vec::new(),
            records: Vec::new(),
            allow: Vec::new(),
            deny: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WifiSecurity {
    Wpa2,
    Wpa3,
    /// WPA3, with WPA2 for devices that cannot do it.
    #[default]
    Mixed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Band {
    G2,
    #[default]
    G5,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Guest {
    pub enabled: bool,
    pub ssid: String,
    pub password: String,
    /// The router's address on the guest network; guests get a /24 around it.
    pub address: String,
}

impl Default for Guest {
    fn default() -> Guest {
        Guest {
            enabled: false,
            ssid: "Guests".into(),
            password: String::new(),
            address: "192.168.9.1".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Wifi {
    pub enabled: bool,
    /// The wireless card to run the access point on.
    pub iface: String,
    pub ssid: String,
    pub password: String,
    pub security: WifiSecurity,
    pub band: Band,
    pub channel: u16,
    /// Channel width in MHz: 20, 40 or 80.
    pub width: u16,
    pub hidden: bool,
    /// Two letters, such as `DE`. Radios need it to pick legal channels.
    pub country: String,
    pub guest: Guest,
}

impl Default for Wifi {
    fn default() -> Wifi {
        Wifi {
            enabled: false,
            iface: String::new(),
            ssid: "Home".into(),
            password: String::new(),
            security: WifiSecurity::Mixed,
            band: Band::G5,
            channel: 36,
            width: 80,
            hidden: false,
            country: String::new(),
            guest: Guest::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Proto {
    #[default]
    Tcp,
    Udp,
    Both,
}

/// Lets the internet reach one port of one device at home.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Forward {
    pub id: u32,
    pub name: String,
    pub proto: Proto,
    /// The port on the internet side.
    pub port: u16,
    pub to: String,
    pub to_port: u16,
    pub enabled: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Zone {
    #[default]
    Home,
    Internet,
    Guest,
    Vpn,
    /// The router itself.
    Router,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Allow,
    #[default]
    Drop,
    /// Refuse and say so, so the sender does not wait for a timeout.
    Reject,
}

/// A rule of the person's own, checked before the built-in ones.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rule {
    pub id: u32,
    pub name: String,
    pub action: Action,
    pub from: Zone,
    pub to: Zone,
    /// Limit to one sender or receiver: an address or `a.b.c.d/nn`. Empty for any.
    pub source: String,
    pub dest: String,
    /// `None` for every protocol.
    pub proto: Option<Proto>,
    /// 0 for every port.
    pub port: u16,
    pub enabled: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Firewall {
    pub forwards: Vec<Forward>,
    pub rules: Vec<Rule>,
}

/// One of the person's own devices that may connect from outside.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Peer {
    pub id: u32,
    pub name: String,
    pub public_key: String,
    pub address: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Vpn {
    pub enabled: bool,
    pub port: u16,
    /// The router's address inside the tunnel; peers share its /24.
    pub address: String,
    /// The name or address peers dial. Empty: the dynamic name, else the
    /// internet address at the time a peer is added.
    pub endpoint: String,
    /// The router's WireGuard key. The server never sends it: the page
    /// always sees it empty, and an empty value means "keep the one stored".
    pub private_key: String,
    pub public_key: String,
    pub peers: Vec<Peer>,
}

impl Default for Vpn {
    fn default() -> Vpn {
        Vpn {
            enabled: false,
            port: 51820,
            address: "10.8.0.1".into(),
            endpoint: String::new(),
            private_key: String::new(),
            public_key: String::new(),
            peers: Vec::new(),
        }
    }
}

/// How the remote server is spoken to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TunnelKind {
    /// VLESS over REALITY: looks like a visit to the site named in `sni`.
    #[default]
    Reality,
    /// VLESS over a WebSocket on a site with its own certificate.
    Websocket,
    /// Trojan over TLS, with its own certificate.
    Trojan,
    Ssh,
}

/// What happens when the remote server does not answer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fallback {
    /// Nothing goes out, so nobody sees this home's own address.
    #[default]
    Block,
    /// Traffic goes out the normal way until the server is back.
    Direct,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TunnelUse {
    /// Everything on the home network, and devices on the VPN.
    #[default]
    Everyone,
    /// The devices whose rule says so.
    Chosen,
}

/// Sends the home's traffic out through a server elsewhere.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tunnel {
    pub enabled: bool,
    pub name: String,
    pub kind: TunnelKind,
    /// The server's name or address.
    pub host: String,
    pub port: u16,
    /// The site name sent in the open when connecting. With REALITY, any
    /// site the server was set up for; otherwise the certificate's name,
    /// and empty for `host`.
    pub sni: String,
    /// The user ID, for REALITY and WebSocket.
    pub id: String,
    /// For Trojan, or for SSH without a key.
    pub password: String,
    /// REALITY: the server's public key and the short ID.
    pub public_key: String,
    pub short_id: String,
    /// REALITY: whether the server expects the Vision flow.
    pub vision: bool,
    /// WebSocket: the path, and the Host header when it is not `sni`.
    pub path: String,
    pub host_header: String,
    /// SSH: the login, its private key and the server's own public key.
    pub user: String,
    pub private_key: String,
    pub host_key: String,
    pub who: TunnelUse,
    pub guests: bool,
    pub fallback: Fallback,
    /// Look names up from the server too.
    pub dns: bool,
}

impl Default for Tunnel {
    fn default() -> Tunnel {
        Tunnel {
            enabled: false,
            name: String::new(),
            kind: TunnelKind::Reality,
            host: String::new(),
            port: 443,
            sni: String::new(),
            id: String::new(),
            password: String::new(),
            public_key: String::new(),
            short_id: String::new(),
            vision: true,
            path: "/".into(),
            host_header: String::new(),
            user: String::new(),
            private_key: String::new(),
            host_key: String::new(),
            who: TunnelUse::Everyone,
            guests: false,
            fallback: Fallback::Block,
            dns: true,
        }
    }
}

impl Tunnel {
    /// The first thing that has to be filled in before it can be used.
    pub fn missing(&self) -> Option<&'static str> {
        let secure = matches!(self.kind, TunnelKind::Websocket | TunnelKind::Trojan);
        let uuid = matches!(self.kind, TunnelKind::Reality | TunnelKind::Websocket);
        let reality = self.kind == TunnelKind::Reality;
        let ssh = self.kind == TunnelKind::Ssh;
        let by_address = self.host.parse::<std::net::IpAddr>().is_ok();
        [
            (self.host.is_empty(), "the server's address"),
            (self.port == 0, "the server's port"),
            (
                self.sni.is_empty() && (reality || (secure && by_address)),
                "the site name to show",
            ),
            (uuid && self.id.is_empty(), "the user ID"),
            (reality && self.public_key.is_empty(), "the server's public key"),
            (
                self.kind == TunnelKind::Trojan && self.password.is_empty(),
                "the password",
            ),
            (ssh && self.user.is_empty(), "the user name"),
            (
                ssh && self.password.is_empty() && self.private_key.is_empty(),
                "a password or a private key",
            ),
            (ssh && self.host_key.is_empty(), "the server's host key"),
        ]
        .into_iter()
        .find_map(|(missing, what)| missing.then_some(what))
    }

    /// What to call the server.
    pub fn title(&self) -> &str {
        if self.name.is_empty() {
            "The remote server"
        } else {
            &self.name
        }
    }
}

/// Shares the line fairly when it is full, given its real speeds.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Qos {
    pub enabled: bool,
    pub down_mbit: u32,
    pub up_mbit: u32,
}

/// Keeps a name on the internet pointing at this router.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ddns {
    pub enabled: bool,
    pub hostname: String,
    /// The provider's update address. `{ip}` becomes the current address.
    pub url: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Route {
    pub id: u32,
    /// Network, such as `10.20.0.0/16`.
    pub dest: String,
    pub via: String,
    pub enabled: bool,
}

/// What the router does about one device, found by hardware address.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceRule {
    pub mac: String,
    /// Always hand it this address. Empty for any.
    pub fixed_ip: String,
    /// No internet. It still reaches the home network.
    pub blocked: bool,
    pub bedtime: bool,
    /// No internet from `bed_from` to `bed_to`, as `HH:MM`.
    pub bed_from: String,
    pub bed_to: String,
    /// 0 for no limit.
    pub limit_mbit: u32,
    /// Goes out through the remote server, when only chosen devices do.
    pub tunnel: bool,
}

impl DeviceRule {
    pub fn new(mac: &str) -> DeviceRule {
        DeviceRule {
            mac: mac.to_owned(),
            bed_from: "23:00".into(),
            bed_to: "07:00".into(),
            ..DeviceRule::default()
        }
    }

    /// True when it says nothing, so it need not be kept.
    pub fn is_empty(&self) -> bool {
        self.fixed_ip.is_empty()
            && !self.blocked
            && !self.bedtime
            && self.limit_mbit == 0
            && !self.tunnel
    }
}

impl Config {
    pub fn rule_for(&self, mac: &str) -> Option<&DeviceRule> {
        self.devices.iter().find(|rule| rule.mac == mac)
    }

    /// The rule for `mac`, made if there is none yet.
    pub fn rule_mut(&mut self, mac: &str) -> &mut DeviceRule {
        let index = match self.devices.iter().position(|rule| rule.mac == mac) {
            Some(index) => index,
            None => {
                self.devices.push(DeviceRule::new(mac));
                self.devices.len() - 1
            }
        };
        &mut self.devices[index]
    }

    /// An id no forward, rule, peer or route uses yet.
    pub fn next_id(&self) -> u32 {
        let used = self
            .firewall
            .forwards
            .iter()
            .map(|f| f.id)
            .chain(self.firewall.rules.iter().map(|r| r.id))
            .chain(self.vpn.peers.iter().map(|p| p.id))
            .chain(self.routes.iter().map(|r| r.id));
        used.max().unwrap_or(0) + 1
    }
}

// ---- Live state -------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Internet,
    Home,
    Wifi,
    Guest,
    Vpn,
    #[default]
    Other,
}

/// One network interface of the machine.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Link {
    pub name: String,
    pub role: Role,
    pub up: bool,
    pub wireless: bool,
    /// Negotiated speed in Mb/s, when the port reports one.
    pub speed_mbit: Option<u32>,
    pub mac: String,
    /// Its first address with prefix, or empty.
    pub address: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Medium {
    Cable,
    Wifi2,
    Wifi5,
    Vpn,
    #[default]
    Unknown,
}

/// Something on the network.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Device {
    pub mac: String,
    /// The name the person gave it, else what it calls itself, else its maker.
    pub name: String,
    /// True when the person named it.
    pub named: bool,
    /// What it calls itself when asking for an address.
    pub hostname: String,
    pub vendor: String,
    /// A guess at what it is, as an icon name: "phone", "laptop", "tv",
    /// "printer", "camera", "speaker", "console", "server" or "chip".
    pub kind: String,
    pub ip: String,
    pub online: bool,
    pub medium: Medium,
    pub signal_dbm: Option<i32>,
    /// Bytes per second right now.
    pub down: f64,
    pub up: f64,
    /// Bytes since midnight.
    pub today: u64,
    pub first_seen: u64,
    pub last_seen: u64,
    /// Joined and not looked at yet.
    pub is_new: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Internet {
    pub up: bool,
    pub address: String,
    pub gateway: String,
    /// Round trip to the internet, when a ping came back.
    pub latency_ms: Option<f32>,
    /// Pings lost in the last hour, 0 to 100.
    pub loss: f32,
    /// Bytes per second.
    pub down: f64,
    pub up_rate: f64,
    /// Bytes since midnight.
    pub today_down: u64,
    pub today_up: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DnsStats {
    /// Lookups since midnight.
    pub queries: u64,
    pub blocked: u64,
    /// Names on the blocklists.
    pub listed: u64,
    /// When the lists were last fetched, or 0.
    pub lists_updated: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FirewallStats {
    /// Packets from the internet dropped since midnight.
    pub dropped: u64,
    /// Connections being tracked now.
    pub connections: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PeerStatus {
    pub id: u32,
    /// Where it last connected from.
    pub endpoint: String,
    /// Seconds since the Unix epoch, or 0 if never.
    pub last_seen: u64,
    pub today: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TunnelState {
    #[default]
    Off,
    /// Started, and nothing has come back yet.
    Connecting,
    Up,
    Down,
}

/// How the remote server is doing.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TunnelStatus {
    pub state: TunnelState,
    /// How long a lookup through it takes.
    pub latency_ms: Option<f32>,
}

/// Everything the page shows, sampled at one moment.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub host: String,
    pub uptime_secs: u64,
    pub internet: Internet,
    pub links: Vec<Link>,
    pub devices: Vec<Device>,
    pub dns: DnsStats,
    pub firewall: FirewallStats,
    pub peers: Vec<PeerStatus>,
    pub tunnel: TunnelStatus,
    /// Problems that are true right now, worst first.
    pub alerts: Vec<Alert>,
}

/// Where the draft stands against what is running.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Staged {
    /// What the router is doing now.
    pub applied: Config,
    /// What the person has asked for; equal to `applied` when nothing waits.
    pub draft: Config,
    /// The differences, one line each, in words.
    pub changes: Vec<String>,
    /// Applied but not kept: seconds until the old settings come back.
    pub confirm: Option<u32>,
}

/// A program the router leans on.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Tool {
    pub name: String,
    /// What stops working without it.
    pub needed_for: String,
    pub found: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HistoryPoint {
    pub time: u64,
    /// Megabits per second.
    pub down: f32,
    pub up: f32,
    pub latency_ms: Option<f32>,
    pub devices: f32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Revision {
    pub id: u64,
    pub time: u64,
    /// What changed, in words.
    pub note: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Lookup {
    pub time: u64,
    /// The device that asked: its name, else its address.
    pub client: String,
    pub name: String,
    pub blocked: bool,
}

/// A generated system file the person can read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileKind {
    Nftables,
    Dnsmasq,
    Hostapd,
    Networkd,
    Wireguard,
    Tunnel,
    /// The whole configuration as JSON, for keeping a copy.
    Export,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Probe {
    Ping,
    Trace,
    Lookup,
}

// ---- Messages ---------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    /// First message on every connection.
    Hello {
        version: u32,
        /// True when the network is simulated and nothing real is touched.
        demo: bool,
        events: Vec<Event>,
        jobs: Vec<Job>,
        notify_url: String,
        tools: Vec<Tool>,
    },
    Snapshot(Snapshot),
    Staged(Staged),
    Event(Event),
    /// A command could not be carried out.
    Error {
        text: String,
    },
    /// Something worked and is worth a word.
    Notice {
        text: String,
    },
    Job {
        id: u64,
        title: String,
        state: JobState,
        line: Option<String>,
    },
    History {
        range: Range,
        points: Vec<HistoryPoint>,
    },
    File {
        kind: FileKind,
        name: String,
        text: String,
    },
    Revisions {
        list: Vec<Revision>,
    },
    Lookups {
        list: Vec<Lookup>,
    },
    /// A VPN peer was added to the draft. Its key exists only in this
    /// message: the device must take the settings now.
    PeerAdded {
        name: String,
        /// The WireGuard file for the device.
        config: String,
        /// The same as a QR code, as SVG markup.
        qr_svg: String,
    },
    Settings {
        notify_url: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    /// Replace the draft. Refused, with the reason, if it is not valid.
    SetDraft {
        config: Box<Config>,
    },
    /// Throw the draft away.
    Discard,
    /// Put the draft on the system. It must then be kept within a minute.
    Apply,
    /// Keep what was just applied.
    Keep,
    /// Go back to the settings from before the last apply.
    Revert,
    RenameDevice {
        mac: String,
        name: String,
    },
    /// The person has seen this new device.
    SeenDevice {
        mac: String,
    },
    /// Forget a device that is away.
    ForgetDevice {
        mac: String,
    },
    /// Send a wake-on-LAN packet.
    Wake {
        mac: String,
    },
    AddPeer {
        name: String,
    },
    /// Fill the remote server's details in from a link.
    TunnelLink {
        link: String,
    },
    /// Try the draft's remote server without applying anything.
    TestTunnel,
    Diagnose {
        probe: Probe,
        target: String,
    },
    History {
        range: Range,
    },
    /// Show a generated file, from the draft or from what is applied.
    ShowFile {
        kind: FileKind,
        draft: bool,
    },
    Revisions,
    /// Load an earlier configuration into the draft.
    Restore {
        id: u64,
    },
    /// Load a configuration exported earlier into the draft.
    Import {
        json: String,
    },
    Lookups,
    /// Fetch the blocklists again now.
    UpdateLists,
    SetNotify {
        url: String,
    },
    TestNotify,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_config_from_an_older_version_still_loads() {
        // Fields that did not exist yet take their defaults.
        let config: Config = serde_json::from_str(r#"{"wan":{"iface":"eth0"}}"#).unwrap();
        assert_eq!(config.wan.iface, "eth0");
        assert_eq!(config.wan.mtu, 1500);
        assert_eq!(config.lan.address, "192.168.1.1");
        assert!(config.dhcp.enabled);
    }

    #[test]
    fn ids_do_not_collide_across_kinds() {
        let mut config = Config::default();
        config.firewall.forwards.push(Forward {
            id: 4,
            ..Forward::default()
        });
        config.routes.push(Route {
            id: 7,
            ..Route::default()
        });
        assert_eq!(config.next_id(), 8);
    }

    #[test]
    fn device_rules_are_made_on_demand() {
        let mut config = Config::default();
        config.rule_mut("aa:bb:cc:dd:ee:ff").blocked = true;
        config.rule_mut("aa:bb:cc:dd:ee:ff").limit_mbit = 5;
        assert_eq!(config.devices.len(), 1);
        assert!(!config.devices[0].is_empty());
        assert!(DeviceRule::new("x").is_empty());
    }
}
