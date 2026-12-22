//! The Agent page: a chat with the Hearth agent, which Hermes runs and
//! `hearthd` relays (`/api/agent`). Everything the agent or a command says
//! is put on the page as text, never as markup.

use hearth_ui::mascot::{Mascot, State as Pose};
use serde_json::{json, Value};
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;
use web_sys::{Element, EventSource, HtmlElement, HtmlTextAreaElement};

use crate::gate::{api, Body};
use crate::parts::Orb;
use crate::{dom, kick, with, Ui};

/// The run being followed. Dropping it closes the line.
struct Stream {
    source: EventSource,
    _message: Closure<dyn FnMut(web_sys::MessageEvent)>,
    _error: Closure<dyn FnMut(web_sys::Event)>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.source.set_onmessage(None);
        self.source.set_onerror(None);
        self.source.close();
    }
}

/// A command that is waiting for a yes or a no.
struct Question {
    card: HtmlElement,
    request: String,
    /// The turn of the run it belongs to; Hermes checks it with the answer.
    generation: u64,
}

pub(crate) struct State {
    face: Mascot,
    orb: Orb,
    /// The conversation, as Hermes knows it.
    session: String,
    /// Counts conversations and messages, so a late reply to an old one is
    /// dropped.
    turn: u32,
    busy: bool,
    run: Option<String>,
    stream: Option<Stream>,
    /// The reply being written, and its text so far.
    reply: Option<(HtmlElement, String)>,
    /// The command being run.
    tool: Option<HtmlElement>,
    question: Option<Question>,
}

/// A new conversation's name: `hearth-` and 32 hex digits.
fn new_session() -> String {
    let digits: String = (0..32)
        .map(|_| char::from_digit((js_sys::Math::random() * 16.0) as u32 & 15, 16).unwrap_or('0'))
        .collect();
    format!("hearth-{digits}")
}

impl State {
    pub(crate) fn new(still: bool) -> State {
        State {
            face: Mascot::mount(&dom::id("agent-face"), Pose::Smile, still),
            orb: Orb::mount(&dom::id("agent-orb")),
            session: new_session(),
            turn: 0,
            busy: false,
            run: None,
            stream: None,
            reply: None,
            tool: None,
            question: None,
        }
    }

    pub(crate) fn set_still(&mut self, still: bool) {
        self.face.set_still(still);
    }

    /// One frame, while the page is on screen.
    pub(crate) fn tick(&mut self, dt: f64, still: bool) {
        self.face.tick(dt);
        if self.busy {
            self.orb.tick(dt, still);
        }
    }
}

fn say_state(text: &str) {
    dom::text(&dom::id("agent-state"), text);
}

fn composer() -> HtmlTextAreaElement {
    dom::id("agent-text").unchecked_into()
}

fn part(parent: &Element, tag: &str, class: &str, text: &str) -> HtmlElement {
    let element = dom::el(tag, class);
    if !text.is_empty() {
        dom::text(&element, text);
    }
    let _ = parent.append_child(&element);
    element
}

/// Changes the conversation with `change`, and keeps the newest line in view
/// unless the person has scrolled up to read.
fn add<T>(change: impl FnOnce(&HtmlElement) -> T) -> T {
    let log = dom::id("agent-log");
    let below = log.scroll_height() - log.scroll_top() - log.client_height();
    let made = change(&log);
    if below < 80 {
        log.set_scroll_top(log.scroll_height());
    }
    made
}

/// The why and the command from an approval's description, which the agent's
/// tool writes as `why`, a line break, `$ ` and the command.
fn read_question(description: &str) -> (&str, &str) {
    match description.split_once("\n$ ") {
        Some((why, command)) => (why.trim(), command),
        None => ("", description),
    }
}

impl Ui {
    pub(crate) fn open_agent(&mut self) {
        kick();
        if !self.agent.busy {
            let _ = composer().focus();
        }
    }

    /// Forgets the conversation and stops what it was doing.
    pub(crate) fn new_chat(&mut self) {
        if let (true, Some(run)) = (self.agent.busy, self.agent.run.clone()) {
            spawn_local(async move {
                let _ = api("POST", &format!("/api/agent/runs/{run}/stop"), Body::None).await;
            });
        }
        self.agent.turn += 1;
        self.agent.session = new_session();
        self.end_turn(Pose::Smile, "Ready when you are.");
        self.agent.reply = None;
        self.agent.tool = None;
        dom::id("agent-log").set_inner_html("");
        dom::id("agent-start").set_hidden(false);
    }

    fn set_agent_busy(&mut self, busy: bool) {
        self.agent.busy = busy;
        dom::id("agent-orb").set_hidden(!busy);
        dom::id("agent-stop").set_hidden(!busy);
        dom::id("agent-send").set_hidden(busy);
        kick();
    }

    fn end_turn(&mut self, pose: Pose, state: &str) {
        self.agent.stream = None;
        self.agent.run = None;
        self.drop_question("Not answered");
        if let Some(row) = self.agent.tool.take() {
            dom::toggle_class(&row, "running", false);
        }
        self.agent.reply = None;
        self.set_agent_busy(false);
        self.agent.face.flash(pose, 2.0, Pose::Smile);
        say_state(state);
    }

    fn agent_note(&mut self, text: &str) {
        add(|log| part(log, "p", "agent-note", text));
    }

    fn send_to_agent(&mut self, text: &str) {
        let text = text.trim().to_owned();
        if text.is_empty() || self.agent.busy {
            return;
        }
        dom::id("agent-start").set_hidden(true);
        add(|log| {
            part(log, "p", "agent-you", &text);
            // One's own message is always worth scrolling to.
            log.set_scroll_top(log.scroll_height());
        });
        self.agent.turn += 1;
        self.set_agent_busy(true);
        self.agent.face.set(Pose::Thinking);
        say_state("Thinking…");
        let turn = self.agent.turn;
        let body = json!({ "text": text, "session": self.agent.session });
        spawn_local(async move {
            let answer = api("POST", "/api/agent/runs", Body::Json(body)).await;
            let run = match &answer {
                Ok((200, reply)) => reply["run"].as_str().map(str::to_owned),
                _ => None,
            };
            let mut stale = None;
            with(|ui| {
                if ui.agent.turn != turn {
                    stale = run;
                    return;
                }
                match run {
                    Some(run) => ui.follow_run(run),
                    None => {
                        let why = answer
                            .as_ref()
                            .ok()
                            .and_then(|(_, reply)| reply["error"].as_str())
                            .unwrap_or("The message did not reach the server. Try again.");
                        ui.agent_note(why);
                        ui.end_turn(Pose::Sad, "Could not answer.");
                    }
                }
            });
            // The chat was cleared or stopped before the run had a name.
            if let Some(run) = stale {
                let _ = api("POST", &format!("/api/agent/runs/{run}/stop"), Body::None).await;
            }
        });
    }

    fn follow_run(&mut self, run: String) {
        let Ok(source) = EventSource::new(&format!("/api/agent/runs/{run}/events")) else {
            self.agent_note("This browser cannot follow the reply.");
            return self.end_turn(Pose::Sad, "Could not answer.");
        };
        let turn = self.agent.turn;
        // Handled after the event returns: the last one drops this closure.
        let message = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(
            move |event: web_sys::MessageEvent| {
                let Some(event) = event
                    .data()
                    .as_string()
                    .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                else {
                    return;
                };
                spawn_local(async move {
                    with(|ui| {
                        if ui.agent.turn == turn && ui.agent.busy {
                            ui.on_agent_event(&event);
                        }
                    });
                });
            },
        );
        let watched = source.clone();
        let error = Closure::<dyn FnMut(web_sys::Event)>::new(move |_: web_sys::Event| {
            // The browser reconnects on its own until it is told there is
            // nothing to connect to.
            if watched.ready_state() != EventSource::CLOSED {
                return;
            }
            spawn_local(async move {
                with(|ui| {
                    if ui.agent.turn == turn && ui.agent.busy {
                        ui.agent_note(
                            "Lost the line to the agent. Ask again to pick up where it was.",
                        );
                        ui.end_turn(Pose::Sad, "Lost the line.");
                    }
                });
            });
        });
        source.set_onmessage(Some(message.as_ref().unchecked_ref()));
        source.set_onerror(Some(error.as_ref().unchecked_ref()));
        self.agent.run = Some(run);
        self.agent.stream = Some(Stream {
            source,
            _message: message,
            _error: error,
        });
    }

    fn on_agent_event(&mut self, event: &Value) {
        let text = |name: &str| event[name].as_str().unwrap_or_default();
        match text("event") {
            "message.delta" => {
                self.write_reply(text("delta"));
                say_state("Answering…");
            }
            "message.interim" if event["already_streamed"] != Value::Bool(true) => {
                self.agent.reply = None;
                self.write_reply(text("text"));
            }
            // Hermes also reports its own bookkeeping; only commands count.
            "tool.started" if text("tool") == "server_run" => {
                self.agent.reply = None;
                self.show_tool(text("preview"));
                self.agent.face.set(Pose::Working);
                say_state("Running a command…");
            }
            "tool.completed" if text("tool") == "server_run" => {
                self.finish_tool(event["error"] == Value::Bool(true));
                self.drop_question("Not answered");
                self.agent.face.set(Pose::Thinking);
                say_state("Thinking…");
            }
            "approval.request" => self.ask(
                text("description"),
                text("prompt_id"),
                event["execution_generation"].as_u64().unwrap_or_default(),
            ),
            "run.completed" => {
                let output = text("output").trim();
                let shown = self
                    .agent
                    .reply
                    .as_ref()
                    .map(|(_, text)| text.trim().to_owned());
                if !output.is_empty() && shown.as_deref() != Some(output) {
                    // The whole answer settles anything lost on the way.
                    if let Some((element, _)) = self.agent.reply.take() {
                        element.remove();
                    }
                    self.write_reply(output);
                }
                self.end_turn(Pose::Happy, "Ready when you are.");
            }
            "run.cancelled" => {
                self.agent_note("Stopped.");
                self.end_turn(Pose::Smile, "Ready when you are.");
            }
            "run.failed" | "run.interrupted" => {
                let why = match text("error") {
                    "" => "The agent stopped before it finished.",
                    why => why,
                };
                self.agent_note(why);
                self.end_turn(Pose::Sad, "Could not finish.");
            }
            _ => {}
        }
    }

    fn write_reply(&mut self, more: &str) {
        if more.is_empty() {
            return;
        }
        let (element, text) = self
            .agent
            .reply
            .get_or_insert_with(|| (add(|log| part(log, "p", "agent-reply", "")), String::new()));
        // A reply that opens with blank lines would leave a gap.
        text.push_str(if text.is_empty() {
            more.trim_start()
        } else {
            more
        });
        add(|_| dom::text(element, text));
    }

    fn show_tool(&mut self, command: &str) {
        self.agent.tool = Some(add(|log| {
            let row = part(log, "div", "agent-tool running", "");
            part(&row, "span", "agent-led", "");
            let code = part(
                &row,
                "code",
                "",
                if command.is_empty() {
                    "command"
                } else {
                    command
                },
            );
            dom::attr(&code, "title", command);
            row
        }));
    }

    fn finish_tool(&mut self, failed: bool) {
        if let Some(row) = self.agent.tool.take() {
            dom::toggle_class(&row, "running", false);
            if failed {
                dom::toggle_class(&row, "failed", true);
            }
        }
    }

    fn ask(&mut self, description: &str, request: &str, generation: u64) {
        self.drop_question("Not answered");
        let (why, command) = read_question(description);
        let card = add(|log| {
            let card = part(log, "section", "agent-ask", "");
            dom::attr(&card, "aria-label", "The agent asks to run a command");
            part(&card, "h2", "", "Allow this change?");
            if !why.is_empty() {
                part(&card, "p", "", why);
            }
            part(&card, "pre", "", command);
            let actions = part(&card, "div", "actions", "");
            for (label, class, choice) in [
                ("Allow once", "primary small", "once"),
                ("Don't allow", "more", "deny"),
            ] {
                let button = part(&actions, "button", class, label);
                dom::attr(&button, "type", "button");
                dom::attr(&button, "data-answer", choice);
            }
            log.set_scroll_top(log.scroll_height());
            card
        });
        // On a phone the page is taller than the screen: show the buttons.
        card.scroll_into_view_with_bool(false);
        self.agent.question = Some(Question {
            card,
            request: request.to_owned(),
            generation,
        });
        self.agent.face.set(Pose::Alert);
        say_state("Waiting for your answer.");
    }

    /// Takes the buttons off the open question and says how it ended.
    fn drop_question(&mut self, how: &str) {
        if let Some(question) = self.agent.question.take() {
            if let Ok(Some(actions)) = question.card.query_selector(".actions") {
                dom::text(&actions, how);
            }
            dom::toggle_class(&question.card, "answered", true);
        }
    }

    fn answer_agent(&mut self, choice: &str) {
        let Some(run) = self.agent.run.clone() else {
            return;
        };
        let Some(body) =
            self.agent.question.as_ref().map(
                |q| json!({ "choice": choice, "request": q.request, "generation": q.generation }),
            )
        else {
            return;
        };
        let allowed = choice == "once";
        self.drop_question(if allowed {
            "Allowed once"
        } else {
            "Not allowed"
        });
        self.agent.face.set(if allowed {
            Pose::Working
        } else {
            Pose::Thinking
        });
        say_state(if allowed {
            "Running a command…"
        } else {
            "Thinking…"
        });
        let turn = self.agent.turn;
        if let (false, Some(row)) = (allowed, &self.agent.tool) {
            dom::toggle_class(row, "failed", true);
        }
        spawn_local(async move {
            let path = format!("/api/agent/runs/{run}/approval");
            let answer = api("POST", &path, Body::Json(body)).await;
            if matches!(answer, Ok((200, _))) {
                return;
            }
            with(|ui| {
                if ui.agent.turn == turn {
                    let why = answer
                        .as_ref()
                        .ok()
                        .and_then(|(_, reply)| reply["error"].as_str());
                    ui.agent_note(
                        why.unwrap_or(
                            "Your answer did not reach the agent, so nothing was changed.",
                        ),
                    );
                }
            });
        });
    }

    fn stop_agent(&mut self) {
        let Some(run) = self.agent.run.clone() else {
            // Sent, but not started yet: drop it when it answers.
            self.agent.turn += 1;
            self.agent_note("Stopped.");
            return self.end_turn(Pose::Smile, "Ready when you are.");
        };
        say_state("Stopping…");
        let turn = self.agent.turn;
        spawn_local(async move {
            let path = format!("/api/agent/runs/{run}/stop");
            if !matches!(api("POST", &path, Body::None).await, Ok((200, _))) {
                with(|ui| {
                    if ui.agent.turn == turn && ui.agent.busy {
                        ui.agent_note("Could not stop the agent. Try again.");
                    }
                });
            }
        });
    }
}

fn send_composer() {
    let field = composer();
    let text = field.value();
    with(|ui| {
        if !ui.agent.busy && !text.trim().is_empty() {
            field.set_value("");
            ui.send_to_agent(&text);
        }
    });
}

pub(crate) fn wire() {
    dom::listen_forever(&dom::id("agent-form"), "submit", |e: web_sys::Event| {
        e.prevent_default();
        send_composer();
    });
    dom::listen_forever(
        &dom::id("agent-text"),
        "keydown",
        |e: web_sys::KeyboardEvent| {
            // Enter also ends a word in an input method; that is not a send.
            if e.key() == "Enter" && !e.shift_key() && !e.is_composing() {
                e.prevent_default();
                send_composer();
            }
        },
    );
    dom::listen_forever(&dom::id("agent-stop"), "click", |_: web_sys::Event| {
        with(Ui::stop_agent)
    });
    dom::listen_forever(&dom::id("agent-new"), "click", |_: web_sys::Event| {
        with(|ui| {
            ui.new_chat();
            ui.open_agent();
        })
    });
    dom::listen_forever(&dom::id("agent-start"), "click", |e: web_sys::Event| {
        if let Some(button) = dom::hit(&e, "button") {
            let text = button.text_content().unwrap_or_default();
            with(|ui| ui.send_to_agent(&text));
        }
    });
    dom::listen_forever(&dom::id("agent-log"), "click", |e: web_sys::Event| {
        if let Some(choice) =
            dom::hit(&e, "[data-answer]").and_then(|b| b.get_attribute("data-answer"))
        {
            with(|ui| ui.answer_agent(&choice));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_splits_into_why_and_command() {
        assert_eq!(
            read_question("Jellyfin hangs.\n$ docker restart jellyfin\n$ echo done"),
            ("Jellyfin hangs.", "docker restart jellyfin\n$ echo done")
        );
        // Anything unexpected is shown whole, not hidden.
        assert_eq!(read_question("rm -rf /"), ("", "rm -rf /"));
    }
}
