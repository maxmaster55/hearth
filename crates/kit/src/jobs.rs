//! Long operations (install, update, backup) run as jobs: every line they
//! print is kept and streamed to all open browsers, so nothing happens
//! behind the person's back.

use std::collections::{HashSet, VecDeque};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use hearth_proto::{Job, JobState};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

/// Finished jobs kept so a browser that connects later can still see them.
const KEEP_JOBS: usize = 8;
const KEEP_LINES: usize = 400;
const MAX_LINE: usize = 500;

pub struct Jobs {
    next: AtomicU64,
    list: Mutex<VecDeque<Job>>,
    /// Apps with a job in flight; a second one must wait.
    busy: Arc<Mutex<HashSet<String>>>,
    /// Told about every change: the job, and its new line. Called with the
    /// list locked.
    tell: Tell,
}

type Tell = Box<dyn Fn(&Job, Option<String>) + Send + Sync>;

/// Held while a job runs on an app. Dropping it frees the app. It owns its
/// share of the list, so it can move into a task that outlives the caller.
pub struct Claim {
    busy: Arc<Mutex<HashSet<String>>>,
    key: String,
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.busy.lock().unwrap().remove(&self.key);
    }
}

impl Jobs {
    pub fn new(tell: impl Fn(&Job, Option<String>) + Send + Sync + 'static) -> Jobs {
        Jobs {
            next: AtomicU64::new(1),
            list: Mutex::new(VecDeque::new()),
            busy: Arc::new(Mutex::new(HashSet::new())),
            tell: Box::new(tell),
        }
    }

    pub fn snapshot(&self) -> Vec<Job> {
        self.list.lock().unwrap().iter().cloned().collect()
    }

    /// Reserves `key` (an app id) for one job, or says it is taken.
    pub fn claim(&self, key: &str) -> Result<Claim, String> {
        if self.busy.lock().unwrap().insert(key.to_owned()) {
            Ok(Claim {
                busy: self.busy.clone(),
                key: key.to_owned(),
            })
        } else {
            Err("Something is already running for this app. Wait for it to finish.".into())
        }
    }

    fn update(&self, id: u64, state: JobState, line: Option<String>) {
        let mut list = self.list.lock().unwrap();
        let Some(job) = list.iter_mut().find(|j| j.id == id) else {
            return;
        };
        job.state = state;
        if let Some(line) = &line {
            if job.lines.len() == KEEP_LINES {
                job.lines.remove(0);
            }
            job.lines.push(line.clone());
        }
        (self.tell)(job, line);
    }

    /// Starts a job in the list and tells every browser; returns its id. A
    /// `quiet` one was not asked for by a person.
    fn begin(&self, title: String, quiet: bool) -> u64 {
        let job = Job {
            id: self.next.fetch_add(1, Ordering::Relaxed),
            title,
            state: JobState::Running,
            lines: Vec::new(),
            quiet,
        };
        let id = job.id;
        let mut list = self.list.lock().unwrap();
        while list.len() >= KEEP_JOBS {
            // Drop the oldest finished job; running ones are never dropped.
            match list.iter().position(|j| j.state != JobState::Running) {
                Some(index) => list.remove(index),
                None => break,
            };
        }
        (self.tell)(&job, None);
        list.push_back(job);
        id
    }

    /// Runs work done in this process, not a command, as one job. `task`
    /// runs on a blocking thread and reports progress through the `say` it
    /// is given; its error is the job's last line.
    pub async fn run_task(
        &self,
        title: String,
        quiet: bool,
        task: impl FnOnce(&dyn Fn(String)) -> Result<(), String> + Send + 'static,
    ) -> bool {
        let id = self.begin(title, quiet);
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let work = tokio::task::spawn_blocking(move || {
            let say = |line: String| {
                // The job outlives a browser; a closed channel just means done.
                let _ = tx.send(line);
            };
            task(&say)
        });
        while let Some(line) = rx.recv().await {
            self.update(id, JobState::Running, Some(line));
        }
        match work.await {
            Ok(Ok(())) => {
                self.update(id, JobState::Done, None);
                true
            }
            Ok(Err(reason)) => {
                self.update(id, JobState::Failed, Some(reason));
                false
            }
            Err(e) => {
                self.update(id, JobState::Failed, Some(format!("Stopped: {e}")));
                false
            }
        }
    }

    /// Runs async work done in this process as one job, such as a request
    /// to another service that takes long. Its error is the job's last line.
    pub async fn run_future(
        &self,
        title: String,
        quiet: bool,
        work: impl std::future::Future<Output = Result<(), String>>,
    ) -> bool {
        let id = self.begin(title, quiet);
        match work.await {
            Ok(()) => {
                self.update(id, JobState::Done, None);
                true
            }
            Err(reason) => {
                self.update(id, JobState::Failed, Some(reason));
                false
            }
        }
    }

    /// Runs `steps` in order as one job and returns whether all succeeded.
    /// The first failure stops it.
    pub async fn run(&self, title: String, steps: Vec<Command>) -> bool {
        let id = self.begin(title, false);
        for mut step in steps {
            let shown = describe(&step);
            self.update(id, JobState::Running, Some(format!("$ {shown}")));
            let child = step
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn();
            let mut child = match child {
                Ok(child) => child,
                Err(e) => {
                    self.update(id, JobState::Failed, Some(format!("Could not start: {e}")));
                    return false;
                }
            };
            let (tx, mut rx) = mpsc::channel::<String>(64);
            forward(child.stdout.take(), tx.clone());
            forward(child.stderr.take(), tx);
            while let Some(line) = rx.recv().await {
                self.update(id, JobState::Running, Some(line));
            }
            match child.wait().await {
                Ok(status) if status.success() => {}
                Ok(status) => {
                    self.update(
                        id,
                        JobState::Failed,
                        Some(format!("Stopped: the command exited with {status}.")),
                    );
                    return false;
                }
                Err(e) => {
                    self.update(id, JobState::Failed, Some(format!("Stopped: {e}")));
                    return false;
                }
            }
        }
        self.update(id, JobState::Done, None);
        true
    }
}

/// Sends each line a pipe prints into `tx`, until the pipe closes.
pub fn forward(pipe: Option<impl AsyncRead + Unpin + Send + 'static>, tx: mpsc::Sender<String>) {
    let Some(pipe) = pipe else { return };
    tokio::spawn(async move {
        let mut lines = BufReader::new(pipe).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            // Progress bars rewrite one line with carriage returns; keep the last state.
            let line = line.rsplit('\r').next().unwrap_or("").trim_end();
            if line.is_empty() {
                continue;
            }
            let line: String = line.chars().take(MAX_LINE).collect();
            if tx.send(line).await.is_err() {
                break;
            }
        }
    });
}

/// The command as someone would type it, for the job's output.
fn describe(command: &Command) -> String {
    let std = command.as_std();
    let program = std::path::Path::new(std.get_program())
        .file_name()
        .unwrap_or(std.get_program())
        .to_string_lossy()
        .into_owned();
    std.get_args().fold(program, |mut line, arg| {
        line.push(' ');
        line.push_str(&arg.to_string_lossy());
        line
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sh(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.args(["-c", script]);
        command
    }

    #[tokio::test]
    async fn output_is_kept_and_success_reported() {
        let told = std::sync::Arc::new(Mutex::new(Vec::new()));
        let sink = told.clone();
        let jobs = Jobs::new(move |job, line| sink.lock().unwrap().push((job.state, line)));
        assert!(
            jobs.run("Echo".into(), vec![sh("echo one; echo two >&2")])
                .await
        );
        let job = &jobs.snapshot()[0];
        assert_eq!(job.state, JobState::Done);
        assert!(job.lines[0].starts_with("$ sh -c"));
        assert!(job.lines.contains(&"one".to_owned()) && job.lines.contains(&"two".to_owned()));
        // The first message announces the job.
        assert_eq!(told.lock().unwrap()[0], (JobState::Running, None));
    }

    #[tokio::test]
    async fn a_failing_step_stops_the_job() {
        let jobs = Jobs::new(|_, _| {});
        assert!(
            !jobs
                .run("Fail".into(), vec![sh("exit 3"), sh("echo never")])
                .await
        );
        let job = &jobs.snapshot()[0];
        assert_eq!(job.state, JobState::Failed);
        assert!(!job.lines.contains(&"never".to_owned()));
    }

    #[test]
    fn one_job_per_app_at_a_time() {
        let jobs = Jobs::new(|_, _| {});
        let claim = jobs.claim("jellyfin").unwrap();
        assert!(jobs.claim("jellyfin").is_err());
        assert!(jobs.claim("immich").is_ok());
        drop(claim);
        assert!(jobs.claim("jellyfin").is_ok());
    }

    #[tokio::test]
    async fn a_claim_moved_into_a_task_keeps_the_app_until_it_ends() {
        let jobs = Jobs::new(|_, _| {});
        let claim = jobs.claim("jellyfin").unwrap();
        let (release, wait) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let _held = claim;
            let _ = wait.await;
        });
        tokio::task::yield_now().await;
        // Nothing can take the app between the caller's claim and the task.
        assert!(jobs.claim("jellyfin").is_err());
        release.send(()).unwrap();
        task.await.unwrap();
        assert!(jobs.claim("jellyfin").is_ok());
    }

    #[tokio::test]
    async fn a_job_no_one_asked_for_says_so() {
        let told = Arc::new(Mutex::new(Vec::new()));
        let sink = told.clone();
        let jobs = Jobs::new(move |job, _| sink.lock().unwrap().push((job.quiet, job.state)));
        assert!(!jobs.run_future("Copying".into(), true, async { Err("Full.".into()) }).await);
        assert_eq!(*told.lock().unwrap(), [(true, JobState::Running), (true, JobState::Failed)]);
        assert!(jobs.run_future("Fetching".into(), false, async { Ok(()) }).await);
        let kept: Vec<bool> = jobs.snapshot().iter().map(|job| job.quiet).collect();
        assert_eq!(kept, [true, false]);
    }
}
