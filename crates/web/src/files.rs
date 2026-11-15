//! The file browser page. It talks to `/api/files`, which confines every
//! path to the folder `hearthd --files` named.

use serde_json::{json, Value};
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::gate::{api, Body};
use crate::{dom, fmt, sheet, with, Ui};

#[derive(Default)]
pub(crate) struct State {
    /// The folder showing, relative to the shared root, without slashes at the ends.
    path: String,
}

/// `name` inside the folder `path`.
fn join(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.to_owned()
    } else {
        format!("{path}/{name}")
    }
}

fn encode(text: &str) -> String {
    js_sys::encode_uri_component(text).into()
}

/// Shows an API failure as a toast.
fn report(reply: Result<(u16, Value), ()>, failed: &str) -> bool {
    let message = match reply {
        Ok((200, _)) => return true,
        Ok((_, body)) => body["error"].as_str().unwrap_or(failed).to_owned(),
        Err(()) => "Can't reach the server.".to_owned(),
    };
    with(|ui| ui.say(&message, None));
    false
}

impl Ui {
    /// Loads the folder the address names.
    pub(crate) fn open_files(&mut self) {
        self.files.path = self.arg.trim_matches('/').to_owned();
        let path = self.files.path.clone();
        spawn_local(async move {
            let reply = api(
                "GET",
                &format!("/api/files?path={}", encode(&path)),
                Body::None,
            )
            .await;
            match reply {
                Ok((200, listing)) => with(|ui| ui.render_files(&path, &listing)),
                other => {
                    report(other, "That folder could not be opened.");
                    // A folder that vanished: go back to the top.
                    if !path.is_empty() {
                        dom::go("files");
                    }
                }
            }
        });
    }

    fn render_files(&mut self, path: &str, listing: &Value) {
        // The page may have moved on while the request was out.
        if self.page != "files" || self.files.path != path {
            return;
        }
        let root = listing["root"].as_str().unwrap_or("Files");
        let mut crumbs = format!(r##"<a href="#files">{}</a>"##, dom::esc(root));
        let mut so_far = String::new();
        for part in path.split('/').filter(|p| !p.is_empty()) {
            so_far = join(&so_far, part);
            crumbs.push_str(&format!(
                r##"<span aria-hidden="true">/</span><a href="#files/{}">{}</a>"##,
                dom::esc(&so_far),
                dom::esc(part)
            ));
        }
        self.html("files-crumbs", crumbs);

        let entries = listing["entries"].as_array().cloned().unwrap_or_default();
        let mut rows = String::new();
        for entry in &entries {
            let name = entry["name"].as_str().unwrap_or_default();
            let full = join(path, name);
            let is_dir = entry["dir"] == true;
            let link = if is_dir {
                format!(
                    r##"<a href="#files/{}">{}</a>"##,
                    dom::esc(&full),
                    dom::esc(name)
                )
            } else {
                format!(
                    r#"<a href="/api/files/raw?path={}" download>{}</a>"#,
                    encode(&full),
                    dom::esc(name)
                )
            };
            rows.push_str(&format!(
                r#"<div class="file"><span class="icon" aria-hidden="true">{}</span>{link}<span class="meta">{}</span><span class="meta">{}</span><span><button class="icon-btn" data-rename="{attr}" aria-label="Rename {attr}" type="button">{}</button><button class="icon-btn" data-delete="{attr}" aria-label="Delete {attr}" type="button">{}</button></span></div>"#,
                dom::icon(if is_dir { "folder" } else { "file" }),
                if is_dir { String::new() } else { fmt::size(entry["size"].as_u64().unwrap_or(0)) },
                fmt::day_time(entry["modified"].as_u64().unwrap_or(0)),
                dom::icon("pencil"),
                dom::icon("trash-2"),
                attr = dom::esc(name),
            ));
        }
        dom::id("files-empty").set_hidden(!entries.is_empty());
        self.html("files-list", rows);
    }

    /// Runs one change on the server, then reloads the folder.
    fn files_do(&mut self, action: Value, failed: &'static str) {
        spawn_local(async move {
            if report(api("POST", "/api/files", Body::Json(action)).await, failed) {
                with(|ui| ui.open_files());
            }
        });
    }
}

/// Uploads the chosen files one after another into the folder showing.
fn upload(files: web_sys::FileList) {
    let mut folder = String::new();
    with(|ui| folder.clone_from(&ui.files.path));
    spawn_local(async move {
        let total = files.length();
        let mut sent = 0;
        for i in 0..total {
            let Some(file) = files.get(i) else { continue };
            let name = file.name();
            with(|ui| ui.say(&format!("Uploading {name} ({} of {total})", i + 1), None));
            let url = format!("/api/files/raw?path={}", encode(&join(&folder, &name)));
            if !report(
                api("POST", &url, Body::Raw(file.into())).await,
                "The upload failed.",
            ) {
                break;
            }
            sent += 1;
        }
        if sent == total {
            with(|ui| {
                ui.say(
                    &format!("Uploaded {}", fmt::plural(sent as usize, "file")),
                    None,
                )
            });
        }
        with(|ui| ui.open_files());
    });
}

pub(crate) fn wire() {
    dom::listen_forever(&dom::id("files-list"), "click", |e: web_sys::Event| {
        let named =
            |attr: &str| dom::hit(&e, &format!("[{attr}]")).and_then(|b| b.get_attribute(attr));
        if let Some(name) = named("data-delete") {
            let body = format!(
                "<p>{} will be deleted for good. A folder goes with everything in it.</p>",
                dom::esc(&name)
            );
            sheet::ask(
                &format!("Delete {name}?"),
                &body,
                "Delete",
                true,
                move || {
                    with(|ui| {
                        let path = join(&ui.files.path, &name);
                        ui.files_do(
                            json!({ "op": "delete", "path": path }),
                            "It was not deleted.",
                        );
                    });
                },
            );
        } else if let Some(name) = named("data-rename") {
            sheet::ask_text("Rename", "New name", &name.clone(), "Rename", move |to| {
                with(|ui| {
                    let (from, to) = (join(&ui.files.path, &name), join(&ui.files.path, &to));
                    ui.files_do(
                        json!({ "op": "rename", "path": from, "to": to }),
                        "It was not renamed.",
                    );
                });
            });
        }
    });
    dom::listen_forever(&dom::id("files-mkdir"), "click", |_: web_sys::Event| {
        sheet::ask_text("New folder", "Name", "", "Create", |name| {
            with(|ui| {
                let path = join(&ui.files.path, &name);
                ui.files_do(
                    json!({ "op": "mkdir", "path": path }),
                    "The folder was not created.",
                );
            });
        });
    });
    dom::listen_forever(&dom::id("files-input"), "change", |e: web_sys::Event| {
        let Some(input) = e
            .target()
            .and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok())
        else {
            return;
        };
        if let Some(files) = input.files().filter(|f| f.length() > 0) {
            upload(files);
        }
        // So choosing the same file again still fires a change.
        input.set_value("");
    });
}
