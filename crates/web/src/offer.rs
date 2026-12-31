//! A store app's own page: what it is, what it can reach, and the ports,
//! folders and variables it will be installed with.
//!
//! The server owns the compose file. This page keeps the store's text and a
//! list of changes to it, and asks after each pause in typing what they make
//! of the file and whether that can be installed.

use hearth_proto::{Change, ClientMsg, Offer, ServiceSetup, Setting, SettingKind, Setup, StoreApp};
use wasm_bindgen::JsCast;
use web_sys::{Element, HtmlElement, HtmlInputElement, HtmlTextAreaElement};

use crate::{dom, prose, sheet, tiles, with, Ui};

/// How long after the last key the server is asked.
const TYPING_MS: i32 = 350;
/// A description taller than this is cut short, so that the settings are not
/// a long way down. The stylesheet's `.cut` is as tall, less a few lines.
const ABOUT_PX: i32 = 320;

#[derive(Default)]
pub(crate) struct Page {
    /// The app the page is about.
    id: String,
    /// What the server said of it. Its setup is that of the last answer.
    offer: Option<Offer>,
    /// The store's file.
    original: String,
    /// The file the changes are made to: the store's, or as edited here.
    base: String,
    changes: Vec<Change>,
    /// The number of the last question. An answer to an older one is about
    /// something that has changed since.
    seq: u32,
    timer: i32,
    /// All of a long description is shown.
    whole_about: bool,
    /// The file is shown, and not the fields.
    as_text: bool,
    /// The file was last changed by typing in it, so it is not written over.
    text_led: bool,
    installing: bool,
}

impl Page {
    fn edited(&self) -> bool {
        !self.changes.is_empty() || self.base != self.original
    }

    fn setup(&self) -> Option<&Setup> {
        self.offer.as_ref().map(|offer| &offer.setup)
    }

    /// The server has not yet answered for what is on the page now.
    fn waiting(&self) -> bool {
        self.setup().is_none_or(|setup| setup.seq != self.seq)
    }

    fn change(&mut self, key: String, value: String) {
        self.changes.retain(|change| change.key != key);
        self.changes.push(Change { key, value });
        self.text_led = false;
        self.seq += 1;
    }

    /// What a field holds: what was typed, before what the server made of it.
    fn shown<'a>(&'a self, setting: &'a Setting) -> &'a str {
        let typed = self.changes.iter().find(|change| change.key == setting.key);
        typed.map_or(&setting.value, |change| &change.value)
    }
}

fn settings(setup: &Setup) -> impl Iterator<Item = &Setting> {
    setup.services.iter().flat_map(|service| &service.settings)
}

/// What stands in the way of installing, in one line. Empty when nothing
/// does. `beside` is for a line next to the settings, which each say what is
/// wrong with them.
fn in_the_way(setup: &Setup, beside: bool) -> String {
    let problems: Vec<&Setting> = settings(setup).filter(|s| !s.problem.is_empty()).collect();
    match problems.as_slice() {
        [] => setup.problem.clone(),
        [one] if beside && !one.fixed => "1 setting needs a change before this can be installed.".to_owned(),
        // Most name the port or the folder themselves.
        [one] if one.problem.contains(&one.value) && !one.value.is_empty() => one.problem.clone(),
        [one] => format!("{}: {}", title(one), one.problem),
        several => format!("{} settings need a change before this can be installed.", several.len()),
    }
}

/// What a setting is called, as text.
fn title(setting: &Setting) -> String {
    if setting.kind != SettingKind::Port {
        return setting.name.clone();
    }
    let port = match setting.name.split_once('/') {
        Some((port, "tcp")) => port.to_owned(),
        Some((port, proto)) => format!("{port} ({})", proto.to_uppercase()),
        None => setting.name.clone(),
    };
    if setting.web {
        format!("App port {port}, its web page")
    } else {
        format!("App port {port}")
    }
}

/// The fields, without what changes as someone types: writing the markup
/// again would take the focus away.
fn form(services: &[ServiceSetup]) -> String {
    let mut out = String::new();
    let mut index = 0;
    for service in services {
        if service.settings.is_empty() {
            continue;
        }
        if services.len() > 1 {
            out.push_str(&format!(
                r#"<h3>{} <code>{}</code></h3>"#,
                dom::esc(&service.name),
                dom::esc(&service.image)
            ));
        }
        for (kind, name, about) in [
            (SettingKind::Port, "Ports", "Where each answers on this server."),
            (SettingKind::Folder, "Folders", "Where its files are kept on this server."),
            (SettingKind::Variable, "Variables", "What it reads when it starts."),
        ] {
            let mut fields = String::new();
            for (i, setting) in service.settings.iter().enumerate() {
                if setting.kind == kind {
                    fields.push_str(&field(setting, index + i));
                }
            }
            if !fields.is_empty() {
                out.push_str(&format!(
                    r#"<div class="setting-group" role="group" aria-label="{name}"><h4>{name}<span>{about}</span></h4><div class="setting-grid">{fields}</div></div>"#
                ));
            }
        }
        index += service.settings.len();
    }
    out
}

fn field(setting: &Setting, index: usize) -> String {
    let name = match setting.kind {
        // Which port the web page is on can change with a key press.
        SettingKind::Port => format!(r#"<span id="setting-{index}-name"></span>"#),
        _ => format!("<code>{}</code>", dom::esc(&title(setting))),
    };
    let about = match setting.about.as_str() {
        "" => String::new(),
        about => format!(r#"<span class="setting-about">{}</span>"#, dom::esc(about)),
    };
    // A range of ports has a dash, which a number pad lacks.
    let digits = setting.kind == SettingKind::Port && !setting.name.contains('-');
    format!(
        r#"<div class="field setting" data-setting="{key}"><label for="setting-{index}">{name}{about}</label><input id="setting-{index}" type="text" aria-describedby="setting-{index}-note" autocomplete="off" autocapitalize="none" spellcheck="false"{mode}{fixed}><p class="setting-note"><span id="setting-{index}-note"></span><button class="more" data-offer="instead" type="button" hidden></button></p></div>"#,
        key = dom::esc(&setting.key),
        mode = if digits { r#" inputmode="numeric""# } else { "" },
        fixed = if setting.fixed { " disabled" } else { "" },
    )
}

/// The facts beside the description. `offer` is there once the server answered.
fn facts(app: &StoreApp, offer: Option<&Offer>) -> String {
    let mut out = String::new();
    let mut fact = |name: &str, value: &str| {
        if !value.is_empty() {
            out.push_str(&format!("<dt>{name}</dt><dd>{value}</dd>"));
        }
    };
    fact("Category", &dom::esc(&app.category));
    if let Some(offer) = offer {
        fact("Version", &dom::esc(&offer.version));
        fact("Made by", &dom::esc(&offer.developer));
    }
    fact(if app.sources.len() > 1 { "Stores" } else { "Store" }, &dom::esc(&app.sources.join(", ")));
    if let Some(offer) = offer {
        fact("Runs on", &dom::esc(&offer.architectures.join(", ")));
        let services = &offer.setup.services;
        let images: Vec<String> = services
            .iter()
            .filter(|service| !service.image.is_empty())
            .map(|service| format!("<code>{}</code>", dom::esc(&service.image)))
            .collect();
        fact(if images.len() > 1 { "Images" } else { "Image" }, &images.join("<br>"));
    }
    out
}

/// What the app can get at beyond its own folders and ports.
fn reach(services: &[ServiceSetup]) -> String {
    let mut found: Vec<&str> = Vec::new();
    for sentence in services.iter().flat_map(|service| &service.reach) {
        if !found.contains(&sentence.as_str()) {
            found.push(sentence);
        }
    }
    found.iter().map(|sentence| format!("<li>{}</li>", dom::esc(sentence))).collect()
}

fn links(offer: &Offer) -> String {
    let icon = dom::icon("external-link");
    let link = |(name, url): &(String, String)| {
        format!(
            r#"<a class="more" href="{}" target="_blank" rel="noopener noreferrer">{icon}{}</a>"#,
            dom::esc(url),
            dom::esc(name)
        )
    };
    offer.links.iter().map(link).collect()
}

/// The pictures, each a button that shows it large. One that does not load
/// takes itself away.
fn shots(offer: &Offer) -> String {
    let count = offer.screenshots.len();
    let shot = |(i, url): (usize, &String)| {
        format!(
            r#"<button class="shot" data-offer="shot" aria-label="Screenshot {} of {count}" type="button"><img src="{}" alt="" loading="lazy" referrerpolicy="no-referrer" onerror="this.parentNode.remove()"></button>"#,
            i + 1,
            dom::esc(url)
        )
    };
    offer.screenshots.iter().enumerate().map(shot).collect()
}

fn text_area() -> HtmlTextAreaElement {
    dom::id("offer-text").unchecked_into()
}

/// Sets a field's value, but not one that already holds it: that would move
/// the caret.
fn fill(input: &HtmlInputElement, value: &str) {
    if input.value() != value {
        input.set_value(value);
    }
}

/// Every button on the page that does `action`.
fn buttons(action: &str) -> Vec<HtmlElement> {
    let found = dom::doc().query_selector_all(&format!(r#"[data-page="offer"] [data-offer="{action}"]"#));
    let Ok(found) = found else { return Vec::new() };
    (0..found.length()).filter_map(|i| found.item(i)).map(|node| node.unchecked_into()).collect()
}

impl Ui {
    /// The page was opened, or the connection came back while it was open.
    pub(crate) fn open_offer(&mut self) {
        if self.offer.id != self.arg {
            self.offer = Page {
                id: self.arg.clone(),
                seq: self.offer.seq + 1,
                ..Page::default()
            };
        }
        self.load(ClientMsg::Offer {
            id: self.arg.clone(),
        });
        self.render_offer();
    }

    pub(crate) fn close_offer(&mut self) {
        dom::window().clear_timeout_with_handle(self.offer.timer);
    }

    pub(crate) fn on_offer(&mut self, mut offer: Offer) {
        if self.page != "offer" || offer.app.id != self.offer.id {
            return;
        }
        let page = &mut self.offer;
        // What was typed is kept, over the store's file as it is now.
        if page.base == page.original {
            page.base.clone_from(&offer.setup.text);
            page.text_led = false;
        }
        page.original.clone_from(&offer.setup.text);
        page.installing = false;
        page.seq += 1;
        let edited = page.edited();
        match page.offer.take() {
            Some(old) if edited => offer.setup = old.setup,
            _ => offer.setup.seq = page.seq,
        }
        page.offer = Some(offer);
        self.render_offer();
        if edited {
            self.ask_setup();
        }
    }

    pub(crate) fn on_setup(&mut self, setup: Setup) {
        if self.page != "offer" || setup.id != self.offer.id || setup.seq != self.offer.seq {
            return;
        }
        // A setting the store has since taken out of its file has no place
        // here to be shown or undone, and would stop every install.
        let mut gone = Vec::new();
        if !setup.services.is_empty() {
            self.offer.changes.retain(|change| {
                let there = settings(&setup).any(|setting| setting.key == change.key);
                if !there {
                    gone.push(change.key.splitn(3, '/').last().unwrap_or_default().to_owned());
                }
                there
            });
        }
        if let Some(offer) = &mut self.offer.offer {
            offer.setup = setup;
            self.render_setup();
        }
        if !gone.is_empty() {
            self.say(&format!("No longer in the store's file, so not changed: {}.", gone.join(", ")), None);
        }
    }

    /// The app is in no store.
    pub(crate) fn on_no_offer(&mut self, id: &str, text: &str) {
        if self.page != "offer" || id != self.offer.id {
            return;
        }
        self.offer.installing = false;
        if self.offer.offer.is_none() {
            // In the place of this page, so that Back does not return to it.
            let _ = dom::window().location().replace("#store");
        }
        self.render_buttons();
        self.say(text, None);
    }

    /// The server refused something, which may have been the install.
    pub(crate) fn offer_refused(&mut self) {
        if self.page == "offer" && self.offer.installing {
            self.offer.installing = false;
            self.render_setup();
        }
    }

    fn ask_setup(&mut self) {
        let page = &mut self.offer;
        dom::window().clear_timeout_with_handle(page.timer);
        page.seq += 1;
        let msg = ClientMsg::Setup {
            id: page.id.clone(),
            seq: page.seq,
            text: page.base.clone(),
            changes: page.changes.clone(),
        };
        // With no connection, the page asks again once there is one.
        self.send(&msg);
    }

    /// Asks once the typing pauses.
    fn ask_setup_soon(&mut self) {
        dom::window().clear_timeout_with_handle(self.offer.timer);
        self.offer.timer = dom::after(TYPING_MS, || with(|ui| ui.ask_setup()));
        self.render_buttons();
    }

    // ---- Drawing -----------------------------------------------------------

    fn render_offer(&self) {
        let page = &self.offer;
        // What the store's list says of it is there at once.
        let listed = || self.store.app(&page.id);
        let Some(app) = page.offer.as_ref().map(|offer| &offer.app).or_else(listed) else {
            dom::id("offer-body").set_hidden(true);
            return;
        };
        let offer = page.offer.as_ref();
        dom::id("offer-body").set_hidden(false);
        let avatar = dom::id("offer-avatar");
        if avatar.get_attribute("data-id").as_deref() != Some(&app.id) {
            dom::attr(&avatar, "data-id", &app.id);
            tiles::draw_big(&avatar, &app.id, &app.name, app.icon.as_deref());
        }
        dom::text(&dom::id("offer-name"), &app.name);
        dom::text(&dom::id("offer-tagline"), &app.tagline);
        dom::set_html("offer-about", prose::markup(&app.description));
        self.cut_about();
        let bare = app.description.trim().is_empty() && offer.is_none_or(|offer| offer.screenshots.is_empty());
        dom::id("offer-about-panel").set_hidden(bare);
        let tips = prose::markup(&app.tips);
        dom::id("offer-tips-panel").set_hidden(tips.is_empty());
        dom::set_html("offer-tips", tips);
        if offer.is_none() {
            self.render_facts();
        }
        dom::set_html("offer-shots", offer.map(shots).unwrap_or_default());
        dom::set_html("offer-links", offer.map(links).unwrap_or_default());

        let open = dom::id("offer-app");
        open.set_hidden(!app.installed);
        dom::attr(&open, "href", &format!("#app/{}", app.id));
        let can = !app.installed && app.unavailable.is_empty();
        let active = dom::doc().active_element();
        for button in ["install", "settings"].into_iter().flat_map(buttons) {
            button.set_hidden(!can);
            // The keyboard was on Install, and the app is there now.
            if app.installed && active.as_ref() == Some(button.as_ref()) {
                let _ = open.focus();
            }
        }
        dom::id("offer-setup").set_hidden(!can || offer.is_none());
        self.render_setup();
    }

    /// What the file as it is now says of itself.
    fn render_facts(&self) {
        let page = &self.offer;
        let offer = page.offer.as_ref();
        let Some(app) = offer.map(|offer| &offer.app).or_else(|| self.store.app(&page.id)) else {
            return;
        };
        dom::set_html("offer-facts", facts(app, offer));
        let reach = offer.map(|offer| reach(&offer.setup.services)).unwrap_or_default();
        dom::id("offer-reach-part").set_hidden(reach.is_empty());
        dom::set_html("offer-reach", reach);
    }

    fn cut_about(&self) {
        let about = dom::id("offer-about");
        let long = about.scroll_height() > ABOUT_PX;
        dom::toggle_class(&about, "cut", long && !self.offer.whole_about);
        let more = dom::id("offer-more");
        more.set_hidden(!long);
        dom::text(&more, if self.offer.whole_about { "Show less" } else { "Read more" });
    }

    /// Brings the settings in line with the last answer.
    fn render_setup(&self) {
        self.render_buttons();
        let page = &self.offer;
        let Some(setup) = page.setup() else { return };
        // Nothing can be told from a file that is broken for now, as in the
        // middle of typing: what was said last stays.
        if !setup.services.is_empty() {
            self.render_facts();
        }
        dom::set_html("offer-fields", form(&setup.services));
        for (i, setting) in settings(setup).enumerate() {
            let input = dom::input(&format!("setting-{i}"));
            fill(&input, page.shown(setting));
            let wrong = !setting.problem.is_empty();
            dom::attr(&input, "aria-invalid", if wrong { "true" } else { "false" });
            if setting.kind == SettingKind::Port {
                // Only a port the file leaves open can be left empty.
                let any = setting.value.is_empty() && !wrong;
                dom::attr(&input, "placeholder", if any { "Any free port" } else { "" });
                dom::text(&dom::id(&format!("setting-{i}-name")), &title(setting));
            }
            let note = if wrong { &setting.problem } else { &setting.note };
            dom::text(&dom::id(&format!("setting-{i}-note")), note);
            let Some(field) = input.closest(".setting").ok().flatten() else { continue };
            dom::toggle_class(&field, "wrong", wrong);
            let instead = dom::within(&field, "[data-offer]");
            instead.set_hidden(setting.instead.is_empty());
            dom::attr(&instead, "data-value", &setting.instead);
            dom::text(&instead, &format!("Use {}", setting.instead));
        }
        let none = !setup.services.is_empty() && settings(setup).next().is_none();
        dom::id("offer-none").set_hidden(!none || page.as_text);
        dom::text(&dom::id("offer-path"), &setup.path);
        let area = text_area();
        if !page.text_led && area.value() != setup.text {
            area.set_value(&setup.text);
        }
    }

    /// What depends on more than the last answer: the buttons, which view is
    /// showing, and what stands in the way.
    fn render_buttons(&self) {
        let page = &self.offer;
        dom::id("offer-fields").set_hidden(page.as_text);
        dom::id("offer-file").set_hidden(!page.as_text);
        let view = if page.as_text { "file" } else { "fields" };
        dom::press_only(&dom::id("offer-view"), "data-offer", view);
        // Until the file has the fields' last changes, typing in it would
        // lose them.
        text_area().set_read_only(page.waiting() && !page.text_led);
        for button in buttons("reset") {
            button.set_hidden(!page.edited());
        }
        for button in buttons("install") {
            dom::text(&button, if page.installing { "Installing…" } else { "Install" });
            // A button that is disabled loses the keyboard's place.
            dom::attr(&button, "aria-disabled", if page.installing { "true" } else { "false" });
            let _ = button.toggle_attribute_with_force("disabled", page.offer.is_none());
        }
        let app = page.offer.as_ref().map(|offer| &offer.app).or_else(|| self.store.app(&page.id));
        let (mut wrong, mut beside, mut note) = (String::new(), String::new(), String::new());
        if let Some(app) = app {
            if !app.unavailable.is_empty() {
                note.clone_from(&app.unavailable);
            } else if !app.installed {
                note.clone_from(&app.engine_note);
                if let Some(setup) = page.setup() {
                    wrong = in_the_way(setup, false);
                    beside = in_the_way(setup, !page.as_text);
                }
            }
        }
        for (id, text) in [("offer-wrong", &wrong), ("offer-problem", &beside), ("offer-note", &note)] {
            let line = dom::id(id);
            dom::text(&line, text);
            line.set_hidden(text.is_empty());
        }
    }

    // ---- What the person does ------------------------------------------------

    fn offer_typed(&mut self, target: &Element) {
        if target.id() == "offer-text" {
            self.offer.base = text_area().value();
            self.offer.changes.clear();
            self.offer.text_led = true;
            self.offer.seq += 1;
        } else if let Some(key) = target.closest("[data-setting]").ok().flatten() {
            let key = key.get_attribute("data-setting").unwrap_or_default();
            let input: &HtmlInputElement = target.unchecked_ref();
            self.offer.change(key, input.value());
        } else {
            return;
        }
        self.ask_setup_soon();
    }

    /// The button beside a setting that cannot stay as it is.
    fn use_instead(&mut self, button: &Element) {
        let field = button.closest("[data-setting]").ok().flatten();
        let key = field.as_ref().and_then(|field| field.get_attribute("data-setting"));
        let (Some(field), Some(key), Some(value)) = (field, key, button.get_attribute("data-value")) else {
            return;
        };
        // The button goes away. A finger does not need the place, and would
        // get a keyboard on the screen for it.
        if button.matches(":focus-visible").unwrap_or(false) {
            let _ = dom::within(&field, "input").focus();
        }
        self.offer.change(key, value);
        self.ask_setup();
        self.render_setup();
    }

    fn reset_offer(&mut self) {
        let page = &mut self.offer;
        page.base.clone_from(&page.original);
        page.changes.clear();
        page.text_led = false;
        self.ask_setup();
        self.render_buttons();
    }

    fn show_offer_file(&mut self, as_text: bool) {
        self.offer.as_text = as_text;
        self.render_setup();
    }

    fn install_offer(&mut self) {
        let page = &self.offer;
        let Some(setup) = page.setup().filter(|_| !page.installing) else {
            return;
        };
        // A known problem is shown instead of being asked about, and looked
        // at again: what was in the way may be gone.
        if !page.waiting() && !in_the_way(setup, false).is_empty() {
            let at = settings(setup).position(|setting| !setting.problem.is_empty() && !setting.fixed);
            let line = match at.filter(|_| !page.as_text) {
                Some(i) => dom::id(&format!("setting-{i}")),
                None => dom::id("offer-problem"),
            };
            line.scroll_into_view_with_scroll_into_view_options(&centred());
            let _ = line.focus();
            self.ask_setup();
            return;
        }
        let msg = ClientMsg::Install {
            id: page.id.clone(),
            compose: page.base.clone(),
            changes: page.changes.clone(),
        };
        self.request(msg);
        self.offer.installing = self.online;
        self.render_buttons();
    }
}

fn centred() -> web_sys::ScrollIntoViewOptions {
    let options = web_sys::ScrollIntoViewOptions::new();
    options.set_block(web_sys::ScrollLogicalPosition::Center);
    options
}

pub(crate) fn wire() {
    let page = dom::within(&dom::doc().document_element().expect("has a root"), r#"[data-page="offer"]"#);
    dom::listen_forever(&page, "input", |e: web_sys::Event| {
        if let Some(target) = e.target().and_then(|target| target.dyn_into::<Element>().ok()) {
            with(|ui| ui.offer_typed(&target));
        }
    });
    // The keyboard reached a link in the part that is cut off.
    dom::listen_forever(&dom::id("offer-about"), "focusin", |e: web_sys::Event| {
        with(|ui| {
            if !ui.offer.whole_about {
                ui.offer.whole_about = true;
                ui.cut_about();
            }
        });
        dom::id("offer-about").set_scroll_top(0);
        if let Some(target) = e.target().and_then(|target| target.dyn_into::<Element>().ok()) {
            // After the browser has scrolled to where the link was.
            dom::after(0, move || target.scroll_into_view_with_scroll_into_view_options(&centred()));
        }
    });
    dom::listen_forever(&page, "click", |e: web_sys::Event| {
        let Some(button) = dom::hit(&e, "[data-offer]") else {
            return;
        };
        match button.get_attribute("data-offer").unwrap_or_default().as_str() {
            "install" => with(|ui| ui.install_offer()),
            "about" => with(|ui| {
                ui.offer.whole_about = !ui.offer.whole_about;
                ui.cut_about();
            }),
            "settings" => dom::id("offer-setup").scroll_into_view(),
            "fields" => with(|ui| ui.show_offer_file(false)),
            "file" => with(|ui| ui.show_offer_file(true)),
            "reset" => with(|ui| ui.reset_offer()),
            "instead" => with(|ui| ui.use_instead(&button)),
            "shot" => {
                let picture = dom::within(&button, "img").get_attribute("src").unwrap_or_default();
                let body = format!(
                    r#"<img class="preview" src="{}" alt="" referrerpolicy="no-referrer">"#,
                    dom::esc(&picture)
                );
                sheet::show("Screenshot", &body, "Close");
            }
            _ => {}
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setting(kind: SettingKind, name: &str, problem: &str) -> Setting {
        Setting {
            key: format!("web/{name}"),
            kind,
            name: name.into(),
            about: String::new(),
            value: String::new(),
            fixed: false,
            web: false,
            note: String::new(),
            problem: problem.into(),
            instead: String::new(),
        }
    }

    #[test]
    fn one_line_says_what_is_in_the_way() {
        let setup = |settings: Vec<Setting>, problem: &str| Setup {
            services: vec![ServiceSetup {
                settings,
                ..ServiceSetup::default()
            }],
            problem: problem.into(),
            ..Setup::default()
        };
        let port = || setting(SettingKind::Port, "53/udp", "In use.");
        let fine = || setting(SettingKind::Folder, "/config", "");
        let line = |settings, problem| in_the_way(&setup(settings, problem), false);
        assert_eq!(line(vec![fine()], ""), "");
        assert_eq!(line(vec![fine()], "No image."), "No image.");
        assert_eq!(line(vec![fine(), port()], ""), "App port 53 (UDP): In use.");
        let taken = Setting {
            value: "53".into(),
            ..setting(SettingKind::Port, "53/udp", "Port 53/udp is in use.")
        };
        assert_eq!(line(vec![taken], ""), "Port 53/udp is in use.");
        assert_eq!(line(vec![port(), port()], ""), "2 settings need a change before this can be installed.");
        assert_eq!(
            in_the_way(&setup(vec![port()], ""), true),
            "1 setting needs a change before this can be installed."
        );
        // One that cannot be changed here says what to do.
        let stuck = Setting { fixed: true, ..port() };
        assert_eq!(in_the_way(&setup(vec![stuck], ""), true), "App port 53 (UDP): In use.");
    }

    #[test]
    fn what_the_store_wrote_is_escaped() {
        let mut variable = setting(SettingKind::Variable, "<b>\"", "");
        variable.about = "<script>".into();
        let service = ServiceSetup {
            name: "<i>".into(),
            image: "<u>".into(),
            settings: vec![variable],
            ..ServiceSetup::default()
        };
        let markup = form(&[service.clone(), service]);
        for tag in ["<b>", "<script>", "<i>", "<u>", "\"\""] {
            assert!(!markup.contains(tag), "{tag} in {markup}");
        }
        // Each field has a number of its own.
        assert!(markup.contains(r#"id="setting-0""#) && markup.contains(r#"id="setting-1""#));
    }
}
