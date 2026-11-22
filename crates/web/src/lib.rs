//! Hearth's frontend. The page skeleton and styles live in `web/`; this
//! crate connects to `hearthd` over a WebSocket and keeps the page in step
//! with it. Everything that moves is a weave spring (see `anim.rs`), so a
//! value that changes mid-animation is followed, never restarted.

mod app;
mod files;
mod gate;
mod home;
mod jobs;
mod palette;
mod settings;
mod storage;
mod store;
mod term;
mod tiles;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use hearth_proto::{Caps, ClientMsg, Event as LogEvent, ServerMsg, Snapshot};
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use weaver_charts::{AnimatedChart, Chart};
use web_sys::{Element, HtmlElement, PointerEvent};

use hearth_ui::socket::Socket;
use hearth_ui::toast::Toast;
use hearth_ui::{anim, dom, fmt, shapes, sheet};

pub(crate) use anim::rise;
use anim::{bar_spring, number_spring, Anim};
use shapes::Morph;
use tiles::Tile;

const EQ_BARS: usize = 14;
const NET_SAMPLES: usize = 30;
/// Events kept on the Activity page, and on the home page's short list.
const SHOWN_EVENTS: usize = 30;
const RECENT_EVENTS: usize = 4;
const PAGES: [&str; 9] = [
    "home", "apps", "app", "store", "storage", "activity", "files", "terminal", "settings",
];
/// CPU use above which the mascot looks busy.
const BUSY_CPU: f32 = 70.0;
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

#[derive(Clone, Copy, PartialEq)]
enum Mood {
    Asleep,
    Happy,
    Busy,
}

struct DiskRow {
    name: String,
    head: HtmlElement,
    amount: HtmlElement,
    bar: u32,
}

pub(crate) struct Ui {
    pub(crate) anim: Anim,
    socket: Option<Socket>,
    pub(crate) retries: u32,
    /// True once a server has answered at least once.
    ever_online: bool,
    pub(crate) online: bool,
    pub(crate) entered: bool,
    /// Which page is showing: one of `PAGES`.
    pub(crate) page: String,
    /// What the page is about: an app id, a folder, a container.
    pub(crate) arg: String,
    pub(crate) snap: Snapshot,
    pub(crate) caps: Caps,
    pub(crate) demo: bool,
    pub(crate) notify_url: String,
    /// Why a compose file was last asked for.
    pub(crate) compose_for: Option<store::Purpose>,
    pub(crate) hist: home::History,
    pub(crate) app_page: app::Page,
    pub(crate) store: store::State,
    pub(crate) files: files::State,
    pub(crate) storage: storage::State,
    filter: String,
    pub(crate) tiles: Vec<Tile>,
    disks: Vec<DiskRow>,
    cpu_history: VecDeque<f64>,
    net_history: VecDeque<f64>,
    mood: Mood,
    // Springs.
    cpu: u32,
    eq: Vec<u32>,
    mem: u32,
    mem_bar: u32,
    sto: u32,
    sto_bar: u32,
    net: u32,
    temp: u32,
    eye: u32,
    mouth_x: u32,
    mouth_y: u32,
    pupil_x: u32,
    pupil_y: u32,
    boop: u32,
    boop_side: Rc<Cell<f64>>,
    shape: u32,
    toast: Toast,
    gate_nudge: u32,
    // Network sparkline.
    spark: AnimatedChart,
    spark_theme: weaver_charts::Theme,
    spark_live: bool,
    // Toast.
    toast_undo: Option<(String, bool)>,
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
        let cpu = anim.spring(0.0, "default", move |v| {
            dom::text(&cpu_el, &format!("{:.0}", v.max(0.0)))
        });
        let eq_box = dom::id("eq");
        let eq = (0..EQ_BARS)
            .map(|_| {
                let bar = dom::el("span", "");
                let _ = eq_box.append_child(&bar);
                anim.spring(0.04, "expressive", move |v| {
                    dom::style(
                        &bar,
                        "transform",
                        &format!("scaleY({:.3})", v.clamp(0.02, 1.2)),
                    )
                })
            })
            .collect();
        let mem = number_spring(&mut anim, "mem-num");
        let mem_bar = bar_spring(&mut anim, dom::id("mem-bar"));
        let sto = number_spring(&mut anim, "sto-num");
        let sto_bar = bar_spring(&mut anim, dom::id("sto-bar"));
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
        let temp = anim.spring(0.0, "default", move |v| {
            if v > 0.5 {
                dom::text(&temp_el, &format!("{v:.0}"));
            }
        });

        // The mascot. Eyes and mouth are springs so a mood change is a
        // movement, and the pupils lag the pointer a little.
        let mascot = dom::id("mascot");
        let eyes = dom::doc()
            .query_selector_all(".eye")
            .expect("valid selector");
        let eye = anim.spring(0.17, "expressive", move |v| {
            for i in 0..eyes.length() {
                if let Some(node) = eyes.item(i) {
                    dom::style(
                        node.unchecked_ref(),
                        "transform",
                        &format!("scaleY({:.3})", v.max(0.05)),
                    );
                }
            }
        });
        let mouth = dom::id("mouth");
        let mouth_scale = Rc::new((Cell::new(0.35f64), Cell::new(0.7f64)));
        let paint_mouth = {
            let scale = mouth_scale.clone();
            move || {
                let (x, y) = (scale.0.get(), scale.1.get());
                dom::style(
                    &mouth,
                    "transform",
                    &format!("scale({:.3},{:.3})", x.max(0.05), y.max(0.05)),
                );
            }
        };
        let mouth_x = {
            let (scale, paint) = (mouth_scale.clone(), paint_mouth.clone());
            anim.spring(0.35, "expressive", move |v| {
                scale.0.set(v);
                paint();
            })
        };
        let mouth_y = {
            let (scale, paint) = (mouth_scale, paint_mouth);
            anim.spring(0.7, "expressive", move |v| {
                scale.1.set(v);
                paint();
            })
        };
        let pupils = dom::doc()
            .query_selector_all(".pupil")
            .expect("valid selector");
        let gaze = Rc::new((Cell::new(0.0f64), Cell::new(0.0f64)));
        let paint_gaze = {
            let gaze = gaze.clone();
            move || {
                let value = format!("translate({:.2}px,{:.2}px)", gaze.0.get(), gaze.1.get());
                for i in 0..pupils.length() {
                    if let Some(node) = pupils.item(i) {
                        dom::style(node.unchecked_ref(), "transform", &value);
                    }
                }
            }
        };
        let pupil_x = {
            let (gaze, paint) = (gaze.clone(), paint_gaze.clone());
            anim.spring(0.0, "fast", move |v| {
                gaze.0.set(v);
                paint();
            })
        };
        let pupil_y = {
            let (gaze, paint) = (gaze, paint_gaze);
            anim.spring(0.0, "fast", move |v| {
                gaze.1.set(v);
                paint();
            })
        };
        let boop_side = Rc::new(Cell::new(1.0f64));
        let boop = {
            let side = boop_side.clone();
            anim.spring(0.0, "expressive", move |v| {
                let value = format!(
                    "translateY({:.2}px) rotate({:.2}deg) scale({:.3})",
                    -34.0 * v,
                    14.0 * v * side.get(),
                    1.0 + 0.1 * v
                );
                dom::style(&mascot, "transform", &value);
            })
        };
        // One spring walks asleep (0) to happy (1) to busy (2); the outline
        // morphs through the shapes in between.
        let outline = dom::id("mascot-shape");
        let morphs = [
            Morph::new(&shapes::squircle(), &shapes::scallop(8.0, 0.13)),
            Morph::new(&shapes::scallop(8.0, 0.13), &shapes::scallop(12.0, 0.2)),
        ];
        let shape = anim.spring(0.0, "expressive", move |v| {
            let points = if v <= 1.0 {
                morphs[0].points(v)
            } else {
                morphs[1].points(v - 1.0)
            };
            dom::attr(&outline, "points", &points);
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
            entered: false,
            page: "home".into(),
            arg: String::new(),
            snap: Snapshot::default(),
            caps: Caps::default(),
            demo: false,
            notify_url: String::new(),
            compose_for: None,
            hist: home::History::default(),
            app_page: app::Page::default(),
            store: store::State::default(),
            files: files::State::default(),
            storage: storage::State::default(),
            filter: "All".into(),
            tiles: Vec::new(),
            disks: Vec::new(),
            cpu_history: VecDeque::new(),
            net_history: VecDeque::new(),
            mood: Mood::Asleep,
            cpu,
            eq,
            mem,
            mem_bar,
            sto,
            sto_bar,
            net,
            temp,
            eye,
            mouth_x,
            mouth_y,
            pupil_x,
            pupil_y,
            boop,
            boop_side,
            shape,
            toast,
            gate_nudge,
            spark,
            spark_theme,
            spark_live: false,
            toast_undo: None,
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
        moving || self.spark_live || charting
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
                notify_url,
                jobs,
                ..
            } => {
                self.caps = caps;
                self.demo = demo;
                self.notify_url = notify_url;
                dom::id("nav-files").set_hidden(!caps.files);
                dom::id("nav-terminal").set_hidden(!caps.terminal);
                self.adopt_jobs(jobs);
                // A reconnect starts a fresh session on the server: whatever
                // this page was following has to be asked for again.
                self.enter_page();
                dom::id("demo").set_hidden(!demo);
                dom::id("events").set_inner_html("");
                dom::id("events-recent").set_inner_html("");
                let skip = events.len().saturating_sub(SHOWN_EVENTS);
                for event in events.iter().skip(skip) {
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
            } => self.on_job(id, title, state, line),
            ServerMsg::History { range, points } => self.on_history(range, points),
            ServerMsg::Store { apps, sources } => self.on_store(apps, sources),
            ServerMsg::Compose { id, text, path } => self.on_compose(id, text, path),
            ServerMsg::Settings { notify_url } => self.on_settings(notify_url),
            ServerMsg::Accounts { names, samba } => self.on_accounts(names, samba),
            ServerMsg::HearthRelease(release) => self.on_hearth_release(release),
            ServerMsg::Storage(storage) => self.on_storage(storage),
            ServerMsg::Cloud { rclone, drives } => self.on_cloud(rclone, drives),
            ServerMsg::Backups { id, every, files } => self.on_backups(&id, every, files),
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
        if self.cpu_history.len() == EQ_BARS {
            self.cpu_history.pop_front();
        }
        self.cpu_history.push_back(s.cpu as f64);
        // Newest reading on the right; bars not yet filled stay flat. The
        // bars show the shape of recent load, so they scale to its peak (the
        // big number carries the absolute value). The 20% floor keeps an idle
        // machine from looking busy.
        let peak = self.cpu_history.iter().copied().fold(20.0, f64::max);
        let empty = EQ_BARS - self.cpu_history.len();
        for (i, id) in self.eq.iter().enumerate() {
            let value = if i < empty {
                0.0
            } else {
                self.cpu_history[i - empty]
            };
            self.anim
                .to(*id, 0.04 + (value / peak).clamp(0.0, 1.0) * 0.96);
        }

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
            }
            None => {
                dom::text(&dom::id("temp-num"), "–");
                dom::text(&dom::id("temp-unit"), "");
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
        if !self.online {
            mood = Mood::Asleep;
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
                .alerts
                .iter()
                .filter(|a| a.level == hearth_proto::Level::Critical)
                .collect();
            if let Some(worst) = critical.first() {
                mood = Mood::Busy;
                headline = "Something needs you.".to_owned();
                status = match critical.len() {
                    1 => worst.text.clone(),
                    more => format!(
                        "{} And {} more below.",
                        worst.text,
                        fmt::plural(more - 1, "problem")
                    ),
                };
            }
        }
        dom::text(&dom::id("headline"), &headline);
        dom::text(&dom::id("status"), &status);
        self.set_mood(mood);
    }

    fn set_mood(&mut self, mood: Mood) {
        if mood == self.mood {
            return;
        }
        self.mood = mood;
        // (eye openness, mouth width, mouth height, outline, mouth corners)
        let (eye, mx, my, shape, radius) = match mood {
            Mood::Asleep => (0.17, 0.35, 0.7, 0.0, "50%"),
            Mood::Happy => (1.0, 1.0, 1.0, 1.0, "6px 6px 40px 40px"),
            Mood::Busy => (0.6, 0.55, 0.35, 2.0, "7px"),
        };
        self.anim.to(self.eye, eye);
        self.anim.to(self.mouth_x, mx);
        self.anim.to(self.mouth_y, my);
        self.anim.to(self.shape, shape);
        dom::style(&dom::id("mouth"), "border-radius", radius);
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
        let (name, arg) = route.split_once('/').unwrap_or((route, ""));
        let allowed = match name {
            "files" => self.caps.files || !self.online,
            "terminal" => self.caps.terminal || !self.online,
            _ => PAGES.contains(&name),
        };
        let (name, arg) = if allowed { (name, arg) } else { ("home", "") };
        let changed = name != self.page || arg != self.arg;
        if !changed {
            return;
        }
        self.leave_page();
        let page_changed = name != self.page;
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
        // An app's page belongs under Apps in the rail.
        let section = if name == "app" { "apps" } else { name };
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
        self.enter_page();
        if page_changed {
            dom::window().scroll_to_with_x_and_y(0.0, 0.0);
            // Before the first data there is nothing to bring in yet; the
            // entrance does it when the data arrives. Navigation is frequent,
            // so the stagger is tighter than on first load.
            if self.entered {
                self.rise_page(0.025);
            }
        }
    }

    /// What a page needs from the server or the browser when it opens.
    fn enter_page(&mut self) {
        match self.page.as_str() {
            "home" => self.refresh_history(true),
            "app" => self.open_app(),
            "store" => self.open_store(),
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
            "terminal" => self.close_terminal(),
            _ => {}
        }
    }

    /// A job ended: pages that list what is installed may be out of date.
    pub(crate) fn after_job(&mut self) {
        if self.page == "store" {
            self.open_store();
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
                let _ = row.append_child(&head);
                let _ = row.append_child(&meter);
                let _ = list.append_child(&row);
                let bar = bar_spring(&mut self.anim, fill);
                self.disks.push(DiskRow {
                    name: disk.name.clone(),
                    head: label,
                    amount,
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
            self.anim.to(row.bar, fmt::fraction(disk.used, disk.total));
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
        for (index, app) in apps.iter().enumerate() {
            if !self.tiles.iter().any(|t| t.id == app.id) {
                let tile = Tile::new(&mut self.anim, app, index);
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
            tile.update(&mut self.anim, app, now);
            let visible = self.filter == "All" || app.category == self.filter;
            tile.root.set_hidden(!visible);
            shown += visible as usize;
        }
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

    fn add_event_to(&mut self, list_id: &str, keep: usize, event: &LogEvent, animate: bool) {
        let list = dom::id(list_id);
        let row = dom::el("div", "event");
        let mark = dom::el("span", "event-mark");
        dom::attr(&mark, "aria-hidden", "true");
        dom::text(
            &mark,
            &event
                .app
                .as_deref()
                .map(tiles::initials)
                .unwrap_or_else(|| "·".into()),
        );
        let text = dom::el("span", "event-text");
        dom::text(&text, &event.text);
        let time = dom::el("span", "event-time");
        dom::text(&time, &fmt::clock(event.time));
        let _ = row.append_child(&mark);
        let _ = row.append_child(&text);
        let _ = row.append_child(&time);
        // Newest first.
        let _ = list.insert_before(&row, list.first_child().as_ref());
        while list.children().length() as usize > keep {
            if let Some(last) = list.last_child() {
                let _ = list.remove_child(&last);
            }
        }
        dom::id(&format!("{list_id}-empty")).set_hidden(true);
        if animate && self.entered {
            rise(&mut self.anim, row, 0.0);
        }
    }

    // ---- Toast -----------------------------------------------------------

    /// Shows a message. With `undo`, the button sends that app back to the
    /// given state; without, it just dismisses.
    pub(crate) fn say(&mut self, text: &str, undo: Option<(String, bool)>) {
        let button = if undo.is_some() { "Undo" } else { "Dismiss" };
        self.toast_undo = undo;
        self.toast.say(&mut self.anim, text, button);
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

    fn look_at(&mut self, x: f64, y: f64) {
        let rect = dom::id("mascot").get_bounding_client_rect();
        let dx = x - (rect.left() + rect.width() / 2.0);
        let dy = y - (rect.top() + rect.height() / 2.0);
        let distance = dx.hypot(dy).max(1.0);
        let reach = (distance / 140.0).min(1.0) * 7.0;
        self.anim.to(self.pupil_x, dx / distance * reach);
        self.anim.to(self.pupil_y, dy / distance * reach);
    }

    fn poke(&mut self) {
        // Up, then back down before it has settled: the spring keeps its
        // momentum through the turn, which is what makes it a hop.
        self.boop_side.set(-self.boop_side.get());
        self.anim.to(self.boop, 1.0);
        self.anim.to_after(self.boop, 0.0, 0.13);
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
            self.ever_online = true;
            self.retries = 0;
        }
        dom::toggle_class(
            &dom::doc().document_element().expect("has a root"),
            "offline",
            !online,
        );
        if !online {
            self.tell_story();
        }
    }
}

// ---- Shared pieces -------------------------------------------------------

// ---- Page wiring ----------------------------------------------------------

fn wire_page() {
    let doc = dom::doc();
    let window = dom::window();

    // Icons come from weaver-icons, by name.
    dom::fill_icons(&doc.document_element().expect("has a root"));
    sheet::wire();
    jobs::wire();
    home::wire();
    app::wire();
    store::wire();
    files::wire();
    term::wire();
    settings::wire();
    storage::wire();
    palette::wire();

    dom::listen_forever(&window, "pointermove", |e: PointerEvent| {
        with(|ui| ui.look_at(e.client_x() as f64, e.client_y() as f64))
    });
    dom::listen_forever(&dom::id("gate-form"), "submit", |e: web_sys::Event| {
        e.prevent_default();
        gate::submit();
    });
    dom::listen_forever(&dom::id("logout"), "click", |_: web_sys::Event| {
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

    hearth_ui::theme::wire("hearth-theme", "th-lagoon");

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
            with(|ui| ui.anim.set_reduced(reduced));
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
