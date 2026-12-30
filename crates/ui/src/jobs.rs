//! The jobs panel: long operations as they run, with every line they print
//! one click away. The page supplies an element with the id `jobs`, a button
//! `jobs-more` after it for the ones out of sight, and `jobs-news`, which a
//! screen reader reads out.

use std::cell::RefCell;
use std::collections::HashSet;

use hearth_proto::{Job, JobState};
use web_sys::{Element, HtmlElement};

use crate::dom;

/// How long a finished job stays before it leaves on its own.
const LINGER_MS: i32 = 6000;
/// How many cards show at once; the rest are counted in one line. On a phone
/// more than one would cover the page.
const SHOWN: usize = 3;
const SHOWN_PHONE: usize = 1;

#[derive(Default)]
struct State {
    jobs: Vec<Job>,
    /// Jobs whose full output is showing.
    open: HashSet<u64>,
    /// Running jobs the person put out of sight.
    hidden: HashSet<u64>,
    /// Jobs that are over and were dismissed or left on their own.
    gone: HashSet<u64>,
    /// Jobs whose output on the page is not what the server has of it.
    stale: HashSet<u64>,
    /// The person asked to see every one.
    all: bool,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
    STATE.with(|state| f(&mut state.borrow_mut()))
}

/// The jobs the server knows of when this tab connects.
pub fn adopt(jobs: Vec<Job>) {
    with(|state| state.adopt(jobs));
}

/// Whether any job is still running.
pub fn running() -> bool {
    with(|panel| panel.jobs.iter().any(|j| j.state == JobState::Running))
}

/// Takes in news of a job, without the lines it had, and its new line. True
/// when it has just finished, whichever way, and someone is waiting for it.
pub fn on_job(news: Job, line: Option<String>) -> bool {
    with(|panel| panel.on_job(news, line))
}

fn word(state: JobState) -> &'static str {
    match state {
        JobState::Running => "Running",
        JobState::Done => "Done",
        JobState::Failed => "Failed",
    }
}

/// Which of `jobs` get a card, oldest first, and how many do not.
fn shown<'a>(jobs: &'a [Job], hidden: &HashSet<u64>, most: usize) -> (Vec<&'a Job>, usize) {
    let mut cards: Vec<&Job> = jobs.iter().filter(|j| !hidden.contains(&j.id)).collect();
    // A failure waits for someone to see it, so it is not the one left out;
    // what Hearth does by itself is the first to be.
    cards.sort_by_key(|j| (j.state == JobState::Failed, !j.quiet));
    let mut cards = cards.split_off(cards.len().saturating_sub(most));
    // The page keeps them in this order, and the stylesheet puts failures
    // last: a card that is moved loses its focus and scroll position.
    cards.sort_by_key(|card| jobs.iter().position(|j| j.id == card.id));
    let rest = jobs.len() - cards.len();
    (cards, rest)
}

/// What the line for the rest of the jobs says.
fn rest_label(rest: usize, alone: bool) -> String {
    match (rest, alone) {
        (1, true) => "1 job running".to_owned(),
        (n, true) => format!("{n} jobs running"),
        (n, false) => format!("{n} more"),
    }
}

impl State {
    /// After a reconnect, a job this tab was showing stays if it ended in the
    /// meantime: nobody has seen how it went. Ids start again with the
    /// server, so the title has to match too.
    fn adopt(&mut self, jobs: Vec<Job>) {
        let was = std::mem::take(&mut self.jobs);
        self.gone.clear();
        for job in jobs {
            let old = was.iter().find(|o| o.id == job.id && o.title == job.title);
            if job.state != JobState::Running && (job.quiet || old.is_none()) {
                self.gone.insert(job.id);
                continue;
            }
            // The server keeps only the newest lines, so the page's may be
            // others than these.
            if old.is_some_and(|old| !job.lines.starts_with(&old.lines)) {
                self.stale.insert(job.id);
            }
            self.jobs.push(job);
        }
        let here: HashSet<u64> = self.jobs.iter().map(|j| j.id).collect();
        self.open.retain(|id| here.contains(id));
        self.hidden.retain(|id| here.contains(id));
        for job in &self.jobs {
            match job.state {
                JobState::Done => leave_soon(job.id),
                JobState::Failed => {
                    self.hidden.remove(&job.id);
                }
                JobState::Running => {}
            }
        }
        self.render();
    }

    fn on_job(&mut self, news: Job, line: Option<String>) -> bool {
        let (id, state, quiet) = (news.id, news.state, news.quiet);
        let known = self.jobs.iter().position(|j| j.id == id);
        // After a tab slept, the server says again where every job stands. One
        // that is over and was dismissed here stays so, but a failure that
        // this tab slept through is still to be seen.
        let missed = state == JobState::Failed && !self.gone.contains(&id);
        if known.is_none() && state != JobState::Running && !missed {
            return false;
        }
        // One that Hearth started by itself shows only while it runs: how it
        // went is told elsewhere.
        if quiet && state != JobState::Running {
            self.forget(id);
            self.render();
            return false;
        }
        let ran = known.is_none_or(|i| self.jobs[i].state == JobState::Running);
        let finished = ran && state != JobState::Running;
        let index = known.unwrap_or_else(|| {
            self.gone.remove(&id);
            self.jobs.push(news);
            self.jobs.len() - 1
        });
        let job = &mut self.jobs[index];
        job.state = state;
        job.lines.extend(line);
        // Said aloud when a job starts or ends, not at every line it prints.
        if !quiet && (finished || known.is_none()) {
            let said = format!("{}: {}", job.title, word(state));
            dom::text(&dom::id("jobs-news"), &said);
        }
        if finished {
            match state {
                // Out of sight and well: there is nothing to come back for.
                JobState::Done if self.hidden.contains(&id) => self.forget(id),
                JobState::Done => leave_soon(id),
                _ => {
                    self.hidden.remove(&id);
                }
            }
        }
        self.render();
        finished
    }

    fn forget(&mut self, id: u64) {
        self.jobs.retain(|j| j.id != id);
        self.open.remove(&id);
        self.hidden.remove(&id);
        self.gone.insert(id);
    }

    /// Brings the panel up to date. What is there is patched in place, so a
    /// steady stream of output leaves the buttons, any text selection and
    /// the `.live` animation alone.
    fn render(&mut self) {
        let usual = if dom::phone() { SHOWN_PHONE } else { SHOWN };
        if self.jobs.len() <= usual {
            self.all = false;
        }
        let most = if self.all { usize::MAX } else { usual };
        let stale = std::mem::take(&mut self.stale);
        let (cards, rest) = shown(&self.jobs, &self.hidden, most);
        let markup = cards
            .iter()
            .map(|job| {
                format!(
                    r#"<div class="job"><div class="job-head"><span class="live" aria-hidden="true"></span><span class="job-title">{}</span><span class="job-state"></span></div><div class="job-line"></div><pre tabindex="0" hidden></pre><div class="actions"><button data-job-toggle="{id}" type="button"></button><button data-job-hide="{id}" type="button"></button></div></div>"#,
                    dom::esc(&job.title),
                    id = job.id,
                )
            })
            .collect();
        for (card, job) in dom::set_list("jobs", markup).iter().zip(&cards) {
            patch(card, job, self.open.contains(&job.id), stale.contains(&job.id));
        }
        let more = dom::id("jobs-more");
        let fewer = self.all && cards.len() > usual;
        more.set_hidden(rest == 0 && !fewer);
        dom::toggle_class(&more, "still", rest == 0);
        let label = match rest {
            0 => "Show fewer".to_owned(),
            n => rest_label(n, cards.is_empty()),
        };
        dom::text(&dom::within(&more, ".word"), &label);
    }
}

/// Takes a finished job away once there was time to see it. Not while its
/// output is open.
fn leave_soon(id: u64) {
    dom::after(LINGER_MS, move || {
        with(|panel| {
            if !panel.open.contains(&id) {
                panel.forget(id);
                panel.render();
            }
        })
    });
}

/// Brings one job's card up to date: its state, and its newest line or,
/// with the output open, the lines it does not show yet. With `stale`, the
/// output is drawn again from the start.
fn patch(card: &Element, job: &Job, open: bool, stale: bool) {
    let class = match job.state {
        JobState::Running => "running",
        JobState::Done => "done",
        JobState::Failed => "failed",
    };
    for state in ["running", "done", "failed"] {
        dom::toggle_class(card, state, state == class);
    }
    dom::text(&dom::within(card, ".job-state"), word(job.state));
    let toggle = dom::within(card, "[data-job-toggle]");
    toggle.set_hidden(job.lines.is_empty());
    dom::text(&toggle, if open { "Hide output" } else { "Show output" });
    // One that still runs goes out of sight, and shows again if it fails. A
    // failure stays until someone has seen it.
    let hide = dom::within(card, "[data-job-hide]");
    dom::text(&hide, if job.state == JobState::Running { "Hide" } else { "Dismiss" });

    let line = dom::within(card, ".job-line");
    let newest = match (job.lines.last(), job.state) {
        (Some(newest), _) => newest,
        (None, JobState::Running) => "Starting",
        (None, _) => "",
    };
    dom::text(&line, newest);
    line.set_hidden(open || newest.is_empty());
    let pre = dom::within(card, "pre");
    let opened = open && pre.hidden();
    // Where someone is reading, if that is not the end.
    let place = (open && !opened && !at_end(&pre)).then(|| pre.scroll_top());
    if stale {
        pre.set_text_content(None);
        let _ = pre.remove_attribute("data-lines");
    }
    pre.set_hidden(!open);
    if open {
        append(&pre, &job.lines);
        pre.set_scroll_top(place.unwrap_or_else(|| pre.scroll_height()));
    }
}

fn at_end(pre: &HtmlElement) -> bool {
    pre.scroll_top() + pre.client_height() >= pre.scroll_height() - 4
}

/// Adds to an open output the lines it does not show yet, as new text, so a
/// selection in what is already there holds.
fn append(pre: &HtmlElement, lines: &[String]) {
    let drawn: usize = pre
        .get_attribute("data-lines")
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    let Some(new) = lines.get(drawn..).filter(|new| !new.is_empty()) else {
        return;
    };
    let mut text = new.join("\n");
    if drawn > 0 {
        text.insert(0, '\n');
    }
    let _ = pre.append_with_str_1(&text);
    dom::attr(pre, "data-lines", &lines.len().to_string());
}

/// Call once at start.
pub fn wire() {
    dom::listen_forever(&dom::id("jobs"), "click", |e: web_sys::Event| {
        let number = |attr: &str| {
            dom::hit(&e, &format!("[{attr}]"))?
                .get_attribute(attr)?
                .parse::<u64>()
                .ok()
        };
        let state = |panel: &State, id| panel.jobs.iter().find(|j| j.id == id).map(|j| j.state);
        if let Some(id) = number("data-job-toggle") {
            with(|panel| {
                if !panel.open.remove(&id) {
                    panel.open.insert(id);
                } else if state(panel, id) == Some(JobState::Done) {
                    leave_soon(id);
                }
                panel.render();
            });
        } else if let Some(id) = number("data-job-hide") {
            with(|panel| {
                if state(panel, id) == Some(JobState::Running) {
                    panel.hidden.insert(id);
                } else {
                    panel.forget(id);
                }
                panel.render();
            });
        }
    });
    dom::listen_forever(&dom::id("jobs-more"), "click", |_: web_sys::Event| {
        with(|panel| {
            let folded = !panel.hidden.is_empty() || !panel.all;
            panel.hidden.clear();
            panel.all = folded;
            panel.render();
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(id: u64, state: JobState) -> Job {
        Job { id, title: format!("Job {id}"), state, lines: Vec::new(), quiet: false }
    }

    fn ids(jobs: &[Job], hidden: &[u64], most: usize) -> (Vec<u64>, usize) {
        let (cards, rest) = shown(jobs, &hidden.iter().copied().collect(), most);
        (cards.iter().map(|j| j.id).collect(), rest)
    }

    #[test]
    fn the_newest_jobs_show_and_a_failure_is_never_left_out() {
        let jobs = [job(1, JobState::Failed), job(2, JobState::Running), job(3, JobState::Running)];
        assert_eq!(ids(&jobs, &[], 3), (vec![1, 2, 3], 0));
        assert_eq!(ids(&jobs, &[], 2), (vec![1, 3], 1));
        assert_eq!(ids(&jobs, &[], 1), (vec![1], 2));
        assert_eq!(ids(&jobs, &[3], 3), (vec![1, 2], 1));
        assert_eq!(ids(&jobs[1..], &[2, 3], 3), (vec![], 2));
    }

    #[test]
    fn the_rest_are_counted_in_words() {
        assert_eq!(rest_label(1, true), "1 job running");
        assert_eq!(rest_label(2, true), "2 jobs running");
        assert_eq!(rest_label(2, false), "2 more");
    }
}
