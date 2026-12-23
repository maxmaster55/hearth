//! The app store page, and the compose editor it shares with the app page.

use hearth_proto::{ClientMsg, Source, StoreApp};

use crate::{dom, fmt, sheet, tiles, with, Ui};

/// Why a compose file was asked for.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Purpose {
    Install,
    Edit,
    /// A pasted file or `docker run` line, or a clone, as a new app.
    Custom,
}

#[derive(Default)]
pub(crate) struct State {
    apps: Vec<StoreApp>,
    sources: Vec<Source>,
    /// The category chip in force; `All` for every category.
    filter: String,
    /// The store pill in force; `All` for every store.
    store: String,
    /// What was typed into the search box.
    query: String,
}

impl State {
    /// Nothing filtered, nothing typed.
    fn clear_filters(&mut self) {
        self.filter = "All".into();
        self.store = "All".into();
        self.query.clear();
    }

    fn filtered(&self) -> bool {
        !self.query.trim().is_empty() || self.filter != "All" || self.store != "All"
    }
}

/// Whether `app` answers `query`, which is already lowercase.
fn answers(app: &StoreApp, query: &str) -> bool {
    let haystack = [
        app.name.as_str(),
        app.tagline.as_str(),
        app.description.as_str(),
        app.category.as_str(),
        app.id.as_str(),
    ]
    .join(" ")
        + " "
        + &app.sources.join(" ");
    haystack.to_lowercase().contains(query)
}

impl Ui {
    pub(crate) fn open_store(&mut self) {
        self.send(&ClientMsg::Store);
    }

    pub(crate) fn on_store(&mut self, apps: Vec<StoreApp>, sources: Vec<Source>) {
        self.store.apps = apps;
        self.store.sources = sources;
        self.render_store();
        self.render_sources();
    }

    /// The stores the catalog comes from, each with what it offers and,
    /// for an added one, a remove button.
    fn render_sources(&mut self) {
        let mut rows = String::new();
        for source in &self.store.sources {
            let mut about = format!(
                "{} {}",
                source.apps,
                if source.apps == 1 { "app" } else { "apps" }
            );
            if source.builtin {
                about.push_str(", bundled with Hearth");
            }
            if !source.error.is_empty() {
                about.push_str(&format!(". Last refresh failed: {}", source.error));
            } else if source.fetched_at.is_none() && source.location.starts_with("https://") {
                about.push_str(". Not downloaded yet");
            }
            let remove = if source.builtin {
                String::new()
            } else {
                format!(
                    r#"<button class="more" data-remove-source="{}" data-name="{}" type="button">Remove</button>"#,
                    source.id,
                    dom::esc(&source.name)
                )
            };
            rows.push_str(&format!(
                r#"<div class="source"><div><div class="tile-name">{}</div><p class="path"><code>{}</code></p><p>{}</p></div>{remove}</div>"#,
                dom::esc(&source.name),
                dom::esc(&source.location),
                dom::esc(&about),
            ));
        }
        self.html("store-sources", rows);
    }

    /// Every store the page can filter by: the ones hearthd reports, then
    /// any name an app says it came from.
    fn store_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .store
            .sources
            .iter()
            .filter(|s| s.apps > 0 || s.builtin)
            .map(|s| s.name.clone())
            .collect();
        for app in &self.store.apps {
            for name in &app.sources {
                if !name.is_empty() && !names.contains(name) {
                    names.push(name.clone());
                }
            }
        }
        names
    }

    fn render_store(&mut self) {
        let mut categories: Vec<&str> = self
            .store
            .apps
            .iter()
            .map(|a| a.category.as_str())
            .collect();
        categories.sort_unstable();
        categories.dedup();
        if !categories.contains(&self.store.filter.as_str()) {
            self.store.filter = "All".into();
        }

        // Category chips, the current one swollen so the row reads as one control.
        let chip = |name: &str, on: bool| {
            format!(
                r#"<button class="filter" data-filter="{0}" aria-pressed="{on}">{0}</button>"#,
                dom::esc(name)
            )
        };
        let mut chips = chip("All", self.store.filter == "All");
        for category in &categories {
            chips.push_str(&chip(category, self.store.filter == *category));
        }
        self.html(
            "store-filters",
            if categories.len() > 1 {
                chips
            } else {
                String::new()
            },
        );

        // Store pills, each with how many apps it offers.
        let names = self.store_names();
        // With one store there are no pills, and nothing to filter by.
        if names.len() < 2 || !names.contains(&self.store.store) {
            self.store.store = "All".into();
        }
        let pills = if names.len() > 1 {
            let pill = |label: &str, value: &str, on: bool| {
                format!(
                    r#"<button class="filter pill" data-store="{0}" aria-pressed="{on}">{1}</button>"#,
                    dom::esc(value),
                    dom::esc(label)
                )
            };
            let mut markup = pill("All stores", "All", self.store.store == "All");
            for name in &names {
                let count = self
                    .store
                    .apps
                    .iter()
                    .filter(|a| a.sources.iter().any(|s| s == name))
                    .count();
                markup.push_str(&pill(
                    &format!("{name}  {count}"),
                    name,
                    self.store.store == *name,
                ));
            }
            markup
        } else {
            String::new()
        };
        self.html("store-pills", pills);

        // The apps that survive the search, the store pill and the category chip.
        let query = self.store.query.trim().to_lowercase();
        let mut cards = String::new();
        let mut shown = 0usize;
        for (index, app) in self.store.apps.iter().enumerate() {
            if self.store.filter != "All" && app.category != self.store.filter {
                continue;
            }
            if self.store.store != "All" && !app.sources.iter().any(|s| s == &self.store.store) {
                continue;
            }
            if !query.is_empty() && !answers(app, &query) {
                continue;
            }
            shown += 1;

            let mut about = dom::esc(&app.tagline);
            if app.sources.len() > 1 {
                about.push_str(&format!("<br>From {}", dom::esc(&app.sources.join(", "))));
            }
            let recommended = if app.recommended {
                r#"<span class="badge rec">Recommended</span>"#.to_owned()
            } else {
                String::new()
            };
            // Which store it is from only says something when there are several.
            let from = app
                .sources
                .first()
                .filter(|_| self.store.sources.len() > 1)
                .map(|s| {
                    format!(
                        r#"<span class="badge from">{}</span>"#,
                        dom::esc(s)
                    )
                })
                .unwrap_or_default();
            let installed = if app.installed {
                format!(
                    r##"<a class="more" href="#app/{}">Installed</a>"##,
                    dom::esc(&app.id)
                )
            } else {
                String::new()
            };
            let action = if !app.unavailable.is_empty() {
                format!("{installed}<p>{}</p>", dom::esc(&app.unavailable))
            } else if app.installed {
                installed
            } else {
                let note = if app.engine_note.is_empty() {
                    String::new()
                } else {
                    format!("<p>{}</p>", dom::esc(&app.engine_note))
                };
                format!(
                    r#"{note}<button class="primary small" data-install="{}" type="button">Install</button>"#,
                    dom::esc(&app.id)
                )
            };
            cards.push_str(&format!(
                r#"<article class="tile"><div class="tile-top"><span class="mini t{}" aria-hidden="true">{}</span><span class="state">{}</span></div><div class="tile-body"><div class="tile-name">{}</div><p>{}</p></div><div class="tile-foot">{from}{recommended}</div>{action}</article>"#,
                index % 4,
                tiles::mark(&app.name, app.icon.as_deref()),
                dom::esc(&app.category),
                dom::esc(&app.name),
                about,
            ));
        }
        self.html("store-grid", cards);

        // What the search left, in words.
        let total = self.store.apps.len();
        let count = if total == 0 {
            "No apps yet".to_owned()
        } else if self.store.filtered() {
            format!(
                "Showing {shown} of {total} {}",
                if total == 1 { "app" } else { "apps" }
            )
        } else {
            format!(
                "{} from {}",
                fmt::plural(total, "app"),
                fmt::plural(self.store_names().len().max(1), "store")
            )
        };
        self.html("store-count", count);

        let empty = total == 0 || shown == 0;
        dom::id("store-empty").set_hidden(!empty);
        if empty {
            let text = if total == 0 {
                "The catalog is empty. Point hearthd at a store with Add a store."
            } else {
                "No apps match that search."
            };
            self.html("store-empty-text", text.to_owned());
            dom::id("store-empty-clear").set_hidden(total == 0);
        }
        dom::id("store-clear").set_hidden(self.store.query.is_empty());
    }

    /// A compose file arrived: open the editor for whatever asked for it.
    pub(crate) fn on_compose(&mut self, id: String, text: String, path: String) {
        let Some(purpose) = self.compose_for.take() else {
            return;
        };
        let (title, intro, ok) = match purpose {
            Purpose::Install => {
                let app = self.store.apps.iter().find(|a| a.id == id);
                let name = app.map_or(id.as_str(), |a| a.name.as_str());
                let about = app.map(|a| a.description.as_str()).unwrap_or_default();
                // Tips from the file, then which engine will run it.
                let tips: String = app
                    .into_iter()
                    .flat_map(|a| [a.tips.as_str(), a.engine_note.as_str()])
                    .filter(|text| !text.is_empty())
                    .map(|text| format!("<p>{}</p>", dom::esc(text)))
                    .collect();
                (
                    format!("Install {name}"),
                    format!("<p>{}</p>{tips}<p>This is the compose file that will be written. Change ports, folders or passwords here before installing.</p>", dom::esc(about)),
                    "Install",
                )
            }
            Purpose::Custom => (
                format!("Install {id}"),
                "<p>This is the compose file that will be written. Check the image, ports and folders, then install. A missing folder is created only inside the data root or the app's own folder. A run line's --name becomes the app's name; its container is named by the app.</p>".to_owned(),
                "Install",
            ),
            Purpose::Edit => (
                "Edit compose file".to_owned(),
                "<p>Saving applies the file straight away: containers whose settings changed are recreated.</p>".to_owned(),
                "Save and apply",
            ),
        };
        let body = format!(
            r#"{intro}<p class="path"><code>{}</code></p><textarea id="sheet-compose" spellcheck="false" aria-label="Compose file">{}</textarea>"#,
            dom::esc(&path),
            dom::esc(&text)
        );
        sheet::ask(&title, &body, ok, false, move || {
            let text = dom::id("sheet-compose").unchecked_text();
            with(|ui| {
                ui.request(match purpose {
                    Purpose::Install => ClientMsg::Install { id, compose: text },
                    Purpose::Custom => ClientMsg::InstallCustom { name: id, text },
                    Purpose::Edit => ClientMsg::SaveCompose { id, text },
                })
            });
        });
    }
}

/// The current value of a textarea.
trait TextValue {
    fn unchecked_text(&self) -> String;
}

impl TextValue for web_sys::HtmlElement {
    fn unchecked_text(&self) -> String {
        js_sys::Reflect::get(self, &"value".into())
            .ok()
            .and_then(|v| v.as_string())
            .unwrap_or_default()
    }
}

/// Asks for a compose file or a `docker run` line, and shows what it
/// would install.
fn ask_custom() {
    let body = r#"<p>Paste a compose file, or one <code>docker run</code> line. You will see the compose file before anything is installed.</p>
<label class="field">Name (optional for a run line with --name, or a file with name:)<input id="sheet-input" type="text" autocomplete="off"></label>
<textarea id="sheet-compose" spellcheck="false" aria-label="Compose file or docker run line" placeholder="docker run -d --name whoami -p 8000:80 traefik/whoami"></textarea>"#;
    sheet::ask("Custom install", body, "Preview", false, || {
        let name = dom::input("sheet-input").value().trim().to_owned();
        let text = dom::id("sheet-compose").unchecked_text();
        if text.trim().is_empty() {
            return;
        }
        with(|ui| {
            ui.compose_for = Some(Purpose::Custom);
            ui.request(ClientMsg::PreviewCustom { name, text });
        });
    });
}

/// Typing in the box narrows the page as it goes: one `input` listener,
/// no request to the server.
fn on_search() {
    let query = dom::input("store-search").value();
    with(|ui| {
        if ui.store.query == query {
            return;
        }
        ui.store.query = query;
        ui.render_store();
    });
}

/// The store page is the only one that has a search box, so the shortcuts
/// check that it is on screen before taking the key.
fn store_page_shown() -> bool {
    dom::doc()
        .query_selector(r#".page[data-page="store"]:not([hidden])"#)
        .ok()
        .flatten()
        .is_some()
}

/// True while the caret is somewhere a key is a character, not a command.
fn caret_is_typing() -> bool {
    let Some(active) = dom::doc().active_element() else {
        return false;
    };
    let tag = active.tag_name().to_lowercase();
    tag == "input"
        || tag == "textarea"
        || tag == "select"
        || active
            .get_attribute("contenteditable")
            .map(|v| v != "false")
            .unwrap_or(false)
}

pub(crate) fn wire() {
    dom::listen_forever(&dom::id("store-custom"), "click", |_: web_sys::Event| {
        ask_custom()
    });
    dom::listen_forever(&dom::id("store-add"), "click", |_: web_sys::Event| {
        sheet::ask_text(
            "Add a store",
            "The https:// URL of a store zip, such as a CasaOS app store, or the full path of a folder on the server",
            "",
            "Add",
            |location| with(|ui| ui.request(ClientMsg::AddSource { location })),
        );
    });
    dom::listen_forever(&dom::id("store-refresh"), "click", |_: web_sys::Event| {
        with(|ui| ui.request(ClientMsg::RefreshSources));
    });

    // Search: as you type, and the two keys people expect in a search box.
    dom::listen_forever(&dom::id("store-search"), "input", |_: web_sys::Event| {
        on_search()
    });
    dom::listen_forever(&dom::id("store-search"), "keydown", |e: web_sys::KeyboardEvent| {
        if e.key() == "Escape" {
            e.prevent_default();
            dom::input("store-search").set_value("");
            on_search();
        }
    });
    let clear = |_: web_sys::Event| {
        dom::input("store-search").set_value("");
        on_search();
        let _ = dom::id("store-search").focus();
    };
    dom::listen_forever(&dom::id("store-clear"), "click", clear);
    dom::listen_forever(&dom::id("store-empty-clear"), "click", |_: web_sys::Event| {
        with(|ui| {
            ui.store.clear_filters();
            dom::input("store-search").set_value("");
            ui.render_store();
        });
    });
    dom::listen_forever(&dom::window(), "keydown", |e: web_sys::KeyboardEvent| {
        if e.key() == "/" && !caret_is_typing() && store_page_shown() {
            e.prevent_default();
            let _ = dom::id("store-search").focus();
            let _ = dom::input("store-search").select();
        }
    });

    dom::listen_forever(&dom::id("store-sources"), "click", |e: web_sys::Event| {
        let Some(button) = dom::hit(&e, "[data-remove-source]") else {
            return;
        };
        let id = button
            .get_attribute("data-remove-source")
            .and_then(|id| id.parse::<i64>().ok());
        let name = button.get_attribute("data-name").unwrap_or_default();
        if let Some(id) = id {
            sheet::ask(
                &format!("Remove {name}?"),
                "<p>Its apps leave the store. Apps you installed from it keep running and keep their files.</p>",
                "Remove",
                true,
                move || with(|ui| ui.request(ClientMsg::RemoveSource { id })),
            );
        }
    });
    dom::listen_forever(&dom::id("store-grid"), "click", |e: web_sys::Event| {
        if let Some(id) =
            dom::hit(&e, "[data-install]").and_then(|b| b.get_attribute("data-install"))
        {
            with(|ui| {
                ui.compose_for = Some(Purpose::Install);
                ui.request(ClientMsg::GetCompose { id, store: true });
            });
        }
    });
    dom::listen_forever(&dom::id("store-filters"), "click", |e: web_sys::Event| {
        if let Some(name) =
            dom::hit(&e, "[data-filter]").and_then(|b| b.get_attribute("data-filter"))
        {
            with(|ui| {
                ui.store.filter = name;
                ui.render_store();
            });
        }
    });
    dom::listen_forever(&dom::id("store-pills"), "click", |e: web_sys::Event| {
        if let Some(name) =
            dom::hit(&e, "[data-store]").and_then(|b| b.get_attribute("data-store"))
        {
            with(|ui| {
                ui.store.store = name;
                ui.render_store();
            });
        }
    });
}
