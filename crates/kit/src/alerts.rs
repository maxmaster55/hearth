//! Keeps track of which problems are current, so each is announced once
//! when it appears and once when it clears.

use std::collections::BTreeMap;
use std::sync::Mutex;

use hearth_proto::Alert;

/// A problem that is current, and when it was last found at its level.
struct Active {
    alert: Alert,
    seen: u64,
}

#[derive(Default)]
pub struct Alerts {
    active: Mutex<BTreeMap<String, Active>>,
}

/// What changed between two evaluations.
#[derive(Debug, Default, PartialEq)]
pub struct Change {
    pub raised: Vec<Alert>,
    pub resolved: Vec<Alert>,
}

impl Alerts {
    /// Takes the problems found now, stamps new ones with `now`, and returns
    /// the full current list plus what was raised or resolved. A problem
    /// that only got worse counts as raised again.
    ///
    /// `hold` says for how many seconds a problem stays current after it was
    /// last found. A reading that hovers around its limit would otherwise be
    /// raised and resolved, and pushed to a phone, every time it crosses it.
    pub fn apply(
        &self,
        found: Vec<Alert>,
        now: u64,
        hold: impl Fn(&Alert) -> u64,
    ) -> (Vec<Alert>, Change) {
        let mut active = self.active.lock().unwrap();
        let mut change = Change::default();
        let mut next = BTreeMap::new();
        let mut current = Vec::with_capacity(found.len());
        for mut alert in found {
            let mut seen = now;
            match active.remove(&alert.key) {
                Some(old) => {
                    alert.since = old.alert.since;
                    if alert.level > old.alert.level {
                        change.raised.push(alert.clone());
                    } else if alert.level < old.alert.level && held(&old, now, &hold) {
                        // Still counts as the worse of the two for a while.
                        (alert, seen) = (old.alert, old.seen);
                    }
                }
                None => {
                    alert.since = now;
                    change.raised.push(alert.clone());
                }
            }
            current.push(alert.clone());
            next.insert(alert.key.clone(), Active { alert, seen });
        }
        // What is left was not found this time.
        for (key, old) in std::mem::take(&mut *active) {
            if held(&old, now, &hold) {
                current.push(old.alert.clone());
                next.insert(key, old);
            } else {
                change.resolved.push(old.alert);
            }
        }
        // Stable, so what the caller put first within a level stays first.
        current.sort_by_key(|alert| std::cmp::Reverse(alert.level));
        *active = next;
        (current, change)
    }
}

fn held(old: &Active, now: u64, hold: &impl Fn(&Alert) -> u64) -> bool {
    now.saturating_sub(old.seen) < hold(&old.alert)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearth_proto::Level;

    fn hot(level: Level) -> Vec<Alert> {
        vec![Alert {
            key: "temp".into(),
            level,
            text: "hot".into(),
            since: 0,
        }]
    }

    #[test]
    fn a_reading_that_hovers_is_said_once() {
        let alerts = Alerts::default();
        let hold = |_: &Alert| 60;
        assert_eq!(alerts.apply(hot(Level::Warn), 100, hold).1.raised.len(), 1);
        for now in 101..150 {
            let found = if now % 2 == 0 { hot(Level::Warn) } else { Vec::new() };
            let (current, change) = alerts.apply(found, now, hold);
            assert_eq!((current.len(), change), (1, Change::default()), "at {now}");
        }
        // Gone for the whole hold: resolved, once.
        assert_eq!(alerts.apply(Vec::new(), 207, hold).1, Change::default());
        assert_eq!(alerts.apply(Vec::new(), 208, hold).1.resolved.len(), 1);
        assert_eq!(alerts.apply(Vec::new(), 209, hold).1, Change::default());
    }

    #[test]
    fn hovering_between_two_levels_is_said_once_for_each() {
        let alerts = Alerts::default();
        let hold = |_: &Alert| 60;
        alerts.apply(hot(Level::Warn), 100, hold);
        assert_eq!(alerts.apply(hot(Level::Critical), 101, hold).1.raised.len(), 1);
        let (current, _) = alerts.apply(hot(Level::Warn), 102, hold);
        assert_eq!(current[0].level, Level::Critical);
        assert!(alerts.apply(hot(Level::Critical), 103, hold).1.raised.is_empty());
        let (current, change) = alerts.apply(hot(Level::Warn), 163, hold);
        assert_eq!((current[0].level, change), (Level::Warn, Change::default()));
    }
}
