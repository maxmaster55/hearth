//! Colour themes: instant, and remembered on this device. Until one is
//! picked, the page follows the system: Night when it asks for dark.

use wasm_bindgen::JsCast;
use web_sys::Element;

use crate::dom;

pub const THEMES: [&str; 6] = [
    "th-op",
    "th-op-night",
    "th-lagoon",
    "th-grape",
    "th-tangerine",
    "th-night",
];
const DARK: &str = "th-op-night";

fn apply(name: &str) {
    let root = dom::doc().document_element().expect("has a root");
    for theme in THEMES {
        dom::toggle_class(&root, theme, theme == name);
    }
    if let Ok(Some(meta)) = dom::doc().query_selector(r#"meta[name="theme-color"]"#) {
        let colour = match name {
            "th-op" => "#E9E7E2",
            "th-op-night" => "#0D0D0C",
            "th-lagoon" => "#f4fafb",
            "th-grape" => "#fdf7ff",
            "th-tangerine" => "#fff8f4",
            _ => "#0f1416",
        };
        dom::attr(&meta, "content", colour);
    }
    for button in buttons() {
        let on = button.get_attribute("data-theme").as_deref() == Some(name);
        dom::attr(&button, "aria-pressed", if on { "true" } else { "false" });
    }
}

fn buttons() -> Vec<Element> {
    let Ok(nodes) = dom::doc().query_selector_all(".theme") else {
        return Vec::new();
    };
    (0..nodes.length())
        .filter_map(|i| nodes.item(i))
        .map(|node| node.unchecked_into())
        .collect()
}

/// Applies the saved theme and wires the `.theme` buttons. `key` is where
/// the choice is stored; `light` is the theme used when the system is not
/// asking for dark. `changed` runs after a new theme is applied, to repaint
/// what is not drawn by the stylesheet.
pub fn wire(key: &'static str, light: &'static str, changed: fn()) {
    let window = dom::window();
    let storage = window.local_storage().ok().flatten();
    let saved = storage
        .as_ref()
        .and_then(|s| s.get_item(key).ok().flatten())
        .filter(|name| THEMES.contains(&name.as_str()));
    let wants_dark = window
        .match_media("(prefers-color-scheme: dark)")
        .ok()
        .flatten()
        .is_some_and(|query| query.matches());
    apply(
        saved
            .as_deref()
            .unwrap_or(if wants_dark { DARK } else { light }),
    );
    for button in buttons() {
        let name = button.get_attribute("data-theme").unwrap_or_default();
        let storage = storage.clone();
        dom::listen_forever(&button, "click", move |_: web_sys::Event| {
            apply(&name);
            changed();
            if let Some(storage) = &storage {
                let _ = storage.set_item(key, &name);
            }
        });
    }
}
