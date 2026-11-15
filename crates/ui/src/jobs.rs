//! The jobs panel: long operations as they run, with every line they print
//! one click away. The page supplies an element with the id `jobs`.

use std::collections::HashSet;

use std::cell::RefCell;

use hearth_proto::{Job, JobState};

use crate::dom;

/// How long a finished job stays before it leaves on its own.
const LINGER_MS: i32 = 6000;
const SHOWN: usize = 3;

#[derive(Default)]
struct State {
    jobs: Vec<Job>,
    /// Jobs whose full output is showing.
    open: HashSet<u64>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
    STATE.with(|state| f(&mut state.borrow_mut()))
}

/// Jobs already running when this tab connected.
pub fn adopt(jobs: Vec<Job>) {
    with(|state| {
        state.jobs = jobs
            .into_iter()
            .filter(|j| j.state == JobState::Running)
            .collect();
        state.render();
    });
}

/// Takes in news of a job. True when it has just finished, whichever way.
pub fn on_job(id: u64, title: String, state: JobState, line: Option<String>) -> bool {
    with(|panel| panel.on_job(id, title, state, line))
}

impl State {
    fn on_job(&mut self, id: u64, title: String, state: JobState, line: Option<String>) -> bool {
        let known = self.jobs.iter().position(|j| j.id == id);
        let index = known.unwrap_or_else(|| {
            self.jobs.push(Job {
                id,
                title,
                state,
                lines: Vec::new(),
            });
            self.jobs.len() - 1
        });
        let job = &mut self.jobs[index];
        let finished = job.state == JobState::Running && state != JobState::Running;
        job.state = state;
        job.lines.extend(line);
        if finished && state == JobState::Done {
            dom::after(LINGER_MS, move || with(|panel| panel.dismiss(id, false)));
        }
        self.render();
        finished
    }

    /// Removes a job from the panel. A timed removal leaves it alone while
    /// its output is open.
    fn dismiss(&mut self, id: u64, by_hand: bool) {
        if !by_hand && self.open.contains(&id) {
            return;
        }
        self.jobs.retain(|j| j.id != id);
        self.open.remove(&id);
        self.render();
    }

    fn render(&mut self) {
        let skip = self.jobs.len().saturating_sub(SHOWN);
        let mut markup = String::new();
        for job in self.jobs.iter().skip(skip) {
            let (class, status) = match job.state {
                JobState::Running => ("running", "Running"),
                JobState::Done => ("done", "Done"),
                JobState::Failed => ("failed", "Failed"),
            };
            let open = self.open.contains(&job.id);
            let detail = if open {
                format!("<pre>{}</pre>", dom::esc(&job.lines.join("\n")))
            } else {
                let last = job.lines.last().map(String::as_str).unwrap_or("Starting");
                format!(r#"<div class="job-line">{}</div>"#, dom::esc(last))
            };
            // A failure stays until someone has seen it.
            let dismiss = if job.state == JobState::Running {
                String::new()
            } else {
                format!(r#"<button data-job-dismiss="{}">Dismiss</button>"#, job.id)
            };
            markup.push_str(&format!(
                r#"<div class="job {class}"><div class="job-head"><span class="live" aria-hidden="true"></span><span class="job-title">{}</span><span>{status}</span></div>{detail}<div class="actions"><button data-job-toggle="{}">{}</button>{dismiss}</div></div>"#,
                dom::esc(&job.title),
                job.id,
                if open { "Hide output" } else { "Show output" },
            ));
        }
        let panel = dom::id("jobs");
        panel.set_inner_html(&markup);
        // Keep an open output scrolled to its newest line.
        if let Ok(outputs) = panel.query_selector_all("pre") {
            for i in 0..outputs.length() {
                if let Some(node) = outputs.item(i) {
                    let pre: web_sys::Element = wasm_bindgen::JsCast::unchecked_into(node);
                    pre.set_scroll_top(pre.scroll_height());
                }
            }
        }
    }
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
        if let Some(id) = number("data-job-toggle") {
            with(|panel| {
                if !panel.open.remove(&id) {
                    panel.open.insert(id);
                }
                panel.render();
            });
        } else if let Some(id) = number("data-job-dismiss") {
            with(|panel| panel.dismiss(id, true));
        }
    });
}
