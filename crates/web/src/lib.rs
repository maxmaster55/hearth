//! Hearth's frontend: Leptos components compiled to WebAssembly. This is the
//! foundation of the port from the weaver frontend; the shell, the theme and
//! page stubs live here, and each page is ported in turn. The old entry and
//! page modules stay in this crate (`legacy.rs` and friends) as the source
//! to port from; they are not compiled while the port is under way.
//!
//! The design system this follows lives on the Doop canvas ChYT58x6F7
//! (pages Hearth and Beacon), mirrored in `web/style.css` tokens.

use leptos::prelude::*;
use wasm_bindgen::prelude::*;

/// Theme id, label, and swatch colour for the rail.
const THEMES: [(&str, &str, &str); 4] = [
    ("th-lagoon", "Lagoon", "#006879"),
    ("th-grape", "Grape", "#6a3fc4"),
    ("th-tangerine", "Tangerine", "#a04100"),
    ("th-night", "Night", "#3b4a50"),
];

const KEY: &str = "hearth-theme";

fn storage() -> Option<web_sys::Storage> {
    web_sys::window().and_then(|w| w.local_storage().ok().flatten())
}

fn initial_theme() -> String {
    let saved = storage()
        .and_then(|s| s.get_item(KEY).ok().flatten())
        .filter(|name| THEMES.iter().any(|(id, ..)| id == name));
    let wants_dark = web_sys::window()
        .and_then(|w| w.match_media("(prefers-color-scheme: dark)").ok().flatten())
        .is_some_and(|q| q.matches());
    saved.unwrap_or_else(|| if wants_dark { "th-night" } else { "th-lagoon" }.to_owned())
}

fn pick(theme: &RwSignal<String>, name: &str) {
    theme.set(name.to_owned());
    if let Some(storage) = storage() {
        let _ = storage.set_item(KEY, name);
    }
}

/// Which page the hash points at: `#home`, `#apps`, `#store`, ...
fn current_page() -> String {
    web_sys::window()
        .and_then(|w| w.location().hash().ok())
        .map(|h| h.trim_start_matches('#').to_owned())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "home".to_owned())
}

const PAGES: [(&str, &str); 7] = [
    ("home", "Home"),
    ("apps", "Apps"),
    ("store", "Store"),
    ("storage", "Storage"),
    ("activity", "Activity"),
    ("files", "Files"),
    ("settings", "Settings"),
];

#[wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(App);
}

#[component]
fn App() -> impl IntoView {
    let theme = RwSignal::new(initial_theme());
    let page = RwSignal::new(current_page());

    Effect::new(move |_| {
        if let Some(root) = web_sys::window()
            .and_then(|w| w.document())
            .and_then(|d| d.document_element())
        {
            let list = root.class_list();
            for (id, ..) in THEMES {
                let _ = list.toggle_with_force(id, id == theme.get());
            }
        }
    });

    let on_hash = window_event_listener(leptos::ev::hashchange, move |_| {
        page.set(current_page());
    });
    on_cleanup(move || on_hash.remove());

    view! {
        <div class="shell">
            <nav class="rail" aria-label="Sections">
                <span class="logo" aria-hidden="true"><span></span><span></span></span>
                {PAGES
                    .into_iter()
                    .map(|(hash, label)| {
                        view! {
                            <a class="nav" class:on=move || page.get() == hash href=format!("#{hash}")>
                                <span class="nav-pill">
                                    <span class="nav-ind"></span>
                                    <span class="icon"></span>
                                </span>
                                {label}
                            </a>
                        }
                    })
                    .collect_view()}
                <div class="themes" role="group" aria-label="Colour theme">
                    {THEMES
                        .into_iter()
                        .map(|(id, label, colour)| {
                            view! {
                                <button
                                    class="theme"
                                    data-theme=id
                                    aria-label=format!("{label} theme")
                                    aria-pressed=move || (theme.get() == id).to_string()
                                    on:click=move |_| pick(&theme, id)
                                >
                                    <span style:background=colour></span>
                                </button>
                            }
                        })
                        .collect_view()}
                </div>
            </nav>
            <main>
                <Page page=page />
            </main>
        </div>
    }
}

/// One page of the app. Home renders the real hero; the rest are stubs that
/// say where the port stands until their weaver version is ported over.
#[component]
fn Page(page: RwSignal<String>) -> impl IntoView {
    view! {
        {move || match page.get().as_str() {
            "home" => view! { <Home /> }.into_any(),
            "apps" => view! { <Stub title="Apps" note="The app grid is being ported to Leptos." /> }.into_any(),
            "store" => view! { <Stub title="Store" note="The store is being ported to Leptos." /> }.into_any(),
            "storage" => view! { <Stub title="Storage" note="Disks and shares are being ported to Leptos." /> }.into_any(),
            "activity" => view! { <Stub title="Activity" note="The activity log is being ported to Leptos." /> }.into_any(),
            "files" => view! { <Stub title="Files" note="The file browser is being ported to Leptos." /> }.into_any(),
            "settings" => view! { <Stub title="Settings" note="Settings are being ported to Leptos." /> }.into_any(),
            _ => view! { <Stub title="Not found" note="Nothing lives at this address." /> }.into_any(),
        }}
    }
}

/// The home page: the status hero is real; the live figures and history
/// come back as the store and chart code are ported.
#[component]
fn Home() -> impl IntoView {
    view! {
        <div class="page" data-page="home">
            <div class="row">
                <section class="hero">
                    <div class="hero-text">
                        <div class="chips">
                            <span class="chip solid"><span class="live" aria-hidden="true"></span><span>"Hearth"</span></span>
                        </div>
                        <h1>"All systems normal"</h1>
                        <p id="status">"Hearth's interface is moving to Leptos; the live figures come back as each page is ported."</p>
                    </div>
                    <div class="mascot-wrap">
                        <span class="mascot-still" aria-hidden="true"></span>
                        <span class="ground" aria-hidden="true"></span>
                    </div>
                </section>
                <section class="cpu" aria-label="CPU">
                    <div class="card-head"><span>"CPU"</span></div>
                    <div class="cpu-num"><span>"–"</span><small>"%"</small></div>
                </section>
            </div>
        </div>
    }
}

/// A page whose port has not landed yet.
#[component]
fn Stub(title: &'static str, note: &'static str) -> impl IntoView {
    view! {
        <div class="page">
            <h1>{title}</h1>
            <section class="panel">
                <h2>"Coming back"</h2>
                <p>{note}</p>
            </section>
        </div>
    }
}
