//! The wire protocol between `hearthd` and the browser.
//!
//! Every WebSocket frame is one JSON object: the server sends [`ServerMsg`],
//! the browser sends [`ClientMsg`].

pub mod net;

use serde::{Deserialize, Serialize};

/// Protocol version. Bump it when a message changes shape.
pub const VERSION: u32 = 2;

/// Everything the dashboard shows, sampled at one moment.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub host: String,
    pub uptime_secs: u64,
    /// Whole-machine CPU use, 0 to 100.
    pub cpu: f32,
    pub cores: u32,
    /// Hottest sensor, when the machine reports one.
    pub temp_c: Option<f32>,
    pub mem_used: u64,
    pub mem_total: u64,
    pub disks: Vec<Disk>,
    /// Bytes per second, summed over physical interfaces.
    pub net_down: f64,
    pub net_up: f64,
    pub apps: Vec<App>,
    /// Problems that are true right now, worst first.
    pub alerts: Vec<Alert>,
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
    pub id: String,
    pub name: String,
    pub tagline: String,
    pub description: String,
    pub category: String,
    pub icon: Option<String>,
    pub port: Option<u16>,
    pub installed: bool,
}

/// Risky features, each off unless `hearthd` was started with its flag.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Caps {
    pub terminal: bool,
    pub files: bool,
    pub power: bool,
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
    },
    History {
        range: Range,
        points: Vec<HistoryPoint>,
    },
    Store {
        apps: Vec<StoreApp>,
    },
    /// The compose file of an app, or of a catalog entry about to be installed.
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
    History {
        range: Range,
    },
    Store,
    /// The compose file of an installed app (`store: false`) or of a
    /// catalog entry (`store: true`).
    GetCompose {
        id: String,
        store: bool,
    },
    /// Install a catalog app with this compose text.
    Install {
        id: String,
        compose: String,
    },
    SaveCompose {
        id: String,
        text: String,
    },
    /// Take an app down and forget it. Its data folder stays unless asked.
    Remove {
        id: String,
        delete_data: bool,
    },
    Backup {
        id: String,
    },
    Power {
        action: PowerAction,
    },
    SetNotify {
        url: String,
    },
    TestNotify,
}
