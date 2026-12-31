//! The wire protocol between `hearthd` and the browser.
//!
//! Every WebSocket frame is one JSON object: the server sends [`ServerMsg`],
//! the browser sends [`ClientMsg`].

use serde::{Deserialize, Serialize};

/// Protocol version. Bump it when a message changes shape.
pub const VERSION: u32 = 14;

/// Everything the dashboard shows, sampled at one moment.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub host: String,
    pub uptime_secs: u64,
    /// Whole-machine CPU use, 0 to 100.
    pub cpu: f32,
    pub cores: u32,
    /// Use of each core, 0 to 100.
    #[serde(default)]
    pub core_load: Vec<f32>,
    /// Hottest sensor, when the machine reports one.
    pub temp_c: Option<f32>,
    pub mem_used: u64,
    pub mem_total: u64,
    pub disks: Vec<Disk>,
    /// Bytes per second, summed over physical interfaces.
    pub net_down: f64,
    pub net_up: f64,
    pub apps: Vec<App>,
    /// Problems that are true right now, worst first, dismissed ones too.
    pub alerts: Vec<Alert>,
}

impl Snapshot {
    /// The problems nobody has dismissed, worst first.
    pub fn open_alerts(&self) -> impl Iterator<Item = &Alert> {
        self.alerts.iter().filter(|alert| !alert.dismissed)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Disk {
    pub name: String,
    pub mount: String,
    /// "SSD", "HDD" or "" when unknown.
    pub kind: String,
    pub used: u64,
    pub total: u64,
    /// SMART self-assessment, when `smartctl` could read the drive.
    pub health: Option<DiskHealth>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DiskHealth {
    pub passed: bool,
    pub temp_c: Option<f32>,
    pub power_on_hours: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppState {
    Running,
    /// Some of a stack's containers run and some do not.
    Partial,
    #[default]
    Stopped,
    /// Docker keeps restarting it: it starts and dies in a loop.
    Restarting,
}

/// One app: a Compose project with all its containers, or a lone container.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct App {
    /// Stable identifier the browser sends back in commands.
    pub id: String,
    pub name: String,
    /// "Media", "Cloud", "Home" or "Tools".
    pub category: String,
    /// An image URL for the app's icon, when its compose file names one.
    pub icon: Option<String>,
    pub state: AppState,
    /// First published host port, if any.
    pub port: Option<u16>,
    /// `http` or `https`. Empty means http, which is also what a file omits.
    #[serde(default)]
    pub scheme: String,
    /// Path appended when opening the app, such as `/`. Empty means the port alone.
    #[serde(default)]
    pub index: String,
    /// `kiri` or `docker`: the engine the app runs on.
    #[serde(default)]
    pub engine: String,
    pub containers: Vec<Container>,
    /// True for a Compose project.
    pub stack: bool,
    /// True when its compose file lives in Hearth's stacks folder, so it can
    /// be edited, updated and removed from here.
    pub managed: bool,
    /// A newer image exists for at least one container.
    pub update: bool,
    /// Percent of one core, summed over containers.
    pub cpu: f32,
    pub mem: u64,
    pub pinned: bool,
}

impl App {
    /// Whether the switch shows on: anything other than fully stopped.
    pub fn running(&self) -> bool {
        self.state != AppState::Stopped
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Container {
    pub id: String,
    pub name: String,
    pub image: String,
    /// Docker's state word: "running", "exited", "restarting", ...
    pub state: String,
}

/// The long form of one app, sent while its page is open.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AppDetail {
    pub id: String,
    pub containers: Vec<ContainerDetail>,
    /// Where its compose file is, when Docker knows.
    pub compose_path: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ContainerDetail {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: String,
    /// RFC 3339, as Docker reports it.
    pub started_at: String,
    pub restart_policy: String,
    pub restart_count: u32,
    pub exit_code: i32,
    pub ports: Vec<PortMap>,
    pub mounts: Vec<Mount>,
    /// Values of variables that look like secrets are replaced with dots.
    pub env: Vec<(String, String)>,
    pub networks: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PortMap {
    pub host: u16,
    pub container: u16,
    pub proto: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Mount {
    pub source: String,
    pub target: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Info,
    Warn,
    Critical,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Alert {
    /// What it is about, such as "disk:/mnt/data". One alert per key.
    pub key: String,
    pub level: Level,
    pub text: String,
    /// Seconds since the Unix epoch.
    pub since: u64,
    /// Someone put it out of sight. It is sent all the same, so the page can
    /// offer it back; it returns by itself when it gets worse.
    #[serde(default)]
    pub dismissed: bool,
}

/// Something that happened, shown in the activity list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Seconds since the Unix epoch.
    pub time: u64,
    /// The app it concerns, when there is one.
    pub app: Option<String>,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Running,
    Done,
    Failed,
}

/// A long operation (install, update, backup) and the output it has printed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub id: u64,
    pub title: String,
    pub state: JobState,
    pub lines: Vec<String>,
    /// Hearth started it by itself. The page shows it only while it runs:
    /// how it went is an alert, or on the page it is about.
    #[serde(default)]
    pub quiet: bool,
}

/// A span of history to chart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Range {
    Hour,
    Day,
    Week,
}

impl Range {
    pub fn seconds(self) -> u64 {
        match self {
            Range::Hour => 3_600,
            Range::Day => 86_400,
            Range::Week => 7 * 86_400,
        }
    }
}

/// One averaged bucket of history.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HistoryPoint {
    pub time: u64,
    pub cpu: f32,
    /// Memory in use, 0 to 100.
    pub mem: f32,
    /// Megabits per second.
    pub net_down: f32,
    pub net_up: f32,
    pub temp_c: Option<f32>,
}

/// An app that can be installed from the catalog.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StoreApp {
    /// Install id: the compose project `name` when that is a legal project
    /// name, otherwise the catalog folder.
    pub id: String,
    /// `x-casaos.id` when the file has one. This is the store's stable key,
    /// not the folder the stack is written to.
    #[serde(default)]
    pub store_id: Option<String>,
    pub name: String,
    pub tagline: String,
    pub description: String,
    pub category: String,
    pub icon: Option<String>,
    pub port: Option<u16>,
    /// `http` or `https`. Empty means http.
    #[serde(default)]
    pub scheme: String,
    /// Path appended when opening the app. Empty means the port alone.
    #[serde(default)]
    pub index: String,
    pub installed: bool,
    /// Why this app cannot be installed on this machine. Empty when it can.
    #[serde(default)]
    pub unavailable: String,
    /// Guidance shown before install. Empty when the file has none.
    #[serde(default)]
    pub tips: String,
    /// Set when the main engine is Kiri and would refuse this file: why, and
    /// that Docker Engine will run it instead. Empty otherwise.
    #[serde(default)]
    pub engine_note: String,
    /// The stores that offer this app; install uses the first.
    #[serde(default)]
    pub sources: Vec<String>,
    /// Named in its store's `recommend-list.json`.
    #[serde(default)]
    pub recommended: bool,
}

/// One store app in full: what its page shows before it is installed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    pub app: StoreApp,
    /// Empty when the file does not say.
    pub version: String,
    /// Who makes the app, or else who packaged it for the store.
    pub developer: String,
    /// Its website, code and the like: a word for each, and a web address.
    pub links: Vec<(String, String)>,
    /// Web addresses of pictures.
    pub screenshots: Vec<String>,
    /// CPU architectures it runs on; empty for any.
    pub architectures: Vec<String>,
    pub setup: Setup,
}

/// A compose file about to be installed, and what can be set in it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Setup {
    /// The app it installs as.
    pub id: String,
    /// The number of the question it answers; 0 in an [`Offer`].
    #[serde(default)]
    pub seq: u32,
    /// The file, with every change that could be made in it.
    pub text: String,
    /// Where it will be written.
    pub path: String,
    pub services: Vec<ServiceSetup>,
    /// Why it cannot be installed like this, when no one setting is to blame.
    pub problem: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ServiceSetup {
    pub name: String,
    pub image: String,
    /// What it can get at beyond its own folders and ports, such as Docker
    /// itself: one sentence each.
    pub reach: Vec<String>,
    pub settings: Vec<Setting>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingKind {
    /// A port on the server.
    Port,
    /// A folder on the server.
    Folder,
    /// An environment variable.
    Variable,
}

/// One value in a compose file that a person may want to choose.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Setting {
    /// Names it in a [`Change`].
    pub key: String,
    pub kind: SettingKind,
    /// The port or folder inside the container, or the variable's name.
    pub name: String,
    /// What the store says it is for. Often empty.
    pub about: String,
    /// With compose's own variables filled in.
    pub value: String,
    /// It is shown, but only changed in the file.
    pub fixed: bool,
    /// The port the app's web page is on.
    pub web: bool,
    /// What else there is to know about the value.
    pub note: String,
    /// Why the app cannot be installed with this value. Empty when it can.
    pub problem: String,
    /// A value that would do instead, when there is a problem and one is known.
    pub instead: String,
}

/// A new value for the setting named `key`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub key: String,
    pub value: String,
}

/// A store the catalog is read from.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Source {
    /// Sent back to remove it. The bundled catalog is 0.
    pub id: i64,
    pub name: String,
    /// The HTTPS URL of a zip, or a folder on the server.
    pub location: String,
    /// The bundled catalog, which cannot be removed.
    pub builtin: bool,
    /// When a zip was last downloaded, Unix seconds.
    pub fetched_at: Option<u64>,
    /// Why the last refresh failed. Empty when it worked.
    pub error: String,
    /// How many apps it offers.
    pub apps: usize,
}

/// Schemes an app may open with. The default is one of these; it is not
/// itself the thing [`open_scheme`] matches, so changing it cannot drop
/// `http` or `https`.
const OPEN_SCHEMES: [&str; 2] = ["https", "http"];

/// Scheme used when a file does not say `http` or `https`. The store, the
/// app list, and [`open_url`] all read this so the default lives in one place.
pub const DEFAULT_SCHEME: &str = "http";

const fn bytes_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut i = 0;
    while i < left.len() {
        if left[i] != right[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// The default has to be a scheme [`open_scheme`] accepts. Compared as bytes
/// because `str` is not comparable in a const.
const fn default_is_known_scheme() -> bool {
    let want = DEFAULT_SCHEME.as_bytes();
    let mut i = 0;
    while i < OPEN_SCHEMES.len() {
        if bytes_eq(OPEN_SCHEMES[i].as_bytes(), want) {
            return true;
        }
        i += 1;
    }
    false
}

const _: () = assert!(
    default_is_known_scheme(),
    "the default scheme must be one open_scheme accepts"
);

/// `http` or `https`, or nothing when `raw` is not one of those.
pub fn open_scheme(raw: &str) -> Option<&'static str> {
    let raw = raw.trim();
    OPEN_SCHEMES
        .into_iter()
        .find(|scheme| scheme.eq_ignore_ascii_case(raw))
}

/// [`open_scheme`], or [`DEFAULT_SCHEME`] when `raw` is empty or anything else.
pub fn scheme_or_http(raw: &str) -> &'static str {
    open_scheme(raw).unwrap_or(DEFAULT_SCHEME)
}

/// A path that stays on the app's own host: it starts with one `/` and
/// carries no whitespace or backslash. Anything else is not an index.
pub fn open_index(raw: &str) -> Option<&str> {
    let index = raw.trim();
    if index.len() > 512 || !index.starts_with('/') || index.starts_with("//") {
        return None;
    }
    if index
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return None;
    }
    Some(index)
}

/// The URL that opens an app's web UI: `scheme://host:port` plus `index`.
///
/// A missing or unknown scheme is `http`. `index` is appended only when
/// [`open_index`] accepts it.
pub fn open_url(scheme: &str, host: &str, port: u16, index: &str) -> String {
    let scheme = scheme_or_http(scheme);
    let index = open_index(index).unwrap_or("");
    format!("{scheme}://{host}:{port}{index}")
}

/// One DNS label as Hearth names apps: 1 to 63 lowercase letters, digits
/// and hyphens, not starting or ending with a hyphen.
pub fn dns_label(text: &str) -> bool {
    (1..=63).contains(&text.len())
        && !text.starts_with('-')
        && !text.ends_with('-')
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A domain apps are named under: [`dns_label`]s joined by dots, at most
/// 253 characters, with no trailing dot.
pub fn dns_name(text: &str) -> bool {
    text.len() <= 253 && text.split('.').all(dns_label)
}

/// The name app `id` is reached at under `domain` (`--app-domain`):
/// `<id>.<domain>`, when the id is a [`dns_label`] and the whole fits in a
/// DNS name. Server and page both use this, so they agree on which apps
/// have a name.
pub fn app_host(id: &str, domain: &str) -> Option<String> {
    let host = format!("{id}.{domain}");
    (dns_label(id) && dns_name(domain) && host.len() <= 253).then_some(host)
}

/// The URL that opens an app by its name: the machine's web server answers
/// on port 80 and passes the request to the app's port.
pub fn named_url(host: &str, index: &str) -> String {
    format!("http://{host}{}", open_index(index).unwrap_or("/"))
}

/// Risky features, each off unless `hearthd` was started with its flag.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Caps {
    pub terminal: bool,
    pub files: bool,
    pub power: bool,
    /// Mount and unmount disks, and USB auto-mount (`--allow-mount`).
    #[serde(default)]
    pub mount: bool,
    /// Talk to the Hearth agent (`--agent-url`).
    #[serde(default)]
    pub agent: bool,
}

/// One block device as `lsblk` lists it: a disk, or a partition or volume
/// on one.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BlockDev {
    /// The `/dev/` node.
    pub path: String,
    /// `disk`, `part`, `crypt`, `lvm`, `raid1`...
    pub kind: String,
    /// The device this one is on; empty for a disk.
    pub parent: String,
    pub size: u64,
    /// The file system or signature on it; empty when blank.
    pub fstype: String,
    pub label: String,
    pub model: String,
    /// Plugged in by USB.
    pub usb: bool,
    pub mounts: Vec<MountPoint>,
    /// It holds a file system Hearth can mount, and is not mounted.
    pub mountable: bool,
    /// A partition with nothing on it at all: no file system or signature,
    /// no mount, no partitions. The only kind Hearth formats.
    #[serde(default)]
    pub formattable: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MountPoint {
    pub path: String,
    /// In Hearth's places (`/mnt/hearth`, the data root), so Hearth may
    /// unmount it.
    pub hearth: bool,
}

/// The storage page: devices, the USB setting, and a change waiting for Keep.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Storage {
    pub devices: Vec<BlockDev>,
    /// Whether USB disks mount on their own; `None` when unknown.
    pub usb_automount: Option<bool>,
    /// Where a new mount goes by default.
    pub mount_base: String,
    /// `--data-root`, where the pool goes.
    pub data_root: String,
    /// The disks the pool at the data root joins; empty when there is none.
    pub pool: Vec<String>,
    pub change: Option<StorageChange>,
    /// Folders shared over SMB, and shares on other machines.
    #[serde(default)]
    pub shares: Shares,
}

/// The storage page's shares.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Shares {
    /// Whether Samba is installed.
    pub samba: bool,
    /// Whether cifs-utils is installed, to connect to a remote share.
    pub cifs: bool,
    /// Whether the options Macs want are on.
    pub mac: bool,
    pub shares: Vec<SmbShare>,
    /// The accounts a share can name: members of the `hearth-share` group.
    pub people: Vec<Person>,
    pub remotes: Vec<RemoteShare>,
    /// Folders CasaOS shares that are not Hearth shares yet.
    pub casaos: Vec<String>,
}

/// A folder shared over SMB.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SmbShare {
    pub name: String,
    pub path: String,
    pub read_only: bool,
    /// Open to anyone on the network, without a password.
    pub guest: bool,
    /// Who may use it; empty for a guest share. A share that is neither,
    /// such as one just imported, is not served until someone is named.
    pub users: Vec<String>,
}

/// An account a share can name.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Person {
    pub name: String,
    /// Whether Hearth has set this person's Samba password.
    pub samba: bool,
}

/// A share on another machine, mounted with `mount -t cifs`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RemoteShare {
    /// `//host/name`.
    pub source: String,
    pub target: String,
    /// Empty for a guest login.
    pub username: String,
    pub connected: bool,
}

/// A password for one person's Samba account, just typed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SambaPassword {
    pub user: String,
    pub password: String,
}

/// A mount or unmount that is undone unless kept in time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StorageChange {
    pub text: String,
    pub seconds_left: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMsg {
    /// First frame on every connection.
    Hello {
        version: u32,
        /// True when Docker is simulated (`--demo`).
        demo: bool,
        /// Recent events, oldest first.
        events: Vec<Event>,
        caps: Caps,
        /// `--app-domain`: when set, an app with a port opens at
        /// [`app_host`] instead of the server's own name and the app's port.
        #[serde(default)]
        app_domain: String,
        /// Where alerts are pushed; empty when nowhere.
        notify_url: String,
        /// Operations still running, or finished in the last few minutes.
        jobs: Vec<Job>,
    },
    Snapshot(Snapshot),
    Event(Event),
    /// A command failed. Successes show up as a snapshot and an event.
    Error {
        text: String,
    },
    /// Sent when the watched app's containers change.
    AppDetail(AppDetail),
    /// New log lines of the watched app, oldest first.
    Log {
        id: String,
        lines: Vec<String>,
    },
    /// A job started, printed a line, or ended.
    Job {
        id: u64,
        title: String,
        state: JobState,
        line: Option<String>,
        /// As in [`Job::quiet`].
        #[serde(default)]
        quiet: bool,
    },
    History {
        range: Range,
        points: Vec<HistoryPoint>,
    },
    Store {
        apps: Vec<StoreApp>,
        /// Where those apps come from, the bundled catalog first.
        #[serde(default)]
        sources: Vec<Source>,
    },
    /// Answers `ClientMsg::Offer`.
    Offer(Box<Offer>),
    /// Answers `ClientMsg::Offer` for an app that is in no store.
    NoOffer {
        id: String,
        text: String,
    },
    /// Answers `ClientMsg::Setup`.
    Setup(Setup),
    /// The compose file of an app, or of one about to be installed.
    Compose {
        id: String,
        text: String,
        path: String,
    },
    Settings {
        notify_url: String,
    },
    /// Something worked and deserves a word, such as a test notification.
    Notice {
        text: String,
    },
    Storage(Storage),
    /// The people who can log in.
    Accounts {
        names: Vec<String>,
        /// Whether each one's Samba account follows their password.
        samba: bool,
    },
    /// Whether a newer Hearth is out, and whether it can be installed here.
    HearthRelease(HearthRelease),
    /// The cloud drives, and whether rclone is installed to mount them.
    Cloud {
        rclone: bool,
        drives: Vec<CloudDrive>,
    },
    /// Where to send the browser to sign in to a cloud drive's provider.
    CloudAuthorize {
        url: String,
    },
    /// An app's backups, newest first, and how often one is taken.
    Backups {
        id: String,
        every: BackupEvery,
        files: Vec<BackupFile>,
    },
    /// Where second copies of backups go, and what is there.
    BackupCopies(BackupCopies),
}

/// How often an app is backed up on its own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackupEvery {
    #[default]
    Off,
    Daily,
    Weekly,
}

impl BackupEvery {
    /// Its name on the wire, as kept in the database.
    pub fn name(self) -> &'static str {
        match self {
            BackupEvery::Off => "off",
            BackupEvery::Daily => "daily",
            BackupEvery::Weekly => "weekly",
        }
    }

    /// The schedule a name stands for; anything else is off.
    pub fn from_name(name: &str) -> Self {
        match name {
            "daily" => BackupEvery::Daily,
            "weekly" => BackupEvery::Weekly,
            _ => BackupEvery::Off,
        }
    }
}

/// One archive of an app's folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupFile {
    /// Its name in the backups folder.
    pub file: String,
    /// When it was taken, Unix seconds.
    pub time: u64,
    pub size: u64,
    /// It is in the backups folder, not only in the second place.
    #[serde(default)]
    pub here: bool,
    /// The folder in the second place that has a copy, one per server;
    /// empty when there is none.
    #[serde(default)]
    pub copy: String,
}

/// The second place backups are copied to.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupCopies {
    /// The key of the chosen place; empty when backups are not copied.
    pub to: String,
    /// This server's own folder there.
    pub folder: String,
    pub places: Vec<CopyPlace>,
    /// Why the last copy failed; empty when it did not.
    pub problem: String,
    /// The newest copy of each app that is not installed here.
    pub lost: Vec<LostApp>,
}

impl BackupCopies {
    /// What the chosen place is called.
    pub fn place_name(&self) -> &str {
        self.places
            .iter()
            .find(|p| p.key == self.to)
            .map_or("the second place", |p| &p.name)
    }
}

/// Somewhere backups can be copied to: a mounted disk or network share, or
/// a cloud drive.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopyPlace {
    /// `folder:<mount point>` or `cloud:<name>`.
    pub key: String,
    pub name: String,
    /// It is there now.
    pub ready: bool,
}

/// An app that has a backup in the second place and is not installed.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LostApp {
    pub id: String,
    pub name: String,
    pub file: String,
    /// The folder there that has it.
    pub copy: String,
    pub time: u64,
    pub size: u64,
}

/// A Dropbox, Google Drive or OneDrive account, mounted by rclone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudDrive {
    pub name: String,
    /// `dropbox`, `drive` or `onedrive`, rclone's names for them.
    pub provider: String,
    /// Where it is mounted, when it is.
    pub path: String,
    pub mounted: bool,
}

/// Hearth's own updates, from this repository's GitHub releases.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HearthRelease {
    /// The version running now.
    pub current: String,
    /// The newest stable release, once a check found one newer than this.
    pub latest: Option<String>,
    /// It is downloaded and its checksum matched.
    pub ready: bool,
    /// This install can replace itself: systemd started it from the
    /// installer's layout.
    pub can_apply: bool,
    /// What to tell the admin.
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerAction {
    Restart,
    ShutDown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    /// Start or stop one app.
    SetApp {
        id: String,
        running: bool,
    },
    Restart {
        id: String,
    },
    Pin {
        id: String,
        pinned: bool,
    },
    /// Follow one app's details and logs; `None` stops following.
    Watch {
        id: Option<String>,
    },
    /// Pull newer images for an app and recreate it.
    Update {
        id: String,
    },
    UpdateAll,
    /// Ask the registries now instead of waiting for the next check.
    CheckUpdates,
    /// Put these problems, by key, out of sight.
    DismissAlerts {
        keys: Vec<String>,
    },
    /// Show dismissed problems again.
    RestoreAlerts {
        keys: Vec<String>,
    },
    History {
        range: Range,
    },
    Store,
    /// Add a store: the HTTPS URL of a zip that holds `Apps/`, or a folder
    /// on the server. The reply is a fresh `Store`.
    AddSource {
        location: String,
    },
    RemoveSource {
        id: i64,
    },
    /// Download every zip store again now instead of waiting for the timer.
    RefreshSources,
    /// The compose file of an installed app (`store: false`) or of a
    /// catalog entry (`store: true`).
    GetCompose {
        id: String,
        store: bool,
    },
    /// Everything about one store app. Answered with `Offer`.
    Offer {
        id: String,
    },
    /// What `changes` make of the compose file `text`, before installing it
    /// as app `id`. Changes nothing on the server. Answered with `Setup`,
    /// which carries `seq` back: someone typing has asked again by then.
    Setup {
        id: String,
        #[serde(default)]
        seq: u32,
        text: String,
        changes: Vec<Change>,
    },
    /// Install a catalog app with this compose text and these changes to it.
    Install {
        id: String,
        compose: String,
        #[serde(default)]
        changes: Vec<Change>,
    },
    SaveCompose {
        id: String,
        text: String,
    },
    /// Turn pasted text (a compose file or one `docker run` line) into the
    /// compose file a custom install would write. Answered with `Compose`,
    /// whose `id` is the app id it would get. `name` may be empty.
    PreviewCustom {
        name: String,
        text: String,
    },
    /// Install pasted text as app `name`: a compose file, or one
    /// `docker run` line, which is converted first.
    InstallCustom {
        name: String,
        text: String,
    },
    /// The compose file of managed app `id`, offered as a new app `name`.
    /// Answered with `Compose`; installing it is an `InstallCustom`.
    CloneApp {
        id: String,
        name: String,
    },
    /// Take an app down and forget it. Its data folder stays unless asked.
    Remove {
        id: String,
        delete_data: bool,
    },
    Backup {
        id: String,
    },
    /// An app's backups. Answered with `Backups`.
    Backups {
        id: String,
    },
    SetBackupSchedule {
        id: String,
        every: BackupEvery,
    },
    /// Put an app's folder back as `file`, one of its backups, had it.
    Restore {
        id: String,
        file: String,
        /// The folder in the second place to take it from when it is not in
        /// the backups folder; empty for a backup that is.
        #[serde(default)]
        copy: String,
    },
    /// Where second copies of backups go. Answered with `BackupCopies`.
    BackupCopies,
    /// Copy backups to this place from now on; empty for nowhere.
    SetBackupCopies {
        to: String,
    },
    Power {
        action: PowerAction,
    },
    SetNotify {
        url: String,
    },
    TestNotify,
    /// The storage page. Answered with `Storage`.
    Storage,
    /// Mount `device` at the folder `target`. The change waits for Keep.
    Mount {
        device: String,
        target: String,
    },
    Unmount {
        target: String,
    },
    /// Keep the mount or unmount that is waiting, or undo it now.
    KeepStorage {
        keep: bool,
    },
    SetUsbAutomount {
        on: bool,
    },
    /// Format the empty partition `device` as ext4, then mount it at
    /// `target` unless that is empty. `confirm` is the device path again,
    /// typed by the admin; anything else changes nothing.
    Format {
        device: String,
        confirm: String,
        target: String,
    },
    /// Join these mount points into one pool at the data root (mergerfs),
    /// or remove the pool when the list is empty. Waits for Keep.
    SetPool {
        members: Vec<String>,
    },
    /// Add a share, or change the one named `previous`. `passwords` sets
    /// people's Samba passwords first; someone without one needs one. The
    /// change to Samba's file waits for Keep.
    SaveShare {
        previous: String,
        share: SmbShare,
        passwords: Vec<SambaPassword>,
    },
    RemoveShare {
        name: String,
    },
    SetMacClients {
        on: bool,
    },
    /// Add CasaOS's shares as Hearth shares that name nobody yet.
    ImportCasaShares,
    /// Remember a share on another machine and mount it at `target`. An
    /// empty `username` logs in as a guest.
    AddRemote {
        source: String,
        target: String,
        username: String,
        password: String,
    },
    /// Mount a remembered share again. `Unmount` disconnects it.
    ConnectRemote {
        target: String,
    },
    /// Forget a share that is not mounted, and its login.
    RemoveRemote {
        target: String,
    },
    /// The people who can log in. Answered with `Accounts`.
    Accounts,
    /// Let another person log in. Everyone is an admin.
    AddAccount {
        name: String,
        password: String,
    },
    /// Stop a person logging in; the last one stays.
    RemoveAccount {
        name: String,
    },
    /// What is known about a newer Hearth. Answered with `HearthRelease`.
    HearthRelease,
    /// Look for a newer Hearth now, and download it if there is one.
    CheckHearth,
    /// Install the downloaded Hearth and restart into it.
    UpdateHearth,
    /// The cloud drives. Answered with `Cloud`.
    Cloud,
    /// Start signing in to a provider; answered with `CloudAuthorize`.
    /// The client id and secret are the admin's own app's, kept only in
    /// rclone's config. `origin` is the page's, for the return address.
    ConnectCloud {
        provider: String,
        name: String,
        client_id: String,
        client_secret: String,
        origin: String,
    },
    /// Mount or unmount a connected drive.
    MountCloud {
        name: String,
        mount: bool,
    },
    /// Unmount a drive and forget its login.
    RemoveCloud {
        name: String,
    },
}

#[cfg(test)]
mod tests {
    use super::{
        app_host, dns_label, dns_name, named_url, open_url, scheme_or_http, DEFAULT_SCHEME,
    };

    #[test]
    fn apps_are_named_by_their_id_when_it_is_a_dns_label() {
        for good in ["hermes", "a", "app-2", "0x", &"a".repeat(63)] {
            assert!(dns_label(good), "{good}");
        }
        for bad in [
            "",
            "-x",
            "x-",
            "Hermes",
            "my_app",
            "a.b",
            "é",
            &"a".repeat(64),
        ] {
            assert!(!dns_label(bad), "{bad}");
        }
        assert!(dns_name("homeserver") && dns_name("home.example.org"));
        for bad in ["", "homeserver.", ".lan", "a..b", "a b", "Max"] {
            assert!(!dns_name(bad), "{bad}");
        }
        assert_eq!(
            app_host("hermes", "homeserver").as_deref(),
            Some("hermes.homeserver")
        );
        assert_eq!(app_host("my_app", "homeserver"), None);
        assert_eq!(app_host("hermes", "bad domain"), None);
        let long = [
            "a".repeat(63),
            "b".repeat(63),
            "c".repeat(63),
            "d".repeat(61),
        ]
        .join(".");
        assert!(
            dns_name(&long) && app_host("x", &long).is_none(),
            "too long as a whole"
        );
        assert_eq!(
            named_url("hermes.homeserver", "/admin"),
            "http://hermes.homeserver/admin"
        );
        assert_eq!(
            named_url("hermes.homeserver", ""),
            "http://hermes.homeserver/"
        );
        assert_eq!(
            named_url("hermes.homeserver", "//evil.example"),
            "http://hermes.homeserver/"
        );
    }

    #[test]
    fn the_open_url_is_scheme_port_and_index() {
        assert_eq!(scheme_or_http(""), DEFAULT_SCHEME);
        assert_eq!(scheme_or_http("HTTPS"), "https");
        assert_eq!(open_url("", "box", 8384, "/"), "http://box:8384/");
        assert_eq!(open_url("http", "box", 3001, ""), "http://box:3001");
        assert_eq!(
            open_url("https", "box", 8443, "/admin"),
            "https://box:8443/admin"
        );
        assert_eq!(
            open_url("HTTPS", "box", 443, " /web "),
            "https://box:443/web"
        );
        // A scheme or index that would leave this host is dropped.
        assert_eq!(
            open_url("javascript", "box", 80, "//evil.example"),
            "http://box:80"
        );
    }
}
