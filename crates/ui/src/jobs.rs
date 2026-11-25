//! The jobs panel: long operations as they run, with every line they print
//! one click away. The page supplies an element with the id `jobs`.

use std::cell::RefCell;
use std::collections::HashSet;

use hearth_proto::{Job, JobState};
use wasm_bindgen::JsCast;
use web_sys::{Element, HtmlElement};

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

/// Whether any job is still running.
pub fn running() -> bool {
    with(|panel| panel.jobs.iter().any(|j| j.state == JobState::Running))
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

    /// Rebuilds the panel's markup only when which jobs show, or which are
    /// open, has changed; every other change is patched in place, so a
    /// steady stream of output leaves the buttons, any text selection and
    /// the `.live` animation alone.
    fn render(&self) {
        let shown = &self.jobs[self.jobs.len().saturating_sub(SHOWN)..];
        let mut markup = String::new();
        for job in shown {
            let open = self.open.contains(&job.id);
            markup.push_str(&format!(
                r#"<div class="job"><div class="job-head"><span class="live" aria-hidden="true"></span><span class="job-title">{}</span><span class="job-status"></span></div>{}<div class="actions"><button data-job-toggle="{id}">{}</button><button data-job-dismiss="{id}" hidden>Dismiss</button></div></div>"#,
                dom::esc(&job.title),
                if open { "<pre></pre>" } else { r#"<div class="job-line"></div>"# },
                if open { "Hide output" } else { "Show output" },
                id = job.id,
            ));
        }
        let panel = dom::id("jobs");
        let focused = focused_button(&panel);
        dom::set_html("jobs", markup);
        if let Some((was, selector)) = focused {
            if !was.is_connected() {
                if let Ok(Some(button)) = panel.query_selector(&selector) {
                    let _ = button.unchecked_into::<HtmlElement>().focus();
                }
            }
        }
        let cards = panel.children();
        for (i, job) in shown.iter().enumerate() {
            if let Some(card) = cards.item(i as u32) {
                patch(&card, job);
            }
        }
    }
}

/// The panel button that has focus, with a selector that finds its
/// replacement after a rebuild.
fn focused_button(panel: &HtmlElement) -> Option<(Element, String)> {
    let active = dom::doc().active_element()?;
    if !panel.contains(Some(&active)) {
        return None;
    }
    ["data-job-toggle", "data-job-dismiss"].into_iter().find_map(|attr| {
        let value = active.get_attribute(attr)?;
        Some((active.clone(), format!(r#"[{attr}="{}"]"#, dom::esc(&value))))
    })
}

/// Brings one job's card up to date: its state, and its newest line or,
/// with the output open, the lines it does not show yet.
fn patch(card: &Element, job: &Job) {
    let (class, status) = match job.state {
        JobState::Running => ("running", "Running"),
        JobState::Done => ("done", "Done"),
        JobState::Failed => ("failed", "Failed"),
    };
    for state in ["running", "done", "failed"] {
        dom::toggle_class(card, state, state == class);
    }
    if let Ok(Some(label)) = card.query_selector(".job-status") {
        dom::text(&label, status);
    }
    // A failure stays until someone has seen it.
    if let Ok(Some(dismiss)) = card.query_selector("[data-job-dismiss]") {
        dismiss
            .unchecked_into::<HtmlElement>()
            .set_hidden(job.state == JobState::Running);
    }
    if let Ok(Some(line)) = card.query_selector(".job-line") {
        dom::text(&line, job.lines.last().map(String::as_str).unwrap_or("Starting"));
    } else if let Ok(Some(pre)) = card.query_selector("pre") {
        // Appended as new text, so a selection in what is already there holds.
        let drawn: usize = pre
            .get_attribute("data-lines")
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        let Some(new) = job.lines.get(drawn..).filter(|new| !new.is_empty()) else {
            return;
        };
        // Follow the output only for someone already reading its end.
        let at_end = drawn == 0 || pre.scroll_top() + pre.client_height() >= pre.scroll_height() - 4;
        let mut text = new.join("\n");
        if drawn > 0 {
            text.insert(0, '\n');
        }
        let _ = pre.append_with_str_1(&text);
        dom::attr(&pre, "data-lines", &job.lines.len().to_string());
        if at_end {
            pre.set_scroll_top(pre.scroll_height());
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
