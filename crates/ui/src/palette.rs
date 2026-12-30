//! The "go to" palette: Ctrl or Cmd with K, then type a name. The page
//! supplies a `<dialog id="palette">` holding `palette-input` and
//! `palette-list`; the app supplies what can be gone to.

use std::cell::RefCell;

use wasm_bindgen::JsCast;
use web_sys::{HtmlDialogElement, KeyboardEvent};

use crate::dom;

/// More than fits, so the list scrolls; enough for every app of a full server.
const SHOWN: usize = 60;

/// A place to go: its label, what kind of thing it is, and its hash.
pub type Item = (String, &'static str, String);

#[derive(Default)]
struct State {
    /// What is listed now.
    items: Vec<Item>,
    selected: usize,
    source: Option<fn() -> Vec<Item>>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
}

fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
    STATE.with(|state| f(&mut state.borrow_mut()))
}

fn dialog() -> HtmlDialogElement {
    dom::id("palette").unchecked_into()
}

fn filter() {
    let query = dom::input("palette-input").value().trim().to_lowercase();
    // Asked for outside the borrow: the source reads the app's own state.
    let all = with(|state| state.source)
        .map(|source| source())
        .unwrap_or_default();
    // Names that start with the query come before ones that only contain it.
    let mut matches: Vec<Item> = all
        .into_iter()
        .filter(|(label, ..)| label.to_lowercase().contains(&query))
        .collect();
    matches.sort_by_key(|(label, ..)| !label.to_lowercase().starts_with(&query));
    matches.truncate(SHOWN);
    with(|state| {
        state.items = matches;
        state.selected = 0;
        state.render();
    });
    // The first one is selected, so it is the one to see.
    dom::id("palette-list").set_scroll_top(0);
}

impl State {
    fn render(&self) {
        let mut markup = String::new();
        for (index, (label, kind, _)) in self.items.iter().enumerate() {
            markup.push_str(&format!(
                r#"<button class="pal" role="option" data-index="{index}" aria-selected="{}" type="button">{}<small>{kind}</small></button>"#,
                index == self.selected,
                dom::esc(label)
            ));
        }
        if markup.is_empty() {
            markup = r#"<p class="empty">Nothing by that name.</p>"#.into();
        }
        dom::set_html("palette-list", markup);
    }
}

fn go(index: usize) {
    if let Some(hash) = with(|state| state.items.get(index).map(|(_, _, hash)| hash.clone())) {
        dom::go(&hash);
    }
    dialog().close();
}

/// Call once at start. `source` lists everything that can be gone to.
pub fn wire(source: fn() -> Vec<Item>) {
    with(|state| state.source = Some(source));
    dom::listen_forever(&dom::window(), "keydown", |e: KeyboardEvent| {
        if (e.ctrl_key() || e.meta_key()) && e.key().eq_ignore_ascii_case("k") {
            e.prevent_default();
            // Not over the login screen, and not over another dialog.
            if dom::id("shell").hidden()
                || dom::doc()
                    .query_selector("dialog[open]")
                    .ok()
                    .flatten()
                    .is_some()
            {
                return;
            }
            dom::input("palette-input").set_value("");
            let _ = dialog().show_modal();
            filter();
        }
    });
    dom::listen_forever(&dom::id("palette-input"), "input", |_: web_sys::Event| {
        filter()
    });
    dom::listen_forever(&dom::id("palette-input"), "keydown", |e: KeyboardEvent| {
        let step: isize = match e.key().as_str() {
            "ArrowDown" => 1,
            "ArrowUp" => -1,
            "Enter" => {
                e.prevent_default();
                return go(with(|state| state.selected));
            }
            _ => return,
        };
        e.prevent_default();
        with(|state| {
            let count = state.items.len() as isize;
            if count > 0 {
                state.selected = (state.selected as isize + step).rem_euclid(count) as usize;
                state.render();
            }
        });
        if let Ok(Some(row)) = dom::id("palette-list").query_selector(r#"[aria-selected="true"]"#) {
            let nearest = web_sys::ScrollIntoViewOptions::new();
            nearest.set_block(web_sys::ScrollLogicalPosition::Nearest);
            nearest.set_behavior(web_sys::ScrollBehavior::Instant);
            row.scroll_into_view_with_scroll_into_view_options(&nearest);
        }
    });
    dom::listen_forever(&dom::id("palette-list"), "click", |e: web_sys::Event| {
        let index = dom::hit(&e, "[data-index]")
            .and_then(|b| b.get_attribute("data-index"))
            .and_then(|i| i.parse().ok());
        if let Some(index) = index {
            go(index);
        }
    });
}
