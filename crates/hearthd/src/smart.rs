//! Drive health from `smartctl`, when it is installed and allowed to read
//! the drives (it usually needs root). Without it, health is just unknown.

use std::collections::HashMap;

use hearth_proto::DiskHealth;
use serde::Deserialize;
use tokio::process::Command;

/// Health per device name without `/dev/`, such as "sda" or "nvme0n1".
/// A drive that is asleep is left asleep, and keeps what `last` says of it:
/// asking it would spin it up at every check.
pub async fn read_all(mut last: HashMap<String, DiskHealth>) -> HashMap<String, DiskHealth> {
    let mut health = HashMap::new();
    let Some(scan) = smartctl(&["--scan", "--json"]).await else {
        return health;
    };
    #[derive(Deserialize)]
    struct Scan {
        #[serde(default)]
        devices: Vec<Device>,
    }
    #[derive(Deserialize)]
    struct Device {
        name: String,
    }
    let Ok(scan) = serde_json::from_str::<Scan>(&scan) else {
        return health;
    };
    for device in scan.devices {
        let report = smartctl(&[
            "--nocheck=standby",
            "--health",
            "--attributes",
            "--json",
            &device.name,
        ])
        .await;
        let name = device.name.trim_start_matches("/dev/").to_owned();
        let known = match report {
            Some(report) if asleep(&report) => last.remove(&name),
            Some(report) => parse_report(&report),
            None => None,
        };
        if let Some(known) = known {
            health.insert(name, known);
        }
    }
    health
}

/// smartctl's exit status is a set of flags and is non-zero for a failing
/// drive, which is exactly when the report matters, so only stdout counts.
async fn smartctl(args: &[&str]) -> Option<String> {
    let out = Command::new("smartctl").args(args).output().await.ok()?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned()).filter(|s| !s.trim().is_empty())
}

/// Whether smartctl left the drive alone because it sleeps. It then exits
/// with status 2 and no verdict, and says so; a drive it cannot open ends
/// the same way but says that instead. Only a sleeping drive keeps what was
/// known: one that cannot be opened is unknown, not still healthy.
fn asleep(json: &str) -> bool {
    let Ok(report) = serde_json::from_str::<serde_json::Value>(json) else {
        return false;
    };
    let said_standby = report["smartctl"]["messages"].as_array().is_some_and(|messages| {
        messages.iter().any(|m| {
            let text = m["string"].as_str().unwrap_or_default().to_ascii_lowercase();
            text.contains("standby") || text.contains("sleep")
        })
    });
    report["smart_status"].is_null() && report["smartctl"]["exit_status"] == 2 && said_standby
}

fn parse_report(json: &str) -> Option<DiskHealth> {
    #[derive(Deserialize)]
    struct Report {
        smart_status: Option<Status>,
        temperature: Option<Temperature>,
        power_on_time: Option<PowerOn>,
    }
    #[derive(Deserialize)]
    struct Status {
        passed: bool,
    }
    #[derive(Deserialize)]
    struct Temperature {
        current: Option<f32>,
    }
    #[derive(Deserialize)]
    struct PowerOn {
        hours: Option<u64>,
    }
    let report: Report = serde_json::from_str(json).ok()?;
    // No verdict (no permission, or not a SMART drive) means unknown, not healthy.
    Some(DiskHealth {
        passed: report.smart_status?.passed,
        temp_c: report.temperature.and_then(|t| t.current),
        power_on_hours: report.power_on_time.and_then(|p| p.hours),
    })
}

/// The health of the drive a partition such as "sda2" or "nvme0n1p2" is on.
pub fn for_partition<'a>(
    health: &'a HashMap<String, DiskHealth>,
    partition: &str,
) -> Option<&'a DiskHealth> {
    health
        .iter()
        .filter(|(device, _)| partition.starts_with(device.as_str()))
        // "sda" must not claim "sdaa1": take the longest matching device.
        .max_by_key(|(device, _)| device.len())
        .map(|(_, health)| health)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_are_understood() {
        let healthy = r#"{"smart_status":{"passed":true},"temperature":{"current":34},"power_on_time":{"hours":12000}}"#;
        assert_eq!(
            parse_report(healthy),
            Some(DiskHealth {
                passed: true,
                temp_c: Some(34.0),
                power_on_hours: Some(12000)
            })
        );
        let failing = r#"{"smart_status":{"passed":false}}"#;
        assert_eq!(parse_report(failing).map(|h| h.passed), Some(false));
        // Permission denied: smartctl still prints JSON, without a verdict.
        assert_eq!(parse_report(r#"{"smartctl":{"exit_status":2}}"#), None);
        assert_eq!(parse_report("not json"), None);
    }

    #[test]
    fn a_sleeping_drive_is_not_a_changed_one() {
        let standby = r#"{"smartctl":{"messages":[{"string":"Device is in STANDBY mode, exit(2)","severity":"information"}],"exit_status":2}}"#;
        assert!(asleep(standby));
        // A drive that cannot be opened has no old reading to keep.
        let broken = r#"{"smartctl":{"messages":[{"string":"Smartctl open device: /dev/sdb failed: No such device","severity":"error"}],"exit_status":2}}"#;
        assert!(!asleep(broken));
        assert!(!asleep(r#"{"smartctl":{"exit_status":2}}"#));
        assert!(!asleep(r#"{"smartctl":{"exit_status":0},"smart_status":{"passed":true}}"#));
        // Status flags of a failing drive come with a verdict.
        assert!(!asleep(r#"{"smartctl":{"exit_status":2},"smart_status":{"passed":false}}"#));
        assert!(!asleep("not json"));
    }

    #[test]
    fn partitions_find_their_drive() {
        let health = HashMap::from([
            (
                "sda".to_owned(),
                DiskHealth {
                    passed: true,
                    ..DiskHealth::default()
                },
            ),
            (
                "nvme0n1".to_owned(),
                DiskHealth {
                    passed: false,
                    ..DiskHealth::default()
                },
            ),
        ]);
        assert_eq!(for_partition(&health, "sda2").map(|h| h.passed), Some(true));
        assert_eq!(
            for_partition(&health, "nvme0n1p2").map(|h| h.passed),
            Some(false)
        );
        assert!(for_partition(&health, "mapper/root").is_none());
    }
}
