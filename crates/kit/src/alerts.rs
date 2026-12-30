//! Keeps track of which problems are current, so each is announced once
//! when it appears and once when it clears, and of which ones someone has
//! dismissed. What it knows outlives a restart, so one is not news either.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use hearth_proto::{Alert, Level};
use serde::{Deserialize, Serialize};

/// Seconds a problem must be gone before its return is news. One that comes
/// and goes every minute is the same problem all along.
const FORGET_SECS: u64 = 3600;
/// Seconds one that is back sooner must last before it is news after all.
/// Also how long after a restart one from before it is still the same one.
const LASTS_SECS: u64 = 300;

/// A problem that is current, or was less than an hour ago.
#[derive(Clone, Serialize, Deserialize)]
struct Known {
    text: String,
    story: Story,
    /// When it was last found at its level.
    #[serde(skip)]
    seen: u64,
    /// It is from before a restart, and was not found since. It is not shown:
    /// it may be over.
    #[serde(skip)]
    loaded: bool,
}

/// What is stored about a problem each time it changes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Story {
    level: Level,
    since: u64,
    /// Since when it is no longer a problem; `None` while it is current.
    gone: Option<u64>,
    /// The worst it was lately. Only getting worse than this is news.
    worst: Level,
    /// Since when it is not as bad as `worst`, or gone.
    fell: Option<u64>,
    /// Its coming was announced, so its end will be.
    said: bool,
    /// Since when it is back, or back at a level it had, without a word.
    quiet: Option<u64>,
    /// How bad it was when someone put it out of sight. Getting worse than
    /// this brings it back.
    dismissed: Option<Level>,
}

impl Known {
    fn new(text: String, level: Level, now: u64) -> Known {
        Known {
            text,
            story: Story {
                level,
                since: now,
                gone: None,
                worst: level,
                fell: None,
                said: true,
                quiet: None,
                dismissed: None,
            },
            seen: now,
            loaded: false,
        }
    }

    fn alert(&self, key: &str) -> Alert {
        Alert {
            key: key.to_owned(),
            level: self.story.level,
            text: self.text.clone(),
            since: self.story.since,
            dismissed: self.story.dismissed.is_some(),
        }
    }

    fn current(&self) -> bool {
        self.story.gone.is_none() && !self.loaded
    }

    /// Whether it still counts, at its level, without being found.
    fn held(&self, key: &str, now: u64, hold: &impl Fn(&Alert) -> u64) -> bool {
        now.saturating_sub(self.seen) < hold(&self.alert(key))
    }
}

impl Story {
    /// Takes in that it was found at `level`; returns whether that is news.
    fn found(&mut self, level: Level, now: u64) -> bool {
        if long_ago(self.fell, now) {
            (self.worst, self.fell) = (self.level, None);
            // Dismissed as it is now, not as bad as it was then.
            self.dismissed = self.dismissed.map(|level| level.min(self.level));
        }
        let back = self.gone.take().is_some();
        if back {
            (self.since, self.said) = (now, false);
        }
        if self.dismissed.is_some() || (level < self.level && self.said) {
            self.quiet = None;
        } else if back || level > self.level {
            // One that is back and gets worse before it was announced has
            // been there all along: its wait goes on.
            self.quiet = self.quiet.filter(|_| !back && !self.said).or(Some(now));
        }
        let lasts = self.quiet.is_some_and(|since| now.saturating_sub(since) >= LASTS_SECS);
        let news = lasts || level > self.dismissed.unwrap_or(self.worst);
        if news {
            (self.dismissed, self.quiet, self.said) = (None, None, true);
        }
        self.level = level;
        self.worst = self.worst.max(level);
        self.fell = (level < self.worst).then(|| self.fell.unwrap_or(now));
        news
    }

    /// Takes in that it is over; returns whether that is news.
    fn over(&mut self, now: u64) -> bool {
        self.gone = Some(now);
        self.fell.get_or_insert(now);
        self.said && self.dismissed.is_none()
    }
}

fn long_ago(at: Option<u64>, now: u64) -> bool {
    at.is_some_and(|at| now.saturating_sub(at) >= FORGET_SECS)
}

#[derive(Default)]
struct State {
    known: BTreeMap<String, Known>,
    /// Problems too short-lived so far to be shown, and when each was first
    /// found.
    pending: BTreeMap<String, u64>,
}

impl State {
    fn stories(&self) -> Vec<(String, Story)> {
        let story = |(key, known): (&String, &Known)| (key.clone(), known.story.clone());
        self.known.iter().map(story).collect()
    }

    /// The entry of a problem that is current.
    fn current(&mut self, key: &str) -> Option<&mut Known> {
        self.known.get_mut(key).filter(|known| known.current())
    }
}

type Keep = Box<dyn Fn(&str) + Send + Sync>;

#[derive(Default)]
pub struct Alerts {
    state: Mutex<State>,
    /// Told what to store each time what is known changes. Called with the
    /// state locked, so the last one stored is the last one that holds.
    keep: Option<Keep>,
}

/// What changed between two evaluations, and is to be announced. Nothing
/// about a dismissed problem is, nor about one that was gone for less than an
/// hour, unless it is worse than it was or then lasts for five minutes.
#[derive(Debug, Default, PartialEq)]
pub struct Change {
    pub raised: Vec<Alert>,
    /// Each at the worst level it had lately, not the one it ended at.
    pub resolved: Vec<Alert>,
}

impl Alerts {
    /// Starts with what was known before a restart: `stored` is the last
    /// thing `keep` was given. Anything unreadable is nothing.
    pub fn new(stored: Option<String>, keep: impl Fn(&str) + Send + Sync + 'static) -> Alerts {
        let mut known: BTreeMap<String, Known> = stored
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        for known in known.values_mut() {
            known.loaded = known.story.gone.is_none();
        }
        Alerts {
            state: Mutex::new(State {
                known,
                pending: BTreeMap::new(),
            }),
            keep: Some(Box::new(keep)),
        }
    }

    /// Puts these problems out of sight until they get worse, or are gone
    /// for an hour and come back.
    pub fn dismiss(&self, keys: &[String]) {
        let mut state = self.state.lock().unwrap();
        for key in keys {
            if let Some(known) = state.current(key) {
                known.story.dismissed = Some(known.story.level);
                known.story.quiet = None;
            }
        }
        self.store(&state);
    }

    /// Shows dismissed problems again.
    pub fn restore(&self, keys: &[String]) {
        let mut state = self.state.lock().unwrap();
        for key in keys {
            if let Some(known) = state.known.get_mut(key) {
                // Whoever wants to see it again wants to hear that it ended.
                known.story.said |= known.story.dismissed.take().is_some();
            }
        }
        self.store(&state);
    }

    fn store(&self, state: &State) {
        if let Some(keep) = &self.keep {
            keep(&serde_json::to_string(&state.known).expect("plain values serialise"));
        }
    }

    /// Whether this problem is out of sight.
    pub fn is_dismissed(&self, key: &str) -> bool {
        let state = self.state.lock().unwrap();
        state.known.get(key).is_some_and(|known| known.story.dismissed.is_some())
    }

    /// Whether this problem is current or was within the hour, so that its
    /// coming is not news.
    pub fn is_known(&self, key: &str) -> bool {
        self.state.lock().unwrap().known.contains_key(key)
    }

    /// Takes the problems found now, stamps new ones with `now`, and returns
    /// the full current list, worst and then oldest first, plus what is to be
    /// announced. A problem that only got worse counts as raised again.
    ///
    /// `hold` says for how many seconds a problem stays current after it was
    /// last found. A reading that hovers around its limit would otherwise be
    /// raised and resolved, and pushed to a phone, every time it crosses it.
    /// `delay` says for how many seconds one must be found before it counts.
    pub fn apply(
        &self,
        found: Vec<Alert>,
        now: u64,
        hold: impl Fn(&Alert) -> u64,
        delay: impl Fn(&Alert) -> u64,
    ) -> (Vec<Alert>, Change) {
        let mut state = self.state.lock().unwrap();
        let before = state.stories();
        let mut change = Change::default();
        let mut present = BTreeSet::new();
        let mut waiting = BTreeMap::new();
        for known in state.known.values_mut().filter(|known| known.loaded) {
            if known.seen == 0 {
                // The first look after the restart.
                known.seen = now;
            } else if now.saturating_sub(known.seen) >= LASTS_SECS {
                // It ended meanwhile, and nobody is told so late.
                known.loaded = false;
                known.story.over(known.seen);
            }
        }
        state.known.retain(|_, known| !long_ago(known.story.gone, now));
        for alert in found {
            let key = alert.key.clone();
            if state.current(&key).is_none() {
                let first = state.pending.get(&key).copied().unwrap_or(now);
                if now.saturating_sub(first) < delay(&alert) {
                    waiting.insert(key, first);
                    continue;
                }
            }
            present.insert(key.clone());
            let news = match state.known.get_mut(&key) {
                Some(known) => {
                    let easier = known.current() && alert.level < known.story.level;
                    if easier && known.held(&key, now, &hold) {
                        // Still counts as the worse of the two for a while.
                        continue;
                    }
                    (known.text, known.seen, known.loaded) = (alert.text, now, false);
                    known.story.found(alert.level, now)
                }
                None => {
                    let known = Known::new(alert.text, alert.level, now);
                    state.known.insert(key.clone(), known);
                    true
                }
            };
            if news {
                change.raised.push(state.known[&key].alert(&key));
            }
        }
        state.pending = waiting;
        for (key, known) in &mut state.known {
            let missed = known.current() && !present.contains(key);
            if missed && !known.held(key, now, &hold) && known.story.over(now) {
                let level = known.story.worst;
                change.resolved.push(Alert { level, ..known.alert(key) });
            }
        }
        if state.stories() != before {
            self.store(&state);
        }
        let current = state.known.iter().filter(|(_, known)| known.current());
        let mut current: Vec<Alert> = current.map(|(key, known)| known.alert(key)).collect();
        current.sort_by(|a, b| b.level.cmp(&a.level).then_with(|| a.since.cmp(&b.since)));
        (current, change)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    fn hot(level: Level) -> Vec<Alert> {
        vec![Alert {
            key: "temp".into(),
            level,
            text: "Hot.".into(),
            since: 0,
            dismissed: false,
        }]
    }

    const NO_HOLD: fn(&Alert) -> u64 = |_| 0;
    const AT_ONCE: fn(&Alert) -> u64 = |_| 0;

    /// How many are announced as raised and as resolved.
    fn told(change: &Change) -> (usize, usize) {
        (change.raised.len(), change.resolved.len())
    }

    /// Alerts that store into `stored`, and start with what is there.
    fn start(stored: &Arc<Mutex<Option<String>>>) -> Alerts {
        let sink = stored.clone();
        let before = stored.lock().unwrap().clone();
        Alerts::new(before, move |text| *sink.lock().unwrap() = Some(text.to_owned()))
    }

    #[test]
    fn a_reading_that_hovers_is_raised_and_resolved_once() {
        let alerts = Alerts::default();
        let hold = |_: &Alert| 60;
        assert_eq!(alerts.apply(hot(Level::Warn), 100, hold, AT_ONCE).1.raised.len(), 1);
        for now in 101..150 {
            let found = if now % 2 == 0 { hot(Level::Warn) } else { Vec::new() };
            let (current, change) = alerts.apply(found, now, hold, AT_ONCE);
            assert_eq!(current.len(), 1, "at {now}");
            assert_eq!(change, Change::default(), "at {now}");
        }
        assert_eq!(alerts.apply(Vec::new(), 207, hold, AT_ONCE).1, Change::default());
        assert_eq!(alerts.apply(Vec::new(), 208, hold, AT_ONCE).1.resolved.len(), 1);
        assert_eq!(alerts.apply(Vec::new(), 209, hold, AT_ONCE).1, Change::default());
    }

    #[test]
    fn a_level_that_drops_back_is_held_too() {
        let alerts = Alerts::default();
        let hold = |_: &Alert| 60;
        alerts.apply(hot(Level::Warn), 100, hold, AT_ONCE);
        assert_eq!(alerts.apply(hot(Level::Critical), 101, hold, AT_ONCE).1.raised.len(), 1);
        let (current, _) = alerts.apply(hot(Level::Warn), 102, hold, AT_ONCE);
        assert_eq!(current[0].level, Level::Critical);
        assert!(alerts.apply(hot(Level::Critical), 103, hold, AT_ONCE).1.raised.is_empty());
        let (current, change) = alerts.apply(hot(Level::Warn), 163, hold, AT_ONCE);
        assert_eq!((current[0].level, change), (Level::Warn, Change::default()));
    }


    #[test]
    fn a_dismissed_problem_that_comes_and_goes_stays_quiet() {
        let alerts = Alerts::default();
        alerts.apply(hot(Level::Warn), 100, NO_HOLD, AT_ONCE);
        alerts.dismiss(&["temp".into()]);
        assert!(alerts.is_dismissed("temp") && alerts.is_known("temp"));
        // Every minute it is gone for a moment and back.
        for minute in 1..200 {
            let (_, change) = alerts.apply(Vec::new(), 100 + minute * 60, NO_HOLD, AT_ONCE);
            assert!(change.raised.is_empty() && change.resolved.is_empty());
            let back = 102 + minute * 60;
            let (current, change) = alerts.apply(hot(Level::Warn), back, NO_HOLD, AT_ONCE);
            assert!(current[0].dismissed && change.raised.is_empty(), "minute {minute}");
        }
    }

    #[test]
    fn a_dismissed_problem_is_news_when_worse_or_long_gone() {
        let alerts = Alerts::default();
        alerts.apply(hot(Level::Warn), 100, NO_HOLD, AT_ONCE);
        alerts.dismiss(&["temp".into()]);
        let (current, change) = alerts.apply(hot(Level::Critical), 101, NO_HOLD, AT_ONCE);
        assert!(!current[0].dismissed && change.raised.len() == 1);

        alerts.dismiss(&["temp".into()]);
        alerts.apply(Vec::new(), 200, NO_HOLD, AT_ONCE);
        assert!(alerts.is_known("temp"));
        alerts.apply(Vec::new(), 200 + FORGET_SECS, NO_HOLD, AT_ONCE);
        assert!(!alerts.is_dismissed("temp") && !alerts.is_known("temp"));
        assert_eq!(alerts.apply(hot(Level::Warn), 4000, NO_HOLD, AT_ONCE).1.raised.len(), 1);
    }

    #[test]
    fn a_dismissed_problem_that_eased_long_ago_is_news_when_worse_again() {
        let alerts = Alerts::default();
        alerts.apply(hot(Level::Critical), 100, NO_HOLD, AT_ONCE);
        alerts.dismiss(&["temp".into()]);
        for now in [200, 1000, 200 + FORGET_SECS] {
            let (current, change) = alerts.apply(hot(Level::Warn), now, NO_HOLD, AT_ONCE);
            assert!(current[0].dismissed && change.raised.is_empty());
        }
        let (current, change) = alerts.apply(hot(Level::Critical), 90_000, NO_HOLD, AT_ONCE);
        assert!(!current[0].dismissed && change.raised.len() == 1);
    }

    #[test]
    fn what_is_dismissed_outlives_a_restart() {
        let stored = Arc::default();
        let alerts = start(&stored);
        alerts.apply(hot(Level::Warn), 100, NO_HOLD, AT_ONCE);
        alerts.dismiss(&["temp".into(), "not there".into()]);

        let alerts = start(&stored);
        // Nothing is known in the first moments after a start.
        alerts.apply(Vec::new(), 90_000, NO_HOLD, AT_ONCE);
        let alerts = start(&stored);
        let (current, change) = alerts.apply(hot(Level::Warn), 90_002, NO_HOLD, AT_ONCE);
        assert!(current[0].dismissed && change.raised.is_empty());

        alerts.restore(&["temp".into()]);
        let again = start(&stored);
        assert!(!again.apply(hot(Level::Warn), 90_004, NO_HOLD, AT_ONCE).0[0].dismissed);

        *stored.lock().unwrap() = Some("not json".into());
        let (current, change) = start(&stored).apply(hot(Level::Warn), 90_006, NO_HOLD, AT_ONCE);
        assert!(!current[0].dismissed && told(&change) == (1, 0));
    }

    #[test]
    fn a_problem_from_before_a_restart_is_not_announced_again() {
        let stored = Arc::default();
        start(&stored).apply(hot(Level::Warn), 100, NO_HOLD, AT_ONCE);

        // It may be over, so it is shown only once it is found, and is then
        // the same problem, however long it lasts.
        let alerts = start(&stored);
        assert_eq!(alerts.apply(Vec::new(), 1000, NO_HOLD, AT_ONCE), Default::default());
        for now in [1010, 2000] {
            let (current, change) = alerts.apply(hot(Level::Warn), now, NO_HOLD, AT_ONCE);
            assert_eq!((current[0].since, told(&change)), (100, (0, 0)));
        }
        // Its end is told, as its coming was.
        assert_eq!(told(&alerts.apply(Vec::new(), 2001, NO_HOLD, AT_ONCE).1), (0, 1));

        // Another restart, and another, each before it is found.
        start(&stored).apply(hot(Level::Critical), 9000, NO_HOLD, AT_ONCE);
        start(&stored).apply(Vec::new(), 9100, NO_HOLD, AT_ONCE);
        let alerts = start(&stored);
        // One that ended meanwhile is dropped without a word.
        for now in [9200, 9499, 9500, 9501] {
            assert_eq!(alerts.apply(Vec::new(), now, NO_HOLD, AT_ONCE), Default::default());
        }
        // Back after that, it is like any other that is soon back.
        let (current, change) = alerts.apply(hot(Level::Critical), 9600, NO_HOLD, AT_ONCE);
        assert_eq!((current[0].since, told(&change)), (9600, (0, 0)));
    }

    #[test]
    fn a_worse_problem_after_a_restart_is_news() {
        let stored = Arc::default();
        start(&stored).apply(hot(Level::Warn), 100, NO_HOLD, AT_ONCE);
        let (_, change) = start(&stored).apply(hot(Level::Critical), 200, NO_HOLD, AT_ONCE);
        assert_eq!(told(&change), (1, 0));
    }

    #[test]
    fn a_problem_that_is_soon_back_comes_and_goes_silently() {
        let alerts = Alerts::default();
        let at = |now, found| alerts.apply(found, now, NO_HOLD, AT_ONCE);
        assert_eq!(told(&at(100, hot(Level::Warn)).1), (1, 0));
        assert_eq!(told(&at(200, Vec::new()).1), (0, 1));
        // Back within the hour, over and over: shown, but not announced.
        for minute in 4..200 {
            let (current, change) = at(minute * 60, hot(Level::Warn));
            assert_eq!((current.len(), current[0].since, told(&change)), (1, minute * 60, (0, 0)));
            assert_eq!(told(&at(minute * 60 + 30, Vec::new()).1), (0, 0), "minute {minute}");
        }
        // Worse is news, and then so is its end, as bad as it was.
        assert_eq!(told(&at(12_000, hot(Level::Critical)).1), (1, 0));
        assert_eq!(told(&at(12_010, hot(Level::Warn)).1), (0, 0));
        let (_, change) = at(12_020, Vec::new());
        assert_eq!((told(&change), change.resolved[0].level), ((0, 1), Level::Critical));
        // At a level it had within the hour it is silent; after that, news.
        assert_eq!(told(&at(12_030, hot(Level::Warn)).1), (0, 0));
        assert_eq!(told(&at(12_040, hot(Level::Critical)).1), (0, 0));
        assert_eq!(told(&at(12_050, Vec::new()).1), (0, 0));
        assert_eq!(told(&at(12_050 + FORGET_SECS, hot(Level::Warn)).1), (1, 0));
    }

    #[test]
    fn a_problem_that_is_back_and_lasts_is_announced_once() {
        let alerts = Alerts::default();
        let at = |now, found| told(&alerts.apply(found, now, NO_HOLD, AT_ONCE).1);
        at(100, hot(Level::Warn));
        at(200, Vec::new());
        // A break starts the five minutes over.
        assert_eq!(at(300, hot(Level::Warn)), (0, 0));
        assert_eq!(at(590, Vec::new()), (0, 0));
        assert_eq!(at(600, hot(Level::Warn)), (0, 0));
        assert_eq!(at(899, hot(Level::Warn)), (0, 0));
        assert_eq!(at(900, hot(Level::Warn)), (1, 0));
        assert_eq!(at(2000, hot(Level::Warn)), (0, 0));
        assert_eq!(at(2001, Vec::new()), (0, 1));

        // One that is dismissed is not, however long it lasts.
        at(2100, hot(Level::Warn));
        alerts.dismiss(&["temp".into()]);
        assert_eq!(at(3000, hot(Level::Warn)), (0, 0));
        alerts.restore(&["temp".into()]);
        assert_eq!(at(3001, hot(Level::Warn)), (0, 0));
    }

    #[test]
    fn a_problem_that_is_back_and_hovers_between_levels_is_announced_once() {
        let alerts = Alerts::default();
        let at = |now, found| told(&alerts.apply(found, now, NO_HOLD, AT_ONCE).1);
        at(100, hot(Level::Critical));
        assert_eq!(at(200, Vec::new()), (0, 1));
        // It is never gone, but critical for one minute in every four.
        for minute in 0..60 {
            let level = if minute % 4 == 3 { Level::Critical } else { Level::Warn };
            let news = usize::from(minute * 60 == LASTS_SECS);
            assert_eq!(at(600 + minute * 60, hot(level)), (news, 0), "minute {minute}");
        }
        assert_eq!(at(9000, Vec::new()), (0, 1));
    }

    #[test]
    fn as_bad_as_before_is_news_when_it_lasts_or_after_an_hour() {
        let alerts = Alerts::default();
        let at = |now, level| told(&alerts.apply(hot(level), now, NO_HOLD, AT_ONCE).1);
        assert_eq!(at(100, Level::Critical), (1, 0));
        assert_eq!(at(200, Level::Warn), (0, 0));
        assert_eq!(at(300, Level::Critical), (0, 0));
        // It was never gone, so that it is still a warning is not news.
        assert_eq!(at(400, Level::Warn), (0, 0));
        assert_eq!(at(1000, Level::Warn), (0, 0));
        assert_eq!(at(1100, Level::Critical), (0, 0));
        assert_eq!(at(1100 + LASTS_SECS, Level::Critical), (1, 0));
        assert_eq!(at(1500, Level::Warn), (0, 0));
        assert_eq!(at(1500 + FORGET_SECS, Level::Critical), (1, 0));
    }

    #[test]
    fn a_problem_shown_again_also_tells_its_end() {
        let alerts = Alerts::default();
        let at = |now, found| alerts.apply(found, now, NO_HOLD, AT_ONCE);
        at(100, hot(Level::Warn));
        alerts.dismiss(&["temp".into()]);
        at(200, Vec::new());
        at(300, hot(Level::Warn));
        alerts.restore(&["temp".into()]);
        let (current, change) = at(301, hot(Level::Warn));
        assert!(!current[0].dismissed && change == Change::default());
        assert_eq!(told(&at(400, Vec::new()).1), (0, 1));
    }

    #[test]
    fn a_problem_can_have_to_last_before_it_counts() {
        let alerts = Alerts::default();
        let at = |now, found| alerts.apply(found, now, |_| 60, |_| 10);
        // Missed once, it starts from nothing.
        for (now, found) in [(100, 1), (109, 1), (110, 0), (111, 1), (120, 1)] {
            let found = if found == 1 { hot(Level::Warn) } else { Vec::new() };
            assert_eq!(at(now, found), (Vec::new(), Change::default()), "at {now}");
        }
        let (current, change) = at(121, hot(Level::Warn));
        assert_eq!((current[0].since, told(&change)), (121, (1, 0)));
        // Once it counts, a moment without it does not start it over.
        at(130, Vec::new());
        assert_eq!(at(131, hot(Level::Warn)).0.len(), 1);
    }

    #[test]
    fn the_order_does_not_change_when_one_is_held() {
        let alerts = Alerts::default();
        let named = |keys: &[&str]| -> Vec<Alert> {
            let named = |key: &&str| Alert {
                key: (*key).into(),
                level: if *key == "worst" { Level::Critical } else { Level::Warn },
                ..hot(Level::Warn).remove(0)
            };
            keys.iter().map(named).collect()
        };
        let at = |now, keys| -> Vec<String> {
            let (current, _) = alerts.apply(named(keys), now, |_| 60, AT_ONCE);
            current.into_iter().map(|alert| alert.key).collect()
        };
        assert_eq!(at(100, &["b", "c"]), ["b", "c"]);
        assert_eq!(at(101, &["a", "c", "worst", "b"]), ["worst", "b", "c", "a"]);
        assert_eq!(at(102, &["a", "worst", "c"]), ["worst", "b", "c", "a"]);
        assert_eq!(at(103, &["c"]), ["worst", "b", "c", "a"]);
    }
}
