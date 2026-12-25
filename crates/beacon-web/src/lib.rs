//! Beacon's frontend. It runs in the browser as WebAssembly, connects to
//! `beacond` over a WebSocket and keeps the page in step with it.
//!
//! Live figures move on weave-motion springs; lists are redrawn from the
//! last snapshot. Settings are edited in a local copy of the draft, which
//! is sent whole after every change.

mod devices;
mod firewall;
mod form;
mod overview;
mod settings;

use std::cell::RefCell;
use std::collections::VecDeque;

use hearth_proto::net::{
    ClientMsg, Config, Device, Lookup, Revision, ServerMsg, Snapshot, Staged, Tool,
};
use hearth_proto::{Event as LogEvent, JobState, Level};
use hearth_ui::anim::{rise, Anim};
use hearth_ui::mascot::{self, Mascot, State as Mood};
use hearth_ui::socket::Socket;
use hearth_ui::toast::Toast;
use hearth_ui::{dom, fmt, gate, jobs, palette, sheet, theme};
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{Element, HtmlElement, HtmlInputElement};

const PAGES: [&str; 6] = [
    "overview", "devices", "device", "firewall", "settings", "activity",
];
/// Events kept, for the Activity page; the overview shows the newest few.
const KEPT_EVENTS: usize = 60;
const RECENT_EVENTS: usize = 4;

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Runs `f` on the app. Does nothing if it is already borrowed, which only
/// happens if a handler fires from inside another one.
pub(crate) fn with(f: impl FnOnce(&mut App)) {
    APP.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            if let Some(app) = guard.as_mut() {
                f(app);
            }
        }
    });
}

pub(crate) struct App {
    pub(crate) anim: Anim,
    socket: Option<Socket>,
    retries: u32,
    ever_online: bool,
    pub(crate) online: bool,
    entered: bool,
    /// Which page is showing: one of `PAGES`.
    pub(crate) page: String,
    /// What the page is about: a device's hardware address, a settings section.
    pub(crate) arg: String,
    pub(crate) snap: Snapshot,
    /// What the server holds: applied settings, draft and what differs.
    pub(crate) staged: Staged,
    /// The draft as edited here; sent whole after every change.
    pub(crate) draft: Config,
    pub(crate) demo: bool,
    pub(crate) tools: Vec<Tool>,
    pub(crate) notify_url: String,
    events: VecDeque<LogEvent>,
    pub(crate) revisions: Vec<Revision>,
    pub(crate) lookups: Vec<Lookup>,
    pub(crate) view: overview::View,
    pub(crate) hist: overview::History,
    pub(crate) dev_filter: String,
    pub(crate) dev_query: String,
    mascot: Mascot,
    toast: Toast,
    gate_nudge: u32,
    /// Seconds left to keep what was applied, counted down here.
    confirm_left: Option<u32>,
    confirm_timer: i32,
    apply_spring: u32,
    running_jobs: Vec<u64>,
}

impl App {
    fn new() -> App {
        let reduced = dom::window()
            .match_media("(prefers-reduced-motion: reduce)")
            .ok()
            .flatten()
            .is_some_and(|query| query.matches());
        let mut anim = Anim::new(reduced);
        let view = overview::View::new(&mut anim);
        let gate_form = dom::id("gate-form");
        let gate_nudge = anim.spring(0.0, "expressive", move |v| {
            dom::style(&gate_form, "translate", &format!("{:.2}px 0", v * 12.0));
        });
        let bar = dom::id("apply");
        let apply_spring = anim.spring(0.0, "expressive", move |v| {
            dom::style(&bar, "opacity", &format!("{:.3}", v.clamp(0.0, 1.0)));
            let value = format!(
                "translateY({:.2}px) scale({:.3})",
                (1.0 - v) * 28.0,
                0.94 + 0.06 * v
            );
            dom::style(&bar, "transform", &value);
        });
        App {
            mascot: Mascot::mount(&dom::id("mascot"), Mood::Sleepy, reduced),
            toast: Toast::new(&mut anim, || with(|app| app.hide_toast())),
            anim,
            socket: None,
            retries: 0,
            ever_online: false,
            online: false,
            entered: false,
            page: "overview".into(),
            arg: String::new(),
            snap: Snapshot::default(),
            staged: Staged::default(),
            draft: Config::default(),
            demo: false,
            tools: Vec::new(),
            notify_url: String::new(),
            events: VecDeque::new(),
            revisions: Vec::new(),
            lookups: Vec::new(),
            view,
            hist: overview::History::default(),
            dev_filter: "all".into(),
            dev_query: String::new(),
            gate_nudge,
            confirm_left: None,
            confirm_timer: 0,
            apply_spring,
            running_jobs: Vec::new(),
        }
    }

    /// One animation frame. Returns whether another is needed.
    fn frame(&mut self, dt: f64) -> bool {
        let moving = self.anim.tick(dt);
        let charting = self.hist.live && self.draw_history(dt);
        // The mascot breathes, drifts and blinks for as long as it is on screen.
        let mascot_showing = self.page == "overview" && !dom::id("shell").hidden();
        if mascot_showing {
            self.mascot.tick(dt);
        }
        moving || charting || mascot_showing
    }

    pub(crate) fn send(&self, msg: &ClientMsg) -> bool {
        let text = serde_json::to_string(msg).expect("protocol messages serialise");
        self.socket
            .as_ref()
            .is_some_and(|socket| socket.send(&text))
    }

    /// Sends a command, and says so if there is no connection to send it on.
    pub(crate) fn request(&mut self, msg: ClientMsg) {
        if !self.send(&msg) {
            self.say("Not connected, so nothing changed. Try again in a moment.");
        }
    }

    /// Changes the draft here and on the server.
    pub(crate) fn edit(&mut self, change: impl FnOnce(&mut Config)) {
        let mut draft = self.draft.clone();
        change(&mut draft);
        self.set_draft(draft);
    }

    pub(crate) fn set_draft(&mut self, draft: Config) {
        if draft == self.draft {
            return;
        }
        self.draft = draft;
        self.request(ClientMsg::SetDraft {
            config: Box::new(self.draft.clone()),
        });
        // After this event has finished: a change often arrives as focus
        // moves to the next control, and that move must land first.
        dom::after(0, || with(|app| app.render_settings()));
    }

    pub(crate) fn device(&self, mac: &str) -> Option<&Device> {
        self.snap.devices.iter().find(|device| device.mac == mac)
    }

    // ---- Server messages -------------------------------------------------

    fn on_message(&mut self, msg: ServerMsg) {
        match msg {
            ServerMsg::Hello {
                demo,
                events,
                jobs: running,
                notify_url,
                tools,
                ..
            } => {
                self.demo = demo;
                self.tools = tools;
                self.notify_url = notify_url;
                dom::id("demo").set_hidden(!demo);
                self.events = events.into_iter().collect();
                self.render_events();
                self.running_jobs = running
                    .iter()
                    .filter(|job| job.state == JobState::Running)
                    .map(|job| job.id)
                    .collect();
                jobs::adopt(running);
                // The page may have been opened before there was a connection.
                self.ask_for_lists();
            }
            ServerMsg::Snapshot(snapshot) => {
                let server_news = self.snap.tunnel != snapshot.tunnel;
                self.snap = snapshot;
                if !self.entered {
                    self.entered = true;
                    self.enter_page();
                }
                self.render_live();
                if server_news && self.page == "settings" && self.arg == "server" {
                    self.render_settings_page();
                }
            }
            ServerMsg::Staged(staged) => {
                let fresh = staged.draft != self.draft;
                self.staged = staged;
                if fresh {
                    self.draft = self.staged.draft.clone();
                }
                self.render_settings();
                self.render_apply();
                self.settle_mood();
            }
            ServerMsg::Event(event) => {
                if self.events.len() == KEPT_EVENTS {
                    self.events.pop_front();
                }
                self.events.push_back(event);
                self.render_events();
                // Something happened: the mascot notices.
                let rest = self.mood();
                self.mascot.flash(Mood::Notify, 1.4, rest);
            }
            ServerMsg::Error { text } => {
                // A control may be showing a value the server refused.
                self.forget_forms();
                self.say(&text);
                let rest = self.mood();
                self.mascot.flash(Mood::Confused, 2.0, rest);
            }
            ServerMsg::Notice { text } => self.say(&text),
            ServerMsg::Job {
                id,
                title,
                state,
                line,
            } => {
                self.running_jobs.retain(|running| *running != id);
                if state == JobState::Running {
                    self.running_jobs.push(id);
                }
                jobs::on_job(id, title, state, line);
                self.settle_mood();
            }
            ServerMsg::History { range, points } => self.on_history(range, points),
            ServerMsg::File { name, text, .. } => {
                let body = format!(
                    r#"<pre class="file" tabindex="0">{}</pre>"#,
                    dom::esc(&text)
                );
                sheet::ask(&name, &body, "Done", false, || {});
            }
            ServerMsg::Revisions { list } => {
                self.revisions = list;
                self.render_settings();
            }
            ServerMsg::Lookups { list } => {
                self.lookups = list;
                self.render_settings();
            }
            ServerMsg::PeerAdded {
                name,
                config,
                qr_svg,
            } => {
                // The code is made by the server from a fixed alphabet; the text is escaped.
                let body = format!(
                    r#"<p>Scan this with the WireGuard app on {}, or copy the text into it. The key is shown this once and is not stored: without it the device must be added again.</p><div class="qr">{qr_svg}</div><pre class="file" tabindex="0">{}</pre><p>The device can connect once you apply and keep the change.</p>"#,
                    dom::esc(&name),
                    dom::esc(&config)
                );
                sheet::ask(&format!("Connect {name}"), &body, "Done", false, || {});
            }
            ServerMsg::Settings { notify_url } => {
                self.notify_url = notify_url;
                self.say("Saved.");
                self.forget_forms();
            }
        }
    }

    // ---- Mascot ----------------------------------------------------------

    /// What the mascot should look like when nothing is passing.
    fn mood(&self) -> Mood {
        if !self.online {
            Mood::Sleepy
        } else if !self.running_jobs.is_empty() {
            Mood::Working
        } else if self.confirm_left.is_some() {
            Mood::Thinking
        } else if self.snap.alerts.iter().any(|alert| alert.key == "internet") {
            Mood::Sad
        } else if self
            .snap
            .alerts
            .iter()
            .any(|alert| alert.level == Level::Critical)
        {
            Mood::Alert
        } else if self
            .snap
            .alerts
            .iter()
            .any(|alert| alert.level == Level::Warn)
        {
            Mood::Confused
        } else if self.snap.internet.down * 8.0 > 60_000_000.0 {
            // The line is busy.
            Mood::Responding
        } else {
            Mood::Idle
        }
    }

    fn settle_mood(&mut self) {
        let mood = self.mood();
        self.mascot.rest(mood);
    }

    // ---- Pages -----------------------------------------------------------

    /// Shows the page the address bar names. The hash is a page name with
    /// an optional argument, as in `device/aa:bb:cc:dd:ee:ff`.
    fn show_page(&mut self, route: &str) {
        let (name, arg) = route.split_once('/').unwrap_or((route, ""));
        let name = if PAGES.contains(&name) {
            name
        } else {
            "overview"
        };
        // A device page needs a device; settings open on their first section.
        let (name, arg) = match (name, arg) {
            ("device", "") => ("devices", ""),
            ("settings", "") => ("settings", "home"),
            other => other,
        };
        let moved = self.page != name || self.arg != arg;
        let page_changed = self.page != name;
        self.page = name.to_owned();
        self.arg = arg.to_owned();
        let pages = dom::doc()
            .query_selector_all(".page")
            .expect("valid selector");
        for i in 0..pages.length() {
            if let Some(node) = pages.item(i) {
                let page: HtmlElement = node.unchecked_into();
                page.set_hidden(page.get_attribute("data-page").as_deref() != Some(name));
            }
        }
        // The rail marks the section; some of its items are settings sections.
        let section = match (name, arg) {
            ("settings", "internet" | "wifi" | "dns" | "vpn") => arg,
            ("device", _) => "devices",
            ("activity", _) => "overview",
            _ => name,
        };
        let links = dom::doc()
            .query_selector_all(".rail .nav[data-nav]")
            .expect("valid selector");
        for i in 0..links.length() {
            if let Some(node) = links.item(i) {
                let link: Element = node.unchecked_into();
                let on = link.get_attribute("data-nav").as_deref() == Some(section);
                dom::toggle_class(&link, "on", on);
                if on {
                    dom::attr(&link, "aria-current", "page");
                } else {
                    let _ = link.remove_attribute("aria-current");
                }
            }
        }
        if !moved {
            return;
        }
        self.ask_for_lists();
        // Opening a new device's page counts as having seen it.
        if name == "device" && self.device(arg).is_some_and(|device| device.is_new) {
            self.request_quiet(ClientMsg::SeenDevice {
                mac: arg.to_owned(),
            });
        }
        self.forget_forms();
        self.render_live();
        self.render_events();
        if page_changed {
            dom::window().scroll_to_with_x_and_y(0.0, 0.0);
        }
        if self.entered {
            self.enter_page();
        }
        hearth_ui::frame::kick();
    }

    /// Asks for the lists the page shows that are only sent on request.
    fn ask_for_lists(&mut self) {
        match (self.page.as_str(), self.arg.as_str()) {
            ("settings", "backup") => self.request_quiet(ClientMsg::Revisions),
            ("settings", "dns") => self.request_quiet(ClientMsg::Lookups),
            _ => {}
        }
    }

    fn request_quiet(&mut self, msg: ClientMsg) {
        let _ = self.send(&msg);
    }

    /// Springs in everything on the page being shown, top to bottom.
    fn enter_page(&mut self) {
        if self.page == "settings" {
            settings::reveal_section();
        }
        let selector = format!(".page[data-page=\"{}\"] [data-enter]", self.page);
        let nodes = dom::doc()
            .query_selector_all(&selector)
            .expect("valid selector");
        for i in 0..nodes.length() {
            if let Some(node) = nodes.item(i) {
                rise(&mut self.anim, node.unchecked_into(), i as f64 * 0.045);
            }
        }
    }

    /// Redraws what follows the network: figures, lists, the story.
    fn render_live(&mut self) {
        self.settle_mood();
        match self.page.as_str() {
            "overview" => {
                self.render_overview();
                self.refresh_history(false);
            }
            "devices" => self.render_devices(),
            "device" => self.render_device(),
            "firewall" => self.render_firewall(),
            _ => {}
        }
    }

    /// Redraws what follows the draft: forms, forwards, a device's rules.
    pub(crate) fn render_settings(&mut self) {
        match self.page.as_str() {
            "devices" => self.render_devices(),
            "device" => self.render_device(),
            "firewall" => self.render_firewall(),
            "settings" => self.render_settings_page(),
            _ => {}
        }
    }

    /// Makes the next draw of every form write its markup again, even if it
    /// is what was written last: a control may show something else by now.
    fn forget_forms(&mut self) {
        for id in ["settings-body", "device-rules", "forwards", "rules"] {
            dom::forget_html(id);
        }
        self.render_settings();
    }

    // ---- Safe apply ------------------------------------------------------

    fn render_apply(&mut self) {
        dom::window().clear_timeout_with_handle(self.confirm_timer);
        self.confirm_left = self.staged.confirm;
        self.draw_apply();
        if self.confirm_left.is_some() {
            self.confirm_timer = dom::after(1000, || with(|app| app.count_down()));
        }
    }

    fn count_down(&mut self) {
        let Some(left) = self.confirm_left else {
            return;
        };
        self.confirm_left = Some(left.saturating_sub(1));
        self.draw_apply();
        // At zero the server puts the earlier settings back and says so.
        if left > 1 {
            self.confirm_timer = dom::after(1000, || with(|app| app.count_down()));
        }
    }

    fn draw_apply(&mut self) {
        let bar = dom::id("apply");
        let changes = self.staged.changes.len();
        let markup = if let Some(left) = self.confirm_left {
            // The ring empties as the minute runs out.
            format!(
                r#"<span class="ring" aria-hidden="true" style="--left:{}%"></span><span>Applied. Keep these settings? Going back in <span class="count">{left} s</span></span><span class="actions"><button class="more" type="button" data-act="revert">Go back now</button><button class="primary small" type="button" data-act="keep">Keep</button></span>"#,
                (left * 100 / 60).min(100)
            )
        } else if changes > 0 {
            format!(
                r#"<span><span class="count">{changes}</span> {} not applied yet</span><span class="actions"><button class="more" type="button" data-act="discard">Discard</button><button class="more" type="button" data-act="review">Review</button><button class="primary small" type="button" data-act="apply">Apply</button></span>"#,
                if changes == 1 {
                    "change is"
                } else {
                    "changes are"
                }
            )
        } else {
            String::new()
        };
        let show = !markup.is_empty();
        if show {
            bar.set_hidden(false);
            dom::set_html("apply", markup);
        }
        dom::attr(
            &bar,
            "role",
            if self.confirm_left.is_some() {
                "alert"
            } else {
                "status"
            },
        );
        if show != (self.anim_target(self.apply_spring) > 0.5) {
            self.anim
                .to(self.apply_spring, if show { 1.0 } else { 0.0 });
            if !show {
                // Leave the page's tab order once it has faded.
                dom::after(260, || {
                    with(|app| {
                        if app.staged.changes.is_empty() && app.confirm_left.is_none() {
                            dom::id("apply").set_hidden(true);
                        }
                    })
                });
            }
        }
    }

    fn anim_target(&self, spring: u32) -> f64 {
        self.anim.target(spring)
    }

    fn review(&mut self) {
        let items: String = self
            .staged
            .changes
            .iter()
            .map(|change| format!("<li>{}</li>", dom::esc(change)))
            .collect();
        let body = format!(
            r#"<p>These are waiting. Apply puts them on the router; you then have a minute to keep them.</p><ul class="changes">{items}</ul>"#
        );
        sheet::ask("Changes not applied yet", &body, "Apply", false, || {
            with(|app| app.request(ClientMsg::Apply))
        });
    }

    // ---- Activity --------------------------------------------------------

    fn render_events(&mut self) {
        let row = |event: &LogEvent, time: String| {
            let (mood, class) = event_mood(&event.text);
            format!(
                r#"<div class="event"><span class="event-mark{class}">{}</span><span class="event-text">{}</span><span class="event-time">{}</span></div>"#,
                mascot::still(mood),
                dom::esc(&event.text),
                time
            )
        };
        let recent: String = self
            .events
            .iter()
            .rev()
            .take(RECENT_EVENTS)
            .map(|event| row(event, fmt::when(event.time)))
            .collect();
        dom::id("events-recent-empty").set_hidden(!recent.is_empty());
        dom::set_html("events-recent", recent);
        mascot::paint_stills(&dom::id("events-recent"));
        if self.page == "activity" {
            // The full list is under one heading a day.
            let mut all = String::new();
            let mut last = String::new();
            for event in self.events.iter().rev() {
                let day = fmt::day(event.time);
                if day != last {
                    all.push_str(&format!(r#"<h2 class="event-day">{day}</h2>"#));
                    last = day;
                }
                all.push_str(&row(event, fmt::clock(event.time)));
            }
            dom::id("events-empty").set_hidden(!all.is_empty());
            dom::set_html("events", all);
            mascot::paint_stills(&dom::id("events"));
        }
    }

    // ---- Toast, gate, socket ---------------------------------------------

    pub(crate) fn say(&mut self, text: &str) {
        self.toast.say(&mut self.anim, text, "Dismiss");
    }

    fn hide_toast(&mut self) {
        self.toast.hide(&mut self.anim);
    }

    fn set_online(&mut self, online: bool) {
        self.online = online;
        if online {
            self.ever_online = true;
            self.retries = 0;
        }
        dom::toggle_class(
            &dom::doc().document_element().expect("has a root"),
            "offline",
            !online,
        );
        self.settle_mood();
        if !online {
            let (headline, status) = if self.ever_online {
                ("Can't reach the router.", "Trying again. If you just applied a change, the earlier settings come back within a minute.")
            } else {
                (
                    "Can't reach the router.",
                    "Check that beacond is running. Trying again.",
                )
            };
            dom::text(&dom::id("headline"), headline);
            dom::text(&dom::id("status"), status);
        }
    }

    /// Does what a pressed control asks for.
    fn act(&mut self, action: &str, element: &Element) {
        let attr = |name: &str| element.get_attribute(name).unwrap_or_default();
        match action {
            "apply" => self.request(ClientMsg::Apply),
            "keep" => {
                self.request(ClientMsg::Keep);
                self.mascot.flash(Mood::Proud, 2.4, Mood::Idle);
            }
            "revert" => self.request(ClientMsg::Revert),
            "discard" => self.request(ClientMsg::Discard),
            "review" => self.review(),
            "show-file" => {
                let kind = serde_json::from_value(attr("data-file").into());
                if let Ok(kind) = kind {
                    self.request(ClientMsg::ShowFile {
                        kind,
                        draft: attr("data-draft") == "true",
                    });
                }
            }
            other => {
                // Each page handles its own.
                let _handled = self.act_device(other, element)
                    || self.act_firewall(other, element)
                    || self.act_settings(other, element);
            }
        }
    }

    /// A bound control changed: write its value into the draft.
    fn commit(&mut self, path: &str, kind: &str, text: &str) {
        let result = form::parse(kind, text).and_then(|value| form::set(&self.draft, path, value));
        match result {
            Ok(mut draft) => {
                if path == "wifi.band" {
                    // The other band has other channels and widths: move to
                    // its usual ones, so the change is valid as it stands.
                    let (channel, width) = match draft.wifi.band {
                        hearth_proto::net::Band::G2 => (6, 20),
                        hearth_proto::net::Band::G5 => (36, 80),
                    };
                    draft.wifi.channel = channel;
                    draft.wifi.width = width;
                }
                self.set_draft(draft)
            }
            Err(message) => {
                self.say(&message);
                self.forget_forms();
            }
        }
    }
}

/// Which face fits an event, and a class for its mark.
fn event_mood(text: &str) -> (Mood, &'static str) {
    let lower = text.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| lower.contains(word));
    if has(&["went down", "losing"]) {
        (Mood::Sad, "")
    } else if has(&["could not", "stopped", "not installed", "failed"]) {
        (Mood::Cross, "")
    } else if has(&["joined"]) {
        (Mood::Notify, "")
    } else if has(&["kept"]) {
        (Mood::Check, "")
    } else if has(&["back.", "resolved", "updated", "now points"]) {
        (Mood::Happy, "")
    } else if has(&["vpn"]) {
        (Mood::Listening, "")
    } else if has(&["nobody pressed", "earlier settings"]) {
        (Mood::Confused, "")
    } else {
        (Mood::Idle, "")
    }
}

// ---- Wiring -----------------------------------------------------------------

fn connect() {
    let socket = Socket::open(
        || with(|app| app.set_online(true)),
        |text| {
            // A message this build does not know is skipped, not fatal.
            if let Ok(msg) = serde_json::from_str::<ServerMsg>(&text) {
                with(|app| app.on_message(msg));
            }
        },
        || {
            with(|app| app.set_online(false));
            retry_later();
        },
    );
    match socket {
        Some(socket) => with(|app| app.socket = Some(socket)),
        None => retry_later(),
    }
}

/// Tries again after 1 s, then 2 s, 4 s, and every 8 s after that. It goes
/// back through the session check, in case the login is what was lost.
fn retry_later() {
    let mut delay = 1000;
    with(|app| {
        delay = 1000 << app.retries.min(3);
        app.retries += 1;
    });
    dom::after(delay, gate::boot);
}

fn palette_items() -> Vec<palette::Item> {
    let mut all: Vec<palette::Item> = [
        ("Overview", "overview"),
        ("Devices", "devices"),
        ("Firewall", "firewall"),
        ("Activity", "activity"),
    ]
    .into_iter()
    .map(|(label, hash)| (label.to_owned(), "Page", hash.to_owned()))
    .collect();
    for (id, label, _) in settings::SECTIONS {
        all.push((label.to_owned(), "Settings", format!("settings/{id}")));
    }
    with(|app| {
        for device in &app.snap.devices {
            all.push((
                device.name.clone(),
                "Device",
                format!("device/{}", device.mac),
            ));
        }
    });
    all
}

fn wire_page() {
    let doc = dom::doc();
    dom::fill_icons(&doc.document_element().expect("has a root"));
    theme::wire("beacon-theme", "th-op");
    sheet::wire();
    jobs::wire();
    palette::wire(palette_items);
    overview::wire();

    // Every control that does something says what in `data-act`; switches
    // and choices bound to a setting say which in `data-toggle` / `data-set`.
    let on_click = |e: web_sys::Event| {
        if let Some(element) = dom::hit(&e, "[data-toggle]") {
            let path = element.get_attribute("data-toggle").unwrap_or_default();
            let on = element.get_attribute("aria-checked").as_deref() == Some("true");
            // Show the new position at once; the redraw confirms it.
            dom::attr(&element, "aria-checked", if on { "false" } else { "true" });
            with(|app| app.commit_value(&path, (!on).into()));
        } else if let Some(element) = dom::hit(&e, "[data-set]") {
            let path = element.get_attribute("data-set").unwrap_or_default();
            let value = element.get_attribute("data-value").unwrap_or_default();
            with(|app| app.commit_value(&path, value.into()));
        } else if let Some(element) = dom::hit(&e, "[data-act]") {
            let action = element.get_attribute("data-act").unwrap_or_default();
            with(|app| app.act(&action, &element));
        }
    };
    dom::listen_forever(&dom::id("main"), "click", on_click);
    dom::listen_forever(&dom::id("sheet"), "click", on_click);
    dom::listen_forever(&dom::id("main"), "change", |e: web_sys::Event| {
        // A device's bedtime clocks are not settings paths: the rule may not exist yet.
        if let Some(clock) = dom::hit(&e, "[data-act-change]") {
            let which = clock.get_attribute("data-act-change").unwrap_or_default();
            let mac = clock.get_attribute("data-mac").unwrap_or_default();
            let value = js_sys::Reflect::get(&clock, &"value".into())
                .ok()
                .and_then(|value| value.as_string())
                .unwrap_or_default();
            return with(|app| app.set_bedtime(&which, &mac, &value));
        }
        let Some(element) = dom::hit(&e, "[data-path]") else {
            return;
        };
        let path = element.get_attribute("data-path").unwrap_or_default();
        let kind = element.get_attribute("data-kind").unwrap_or_default();
        // Text boxes and selects both carry `value`.
        let text = js_sys::Reflect::get(&element, &"value".into())
            .ok()
            .and_then(|value| value.as_string())
            .unwrap_or_default();
        with(|app| app.commit(&path, &kind, &text));
    });

    dom::listen_forever(&dom::id("dev-search"), "input", |e: web_sys::Event| {
        let query = e
            .target()
            .and_then(|target| target.dyn_into::<HtmlInputElement>().ok())
            .map(|input| input.value())
            .unwrap_or_default();
        with(|app| {
            app.dev_query = query.trim().to_lowercase();
            app.render_devices();
        });
    });
    dom::listen_forever(&dom::id("mascot"), "click", |_: web_sys::Event| {
        with(|app| {
            let rest = app.mood();
            app.mascot.flash(Mood::Happy, 1.6, rest);
        })
    });
    // The mascot pays attention while the pointer is over its card.
    dom::listen_forever(&dom::id("hero"), "pointerenter", |_: web_sys::Event| {
        with(|app| {
            if app.mascot.state() == Mood::Idle {
                app.mascot.set(Mood::Listening);
            }
        })
    });
    dom::listen_forever(&dom::id("hero"), "pointerleave", |_: web_sys::Event| {
        with(|app| {
            if app.mascot.state() == Mood::Listening {
                let mood = app.mood();
                app.mascot.set(mood);
            }
        })
    });

    dom::listen_forever(&dom::id("toast-btn"), "click", |_: web_sys::Event| {
        with(|app| app.hide_toast())
    });
    dom::listen_forever(&dom::id("gate-form"), "submit", |e: web_sys::Event| {
        e.prevent_default();
        gate::submit();
    });
    dom::listen_forever(&dom::id("logout"), "click", |_: web_sys::Event| {
        gate::log_out()
    });

    // Each rail item is a page, named by the address bar's hash.
    let from_hash = || {
        let hash = dom::window().location().hash().unwrap_or_default();
        let route = js_sys::decode_uri_component(hash.trim_start_matches('#'))
            .ok()
            .and_then(|s| s.as_string())
            .unwrap_or_default();
        with(|app| app.show_page(&route));
    };
    from_hash();
    dom::listen_forever(&dom::window(), "hashchange", move |_: web_sys::Event| {
        from_hash()
    });
}

impl App {
    fn commit_value(&mut self, path: &str, value: serde_json::Value) {
        // Some connection types are not valid until their details are in.
        if path == "wan.mode" && self.ask_connection(value.as_str().unwrap_or_default()) {
            return;
        }
        match form::set(&self.draft, path, value) {
            Ok(draft) => self.set_draft(draft),
            Err(message) => self.say(&message),
        }
    }
}

#[wasm_bindgen(start)]
pub fn start() {
    let app = App::new();
    APP.with(|cell| *cell.borrow_mut() = Some(app));
    wire_page();
    hearth_ui::frame::start(|dt| {
        let mut again = false;
        with(|app| again = app.frame(dt));
        again
    });
    gate::init(gate::Hooks {
        thing: "router",
        daemon: "beacond",
        enter: || {
            with(|app| app.retries = 0);
            connect();
        },
        unreachable: || {
            with(|app| app.set_online(false));
            retry_later();
        },
        appear: |form| with(|app| rise(&mut app.anim, form, 0.0)),
        nudge: || {
            with(|app| {
                app.anim.to(app.gate_nudge, 1.0);
                app.anim.to_after(app.gate_nudge, 0.0, 0.07);
            })
        },
        say: |text| with(|app| app.say(text)),
        leave: || {
            with(|app| {
                if let Some(socket) = &app.socket {
                    socket.close();
                }
            })
        },
    });
    gate::boot();
}
