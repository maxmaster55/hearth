//! Decides what is wrong right now. The rules are a pure function of the
//! current state; [`Alerts`] remembers what was already raised so each
//! problem is announced once and announced again when it clears.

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

/// Every problem the state shows, worst first. `since` is filled in later.
pub fn evaluate(snapshot: &Snapshot, containers: &[Inspected]) -> Vec<Alert> {
    let mut alerts = Vec::new();
    let mut raise = |key: String, level: Level, text: String| {
        alerts.push(Alert {
            key,
            level,
            text,
            since: 0,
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
                format!("crash:{}", app.id),
                Level::Warn,
                format!("{} stopped with an error (exit code {code}).", app.name),
            );
        }
    }
    alerts.sort_by(|a, b| b.level.cmp(&a.level).then_with(|| a.key.cmp(&b.key)));
    alerts
}

fn crash_code(app: &App, containers: &[Inspected]) -> Option<i32> {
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
                ("disk:/data", Level::Critical),
                ("smart:sda1", Level::Critical),
                ("temp", Level::Critical),
                ("disk:/", Level::Warn),
                ("memory", Level::Warn),
            ]
        );
        assert_eq!(alerts[3].text, "/ is 92% full.");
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
        assert_eq!(keys, ["loop:looping", "crash:crashed"]);
    }

    #[test]
    fn each_problem_is_raised_once_and_resolved_once() {
        let alerts = Alerts::default();
        let warn = |level| {
            vec![Alert {
                key: "disk:/".into(),
                level,
                text: "full".into(),
                since: 0,
            }]
        };
        let (current, change) = alerts.apply(warn(Level::Warn), 10);
        assert_eq!(
            (current[0].since, change.raised.len(), change.resolved.len()),
            (10, 1, 0)
        );
        // Still true later: nothing new, and the start time is kept.
        let (current, change) = alerts.apply(warn(Level::Warn), 20);
        assert_eq!((current[0].since, change), (10, Change::default()));
        // Getting worse is announced again.
        let (_, change) = alerts.apply(warn(Level::Critical), 30);
        assert_eq!(change.raised.len(), 1);
        let (current, change) = alerts.apply(Vec::new(), 40);
        assert!(current.is_empty());
        assert_eq!((change.raised.len(), change.resolved.len()), (0, 1));
    }
}
