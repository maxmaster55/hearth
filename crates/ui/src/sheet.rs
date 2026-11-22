//! One dialog for every question the app asks: confirm a removal, name a
//! folder, edit a compose file. It is a native `<dialog>`, so focus is
//! trapped and Escape cancels without any code here.

use std::cell::RefCell;

use wasm_bindgen::JsCast;
use web_sys::HtmlDialogElement;

use crate::dom;

thread_local! {
    static ON_OK: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
}

fn dialog() -> HtmlDialogElement {
    dom::id("sheet").unchecked_into()
}

/// Shows the sheet. `body` is markup; anything from outside must already be
/// escaped. `on_ok` runs if the person confirms, while the body is still in
/// the page, so it can read the fields.
pub fn ask(title: &str, body: &str, ok_label: &str, danger: bool, on_ok: impl FnOnce() + 'static) {
    dom::text(&dom::id("sheet-title"), title);
    dom::id("sheet-body").set_inner_html(body);
    let ok = dom::id("sheet-ok");
    dom::text(&ok, ok_label);
    dom::toggle_class(&ok, "danger", danger);
    ON_OK.with(|slot| *slot.borrow_mut() = Some(Box::new(on_ok)));
    let dialog = dialog();
    dialog.set_return_value("cancel");
    if !dialog.open() {
        let _ = dialog.show_modal();
    }
}

/// Asks for one line of text.
pub fn ask_text(
    title: &str,
    label: &str,
    value: &str,
    ok_label: &str,
    on_ok: impl FnOnce(String) + 'static,
) {
    let body = format!(
        r#"<label class="field">{}<input id="sheet-input" type="text" value="{}" autocomplete="off" required></label>"#,
        dom::esc(label),
        dom::esc(value)
    );
    ask(title, &body, ok_label, false, move || {
        let text = dom::input("sheet-input").value().trim().to_owned();
        if !text.is_empty() {
            on_ok(text);
        }
    });
}

/// Call once at start.
pub fn wire() {
    dom::listen_forever(&dom::id("sheet"), "close", |_: web_sys::Event| {
        // The close event comes a moment after the close. If another
        // question was asked in that moment, it is not this one's to clear.
        if dialog().open() {
            return;
        }
        let confirmed = dialog().return_value() == "ok";
        let action = ON_OK.with(|slot| slot.borrow_mut().take());
        if let (true, Some(action)) = (confirmed, action) {
            action();
        }
        // The action may have asked the next question already.
        if !dialog().open() {
            dom::id("sheet-body").set_inner_html("");
        }
    });
}
