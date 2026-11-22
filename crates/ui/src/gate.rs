//! The login and first-run screens, and the session check that decides
//! whether to show them. The page supplies the elements (`gate`, `shell`,
//! `gate-form` and its fields) and the app supplies [`Hooks`]. A page with
//! a `gate-name` field logs in by name as well as password.

use std::cell::Cell;

use serde_json::json;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;
use web_sys::{HtmlElement, HtmlInputElement};

use crate::dom;
use crate::http::{api, Body};

/// What the gate needs from the app around it.
#[derive(Clone, Copy)]
pub struct Hooks {
    /// What is being managed, as the person would say it: "server".
    pub thing: &'static str,
    /// The program to check on when nothing answers.
    pub daemon: &'static str,
    /// Logged in: open the connection.
    pub enter: fn(),
    /// The session check got no answer: show the offline state and retry.
    pub unreachable: fn(),
    /// Animate the form in.
    pub appear: fn(HtmlElement),
    /// Shake the form after a refusal.
    pub nudge: fn(),
    pub say: fn(&str),
    /// Logged out: close the connection.
    pub leave: fn(),
}

thread_local! {
    static HOOKS: Cell<Option<Hooks>> = const { Cell::new(None) };
}

fn hooks() -> Hooks {
    HOOKS.get().expect("gate::init runs first")
}

pub fn init(hooks: Hooks) {
    HOOKS.set(Some(hooks));
}

/// Asks the server who we are, then shows the app, the login screen or the
/// first-run screen. Also runs after the socket drops, because an expired
/// session looks the same as a lost connection from the socket's side.
pub fn boot() {
    spawn_local(async {
        match api("GET", "/api/session", Body::None).await {
            Ok((200, session)) => {
                if session["authed"] == true {
                    show_app();
                    (hooks().enter)();
                } else {
                    show_gate(session["setup"] == true, session["needs_code"] == true);
                }
            }
            _ => {
                // No answer: show the app with its "can't reach" story and keep trying.
                show_app();
                (hooks().unreachable)();
            }
        }
    });
}

/// The name field, on a page whose app has named accounts.
fn name_field() -> Option<HtmlInputElement> {
    dom::doc()
        .get_element_by_id("gate-name")
        .map(|e| e.unchecked_into())
}

fn show_app() {
    dom::id("gate").set_hidden(true);
    dom::id("shell").set_hidden(false);
}

fn show_gate(setup: bool, needs_code: bool) {
    let gate = dom::id("gate");
    let was_hidden = gate.hidden();
    dom::id("shell").set_hidden(true);
    gate.set_hidden(false);
    dom::attr(
        &dom::id("gate-form"),
        "data-mode",
        if setup { "setup" } else { "login" },
    );
    let Hooks { thing, daemon, .. } = hooks();
    let (title, text, button, autocomplete) = if setup {
        (
            "Set a password.",
            if needs_code {
                format!("This {thing} has no password yet. Choose one, and enter the setup code {daemon} printed when it started.")
            } else {
                format!("This {thing} has no password yet. Choose one to protect it; you will need it on every device.")
            },
            "Set password",
            "new-password",
        )
    } else {
        (
            "Welcome back.",
            if name_field().is_some() {
                format!("Enter your name and password to manage this {thing}.")
            } else {
                format!("Enter your password to manage this {thing}.")
            },
            "Log in",
            "current-password",
        )
    };
    dom::text(&dom::id("gate-title"), title);
    dom::text(&dom::id("gate-text"), &text);
    dom::text(&dom::id("gate-submit"), button);
    dom::id("gate-code-field").set_hidden(!(setup && needs_code));
    let password = dom::id("gate-password");
    dom::attr(&password, "autocomplete", autocomplete);
    dom::id("gate-error").set_hidden(true);
    let name = name_field();
    if let Some(name) = &name {
        // The first person is named for them; they can change it.
        if setup && name.value().is_empty() {
            name.set_value("admin");
        }
    }
    if was_hidden {
        (hooks().appear)(dom::id("gate-form"));
        let first = if setup && needs_code {
            dom::id("gate-code")
        } else {
            match name.filter(|n| !setup && n.value().is_empty()) {
                Some(name) => name.unchecked_into(),
                None => password,
            }
        };
        let _ = first.focus();
    }
}

fn input(id: &str) -> HtmlInputElement {
    dom::id(id).unchecked_into()
}

fn refuse(message: &str) {
    let error = dom::id("gate-error");
    dom::text(&error, message);
    error.set_hidden(false);
    (hooks().nudge)();
    let _ = dom::id("gate-password").focus();
}

/// The form was submitted: log in, or set the first password.
pub fn submit() {
    let setup = dom::id("gate-form").get_attribute("data-mode").as_deref() == Some("setup");
    let password = input("gate-password").value();
    if password.is_empty() {
        return refuse("Enter a password.");
    }
    if setup && password.chars().count() < 8 {
        return refuse("Use at least 8 characters.");
    }
    let name = name_field()
        // Names are lowercase; a phone may have capitalised the first letter.
        .map(|n| n.value().trim().to_lowercase())
        .unwrap_or_default();
    let (path, body) = if setup {
        (
            "/api/setup",
            json!({ "name": name, "password": password, "code": input("gate-code").value() }),
        )
    } else {
        ("/api/login", json!({ "name": name, "password": password }))
    };
    let button = dom::id("gate-submit");
    dom::attr(&button, "disabled", "");
    spawn_local(async move {
        let result = api("POST", path, Body::Json(body)).await;
        let _ = button.remove_attribute("disabled");
        match result {
            Ok((200, _)) => {
                input("gate-password").set_value("");
                input("gate-code").set_value("");
                show_app();
                (hooks().enter)();
            }
            Ok((_, reply)) => refuse(
                reply["error"]
                    .as_str()
                    .unwrap_or("That did not work. Try again."),
            ),
            Err(()) => refuse(&format!(
                "Can't reach the {}. Check that {} is running, then try again.",
                hooks().thing,
                hooks().daemon
            )),
        }
    });
}

pub fn log_out() {
    spawn_local(async {
        if api("POST", "/api/logout", Body::None).await.is_err() {
            (hooks().say)("Can't reach it, so you are still logged in.");
            return;
        }
        // Closing the socket is enough: its close handler re-checks the
        // session, finds none, and shows the login screen.
        (hooks().leave)();
        show_gate(false, false);
    });
}

/// Changes the password from the fields `password-current` and
/// `password-new`, reporting problems in `password-note`.
pub fn change_password() {
    let (current, new) = (
        input("password-current").value(),
        input("password-new").value(),
    );
    let note = |text: &str| {
        let element = dom::id("password-note");
        dom::text(&element, text);
        element.set_hidden(false);
    };
    if new.chars().count() < 8 {
        return note("Use at least 8 characters for the new password.");
    }
    spawn_local(async move {
        let reply = api(
            "POST",
            "/api/password",
            Body::Json(json!({ "current": current, "new": new })),
        )
        .await;
        match reply {
            Ok((200, _)) => {
                input("password-current").set_value("");
                input("password-new").set_value("");
                dom::id("password-note").set_hidden(true);
                (hooks().say)("Password changed. Other devices were logged out.");
            }
            Ok((_, body)) => note(
                body["error"]
                    .as_str()
                    .unwrap_or("The password was not changed."),
            ),
            Err(()) => note(&format!("Can't reach the {}.", hooks().thing)),
        }
    });
}
