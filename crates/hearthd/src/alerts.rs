//! Decides what is wrong right now. The rules are a pure function of the
//! current state; [`Alerts`] remembers what was already raised so each
//! problem is announced once and announced again when it clears.

use std::time::{Duration, Instant};

use hearth_proto::{Alert, App, AppState, Level, Snapshot};

use crate::docker::Inspected;

const DISK_WARN: f64 = 0.90;
const DISK_CRITICAL: f64 = 0.97;
const TEMP_WARN: f32 = 85.0;
const TEMP_CRITICAL: f32 = 95.0;
const MEMORY_WARN: f64 = 0.95;
/// Exit codes of a container that was stopped on purpose: a clean exit, and
/// the two signals `docker stop` sends.
const DELIBERATE_EXITS: [i32; 3] = [0, 137, 143];

/// Every problem the state shows. [`Alerts`] puts them in order and fills in
/// `since`.
pub fn evaluate(snapshot: &Snapshot, containers: &[Inspected]) -> Vec<Alert> {
    let mut alerts = Vec::new();
    let mut raise = |key: String, level: Level, text: String| {
        alerts.push(Alert {
            key,
            level,
            text,
            since: 0,
            dismissed: false,
        })
    };

    for disk in &snapshot.disks {
        if disk.total > 0 {
            let full = disk.used as f64 / disk.total as f64;
            if full >= DISK_WARN {
                let level = if full >= DISK_CRITICAL {
                    Level::Critical
                } else {
                    Level::Warn
                };
                raise(
                    format!("disk:{}", disk.mount),
                    level,
                    format!("{} is {:.0}% full.", disk.mount, full * 100.0),
                );
            }
        }
        if disk.health.as_ref().is_some_and(|h| !h.passed) {
            raise(
                format!("smart:{}", disk.name),
                Level::Critical,
                format!("The drive behind {} is failing its health check. Back up its data and replace it.", disk.mount),
            );
        }
    }
    if let Some(temp) = snapshot.temp_c.filter(|t| *t >= TEMP_WARN) {
        let level = if temp >= TEMP_CRITICAL {
            Level::Critical
        } else {
            Level::Warn
        };
        raise(
            "temp".into(),
            level,
            format!("The server is at {temp:.0} °C. Check its cooling."),
        );
    }
    if snapshot.mem_total > 0 && snapshot.mem_used as f64 / snapshot.mem_total as f64 >= MEMORY_WARN
    {
        raise(
            "memory".into(),
            Level::Warn,
            "Memory is almost full. Apps may be stopped by the system.".into(),
        );
    }
    for app in &snapshot.apps {
        if app.state == AppState::Restarting {
            raise(
                format!("loop:{}", app.id),
                Level::Critical,
                format!("{} keeps restarting. Its logs will say why.", app.name),
            );
        } else if let Some(code) = crash_code(app, containers) {
            raise(
                format!("{CRASH}{}", app.id),
                Level::Warn,
                format!("{} stopped with an error (exit code {code}).", app.name),
            );
        }
    }
    alerts
}

/// What the keys of crashed apps start with.
pub const CRASH: &str = "crash:";

/// How long the engine may be away before it is worth an alert: an upgrade
/// or a restart of Docker takes a few seconds.
const ENGINE_AWAY: Duration = Duration::from_secs(30);

/// The engine stopped answering, so the app list is as it last was.
pub fn engine(failing: Option<Instant>) -> Option<Alert> {
    away("engine", failing, "Docker is not answering, so the apps shown may be out of date.")
}

/// Beside Kiri, Docker Engine stopped answering, so its apps are as they last
/// were.
pub fn fallback(failing: Option<Instant>) -> Option<Alert> {
    let text = "Docker Engine is not answering, so the apps it runs may be out of date.";
    away("engine:docker", failing, text)
}

fn away(key: &str, failing: Option<Instant>, text: &str) -> Option<Alert> {
    failing.filter(|since| since.elapsed() >= ENGINE_AWAY)?;
    Some(Alert {
        key: key.into(),
        level: Level::Critical,
        text: text.into(),
        since: 0,
        dismissed: false,
    })
}

/// Scheduled backups that failed: nobody is watching those.
pub fn backups(failures: &crate::backups::Failures, snapshot: &Snapshot) -> Vec<Alert> {
    failures
        .iter()
        .map(|(id, reason)| {
            let name = snapshot
                .apps
                .iter()
                .find(|app| app.id == *id)
                .map_or_else(|| crate::apps::display_name(id), |app| app.name.clone());
            Alert {
                key: format!("backup:{id}"),
                level: Level::Warn,
                text: format!("The scheduled backup of {name} failed: {reason}"),
                since: 0,
                dismissed: false,
            }
        })
        .collect()
}

/// Backups are not reaching the second place.
pub fn copies(problem: &str) -> Option<Alert> {
    (!problem.is_empty()).then(|| Alert {
        key: "backup-copy".into(),
        level: Level::Warn,
        text: format!("Backups are not being copied to their second place: {problem}"),
        since: 0,
        dismissed: false,
    })
}

/// Seconds a reading that hovers around its limit stays an alert after it
/// was last over it. A container that keeps restarting runs for a moment in
/// between. A disk, or an app, that is gone or was stopped is not held.
pub fn hold(snapshot: &Snapshot) -> impl Fn(&Alert) -> u64 {
    let held: std::collections::HashSet<String> = snapshot
        .disks
        .iter()
        .map(|disk| format!("disk:{}", disk.mount))
        .chain(
            snapshot
                .apps
                .iter()
                .filter(|app| app.running())
                .map(|app| format!("loop:{}", app.id)),
        )
        .chain(["temp".to_owned(), "memory".to_owned()])
        .collect();
    move |alert| if held.contains(&alert.key) { HOLD } else { 0 }
}

const HOLD: u64 = 90;

/// The exit code of an app that ended by itself, with an error.
pub fn crash_code(app: &App, containers: &[Inspected]) -> Option<i32> {
    app.containers
        .iter()
        .filter_map(|member| containers.iter().find(|c| c.id == member.id))
        .find(|c| c.state == "exited" && !DELIBERATE_EXITS.contains(&c.exit_code))
        .map(|c| c.exit_code)
}

pub use hearth_kit::alerts::Alerts;
#[cfg(test)]
use hearth_kit::alerts::Change;

#[cfg(test)]
mod tests {
    use super::*;
    use hearth_proto::{Container, Disk, DiskHealth};

    fn disk(mount: &str, used: u64, passed: Option<bool>) -> Disk {
        Disk {
            name: "sda1".into(),
            mount: mount.into(),
            used,
            total: 100,
            health: passed.map(|passed| DiskHealth {
                passed,
                ..DiskHealth::default()
            }),
            ..Disk::default()
        }
    }

    #[test]
    fn a_healthy_server_raises_nothing() {
        let snapshot = Snapshot {
            disks: vec![disk("/", 50, Some(true))],
            temp_c: Some(60.0),
            mem_used: 50,
            mem_total: 100,
            ..Snapshot::default()
        };
        assert!(evaluate(&snapshot, &[]).is_empty());
    }

    #[test]
    fn disks_temperature_and_memory() {
        let snapshot = Snapshot {
            disks: vec![disk("/", 92, None), disk("/data", 98, Some(false))],
            temp_c: Some(96.0),
            mem_used: 96,
            mem_total: 100,
            ..Snapshot::default()
        };
        let alerts = evaluate(&snapshot, &[]);
        let keys: Vec<(&str, Level)> = alerts.iter().map(|a| (a.key.as_str(), a.level)).collect();
        assert_eq!(
            keys,
            [
                ("disk:/", Level::Warn),
                ("disk:/data", Level::Critical),
                ("smart:sda1", Level::Critical),
                ("temp", Level::Critical),
                ("memory", Level::Warn),
            ]
        );
        assert_eq!(alerts[0].text, "/ is 92% full.");
    }

    #[test]
    fn crashes_are_told_from_deliberate_stops() {
        let app = |id: &str, state| App {
            id: id.into(),
            name: id.into(),
            state,
            containers: vec![Container {
                id: format!("c-{id}"),
                ..Container::default()
            }],
            ..App::default()
        };
        let exited = |id: &str, exit_code| Inspected {
            id: format!("c-{id}"),
            state: "exited".into(),
            exit_code,
            ..Inspected::default()
        };
        let snapshot = Snapshot {
            apps: vec![
                app("crashed", AppState::Stopped),
                app("stopped", AppState::Stopped),
                app("looping", AppState::Restarting),
            ],
            ..Snapshot::default()
        };
        let alerts = evaluate(&snapshot, &[exited("crashed", 1), exited("stopped", 143)]);
        let keys: Vec<&str> = alerts.iter().map(|a| a.key.as_str()).collect();
        assert_eq!(keys, ["crash:crashed", "loop:looping"]);
    }

    #[test]
    fn an_engine_away_for_a_moment_is_no_problem() {
        let ago = |secs| Instant::now().checked_sub(Duration::from_secs(secs));
        assert!(fallback(None).is_none() && fallback(ago(5)).is_none());
        assert_eq!(fallback(ago(31)).unwrap().key, "engine:docker");
        assert_eq!(engine(ago(31)).unwrap().key, "engine");
    }

    #[test]
    fn each_problem_is_raised_once_and_resolved_once() {
        let alerts = Alerts::default();
        let none: fn(&Alert) -> u64 = |_| 0;
        let warn = |level| {
            vec![Alert {
                key: "disk:/".into(),
                level,
                text: "full".into(),
                since: 0,
                dismissed: false,
            }]
        };
        let (current, change) = alerts.apply(warn(Level::Warn), 10, none, none);
        assert_eq!(
            (current[0].since, change.raised.len(), change.resolved.len()),
            (10, 1, 0)
        );
        // Still true later: nothing new, and the start time is kept.
        let (current, change) = alerts.apply(warn(Level::Warn), 20, none, none);
        assert_eq!((current[0].since, change), (10, Change::default()));
        // Getting worse is announced again.
        let (_, change) = alerts.apply(warn(Level::Critical), 30, none, none);
        assert_eq!(change.raised.len(), 1);
        let (current, change) = alerts.apply(Vec::new(), 40, none, none);
        assert!(current.is_empty());
        assert_eq!((change.raised.len(), change.resolved.len()), (0, 1));
    }
}
