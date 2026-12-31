//! One tile per app: an avatar that morphs under the pointer, a switch whose
//! knob is a spring, and a link that opens the app.

use std::cell::Cell;
use std::rc::Rc;

use hearth_proto::{App, AppState};
use wasm_bindgen::prelude::*;
use web_sys::{Element, HtmlElement, PointerEvent};

use crate::anim::Anim;
use crate::shapes::{self, Morph};
use crate::{dom, fmt, with};

/// How far a switch's knob slides, in pixels: the track less its padding and
/// the knob.
const KNOB_TRAVEL: f64 = 18.0;

/// The address the Open link points at, for an app with a port: its own
/// name under `domain` (`--app-domain`) when it has one, else its port on
/// the host the page was opened from.
pub(crate) fn open_href(app: &App, domain: &str) -> Option<String> {
    let port = app.port?;
    if let Some(name) = hearth_proto::app_host(&app.id, domain) {
        return Some(hearth_proto::named_url(&name, &app.index));
    }
    let host = dom::window().location().hostname().unwrap_or_default();
    if host.is_empty() {
        return None;
    }
    Some(hearth_proto::open_url(&app.scheme, &host, port, &app.index))
}

/// What an app is using right now: "2.4% · 911 MB". Empty while it is off.
pub(crate) fn usage(app: &App) -> String {
    if !app.running() {
        return String::new();
    }
    let digits = if app.cpu < 10.0 { 1 } else { 0 };
    format!("{:.digits$}% · {}", app.cpu, fmt::size(app.mem))
}

/// What the avatar's springs write to. Hover and sleep both move the same
/// element, so they share its state and repaint together.
struct Avatar {
    hover: Cell<f64>,
    sleep: Cell<f64>,
    morph: Morph,
    outline: Element,
    wrap: HtmlElement,
    letters: HtmlElement,
}

impl Avatar {
    fn paint(&self) {
        let (hover, sleep) = (self.hover.get(), self.sleep.get());
        dom::attr(&self.outline, "points", &self.morph.points(hover));
        // Under the pointer it turns a quarter; asleep it slumps to one side.
        let turn = hover * 90.0;
        let value = format!(
            "rotate({:.2}deg) scale({:.3})",
            turn - sleep * 14.0,
            1.0 + hover * 0.08 - sleep * 0.1
        );
        dom::style(&self.wrap, "transform", &value);
        // The letters stay upright while the shape turns behind them.
        dom::style(
            &self.letters,
            "transform",
            &format!("rotate({:.2}deg)", -turn),
        );
    }
}

pub(crate) struct Tile {
    pub id: String,
    pub name: String,
    pub root: HtmlElement,
    pub running: bool,
    /// A state the person asked for and when to stop waiting for it (ms).
    pub pending: Option<(bool, f64)>,
    switch: HtmlElement,
    sub: HtmlElement,
    using: HtmlElement,
    open: HtmlElement,
    badge: HtmlElement,
    category: String,
    knob: u32,
    hover: u32,
    sleep: u32,
    _enter: Closure<dyn FnMut(PointerEvent)>,
    _leave: Closure<dyn FnMut(PointerEvent)>,
}

impl Tile {
    pub fn new(anim: &mut Anim, app: &App) -> Tile {
        let root = dom::el("article", "tile");
        dom::attr(&root, "data-id", &app.id);
        // Until its entrance runs, a new tile is not shown.
        dom::style(&root, "opacity", "0");

        let top = dom::el("div", "tile-top");
        let wrap = dom::el("span", &format!("avatar t{}", tone(&app.id)));
        dom::attr(&wrap, "aria-hidden", "true");
        let svg = dom::svg("svg");
        // Morph points come back in the unit box; leave a margin for the stroke-free edge.
        dom::attr(&svg, "viewBox", "-0.08 -0.08 1.16 1.16");
        let outline = dom::svg("polygon");
        let _ = svg.append_child(&outline);
        let letters = dom::el("b", "");
        letters.set_inner_html(&mark(&app.name, app.icon.as_deref()));
        let _ = wrap.append_child(&svg);
        let _ = wrap.append_child(&letters);

        let switch = dom::el("button", "switch");
        dom::attr(&switch, "role", "switch");
        let track = dom::el("span", "track");
        let knob_el = dom::el("span", "knob");
        let _ = track.append_child(&knob_el);
        let _ = switch.append_child(&track);
        let _ = top.append_child(&wrap);
        let _ = top.append_child(&switch);

        let labels = dom::el("div", "");
        // The name opens the app's own page.
        let name = dom::el("a", "tile-name");
        dom::attr(&name, "href", &format!("#app/{}", app.id));
        dom::text(&name, &app.name);
        let sub = dom::el("div", "tile-sub");
        let _ = labels.append_child(&name);
        let _ = labels.append_child(&sub);
        let using = dom::el("div", "tile-use");
        let _ = labels.append_child(&using);

        let foot = dom::el("div", "tile-foot");
        let open = dom::el("a", "tile-open");
        dom::attr(&open, "target", "_blank");
        dom::attr(&open, "rel", "noopener");
        dom::text(&open, "Open");
        let badge = dom::el("a", "badge");
        dom::attr(&badge, "href", &format!("#app/{}", app.id));
        dom::text(&badge, "Update ready");
        let _ = foot.append_child(&open);
        let _ = foot.append_child(&badge);

        let _ = root.append_child(&top);
        let _ = root.append_child(&labels);
        let _ = root.append_child(&foot);

        let avatar = Rc::new(Avatar {
            hover: Cell::new(0.0),
            sleep: Cell::new(0.0),
            morph: Morph::new(&shapes::avatar(tone(&app.id) as usize), &shapes::cookie()),
            outline,
            wrap,
            letters,
        });
        let hover = {
            let avatar = avatar.clone();
            anim.spring(0.0, "expressive", move |v| {
                avatar.hover.set(v);
                avatar.paint();
            })
        };
        let start_asleep = if app.running() { 0.0 } else { 1.0 };
        let sleep = {
            let avatar = avatar.clone();
            anim.spring(start_asleep, "expressive", move |v| {
                avatar.sleep.set(v);
                avatar.paint();
            })
        };
        let start_on = if app.running() { 1.0 } else { 0.0 };
        let knob = anim.spring(start_on, "expressive", slide(knob_el));

        // Only a mouse hovers. On touch, hover would stick after a tap.
        let enter = dom::listen(&root, "pointerenter", move |e: PointerEvent| {
            if e.pointer_type() == "mouse" {
                with(|ui| ui.anim.to(hover, 1.0));
            }
        });
        let leave = dom::listen(&root, "pointerleave", move |_: PointerEvent| {
            with(|ui| ui.anim.to(hover, 0.0));
        });

        let mut tile = Tile {
            id: app.id.clone(),
            name: app.name.clone(),
            root,
            running: !app.running(),
            pending: None,
            switch,
            sub,
            using,
            open,
            badge,
            category: String::new(),
            knob,
            hover,
            sleep,
            _enter: enter,
            _leave: leave,
        };
        tile.category.clone_from(&app.category);
        tile.set_running(anim, app.running());
        tile
    }

    /// Brings the tile in line with the server, unless the person has just
    /// flipped the switch and the server has not caught up yet.
    pub fn update(&mut self, anim: &mut Anim, app: &App, domain: &str, now_ms: f64) {
        // What the line under the name says while the app is on.
        self.category = match app.state {
            AppState::Restarting => "Keeps restarting".to_owned(),
            AppState::Partial => format!("{}, partly running", app.category),
            _ => app.category.clone(),
        };
        self.badge.set_hidden(!app.update);
        dom::text(&self.using, &usage(app));
        match Some(app)
            .filter(|app| app.running())
            .and_then(|app| open_href(app, domain))
        {
            Some(href) => {
                dom::attr(&self.open, "href", &href);
                dom::attr(&self.open, "aria-label", &format!("Open {}", app.name));
                self.open.set_hidden(false);
            }
            _ => self.open.set_hidden(true),
        }
        if let Some((want, deadline)) = self.pending {
            if app.running() == want || now_ms > deadline {
                self.pending = None;
            } else {
                // An app with no page to open has no link to show early.
                self.open
                    .set_hidden(!want || !self.open.has_attribute("href"));
                return;
            }
        }
        self.set_running(anim, app.running());
    }

    pub fn set_running(&mut self, anim: &mut Anim, running: bool) {
        if running != self.running {
            self.running = running;
            anim.to(self.knob, if running { 1.0 } else { 0.0 });
            anim.to(self.sleep, if running { 0.0 } else { 1.0 });
        }
        dom::toggle_class(&self.root, "off", !running);
        dom::attr(
            &self.switch,
            "aria-checked",
            if running { "true" } else { "false" },
        );
        let action = if running { "Stop" } else { "Start" };
        dom::attr(
            &self.switch,
            "aria-label",
            &format!("{action} {}", self.name),
        );
        dom::text(&self.sub, if running { &self.category } else { "Stopped" });
    }

    pub fn remove(self, anim: &mut Anim) {
        anim.release(self.knob);
        anim.release(self.hover);
        anim.release(self.sleep);
        self.root.remove();
    }
}

/// Moves a switch's knob: 0 is off, at the left, and 1 is on.
pub(crate) fn slide(knob: HtmlElement) -> impl FnMut(f64) {
    move |v| {
        dom::style(
            &knob,
            "transform",
            &format!("translateX({:.2}px)", v * KNOB_TRAVEL),
        )
    }
}

/// Draws the large avatar at the top of an app's page.
pub(crate) fn draw_big(slot: &HtmlElement, id: &str, name: &str, icon: Option<&str>) {
    let outline = Morph::new(&shapes::cookie(), &shapes::cookie()).points(0.0);
    slot.set_class_name(&format!("avatar big t{}", tone(id)));
    slot.set_inner_html(&format!(
        r#"<svg viewBox="-0.08 -0.08 1.16 1.16"><polygon points="{outline}"></polygon></svg><b>{}</b>"#,
        mark(name, icon)
    ));
}

/// Which of the four tones an app wears. It comes from the id, so the app
/// has the same one on every page.
pub(crate) fn tone(id: &str) -> u32 {
    // FNV-1a.
    let hash = id.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    hash % 4
}

/// Two letters that stand for a name: "Home Assistant" gives "HA",
/// "Jellyfin" gives "Je".
pub(crate) fn initials(name: &str) -> String {
    let mut words = name
        .split_whitespace()
        .filter(|w| w.chars().any(char::is_alphanumeric));
    let first = words.next().unwrap_or("?");
    let mut out: String = first.chars().take(1).flat_map(char::to_uppercase).collect();
    match words.next() {
        Some(second) => out.extend(second.chars().take(1).flat_map(char::to_uppercase)),
        None => out.extend(first.chars().skip(1).take(1)),
    }
    out
}

/// What stands for an app inside an avatar: its icon when it has one,
/// otherwise its initials. A missing icon falls back to the initials too.
pub(crate) fn mark(name: &str, icon: Option<&str>) -> String {
    let letters = dom::esc(&initials(name));
    match icon {
        Some(url) => format!(
            r#"<img src="{}" alt="{letters}" loading="lazy" onload="this.classList.add('shown')" onerror="this.replaceWith(this.alt)">"#,
            dom::esc(url)
        ),
        None => letters,
    }
}
