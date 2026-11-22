//! Apply, then confirm, or roll back: the shape of every change that could
//! cut the admin off. A change goes on the system; if that fails, the
//! previous settings go back on at once. If it works, it waits for Keep
//! for a while, and when nobody presses it, the previous settings come back.
//!
//! This holds the state and the rule; the caller owns the lock, the timer
//! task and what "apply" means.

use std::time::{Duration, Instant};

/// How long an applied change waits to be kept: 60 seconds, or the number
/// of seconds in the environment variable `var` (tests shorten it).
pub fn confirm_time(var: &str) -> Duration {
    let seconds = std::env::var(var)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    Duration::from_secs(seconds)
}

/// Runs `attempt`, the new settings going on. When it fails, runs
/// `restore`, the previous settings going back on whatever the attempt half
/// did, and returns the attempt's failure. What `restore` returns is not
/// looked at: the attempt's failure is the one to report, and the caller's
/// next apply tries again.
pub async fn apply_or_restore<R, B: std::future::Future>(
    attempt: impl std::future::Future<Output = Result<R, String>>,
    restore: impl FnOnce() -> B,
) -> Result<R, String> {
    let result = attempt.await;
    if result.is_err() {
        restore().await;
    }
    result
}

struct Pending<T> {
    previous: T,
    deadline: Instant,
    /// What changed, for the record once it is kept.
    note: String,
    generation: u64,
}

/// What is applied, and the change still waiting to be kept, if any.
pub struct Staged<T> {
    applied: T,
    pending: Option<Pending<T>>,
    generation: u64,
}

impl<T: Clone> Staged<T> {
    pub fn new(applied: T) -> Self {
        Staged {
            applied,
            pending: None,
            generation: 0,
        }
    }

    /// What the system is running now.
    pub fn applied(&self) -> &T {
        &self.applied
    }

    /// What is known to be good: what was last kept.
    pub fn kept(&self) -> &T {
        self.pending.as_ref().map_or(&self.applied, |p| &p.previous)
    }

    /// How long the waiting change has left, if one is waiting.
    pub fn waiting(&self) -> Option<Duration> {
        self.pending
            .as_ref()
            .map(|p| p.deadline.saturating_duration_since(Instant::now()))
    }

    /// Records what the system runs now, as read from it, when nothing is
    /// waiting; refused (false) while a change waits. Numbering goes on,
    /// so an old timer never takes back a newer change.
    pub fn rebase(&mut self, applied: T) -> bool {
        if self.pending.is_some() {
            return false;
        }
        self.applied = applied;
        true
    }

    /// What the waiting change did, as told to [`Staged::applied_now`].
    pub fn note(&self) -> Option<&str> {
        self.pending.as_ref().map(|p| p.note.as_str())
    }

    /// Records that `next` was applied over what ran before, and starts the
    /// wait. Returns the number to pass to [`Staged::take_back_if`] when the
    /// wait is over. Refused while another change is waiting, since what it
    /// would go back to has not been kept.
    pub fn applied_now(&mut self, next: T, note: String, wait: Duration) -> Option<u64> {
        if self.pending.is_some() {
            return None;
        }
        self.generation += 1;
        let previous = std::mem::replace(&mut self.applied, next);
        self.pending = Some(Pending {
            previous,
            deadline: Instant::now() + wait,
            note,
            generation: self.generation,
        });
        Some(self.generation)
    }

    /// Whether the change numbered `generation` is still waiting, so its
    /// timer should take it back.
    pub fn expired(&self, generation: u64) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| p.generation == generation)
    }

    /// Keeps the waiting change. Returns its note and what it replaced.
    pub fn keep(&mut self) -> Option<(String, T)> {
        self.pending.take().map(|p| (p.note, p.previous))
    }

    /// Goes back from the change numbered `generation` only, for its timer:
    /// if that change was kept and another applied since, the newer one is
    /// not this timer's to take back.
    pub fn take_back_if(&mut self, generation: u64) -> Option<T> {
        if self.expired(generation) {
            self.take_back()
        } else {
            None
        }
    }

    /// Ends the wait by going back: the previous settings are what is
    /// applied again. Returns them, for the caller to put on the system.
    /// The state says "gone back" from here on, even if putting them on
    /// the system then fails; the caller reports that failure.
    pub fn take_back(&mut self) -> Option<T> {
        let pending = self.pending.take()?;
        self.applied = pending.previous.clone();
        Some(pending.previous)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[tokio::test]
    async fn a_failed_apply_restores_the_previous_text() {
        let file = Mutex::new("old".to_owned());
        let apply = async |text: &str| {
            if text.contains("bad") {
                // Half of it lands before the failure.
                *file.lock().unwrap() = format!("{text}, half done");
                Err("it broke".to_owned())
            } else {
                *file.lock().unwrap() = text.to_string();
                Ok(())
            }
        };
        assert!(apply_or_restore(apply("bad"), || apply("old"))
            .await
            .is_err());
        assert_eq!(*file.lock().unwrap(), "old");
        assert!(apply_or_restore(apply("new"), || apply("old"))
            .await
            .is_ok());
        assert_eq!(*file.lock().unwrap(), "new");
    }

    #[test]
    fn a_change_waits_then_is_kept_or_taken_back() {
        let mut staged = Staged::new(1);
        let first = staged
            .applied_now(2, "one to two".into(), Duration::from_secs(60))
            .unwrap();
        // Nothing new goes on while that one waits.
        assert_eq!(
            staged.applied_now(9, "no".into(), Duration::from_secs(60)),
            None
        );
        assert_eq!((*staged.applied(), *staged.kept()), (2, 1));
        assert!(staged.waiting().is_some() && staged.expired(first));
        assert_eq!(staged.note(), Some("one to two"));
        assert_eq!(staged.take_back(), Some(1));
        assert_eq!((*staged.applied(), staged.waiting()), (1, None));
        assert!(!staged.expired(first));

        let second = staged
            .applied_now(3, "one to three".into(), Duration::from_secs(60))
            .unwrap();
        assert_eq!(staged.keep(), Some(("one to three".to_owned(), 1)));
        assert_eq!(*staged.kept(), 3);
        // A newer change is not the old timer's to take back.
        staged
            .applied_now(4, "three to four".into(), Duration::from_secs(60))
            .unwrap();
        assert_eq!(staged.take_back_if(second), None);
        assert_eq!(*staged.applied(), 4);
        assert_eq!(staged.take_back(), Some(3));
        // A new baseline keeps the numbering, so the old timer stays out.
        assert!(staged.rebase(7));
        let third = staged
            .applied_now(8, "seven to eight".into(), Duration::from_secs(60))
            .unwrap();
        assert!(third > second && !staged.expired(second));
        assert!(!staged.rebase(1), "not while a change waits");
    }
}
