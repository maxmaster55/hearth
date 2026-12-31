//! Hearth's frontend. The page skeleton and styles live in `web/`; this
//! crate connects to `hearthd` over a WebSocket and keeps the page in step
//! with it. Everything that moves is a weave spring (see `anim.rs`), so a
//! value that changes mid-animation is followed, never restarted.

mod agent;
mod app;
mod files;
mod gate;
mod home;
mod jobs;
mod offer;
mod palette;
mod parts;
mod prose;
mod settings;
mod storage;
mod store;
mod term;
mod tiles;

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};

use hearth_proto::{Caps, ClientMsg, Event as LogEvent, Job, ServerMsg, Snapshot};
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use weaver_charts::{AnimatedChart, Chart};
use web_sys::{Element, HtmlElement};

use hearth_ui::socket::Socket;
use hearth_ui::toast::Toast;
use hearth_ui::mascot::{Mascot, State};
use hearth_ui::{anim, dom, fmt, shapes, sheet};

pub(crate) use anim::rise;
use anim::{bar_spring, number_spring, Anim};
use tiles::Tile;

const NET_SAMPLES: usize = 30;
/// Events kept on the Activity page, and on the home page's short list.
/// From here on a disk is drawn as nearly full.
const DISK_TIGHT: f64 = 0.85;
const SHOWN_EVENTS: usize = 30;
const RECENT_EVENTS: usize = 4;
const PAGES: [&str; 11] = [
    "home", "agent", "apps", "app", "store", "offer", "storage", "activity", "files", "terminal", "settings",
];
/// CPU use above which the mascot looks busy.
const BUSY_CPU: f32 = 70.0;
/// How long without a connection before the page says so.
const AWAY_MS: i32 = 3000;
/// How many rows up a repeated event may be to count as "again".
const AGAIN: usize = 5;
/// Temperature from which the status line stops calling the server chill.
const HOT_C: f32 = 80.0;

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

/// Runs `f` on the UI. Does nothing if the UI is already borrowed, which
/// only happens if a handler fires from inside another one.
pub(crate) fn with(f: impl FnOnce(&mut Ui)) {
    UI.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut() {
            if let Some(ui) = guard.as_mut() {
                f(ui);
            }
        }
    });
}

pub(crate) use hearth_ui::frame::kick;

#[wasm_bindgen(start)]
pub fn start() {
    let ui = Ui::new();
    UI.with(|cell| *cell.borrow_mut() = Some(ui));
    wire_page();
    hearth_ui::frame::start(|dt| {
        let mut again = false;
        with(|ui| again = ui.frame(dt));
        again
    });
    gate::init();
    gate::boot();
}

/// How the server is doing, as the home page's story tells it.
#[derive(Clone, Copy, PartialEq)]
enum Mood {
    /// The server has not answered yet.
    Waking,
    /// It answered once and has stopped answering.
    Lost,
    /// Every app is stopped.
    Asleep,
    Happy,
    /// CPU use is above `BUSY_CPU`.
    Busy,
    /// Something is off but not urgent, such as an app that stopped with an
    /// error.
    Uneasy,
    /// An app keeps restarting.
    Looping,
    /// Something else needs attention now.
    Trouble,
}

impl Mood {
    /// The mascot's pose for this mood. A running job shows over the calm
    /// moods, never over a problem.
    fn pose(self, job: bool) -> State {
        match self {
            Mood::Waking => State::Sleepy,
            Mood::Lost => State::Sad,
            Mood::Looping => State::Dizzy,
            Mood::Trouble => State::Alert,
            _ if job => State::Gear,
            Mood::Uneasy => State::Confused,
            Mood::Asleep => State::Moon,
            Mood::Busy => State::Working,
            Mood::Happy => State::Smile,
        }
    }
}

/// The app a toast can put back, and the state to put it in.
type Undo = Option<(String, bool)>;

struct DiskRow {
    name: String,
    root: HtmlElement,
    head: HtmlElement,
    amount: HtmlElement,
    percent: HtmlElement,
    foot: HtmlElement,
    bar: u32,
}

pub(crate) struct Ui {
    pub(crate) anim: Anim,
    socket: Option<Socket>,
    pub(crate) retries: u32,
    /// True once a server has answered at least once.
    ever_online: bool,
    pub(crate) online: bool,
    /// The connection has been gone long enough to say so.
    away: bool,
    away_timer: i32,
    pub(crate) entered: bool,
    /// Which page is showing: one of `PAGES`.
    pub(crate) page: String,
    /// What the page is about: an app id, a folder, a container.
    pub(crate) arg: String,
    pub(crate) snap: Snapshot,
    pub(crate) caps: Caps,
    /// `--app-domain`, or empty: apps open at their own name under it.
    pub(crate) app_domain: String,
    pub(crate) demo: bool,
    pub(crate) notify_url: String,
    /// The second place for backups.
    pub(crate) copies: hearth_proto::BackupCopies,
    /// Why a compose file was last asked for.
    pub(crate) compose_for: Option<store::Purpose>,
    /// The list of problems on Home is unfolded.
    pub(crate) alerts_open: bool,
    /// The problems of the last snapshot, by key. `None` before the first.
    pub(crate) alerts_known: Option<HashMap<String, hearth_proto::Level>>,
    pub(crate) hist: home::History,
    pub(crate) app_page: app::Page,
    pub(crate) store: store::State,
    pub(crate) offer: offer::Page,
    pub(crate) files: files::State,
    pub(crate) storage: storage::State,
    filter: String,
    pub(crate) tiles: Vec<Tile>,
    disks: Vec<DiskRow>,
    net_history: VecDeque<f64>,
    mood: Mood,
    // Springs.
    cpu: u32,
    mem: u32,
    mem_bar: u32,
    sto: u32,
    sto_bar: u32,
    net: u32,
    temp: u32,
    mascot: Mascot,
    wave: parts::Wave,
    orb: parts::Orb,
    pub(crate) agent: agent::State,
    /// The person prefers no motion.
    still: bool,
    toast: Toast,
    gate_nudge: u32,
    // Network sparkline.
    spark: AnimatedChart,
    spark_theme: weaver_charts::Theme,
    spark_live: bool,
    // Toast.
    toast_undo: Undo,
    /// What a toast had to say while a sheet was in front of it.
    toast_held: Option<(String, Undo)>,
}

impl Ui {
    fn new() -> Ui {
        let reduced = dom::window()
            .match_media("(prefers-reduced-motion: reduce)")
            .ok()
            .flatten()
            .is_some_and(|query| query.matches());
        let mut anim = Anim::new(reduced);

        // Numbers roll to their new value instead of jumping.
        let cpu_el = dom::id("cpu-num");
        let mut dial = parts::dial(&dom::id("cpu-dial"));
        let cpu = anim.spring(0.0, "default", move |v| {
            dom::text(&cpu_el, &format!("{:.0}", v.max(0.0)));
            dial(v);
        });
        let mem = number_spring(&mut anim, "mem-num");
        let mem_bar = anim.spring(0.0, "default", parts::leds(&dom::id("mem-bar")));
        let sto = number_spring(&mut anim, "sto-num");
        let (wave, fill) = parts::Wave::new(&dom::id("sto-bar"));
        let sto_bar = anim.spring(0.0, "default", fill);
        let (net_el, net_unit) = (dom::id("net-num"), dom::id("net-unit"));
        let net = anim.spring(0.0, "default", move |megabits| {
            // Below 1 Mb/s the figure reads better in kb/s.
            let megabits = megabits.max(0.0);
            if megabits < 1.0 {
                dom::text(&net_el, &format!("{:.0}", megabits * 1000.0));
                dom::text(&net_unit, "kb/s");
            } else {
                let digits = if megabits < 10.0 { 1 } else { 0 };
                dom::text(&net_el, &format!("{megabits:.digits$}"));
                dom::text(&net_unit, "Mb/s");
            }
        });
        let temp_el = dom::id("temp-num");
        let mut gauge = parts::gauge(&dom::id("temp-bar"));
        let temp = anim.spring(0.0, "default", move |v| {
            if v > 0.5 {
                dom::text(&temp_el, &format!("{v:.0}"));
                gauge(v);
            }
        });

        let gate_form = dom::id("gate-form");
        let gate_nudge = anim.spring(0.0, "expressive", move |v| {
            dom::style(&gate_form, "translate", &format!("{:.2}px 0", v * 12.0));
        });

        let toast = Toast::new(&mut anim, || with(|ui| ui.hide_toast()));

        let spark_theme = weaver_charts::Theme {
            background: None,
            ..weaver_charts::Theme::light().with_series(["currentColor"])
        };
        let spark = AnimatedChart::new(Chart::sparkline(vec![0.0; NET_SAMPLES]).size(120.0, 32.0));

        Ui {
            anim,
            socket: None,
            retries: 0,
            ever_online: false,
            online: false,
            away: false,
            away_timer: 0,
            entered: false,
            page: "home".into(),
            arg: String::new(),
            snap: Snapshot::default(),
            caps: Caps::default(),
            app_domain: String::new(),
            demo: false,
            notify_url: String::new(),
            copies: Default::default(),
            compose_for: None,
            alerts_open: false,
            alerts_known: None,
            hist: home::History::default(),
            app_page: app::Page::default(),
            store: store::State::default(),
            offer: offer::Page::default(),
            files: files::State::default(),
            storage: storage::State::default(),
            filter: "All".into(),
            tiles: Vec::new(),
            disks: Vec::new(),
            net_history: VecDeque::new(),
            mood: Mood::Waking,
            cpu,
            mem,
            mem_bar,
            sto,
            sto_bar,
            net,
            temp,
            mascot: Mascot::mount(&dom::id("mascot"), Mood::Waking.pose(false), reduced),
            wave,
            orb: parts::Orb::mount(&dom::id("orb")),
            agent: agent::State::new(reduced),
            still: reduced,
            toast,
            gate_nudge,
            spark,
            spark_theme,
            spark_live: false,
            toast_undo: None,
            toast_held: None,
        }
    }

    /// One animation frame. Returns whether another is needed.
    fn frame(&mut self, dt: f64) -> bool {
        let moving = self.anim.tick(dt);
        if self.spark_live {
            self.spark_live = self.spark.advance(dt);
            dom::id("spark").set_inner_html(&self.spark.chart().to_svg_with(&self.spark_theme));
        }
        let charting = self.hist.live && self.draw_history(dt);
        // The mascot breathes and blinks for as long as it is on screen.
        let showing = !dom::id("shell").hidden();
        let home_showing = showing && self.page == "home";
        if home_showing {
            self.mascot.tick(dt);
            self.wave.tick(dt, self.still);
            if hearth_ui::jobs::running() {
                self.orb.tick(dt, self.still);
            }
        }
        let agent_showing = showing && self.page == "agent";
        if agent_showing {
            self.agent.tick(dt, self.still);
        }
        moving || self.spark_live || charting || home_showing || agent_showing
    }

    /// Sets an element's markup, unless it already holds exactly that.
    /// Everything interpolated into `markup` must be escaped.
    pub(crate) fn html(&mut self, id: &'static str, markup: String) {
        dom::set_html(id, markup);
    }

    /// Asks for what a page shows as it opens. Before the socket is open
    /// this sends nothing and says nothing: Hello opens the page again.
    pub(crate) fn load(&mut self, msg: ClientMsg) {
        self.send(&msg);
    }

    /// Sends a command, and says so if there is no connection to send it on.
    pub(crate) fn request(&mut self, msg: ClientMsg) {
        if !self.send(&msg) {
            self.say(
                "Not connected, so nothing changed. Try again in a moment.",
                None,
            );
        }
    }

    // ---- Server messages -------------------------------------------------

    fn on_message(&mut self, msg: ServerMsg) {
        match msg {
            ServerMsg::Hello {
                demo,
                events,
                caps,
                app_domain,
                notify_url,
                jobs,
                ..
            } => {
                self.caps = caps;
                self.app_domain = app_domain;
                self.demo = demo;
                self.notify_url = notify_url;
                dom::id("nav-files").set_hidden(!caps.files);
                dom::id("nav-terminal").set_hidden(!caps.terminal);
                dom::id("nav-agent").set_hidden(!caps.agent);
                self.adopt_jobs(jobs);
                // A reconnect starts a fresh session on the server: whatever
                // this page was following has to be asked for again.
                self.enter_page();
                // A storage change may be waiting for its Keep on any page.
                if caps.mount && self.page != "storage" {
                    self.load(ClientMsg::Storage);
                }
                dom::id("demo").set_hidden(!demo);
                dom::id("events").set_inner_html("");
                dom::id("events-recent").set_inner_html("");
                // The lists trim themselves: folded repeats leave them room
                // for more than `SHOWN_EVENTS` events.
                for event in &events {
                    self.add_event(event, false);
                }
            }
            ServerMsg::Snapshot(snap) => self.on_snapshot(snap),
            ServerMsg::Event(event) => self.add_event(&event, true),
            ServerMsg::Error { text } => {
                // An optimistic switch may have been wrong: put every tile back.
                for tile in &mut self.tiles {
                    tile.pending = None;
                }
                self.sync_tiles();
                self.compose_for = None;
                self.offer_refused();
                // The backup-copy place may have been refused: show the real one.
                self.on_copies(self.copies.clone());
                self.say(&text, None);
            }
            ServerMsg::Notice { text } => self.say(&text, None),
            ServerMsg::AppDetail(detail) => self.on_app_detail(detail),
            ServerMsg::Log { id, lines } => self.on_log(&id, lines),
            ServerMsg::Job {
                id,
                title,
                state,
                line,
                quiet,
            } => self.on_job(Job { id, title, state, lines: Vec::new(), quiet }, line),
            ServerMsg::History { range, points } => self.on_history(range, points),
            ServerMsg::Store { apps, sources } => self.on_store(apps, sources),
            ServerMsg::Offer(offer) => self.on_offer(*offer),
            ServerMsg::NoOffer { id, text } => self.on_no_offer(&id, &text),
            ServerMsg::Setup(setup) => self.on_setup(setup),
            ServerMsg::Compose { id, text, path } => self.on_compose(id, text, path),
            ServerMsg::Settings { notify_url } => self.on_settings(notify_url),
            ServerMsg::Accounts { names, samba } => self.on_accounts(names, samba),
            ServerMsg::HearthRelease(release) => self.on_hearth_release(release),
            ServerMsg::Storage(storage) => self.on_storage(storage),
            ServerMsg::Cloud { rclone, drives } => self.on_cloud(rclone, drives),
            ServerMsg::Backups { id, every, files } => self.on_backups(&id, every, files),
            ServerMsg::BackupCopies(copies) => self.on_copies(copies),
            ServerMsg::CloudAuthorize { url } => {
                let _ = dom::window().location().assign(&url);
            }
        }
    }

    fn on_snapshot(&mut self, snap: Snapshot) {
        self.snap = snap;
        let s = &self.snap;

        dom::text(
            &dom::id("host"),
            if s.host.is_empty() { "Hearth" } else { &s.host },
        );
        let uptime = dom::id("uptime");
        uptime.set_hidden(s.uptime_secs == 0);
        dom::text(&uptime, &format!("Up {}", fmt::duration(s.uptime_secs)));
        if s.cores > 0 {
            let cores = if s.cores == 1 {
                "1 core".to_owned()
            } else {
                format!("{} cores", s.cores)
            };
            dom::text(&dom::id("cpu-meta"), &cores);
        }

        self.anim.to(self.cpu, s.cpu as f64);
        dom::set_html("cores", parts::cores(&s.core_load));

        let (mem_value, mem_unit) = fmt::scaled(s.mem_used, s.mem_total);
        self.anim.to(self.mem, mem_value);
        dom::text(
            &dom::id("mem-of"),
            &format!("of {}", fmt::bytes(s.mem_total, mem_unit)),
        );
        self.anim
            .to(self.mem_bar, fmt::fraction(s.mem_used, s.mem_total));

        let used: u64 = s.disks.iter().map(|d| d.used).sum();
        let total: u64 = s.disks.iter().map(|d| d.total).sum();
        let (sto_value, sto_unit) = fmt::scaled(used, total);
        self.anim.to(self.sto, sto_value);
        dom::text(
            &dom::id("sto-of"),
            &format!("of {}", fmt::bytes(total, sto_unit)),
        );
        self.anim.to(self.sto_bar, fmt::fraction(used, total));

        let megabits = s.net_down * 8.0 / 1e6;
        self.anim.to(self.net, megabits);
        dom::text(
            &dom::id("net-up"),
            &format!("{} going up", fmt::rate(s.net_up)),
        );
        if self.net_history.len() == NET_SAMPLES {
            self.net_history.pop_front();
        }
        self.net_history.push_back(megabits);
        let mut series = vec![0.0; NET_SAMPLES - self.net_history.len()];
        series.extend(self.net_history.iter().copied());
        self.spark.set_series(0, series);
        self.spark_live = true;
        kick();

        match s.temp_c {
            Some(celsius) => {
                self.anim.to(self.temp, celsius as f64);
                dom::text(&dom::id("temp-unit"), "°C");
                dom::text(&dom::id("temp-foot"), "Hottest sensor");
                dom::id("temp-bar").set_hidden(false);
            }
            None => {
                dom::text(&dom::id("temp-num"), "–");
                dom::text(&dom::id("temp-unit"), "");
                dom::id("temp-bar").set_hidden(true);
                dom::text(&dom::id("temp-foot"), "This machine reports no sensor.");
            }
        }

        self.sync_disks();
        self.sync_filters();
        self.sync_tiles();
        self.tell_story();
        self.render_alerts();
        self.render_pinned();
        self.render_update_all();
        self.render_app();
        self.refresh_history(false);
        if !self.entered {
            self.entered = true;
            self.enter();
        }
    }

    // ---- Story: headline, status line and the mascot's mood --------------

    fn tell_story(&mut self) {
        let (mut headline, mut status, mut mood);
        if self.away {
            mood = if self.ever_online {
                Mood::Lost
            } else {
                Mood::Waking
            };
            if self.ever_online {
                headline = "Lost the server.".to_owned();
                status = "Trying to reconnect. What you see is the last known state.".to_owned();
            } else {
                headline = "Can't reach the server.".to_owned();
                status =
                    "Check that hearthd is running. Trying again every few seconds.".to_owned();
            }
        } else {
            let total = self.snap.apps.len();
            let running = self.snap.apps.iter().filter(|a| a.running()).count();
            let asleep = total - running;
            let busy = self.snap.cpu > BUSY_CPU;
            mood = if total > 0 && running == 0 {
                Mood::Asleep
            } else if busy {
                Mood::Busy
            } else {
                Mood::Happy
            };
            headline = match (total, asleep) {
                (0, _) => "No apps yet.".to_owned(),
                (_, 0) => "Everything is humming along.".to_owned(),
                (t, a) if a == t => "Shh. Everything is asleep.".to_owned(),
                (_, 1) => "All good. One app is napping.".to_owned(),
                (_, a) => format!("{a} apps are taking a nap."),
            };
            let apps = match total {
                0 => "Hearth lists the Docker containers on this machine.".to_owned(),
                _ => format!("{running} of {total} apps running."),
            };
            let feeling = match (self.snap.temp_c, mood) {
                (_, Mood::Asleep) => "Nothing to do, so the server is snoozing.".to_owned(),
                (Some(t), Mood::Busy) => format!("{t:.0} °C and working hard."),
                (Some(t), _) if t >= HOT_C => format!("Running hot at {t:.0} °C."),
                (Some(t), _) => format!("{t:.0} °C and feeling chill."),
                (None, Mood::Busy) => "Working hard.".to_owned(),
                (None, _) => "Feeling chill.".to_owned(),
            };
            status = format!("{apps} {feeling}");
            let critical: Vec<&hearth_proto::Alert> = self
                .snap
                .open_alerts()
                .filter(|a| a.level == hearth_proto::Level::Critical)
                .collect();
            if let Some(worst) = critical.first() {
                mood = if worst.key.starts_with("loop:") {
                    Mood::Looping
                } else {
                    Mood::Trouble
                };
                headline = "Something needs you.".to_owned();
                status = match critical.len() {
                    1 => worst.text.clone(),
                    2 => format!("{} And 1 more problem.", worst.text),
                    more => format!("{} And {} more problems.", worst.text, more - 1),
                };
            } else if self
                .snap
                .open_alerts()
                .any(|a| a.level == hearth_proto::Level::Warn)
            {
                mood = Mood::Uneasy;
                // Not "all good" above a list of things that are not.
                headline = match self.snap.open_alerts().count() {
                    1 => "One thing to look at.".to_owned(),
                    more => format!("{more} things to look at."),
                };
            }
        }
        dom::text(&dom::id("headline"), &headline);
        dom::text(&dom::id("status"), &status);
        self.mood = mood;
        self.settle_mascot();
    }

    // ---- Entrance --------------------------------------------------------

    /// The one orchestrated moment: when the first data arrives, the page
    /// below the hero rises in, top to bottom, 45 ms apart.
    fn enter(&mut self) {
        self.rise_page(0.045);
    }

    /// Springs in everything on the page being shown, top to bottom.
    pub(crate) fn rise_page(&mut self, stagger: f64) {
        let selector = format!(
            ".page[data-page=\"{0}\"] [data-enter], .page[data-page=\"{0}\"] .tile:not([hidden])",
            self.page
        );
        let nodes = dom::doc()
            .query_selector_all(&selector)
            .expect("valid selector");
        for i in 0..nodes.length() {
            if let Some(node) = nodes.item(i) {
                rise(&mut self.anim, node.unchecked_into(), i as f64 * stagger);
            }
        }
    }

    // ---- Pages -----------------------------------------------------------

    /// Shows the page the address bar names. The hash is a page name with
    /// an optional argument, as in `app/jellyfin`; it keeps Back, Forward
    /// and reload working.
    fn show_page(&mut self, route: &str) {
        let (name, arg) = match route.split_once('/').unwrap_or((route, "")) {
            // An app's page in the store has an address under the store's.
            ("store", id) if !id.is_empty() => ("offer", id),
            ("offer", _) => ("store", ""),
            page => page,
        };
        let allowed = match name {
            "files" => self.caps.files || !self.online,
            "terminal" => self.caps.terminal || !self.online,
            "agent" => self.caps.agent || !self.online,
            _ => PAGES.contains(&name),
        };
        let (name, arg) = if allowed { (name, arg) } else { ("home", "") };
        let changed = name != self.page || arg != self.arg;
        if !changed {
            return;
        }
        self.leave_page();
        let page_changed = name != self.page;
        // Back from an app, the store is as it was left, also when the way
        // led on to that app's own page.
        let from_app = self.page == "offer";
        let back = match name {
            "store" => self.store.scroll.take().filter(|_| from_app),
            _ => None,
        };
        if self.page == "store" && name == "offer" {
            self.store.scroll = dom::window().scroll_y().ok();
        }
        self.page = name.to_owned();
        self.arg = arg.to_owned();
        if let Ok(pages) = dom::doc().query_selector_all(".page") {
            for i in 0..pages.length() {
                if let Some(page) = pages.item(i) {
                    let page: HtmlElement = page.unchecked_into();
                    page.set_hidden(page.get_attribute("data-page").as_deref() != Some(name));
                }
            }
        }
        // An app's page belongs under Apps in the rail, or under Store.
        let section = match name {
            "app" => "apps",
            "offer" => "store",
            name => name,
        };
        if let Ok(links) = dom::doc().query_selector_all("a.nav") {
            for i in 0..links.length() {
                if let Some(link) = links.item(i) {
                    let link: Element = link.unchecked_into();
                    let on = link.get_attribute("href").as_deref() == Some(&format!("#{section}"));
                    dom::toggle_class(&link, "on", on);
                    if on {
                        dom::attr(&link, "aria-current", "page");
                    } else {
                        let _ = link.remove_attribute("aria-current");
                    }
                }
            }
        }
        self.show_away();
        self.enter_page();
        if page_changed {
            if back.is_some() || name == "offer" {
                let place = web_sys::ScrollToOptions::new();
                place.set_top(back.unwrap_or(0.0));
                place.set_behavior(web_sys::ScrollBehavior::Instant);
                dom::window().scroll_to_with_scroll_to_options(&place);
            } else {
                // Not at once: on Back, the browser goes to where the page
                // was, and this must not undo that.
                dom::window().scroll_to_with_x_and_y(0.0, 0.0);
            }
            // Before the first data there is nothing to bring in yet; the
            // entrance does it when the data arrives. Navigation is frequent,
            // so the stagger is tighter than on first load.
            if self.entered && back.is_none() {
                self.rise_page(0.025);
            }
        }
    }

    /// What a page needs from the server or the browser when it opens.
    fn enter_page(&mut self) {
        match self.page.as_str() {
            "home" => self.refresh_history(true),
            "agent" => self.open_agent(),
            "app" => self.open_app(),
            "store" => self.open_store(),
            "offer" => self.open_offer(),
            "files" => self.open_files(),
            "terminal" => self.open_terminal(),
            "settings" => self.open_settings(),
            "storage" => self.open_storage(),
            _ => {}
        }
    }

    fn leave_page(&mut self) {
        match self.page.as_str() {
            "app" => self.close_app(),
            "offer" => self.close_offer(),
            "terminal" => self.close_terminal(),
            _ => {}
        }
    }

    /// A job ended: pages that list what is installed may be out of date.
    pub(crate) fn after_job(&mut self) {
        match self.page.as_str() {
            "store" => self.open_store(),
            "offer" => self.open_offer(),
            _ => {}
        }
    }

    // ---- Storage ---------------------------------------------------------

    fn sync_disks(&mut self) {
        let same = self.disks.len() == self.snap.disks.len()
            && self
                .disks
                .iter()
                .zip(&self.snap.disks)
                .all(|(row, disk)| row.name == disk.name);
        if !same {
            for row in self.disks.drain(..) {
                self.anim.release(row.bar);
            }
            let list = dom::id("disks");
            list.set_inner_html("");
            for disk in &self.snap.disks {
                let row = dom::el("div", "disk");
                let head = dom::el("div", "disk-head");
                let label = dom::el("span", "");
                let amount = dom::el("span", "");
                let meter = dom::el("div", "meter");
                let fill = dom::el("div", "meter-fill");
                let _ = head.append_child(&label);
                let _ = head.append_child(&amount);
                let _ = meter.append_child(&fill);
                let percent = dom::el("div", "disk-full");
                let foot = dom::el("div", "disk-foot");
                let _ = row.append_child(&head);
                let _ = row.append_child(&percent);
                let _ = row.append_child(&meter);
                let _ = row.append_child(&foot);
                let _ = list.append_child(&row);
                let bar = bar_spring(&mut self.anim, fill);
                self.disks.push(DiskRow {
                    name: disk.name.clone(),
                    root: row,
                    head: label,
                    amount,
                    percent,
                    foot,
                    bar,
                });
            }
            if self.snap.disks.is_empty() {
                let note = dom::el("p", "empty");
                dom::text(&note, "No disks found.");
                let _ = list.append_child(&note);
            }
        }
        for (row, disk) in self.disks.iter().zip(&self.snap.disks) {
            let kind = if disk.kind.is_empty() {
                String::new()
            } else {
                format!(" {}", disk.kind)
            };
            dom::text(&row.head, &format!("{}{kind}", disk.mount));
            let (value, unit) = fmt::scaled(disk.used, disk.total);
            let digits = if value < 100.0 { 1 } else { 0 };
            dom::text(
                &row.amount,
                &format!("{value:.digits$} of {}", fmt::bytes(disk.total, unit)),
            );
            let full = fmt::fraction(disk.used, disk.total);
            dom::toggle_class(&row.root, "tight", full >= DISK_TIGHT);
            let failing = disk.health.as_ref().is_some_and(|h| !h.passed);
            dom::toggle_class(&row.root, "failing", failing);
            row.percent
                .set_inner_html(&format!("{:.0}<small>% full</small>", full * 100.0));
            let mut about = vec![format!(
                "{} free",
                fmt::size(disk.total.saturating_sub(disk.used))
            )];
            if let Some(health) = &disk.health {
                if health.passed {
                    about.push("healthy".to_owned());
                }
                if let Some(celsius) = health.temp_c {
                    about.push(format!("{celsius:.0} °C"));
                }
            }
            let about = about.join(" · ");
            if failing {
                row.foot.set_inner_html(&format!(
                    r#"<span class="badge bad">Failing</span> {}"#,
                    dom::esc(&about)
                ));
            } else {
                dom::text(&row.foot, &about);
            }
            self.anim.to(row.bar, full);
        }
    }

    // ---- Apps ------------------------------------------------------------

    /// One filter chip per category that has apps, plus "All".
    fn sync_filters(&mut self) {
        let mut names = vec!["All".to_owned()];
        for app in &self.snap.apps {
            if !names.contains(&app.category) {
                names.push(app.category.clone());
            }
        }
        names[1..].sort();
        if !names.contains(&self.filter) {
            self.filter = "All".into();
        }
        let bar = dom::id("filters");
        let current: Vec<String> = (0..bar.children().length())
            .filter_map(|i| bar.children().item(i).and_then(|c| c.text_content()))
            .collect();
        if current != names {
            bar.set_inner_html("");
            // A single category needs no filter.
            if names.len() > 2 {
                for name in &names {
                    let chip = dom::el("button", "filter");
                    dom::text(&chip, name);
                    let _ = bar.append_child(&chip);
                }
            }
        }
        for i in 0..bar.children().length() {
            if let Some(chip) = bar.children().item(i) {
                let on = chip.text_content().as_deref() == Some(self.filter.as_str());
                dom::attr(&chip, "aria-pressed", if on { "true" } else { "false" });
            }
        }
    }

    fn set_filter(&mut self, name: String) {
        if name == self.filter {
            return;
        }
        self.filter = name;
        self.sync_filters();
        self.sync_tiles();
        // The tiles that remain rise in again, so the change reads as a new set.
        let mut shown = 0;
        for tile in &self.tiles {
            if !tile.root.hidden() {
                rise(&mut self.anim, tile.root.clone(), shown as f64 * 0.035);
                shown += 1;
            }
        }
    }

    fn sync_tiles(&mut self) {
        let grid = dom::id("grid");
        let apps = self.snap.apps.clone();
        // Drop tiles whose app is gone.
        let mut kept = Vec::new();
        for tile in self.tiles.drain(..) {
            if apps.iter().any(|a| a.id == tile.id) {
                kept.push(tile);
            } else {
                tile.remove(&mut self.anim);
            }
        }
        self.tiles = kept;
        let mut changed = false;
        for app in &apps {
            if !self.tiles.iter().any(|t| t.id == app.id) {
                let tile = Tile::new(&mut self.anim, app);
                // Tiles that arrive after the entrance get their own.
                if self.entered {
                    rise(&mut self.anim, tile.root.clone(), 0.0);
                }
                self.tiles.push(tile);
                changed = true;
            }
        }
        if changed {
            // Appending an attached node moves it, which puts the grid in order.
            self.tiles
                .sort_by_key(|t| apps.iter().position(|a| a.id == t.id));
            for tile in &self.tiles {
                let _ = grid.append_child(&tile.root);
            }
        }
        let now = js_sys::Date::now();
        let mut shown = 0;
        for tile in &mut self.tiles {
            let Some(app) = apps.iter().find(|a| a.id == tile.id) else {
                continue;
            };
            tile.update(&mut self.anim, app, &self.app_domain, now);
            let visible = self.filter == "All" || app.category == self.filter;
            tile.root.set_hidden(!visible);
            shown += visible as usize;
        }
        let on = apps.iter().filter(|a| a.running()).count();
        let mut count = vec![format!("{on} running")];
        if on < apps.len() {
            count.push(format!("{} stopped", apps.len() - on));
        }
        let updates = apps.iter().filter(|a| a.update).count();
        if updates > 0 {
            count.push(fmt::plural(updates, "update"));
        }
        let line = dom::id("apps-count");
        line.set_hidden(apps.is_empty());
        dom::text(&line, &count.join(" · "));
        let empty = dom::id("apps-empty");
        empty.set_hidden(shown > 0);
        if shown == 0 {
            dom::text(
                &empty,
                if apps.is_empty() {
                    "No apps found. Hearth shows the Docker containers on this machine, running or stopped."
                } else {
                    "No apps in this category."
                },
            );
        }
    }

    /// The person flipped a switch: show it at once, then ask the server.
    pub(crate) fn toggle(&mut self, id: &str) {
        let Some(tile) = self.tiles.iter_mut().find(|t| t.id == id) else {
            return;
        };
        let want = !tile.running;
        let name = tile.name.clone();
        if !self.send(&ClientMsg::SetApp {
            id: id.to_owned(),
            running: want,
        }) {
            self.say(
                "Not connected, so nothing changed. Try again in a moment.",
                None,
            );
            return;
        }
        if let Some(tile) = self.tiles.iter_mut().find(|t| t.id == id) {
            tile.set_running(&mut self.anim, want);
            // Believe the switch until the server agrees, or for 8 seconds.
            tile.pending = Some((want, js_sys::Date::now() + 8000.0));
        }
        self.render_app();
        let verb = if want { "started" } else { "stopped" };
        self.say(&format!("{name} {verb}"), Some((id.to_owned(), !want)));
    }

    pub(crate) fn send(&self, msg: &ClientMsg) -> bool {
        let text = serde_json::to_string(msg).expect("protocol messages serialise");
        self.socket
            .as_ref()
            .is_some_and(|socket| socket.send(&text))
    }

    // ---- Activity --------------------------------------------------------

    fn add_event(&mut self, event: &LogEvent, animate: bool) {
        // The full list on the Activity page, and the short one on the home page.
        self.add_event_to("events", SHOWN_EVENTS, event, animate);
        self.add_event_to("events-recent", RECENT_EVENTS, event, animate);
    }

    /// Puts an event at the top of a list. One that repeats a row of the same
    /// day, a few rows up at most, moves that row to the top and counts it.
    fn add_event_to(&mut self, list_id: &str, keep: usize, event: &LogEvent, animate: bool) {
        let list = dom::id(list_id);
        let by_day = list_id == "events";
        let day = fmt::day(event.time);
        let again = latest_events(&list)
            .into_iter()
            .find(|row| row.get_attribute("data-day").as_deref() == Some(&day)
                && dom::within(row, ".event-what").text_content().as_deref() == Some(&event.text));
        let fresh = again.is_none();
        let row = again.unwrap_or_else(|| event_row(event, &day));
        let times = row.get_attribute("data-times").and_then(|n| n.parse().ok()).unwrap_or(0) + 1;
        dom::attr(&row, "data-times", &times.to_string());
        let count = dom::within(&row, ".event-times");
        count.set_hidden(times < 2);
        if times > 1 {
            dom::text(&count, &format!("{times} times"));
        }
        dom::text(
            &dom::within(&row, ".event-time"),
            &if by_day {
                fmt::clock(event.time)
            } else {
                fmt::when(event.time)
            },
        );
        row.remove();
        // Newest first.
        let mut before = list.first_child();
        if by_day {
            // The full list is under one heading a day.
            let heading = list.first_element_child();
            if heading.as_ref().and_then(|h| h.text_content()).as_deref() != Some(&day) {
                let heading = dom::el("h2", "event-day");
                dom::text(&heading, &day);
                let _ = list.insert_before(&heading, before.as_ref());
            }
            before = list.first_child().and_then(|h| h.next_sibling());
        }
        let _ = list.insert_before(&row, before.as_ref());
        let rows = |list: &HtmlElement| {
            list.query_selector_all(".event")
                .map_or(0, |found| found.length() as usize)
        };
        while rows(&list) > keep {
            let Some(last) = list.last_element_child() else {
                break;
            };
            last.remove();
        }
        // A day whose last row went takes its heading along.
        if let Some(last) = list.last_element_child() {
            if last.class_list().contains("event-day") {
                last.remove();
            }
        }
        dom::id(&format!("{list_id}-empty")).set_hidden(true);
        if animate && self.entered && fresh {
            rise(&mut self.anim, row, 0.0);
        }
    }

    // ---- Toast -----------------------------------------------------------

    /// Shows a message. With `undo`, the button sends that app back to the
    /// given state; without, it just dismisses.
    pub(crate) fn say(&mut self, text: &str, undo: Undo) {
        // Behind a sheet it could be neither read nor pressed.
        if sheet::is_open() {
            self.toast_held = Some((text.to_owned(), undo));
            return;
        }
        let button = if undo.is_some() { "Undo" } else { "Dismiss" };
        self.toast_undo = undo;
        self.toast.say(&mut self.anim, text, button);
    }

    /// The sheet has closed: says what was held back meanwhile.
    fn say_held(&mut self) {
        if let Some((text, undo)) = self.toast_held.take() {
            self.say(&text, undo);
        }
    }

    fn hide_toast(&mut self) {
        self.toast_undo = None;
        self.toast.hide(&mut self.anim);
    }

    fn toast_button(&mut self) {
        match self.toast_undo.take() {
            Some((id, running)) => {
                let still_right = self
                    .tiles
                    .iter()
                    .any(|t| t.id == id && t.running != running);
                self.hide_toast();
                if still_right {
                    self.toggle(&id);
                }
            }
            None => self.hide_toast(),
        }
    }

    // ---- Mascot ----------------------------------------------------------

    /// What the mascot shows when nothing is passing.
    fn resting_pose(&self) -> State {
        self.mood.pose(hearth_ui::jobs::running())
    }

    /// Settles the mascot into its resting pose, once anything it is
    /// showing for a moment has passed.
    pub(crate) fn settle_mascot(&mut self) {
        let pose = self.resting_pose();
        self.mascot.rest(pose);
        dom::id("orb").set_hidden(!hearth_ui::jobs::running());
    }

    /// A poke: a moment of delight, then back to how things are.
    fn poke(&mut self) {
        let rest = self.resting_pose();
        self.mascot.flash(State::Happy, 1.6, rest);
    }

    // ---- Connection ------------------------------------------------------

    /// A refused password: the card flinches sideways and springs back.
    pub(crate) fn nudge_gate(&mut self) {
        self.anim.to(self.gate_nudge, 1.0);
        self.anim.to_after(self.gate_nudge, 0.0, 0.07);
    }

    pub(crate) fn close_socket(&mut self) {
        if let Some(socket) = &self.socket {
            socket.close();
        }
    }

    pub(crate) fn set_online(&mut self, online: bool) {
        self.online = online;
        if online {
            dom::window().clear_timeout_with_handle(self.away_timer);
            self.away_timer = 0;
            self.ever_online = true;
            self.retries = 0;
            self.set_away(false);
        } else if !self.away && self.away_timer == 0 {
            // Most losses are over in a second, as when a phone wakes up. This
            // runs again for each retry that fails, so the first one counts.
            self.away_timer = dom::after(AWAY_MS, || with(|ui| ui.set_away(true)));
        }
    }

    fn set_away(&mut self, away: bool) {
        self.away = away;
        dom::toggle_class(
            &dom::doc().document_element().expect("has a root"),
            "offline",
            away,
        );
        self.show_away();
        if away {
            self.tell_story();
        }
    }

    /// Says on the pages without a headline that their figures are old.
    fn show_away(&self) {
        dom::id("offline").set_hidden(!(self.away && self.ever_online && self.page != "home"));
    }
}

// ---- Shared pieces -------------------------------------------------------

/// The newest rows of a list of events, where a repeat is looked for.
fn latest_events(list: &HtmlElement) -> Vec<HtmlElement> {
    let Ok(rows) = list.query_selector_all(".event") else {
        return Vec::new();
    };
    (0..rows.length().min(AGAIN as u32))
        .filter_map(|i| rows.item(i))
        .map(|row| row.unchecked_into())
        .collect()
}

/// A row for an event, without its time and count.
fn event_row(event: &LogEvent, day: &str) -> HtmlElement {
    let row = dom::el("div", "event");
    dom::attr(&row, "data-day", day);
    let mark = match event.app.as_deref() {
        Some(app) => dom::esc(&tiles::initials(app)),
        // About the server itself, not one app.
        None => dom::icon("server"),
    };
    row.set_inner_html(&format!(
        r#"<span class="event-mark" aria-hidden="true">{mark}</span><span class="event-text"><span class="event-what">{}</span> <span class="event-times badge" hidden></span></span><span class="event-time"></span>"#,
        dom::esc(&event.text),
    ));
    row
}

// ---- Page wiring ----------------------------------------------------------

fn wire_page() {
    let doc = dom::doc();
    let window = dom::window();

    // Icons come from weaver-icons, by name.
    dom::fill_icons(&doc.document_element().expect("has a root"));
    sheet::wire(|| with(|ui| ui.say_held()));
    jobs::wire();
    home::wire();
    agent::wire();
    app::wire();
    store::wire();
    offer::wire();
    files::wire();
    term::wire();
    settings::wire();
    storage::wire();
    palette::wire();

    dom::listen_forever(&dom::id("gate-form"), "submit", |e: web_sys::Event| {
        e.prevent_default();
        gate::submit();
    });
    dom::listen_forever(&dom::id("logout"), "click", |_: web_sys::Event| {
        // While there is still a login to stop the agent with.
        with(|ui| ui.new_chat());
        gate::log_out()
    });
    dom::listen_forever(&dom::id("mascot"), "click", |_: web_sys::Event| {
        with(|ui| ui.poke())
    });
    dom::listen_forever(&dom::id("toast-btn"), "click", |_: web_sys::Event| {
        with(|ui| ui.toast_button())
    });

    // One listener for every switch and every filter chip.
    dom::listen_forever(&dom::id("grid"), "click", |e: web_sys::Event| {
        let Some(target) = e.target().and_then(|t| t.dyn_into::<Element>().ok()) else {
            return;
        };
        if target.closest(".switch").ok().flatten().is_none() {
            return;
        }
        let Some(tile) = target.closest(".tile").ok().flatten() else {
            return;
        };
        if let Some(id) = tile.get_attribute("data-id") {
            with(|ui| ui.toggle(&id));
        }
    });
    dom::listen_forever(&dom::id("filters"), "click", |e: web_sys::Event| {
        let Some(target) = e.target().and_then(|t| t.dyn_into::<Element>().ok()) else {
            return;
        };
        if let Some(chip) = target.closest(".filter").ok().flatten() {
            let name = chip.text_content().unwrap_or_default();
            with(|ui| ui.set_filter(name));
        }
    });

    hearth_ui::theme::wire("hearth-theme", "th-op", || {
        with(|ui| ui.repaint_history())
    });

    // Point the Beacon rail button at the sibling beacon.<domain> host when
    // Hearth is reached by hostname, keeping the default href otherwise.
    if let Some(link) = dom::doc().get_element_by_id("nav-beacon") {
        let loc = window.location();
        if let (Ok(proto), Ok(host)) = (loc.protocol(), loc.hostname()) {
            for prefix in ["hearth.", "casa.", "apps."] {
                if let Some(rest) = host.strip_prefix(prefix) {
                    let port = loc.port().unwrap_or_default();
                    let suffix = if port.is_empty() {
                        String::new()
                    } else {
                        format!(":{port}")
                    };
                    dom::attr(&link, "href", &format!("{proto}//beacon.{rest}{suffix}"));
                    break;
                }
            }
        }
    }

    // Each rail item is a page, named by the address bar's hash.
    let from_hash = || {
        let hash = dom::window().location().hash().unwrap_or_default();
        let route = js_sys::decode_uri_component(hash.trim_start_matches('#'))
            .ok()
            .and_then(|text| text.as_string())
            .unwrap_or_default();
        let route = if route.is_empty() {
            "home".to_owned()
        } else {
            route
        };
        with(|ui| ui.show_page(&route));
    };
    from_hash();
    dom::listen_forever(&window, "hashchange", move |_: web_sys::Event| from_hash());

    if let Ok(Some(query)) = window.match_media("(prefers-reduced-motion: reduce)") {
        let watched = query.clone();
        dom::listen_forever(&query, "change", move |_: web_sys::Event| {
            let reduced = watched.matches();
            with(|ui| {
                ui.anim.set_reduced(reduced);
                ui.mascot.set_still(reduced);
                ui.agent.set_still(reduced);
                ui.still = reduced;
            });
        });
    }
}

pub(crate) fn connect() {
    let socket = Socket::open(
        || with(|ui| ui.set_online(true)),
        |text| {
            // A message this build does not know is skipped, not fatal.
            if let Ok(msg) = serde_json::from_str::<ServerMsg>(&text) {
                with(|ui| ui.on_message(msg));
            }
        },
        || {
            with(|ui| ui.set_online(false));
            retry_later();
        },
    );
    match socket {
        Some(socket) => with(|ui| ui.socket = Some(socket)),
        None => retry_later(),
    }
}

/// Tries again after 1 s, then 2 s, 4 s, and every 8 s after that. It goes
/// back through the session check, in case the login is what was lost.
pub(crate) fn retry_later() {
    let mut delay = 1000;
    with(|ui| {
        delay = 1000 << ui.retries.min(3);
        ui.retries += 1;
    });
    dom::after(delay, gate::boot);
}
