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
/// did, and returns the attempt's failure.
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

    /// Records that `next` was applied over what ran before, and starts the
    /// wait. Returns the number to pass to [`Staged::expired`] when the
    /// wait is over.
    pub fn applied_now(&mut self, next: T, note: String, wait: Duration) -> u64 {
        self.generation += 1;
        let previous = std::mem::replace(&mut self.applied, next);
        self.pending = Some(Pending {
            previous,
            deadline: Instant::now() + wait,
            note,
            generation: self.generation,
        });
        self.generation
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

    /// Ends the wait by going back: the previous settings are what is
    /// applied again. Returns them, for the caller to put on the system.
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
        let first = staged.applied_now(2, "one to two".into(), Duration::from_secs(60));
        assert_eq!((*staged.applied(), *staged.kept()), (2, 1));
        assert!(staged.waiting().is_some() && staged.expired(first));
        assert_eq!(staged.take_back(), Some(1));
        assert_eq!((*staged.applied(), staged.waiting()), (1, None));
        assert!(!staged.expired(first));

        let second = staged.applied_now(3, "one to three".into(), Duration::from_secs(60));
        assert_eq!(staged.keep(), Some(("one to three".to_owned(), 1)));
        assert_eq!(*staged.kept(), 3);
        // The old timer finds nothing of its own to take back.
        assert!(!staged.expired(second) && staged.take_back().is_none());
    }
}
