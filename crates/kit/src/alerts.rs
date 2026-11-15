//! Keeps track of which problems are current, so each is announced once
//! when it appears and once when it clears.

use std::collections::BTreeMap;
use std::sync::Mutex;

use hearth_proto::Alert;

#[derive(Default)]
pub struct Alerts {
    active: Mutex<BTreeMap<String, Alert>>,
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
    pub fn apply(&self, found: Vec<Alert>, now: u64) -> (Vec<Alert>, Change) {
        let mut active = self.active.lock().unwrap();
        let mut change = Change::default();
        let mut current = Vec::with_capacity(found.len());
        for mut alert in found {
            match active.get(&alert.key) {
                Some(old) => {
                    alert.since = old.since;
                    if alert.level > old.level {
                        change.raised.push(alert.clone());
                    }
                }
                None => {
                    alert.since = now;
                    change.raised.push(alert.clone());
                }
            }
            current.push(alert);
        }
        change.resolved = active
            .values()
            .filter(|old| !current.iter().any(|a| a.key == old.key))
            .cloned()
            .collect();
        *active = current.iter().map(|a| (a.key.clone(), a.clone())).collect();
        (current, change)
    }
}
