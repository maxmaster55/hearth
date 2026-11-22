//! Small helpers over `web-sys`, so the UI code reads like what it does.

use wasm_bindgen::convert::FromWasmAbi;
use wasm_bindgen::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::{Document, Element, EventTarget, HtmlElement, Window};

pub fn window() -> Window {
    web_sys::window().expect("runs in a browser window")
}

pub fn doc() -> Document {
    window().document().expect("window has a document")
}

/// The element with this id. The ids are fixed in `index.html`, so a miss is
/// a build mistake, not something to recover from.
pub fn id(name: &str) -> HtmlElement {
    doc()
        .get_element_by_id(name)
        .unwrap_or_else(|| panic!("index.html has no #{name}"))
        .unchecked_into()
}

pub fn el(tag: &str, class: &str) -> HtmlElement {
    let e: HtmlElement = doc()
        .create_element(tag)
        .expect("valid tag")
        .unchecked_into();
    if !class.is_empty() {
        e.set_class_name(class);
    }
    e
}

pub fn svg(tag: &str) -> Element {
    doc()
        .create_element_ns(Some("http://www.w3.org/2000/svg"), tag)
        .expect("valid svg tag")
}

/// Sets text only when it differs, so unchanged frames touch nothing.
pub fn text(e: &Element, value: &str) {
    if e.text_content().as_deref() != Some(value) {
        e.set_text_content(Some(value));
    }
}

pub fn style(e: &HtmlElement, property: &str, value: &str) {
    let _ = e.style().set_property(property, value);
}

pub fn attr(e: &Element, name: &str, value: &str) {
    let _ = e.set_attribute(name, value);
}

pub fn toggle_class(e: &Element, class: &str, on: bool) {
    let _ = e.class_list().toggle_with_force(class, on);
}

/// Adds a listener and returns the closure that must stay alive with it.
pub fn listen<E: FromWasmAbi + 'static>(
    target: &EventTarget,
    event: &str,
    handler: impl FnMut(E) + 'static,
) -> Closure<dyn FnMut(E)> {
    let closure = Closure::<dyn FnMut(E)>::new(handler);
    let _ = target.add_event_listener_with_callback(event, closure.as_ref().unchecked_ref());
    closure
}

/// A listener on something that lives as long as the page.
pub fn listen_forever<E: FromWasmAbi + 'static>(
    target: &EventTarget,
    event: &str,
    handler: impl FnMut(E) + 'static,
) {
    listen(target, event, handler).forget();
}

/// Runs `f` once after `ms` milliseconds. Returns the timer id.
pub fn after(ms: i32, f: impl FnOnce() + 'static) -> i32 {
    let closure = Closure::once_into_js(f);
    window()
        .set_timeout_with_callback_and_timeout_and_arguments_0(closure.unchecked_ref(), ms)
        .unwrap_or(0)
}

/// Text made safe to place inside HTML markup or a quoted attribute.
pub fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// A weaver-icons icon as inline SVG, or nothing if the name is unknown.
pub fn icon(name: &str) -> String {
    weaver_icons::get(name)
        .map(|icon| {
            icon.svg()
                .size(22.0)
                .stroke_width(2.2)
                .color("currentColor")
                .to_string()
        })
        .unwrap_or_default()
}

/// Draws the icon named by each `data-icon` attribute under `root`.
pub fn fill_icons(root: &Element) {
    let Ok(slots) = root.query_selector_all("[data-icon]") else {
        return;
    };
    for i in 0..slots.length() {
        if let Some(slot) = slots.item(i) {
            let slot: Element = slot.unchecked_into();
            slot.set_inner_html(&icon(&slot.get_attribute("data-icon").unwrap_or_default()));
        }
    }
}

/// The element matching `selector` that an event happened in, for handlers
/// that listen on a container.
pub fn hit(event: &web_sys::Event, selector: &str) -> Option<Element> {
    let target: Element = event.target()?.dyn_into().ok()?;
    target.closest(selector).ok().flatten()
}

pub fn input(name: &str) -> web_sys::HtmlInputElement {
    id(name).unchecked_into()
}

pub fn select(name: &str) -> web_sys::HtmlSelectElement {
    id(name).unchecked_into()
}

/// Marks which button of a group is chosen, by an attribute's value.
pub fn press_only(group: &Element, attribute: &str, value: &str) {
    let children = group.children();
    for i in 0..children.length() {
        if let Some(child) = children.item(i) {
            let on = child.get_attribute(attribute).as_deref() == Some(value);
            attr(&child, "aria-pressed", if on { "true" } else { "false" });
        }
    }
}

/// Goes to another page of the app.
pub fn go(hash: &str) {
    let _ = window().location().set_hash(hash);
}

thread_local! {
    /// Markup last written per element, so unchanged lists are left alone.
    static HTML: std::cell::RefCell<std::collections::HashMap<String, String>> = std::cell::RefCell::default();
}

/// Sets an element's markup, unless it already holds exactly that, so
/// focus, scroll position and running transitions inside it survive.
/// Everything interpolated into `markup` must be escaped.
pub fn set_html(name: &str, markup: String) {
    HTML.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.get(name) != Some(&markup) {
            id(name).set_inner_html(&markup);
            cache.insert(name.to_owned(), markup);
        }
    });
}

/// Makes the next [`set_html`] of this element write, whatever it holds.
pub fn forget_html(name: &str) {
    HTML.with(|cache| cache.borrow_mut().remove(name));
}
