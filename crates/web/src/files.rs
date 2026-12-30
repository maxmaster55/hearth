//! The file browser page. It talks to `/api/files`, which confines every
//! path to the folder `hearthd --files` named.

use std::collections::BTreeSet;

use serde_json::{json, Value};
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

use crate::gate::{api, Body};
use crate::{dom, fmt, sheet, with, Ui};
use hearth_proto::{ClientMsg, CloudDrive};

/// What a provider is called, from rclone's name for it.
pub(crate) fn provider_title(id: &str) -> &str {
    match id {
        "dropbox" => "Dropbox",
        "drive" => "Google Drive",
        "onedrive" => "OneDrive",
        other => other,
    }
}

#[derive(Default)]
pub(crate) struct State {
    /// The folder showing, relative to the shared root, without slashes at the ends.
    path: String,
    /// Names ticked in the folder showing.
    picked: BTreeSet<String>,
    /// The names in the folder showing, for "select all".
    names: Vec<String>,
    /// The shared root's full path on the server.
    root: String,
    /// Counts what was asked for, listings and searches alike: only the
    /// answer to the latest is shown.
    asked: u64,
    /// The number of the latest listing among those.
    listing: u64,
}

/// Whether the answer to this request is still the one to show.
fn is_latest(asked: u64) -> bool {
    let mut latest = false;
    with(|ui| latest = ui.page == "files" && ui.files.asked == asked);
    latest
}

/// `name` inside the folder `path`.
fn join(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.to_owned()
    } else {
        format!("{path}/{name}")
    }
}

/// The folder a path is in.
fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn encode(text: &str) -> String {
    js_sys::encode_uri_component(text).into()
}

thread_local! {
    /// The root showing: empty for the shared folder, `cloud/<name>` for a
    /// cloud drive. Kept here so every address built below can carry it.
    static PLACE: std::cell::RefCell<String> = std::cell::RefCell::default();
}

fn place() -> String {
    PLACE.with(|p| p.borrow().clone())
}

/// A file API address in the root showing.
fn at(url: String) -> String {
    let place = place();
    if place.is_empty() {
        return url;
    }
    let join = if url.contains('?') { '&' } else { '?' };
    format!("{url}{join}place={}", encode(&place))
}

fn extension(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .unwrap_or_default()
}

/// Pictures the server sends with an image type (no SVG, which can carry script).
fn is_image(name: &str) -> bool {
    matches!(
        extension(name).as_str(),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "avif" | "bmp" | "ico"
    )
}

/// Files that open in the editor instead of downloading.
fn is_text(name: &str) -> bool {
    matches!(
        extension(name).as_str(),
        "txt"
            | "md"
            | "markdown"
            | "json"
            | "yaml"
            | "yml"
            | "toml"
            | "ini"
            | "conf"
            | "cfg"
            | "env"
            | "log"
            | "csv"
            | "tsv"
            | "xml"
            | "html"
            | "css"
            | "js"
            | "ts"
            | "sh"
            | "py"
            | "rs"
            | "go"
            | "properties"
            | "service"
            | "nfo"
            | "srt"
    ) || name.starts_with('.') && !name[1..].contains('.')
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
    /// Offers each mounted cloud drive as a root beside the shared folder.
    pub(crate) fn files_places(&mut self, drives: &[CloudDrive]) {
        let mounted: Vec<&CloudDrive> = drives.iter().filter(|d| d.mounted).collect();
        let showing = place();
        // A drive that went away takes the browser back to the shared folder.
        if !showing.is_empty()
            && !mounted
                .iter()
                .any(|d| format!("cloud/{}", d.name) == showing)
        {
            PLACE.with(|p| p.borrow_mut().clear());
            if self.page == "files" {
                self.open_files();
            }
        }
        let select = dom::id("files-place");
        select.set_hidden(mounted.is_empty());
        let mut options = String::from(r#"<option value="">Shared folder</option>"#);
        for drive in mounted {
            let value = format!("cloud/{}", drive.name);
            options.push_str(&format!(
                r#"<option value="{}"{}>{} ({})</option>"#,
                dom::esc(&value),
                if value == place() { " selected" } else { "" },
                dom::esc(&drive.name),
                dom::esc(provider_title(&drive.provider)),
            ));
        }
        self.html("files-place", options);
    }

    /// Loads the folder the address names.
    pub(crate) fn open_files(&mut self) {
        if self.caps.mount {
            self.load(ClientMsg::Cloud);
        }
        dom::id("files-links").set_hidden(!place().is_empty());
        let path = self.arg.trim_matches('/').to_owned();
        if path != self.files.path {
            self.files.picked.clear();
        }
        self.files.path = path.clone();
        dom::input("files-search").set_value("");
        dom::id("files-clear").set_hidden(true);
        self.files.asked += 1;
        self.files.listing = self.files.asked;
        let asked = self.files.asked;
        spawn_local(async move {
            let reply = api(
                "GET",
                &at(format!("/api/files?path={}", encode(&path))),
                Body::None,
            )
            .await;
            match reply {
                Ok((200, listing)) => with(|ui| ui.render_files(&path, &listing, asked)),
                _ if !is_latest(asked) => {}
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

    fn render_files(&mut self, path: &str, listing: &Value, asked: u64) {
        // The page may have moved on while the request was out.
        if self.page != "files" || self.files.path != path || self.files.listing != asked {
            return;
        }
        let root = listing["root"].as_str().unwrap_or("Files");
        self.files.root = root.to_owned();
        let mut crumbs = format!(r##"<a href="#files">{}</a>"##, dom::esc(root));
        let mut so_far = String::new();
        for part in path.split('/').filter(|p| !p.is_empty()) {
            so_far = join(&so_far, part);
            crumbs.push_str(&format!(
                r##"<span aria-hidden="true">/</span><a href="#files/{}">{}</a>"##,
                // The route is read back with decodeURIComponent, which a
                // bare `%` in a folder's name would break.
                dom::esc(&encode(&so_far)),
                dom::esc(part)
            ));
        }
        self.html("files-crumbs", crumbs);
        // On a phone the path is one line that scrolls: show its end.
        let path_line = dom::id("files-crumbs");
        path_line.set_scroll_left(path_line.scroll_width());
        // A search asked for since then fills the list instead.
        if self.files.asked != asked {
            return;
        }

        let entries = listing["entries"].as_array().cloned().unwrap_or_default();
        self.files.names = entries
            .iter()
            .filter_map(|e| e["name"].as_str().map(str::to_owned))
            .collect();
        let names = &self.files.names;
        self.files.picked.retain(|name| names.contains(name));
        let mut rows = String::new();
        for entry in &entries {
            let name = entry["name"].as_str().unwrap_or_default();
            let is_dir = entry["dir"] == true;
            let size = if is_dir {
                format!(
                    r#"<button class="link" data-size="{}" type="button">Size</button>"#,
                    dom::esc(name)
                )
            } else {
                fmt::size(entry["size"].as_u64().unwrap_or(0))
            };
            rows.push_str(&row(
                path,
                name,
                is_dir,
                Some(self.files.picked.contains(name)),
                &size,
                &fmt::day_time(entry["modified"].as_u64().unwrap_or(0)),
            ));
        }
        dom::id("files-empty").set_hidden(!entries.is_empty());
        dom::text(&dom::id("files-empty"), "This folder is empty.");
        self.html("files-list", rows);
        self.show_picked();
    }

    /// Says how many names are ticked, and offers what can be done to them.
    fn show_picked(&self) {
        let count = self.files.picked.len();
        // The bar stays while there is something to tick, so ticking moves nothing.
        dom::id("files-picked").set_hidden(self.files.names.is_empty());
        dom::id("files-acts").set_hidden(count == 0);
        dom::text(
            &dom::id("files-picked-count"),
            &if count == 0 {
                "Select all".to_owned()
            } else {
                format!("{count} selected")
            },
        );
        let all = dom::input("files-all");
        all.set_checked(count > 0 && count == self.files.names.len());
        all.set_indeterminate(count > 0 && count < self.files.names.len());
    }

    /// The ticked names as paths from the shared root.
    fn picked_paths(&self) -> Vec<String> {
        self.files
            .picked
            .iter()
            .map(|name| join(&self.files.path, name))
            .collect()
    }

    /// Runs one change on the server, then reloads the folder.
    fn files_do(&mut self, action: Value, failed: &'static str) {
        spawn_local(async move {
            // Reload either way: in a selection, some may have worked.
            let worked = report(
                api("POST", &at("/api/files".into()), Body::Json(action)).await,
                failed,
            );
            with(|ui| {
                if worked {
                    ui.files.picked.clear();
                }
                ui.open_files();
            });
        });
    }

    /// Searches names under the folder showing and lists what matched.
    fn search_files(&mut self, query: String) {
        let path = self.files.path.clone();
        self.files.asked += 1;
        let asked = self.files.asked;
        spawn_local(async move {
            let url = at(format!(
                "/api/files/search?q={}&path={}",
                encode(&query),
                encode(&path)
            ));
            let reply = api("GET", &url, Body::None).await;
            // The box may have been emptied while the search ran.
            if !is_latest(asked) {
                return;
            }
            let Ok((200, found)) = reply else {
                report(reply, "The search failed.");
                return;
            };
            with(|ui| {
                ui.files.picked.clear();
                ui.files.names.clear();
                let results = found["results"].as_array().cloned().unwrap_or_default();
                let mut rows = String::new();
                for result in &results {
                    let full = result["path"].as_str().unwrap_or_default();
                    let is_dir = result["dir"] == true;
                    let (folder, name) = full.rsplit_once('/').unwrap_or(("", full));
                    let shown_in = if folder.is_empty() { "/" } else { folder };
                    rows.push_str(&row(folder, name, is_dir, None, "", shown_in));
                }
                let empty = if found["complete"] == false {
                    "Showing the first matches. Type more of the name to narrow it."
                } else {
                    "Nothing here has that in its name."
                };
                let empty_note = dom::id("files-empty");
                dom::text(&empty_note, empty);
                empty_note.set_hidden(!results.is_empty() && found["complete"] != false);
                ui.html("files-list", rows);
                ui.show_picked();
            });
        });
    }
}

/// One line of the list. `folder` is where `name` is; `size` is markup.
/// `picked` is whether its box is ticked, or `None` for no box (search
/// results, which span folders).
fn row(
    folder: &str,
    name: &str,
    is_dir: bool,
    picked: Option<bool>,
    size: &str,
    when: &str,
) -> String {
    let full = join(folder, name);
    let link = if is_dir {
        format!(
            r##"<a href="#files/{}">{}</a>"##,
            dom::esc(&encode(&full)),
            dom::esc(name)
        )
    } else if is_image(name) || is_text(name) {
        format!(
            r#"<button class="link" data-open="{}" type="button">{}</button>"#,
            dom::esc(&full),
            dom::esc(name)
        )
    } else {
        format!(
            r#"<a href="{}" download>{}</a>"#,
            dom::esc(&at(format!("/api/files/raw?path={}", encode(&full)))),
            dom::esc(name)
        )
    };
    let icon = if is_dir {
        "folder"
    } else if is_image(name) {
        "image"
    } else if is_text(name) {
        "file-text"
    } else {
        "file"
    };
    let pick = match picked {
        Some(on) => format!(
            r#"<label class="pick"><input type="checkbox" data-pick="{}" aria-label="Select {}"{}></label>"#,
            dom::esc(name),
            dom::esc(name),
            if on { " checked" } else { "" }
        ),
        None => "<span></span>".to_owned(),
    };
    // Links and network shares are for the shared folder, not a cloud drive.
    let share = if place().is_empty() {
        format!(
            r#"<button class="icon-btn" data-share="{path}"{dir} aria-label="Share {attr}" type="button">{}<span class="word">Share</span></button>"#,
            dom::icon("link"),
            attr = dom::esc(name),
            path = dom::esc(&full),
            dir = if is_dir { r#" data-dir="""# } else { "" },
        )
    } else {
        String::new()
    };
    format!(
        r#"<div class="file">{pick}<span class="icon" aria-hidden="true">{}</span>{link}<span class="meta size">{size}</span><span class="meta when">{}</span><button class="icon-btn file-more" data-more aria-expanded="false" aria-label="What to do with {attr}" type="button">{}</button><span class="file-acts">{share}<button class="icon-btn" data-rename="{path}" aria-label="Rename {attr}" type="button">{}<span class="word">Rename</span></button><button class="icon-btn" data-delete="{path}" aria-label="Delete {attr}" type="button">{}<span class="word">Delete</span></button></span></div>"#,
        dom::icon(icon),
        dom::esc(when),
        dom::icon("ellipsis"),
        dom::icon("pencil"),
        dom::icon("trash-2"),
        attr = dom::esc(name),
        path = dom::esc(&full),
    )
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
            let url = at(format!(
                "/api/files/raw?path={}",
                encode(&join(&folder, &name))
            ));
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

/// Downloads `paths` as one zip. A posted form, so the browser saves the zip
/// as it arrives instead of the page holding all of it.
fn download_zip(paths: &[String]) {
    let doc = dom::doc();
    let Ok(form) = doc.create_element("form") else {
        return;
    };
    dom::attr(&form, "method", "post");
    dom::attr(&form, "action", &at("/api/files/archive".into()));
    // Into a hidden frame, so a refusal does not replace the page.
    dom::attr(&form, "target", "files-zip");
    dom::attr(&form, "hidden", "");
    let field: web_sys::HtmlInputElement = dom::el("input", "").unchecked_into();
    field.set_type("hidden");
    field.set_name("paths");
    field.set_value(&json!(paths).to_string());
    let _ = form.append_child(&field);
    let Some(body) = doc.body() else { return };
    let _ = body.append_child(&form);
    let _ = form.unchecked_ref::<web_sys::HtmlFormElement>().submit();
    form.remove();
}

/// Opens a picture to look at, or a text file to edit.
fn open(path: String) {
    let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
    let raw = dom::esc(&at(format!("/api/files/raw?path={}", encode(&path))));
    if is_image(&name) {
        let body = format!(
            r#"<img class="preview" src="{raw}" alt="{}"><p><a class="more" href="{raw}" download>Download</a></p>"#,
            dom::esc(&name)
        );
        return sheet::show(&name, &body, "Close");
    }
    spawn_local(async move {
        let url = at(format!("/api/files/text?path={}", encode(&path)));
        match api("GET", &url, Body::None).await {
            Ok((200, body)) => {
                let text = body["text"].as_str().unwrap_or_default().to_owned();
                edit(path, &text, false);
            }
            other => {
                report(other, "That file could not be opened.");
            }
        }
    });
}

/// The text editor. With `new`, `path` is a file to create, and saving
/// refuses to replace one that appeared meanwhile.
fn edit(path: String, text: &str, new: bool) {
    let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
    let body = format!(
        r#"<p class="path"><code>{}</code></p><textarea id="sheet-text" spellcheck="false" aria-label="Text of {}">{}</textarea>"#,
        dom::esc(&path),
        dom::esc(&name),
        dom::esc(text)
    );
    sheet::ask(&name.clone(), &body, "Save", false, move || {
        let text = dom::id("sheet-text")
            .unchecked_into::<web_sys::HtmlTextAreaElement>()
            .value();
        spawn_local(async move {
            let url = at(format!("/api/files/text?path={}", encode(&path)));
            let reply = api("PUT", &url, Body::Json(json!({ "text": text, "new": new }))).await;
            if report(reply, "The file was not saved.") {
                with(|ui| {
                    ui.say(&format!("Saved {name}"), None);
                    ui.open_files();
                });
            }
        });
    });
}

/// Asks how long a link should last, then makes it and shows it.
fn share(path: String, is_dir: bool) {
    let days: String = (1..=7)
        .map(|d| format!(r#"<option value="{d}">{}</option>"#, fmt::plural(d, "day")))
        .collect();
    let mut write = if is_dir {
        r#"<label class="check"><input type="checkbox" id="share-write">Let people add files to this folder</label>"#.to_owned()
    } else {
        String::new()
    };
    // A folder can also be shared on the network, from the storage page's
    // share sheet.
    with(|ui| {
        if is_dir && ui.caps.mount && !ui.files.root.is_empty() {
            let full = format!("{}/{path}", ui.files.root.trim_end_matches('/'));
            write.push_str(&format!(
                r#"<p><button class="more" data-smb-share="{}" type="button">Share on the network instead</button></p>"#,
                dom::esc(&full)
            ));
        }
    });
    let body = format!(
        r#"<p>Anyone with the link can download {} without logging in, until it expires or you revoke it.</p><label class="field inline">Lasts<select id="share-days">{days}</select></label>{write}"#,
        if is_dir {
            "this folder as a zip"
        } else {
            "this file"
        }
    );
    let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
    sheet::ask(
        &format!("Share {name}"),
        &body,
        "Make link",
        false,
        move || {
            let days: u64 = dom::select("share-days").value().parse().unwrap_or(1);
            let write = is_dir && dom::input("share-write").checked();
            spawn_local(async move {
                let request = json!({ "path": path, "days": days, "write": write });
                let reply = api("POST", "/api/files/share", Body::Json(request)).await;
                let Ok((200, made)) = reply else {
                    report(reply, "The link was not made.");
                    return;
                };
                let origin = dom::window().location().origin().unwrap_or_default();
                let url = format!("{origin}{}", made["url"].as_str().unwrap_or_default());
                let expires = made["share"]["expires"].as_u64().unwrap_or(0);
                let body = format!(
                    r#"<p>This is the only time the link is shown. {} It stops working {}.</p><label class="field">Link<input id="share-url" type="text" value="{}" readonly></label>"#,
                    if write {
                        "It can download and add files."
                    } else {
                        "It is read-only."
                    },
                    dom::esc(&fmt::day_time(expires)),
                    dom::esc(&url)
                );
                sheet::show_with(
                    "Link made",
                    &body,
                    "Copy and close",
                    Some("Close"),
                    false,
                    move || {
                        let clipboard = dom::window().navigator().clipboard();
                        let _ = clipboard.write_text(&url);
                        with(|ui| ui.say("Link copied", None));
                    },
                );
                let field = dom::input("share-url");
                let _ = field.focus();
                field.select();
            });
        },
    );
}

const NO_LINKS: &str = "<p>No links are live. Share a file or folder from its row.</p>";

/// Lists the live links, each with a button to revoke it.
fn show_links() {
    spawn_local(async move {
        let reply = api("GET", "/api/files/share", Body::None).await;
        let Ok((200, listing)) = reply else {
            report(reply, "The links could not be listed.");
            return;
        };
        let shares = listing["shares"].as_array().cloned().unwrap_or_default();
        let body = if shares.is_empty() {
            NO_LINKS.to_owned()
        } else {
            let rows: String = shares
                .iter()
                .map(|share| {
                    let path = share["path"].as_str().unwrap_or_default();
                    format!(
                        r#"<div class="share"><span><strong>{}</strong><small>{} · until {}</small></span><button class="more danger" data-revoke="{}" type="button">Revoke</button></div>"#,
                        dom::esc(if path.is_empty() { "/" } else { path }),
                        if share["write"] == true { "can add files" } else { "read-only" },
                        dom::esc(&fmt::day_time(share["expires"].as_u64().unwrap_or(0))),
                        share["id"].as_i64().unwrap_or(0),
                    )
                })
                .collect();
            format!(r#"<div class="shares">{rows}</div>"#)
        };
        sheet::show("Shared links", &body, "Done");
    });
}

/// Asks for a folder to copy or move the ticked names into.
fn copy_or_move(op: &'static str) {
    let mut here = String::new();
    with(|ui| here.clone_from(&ui.files.path));
    let (title, verb) = if op == "copy" {
        ("Copy to", "Copy")
    } else {
        ("Move to", "Move")
    };
    sheet::ask_text(
        title,
        "Folder, from the top of the shared folder",
        if here.is_empty() { "/" } else { &here },
        verb,
        move |to| {
            with(|ui| {
                let paths = ui.picked_paths();
                let to = to.trim_matches('/').to_owned();
                ui.files_do(
                    json!({ "op": op, "paths": paths, "to": to }),
                    if op == "copy" {
                        "They were not copied."
                    } else {
                        "They were not moved."
                    },
                );
            });
        },
    );
}

pub(crate) fn wire() {
    dom::listen_forever(&dom::id("files-place"), "change", |_: web_sys::Event| {
        PLACE.with(|p| *p.borrow_mut() = dom::select("files-place").value());
        with(|ui| {
            ui.files.picked.clear();
        });
        // The top of the new root; open it here too, since the address
        // may already be #files.
        dom::go("files");
        with(|ui| {
            ui.arg.clear();
            ui.open_files();
        });
    });
    let list = dom::id("files-list");
    dom::listen_forever(&list, "click", |e: web_sys::Event| {
        let named =
            |attr: &str| dom::hit(&e, &format!("[{attr}]")).and_then(|b| b.get_attribute(attr));
        if let Some(path) = named("data-delete") {
            let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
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
                        ui.files_do(
                            json!({ "op": "delete", "path": path }),
                            "It was not deleted.",
                        )
                    });
                },
            );
        } else if let Some(path) = named("data-rename") {
            let name = path.rsplit('/').next().unwrap_or(&path).to_owned();
            sheet::ask_text("Rename", "New name", &name, "Rename", move |to| {
                with(|ui| {
                    let to = join(parent(&path), &to);
                    ui.files_do(
                        json!({ "op": "rename", "path": path, "to": to }),
                        "It was not renamed.",
                    );
                });
            });
        } else if let Some(path) = named("data-share") {
            let is_dir = dom::hit(&e, "[data-share]").is_some_and(|b| b.has_attribute("data-dir"));
            share(path, is_dir);
        } else if let Some(path) = named("data-open") {
            open(path);
        } else if let Some(button) = dom::hit(&e, "[data-more]") {
            // On a phone the row's buttons wait behind this one.
            if let Some(row) = button.closest(".file").ok().flatten() {
                let on = row.class_list().toggle("open").unwrap_or(false);
                dom::attr(&button, "aria-expanded", if on { "true" } else { "false" });
            }
        } else if let Some(name) = named("data-size") {
            let Some(button) = dom::hit(&e, "[data-size]") else {
                return;
            };
            let mut path = String::new();
            with(|ui| path = join(&ui.files.path, &name));
            dom::text(&button, "Counting…");
            spawn_local(async move {
                let url = at(format!("/api/files/size?path={}", encode(&path)));
                let shown = match api("GET", &url, Body::None).await {
                    Ok((200, size)) => {
                        let bytes = fmt::size(size["bytes"].as_u64().unwrap_or(0));
                        if size["complete"] == true {
                            bytes
                        } else {
                            format!("over {bytes}")
                        }
                    }
                    _ => "Unknown".to_owned(),
                };
                dom::text(&button, &shown);
            });
        }
    });
    dom::listen_forever(&list, "change", |e: web_sys::Event| {
        let Some(input) = dom::hit(&e, "[data-pick]") else {
            return;
        };
        let name = input.get_attribute("data-pick").unwrap_or_default();
        let on = input
            .unchecked_into::<web_sys::HtmlInputElement>()
            .checked();
        // The list no longer matches the markup last written, so the next
        // render must write it even when it is the same text as before.
        dom::forget_html("files-list");
        with(|ui| {
            if on {
                ui.files.picked.insert(name);
            } else {
                ui.files.picked.remove(&name);
            }
            ui.show_picked();
        });
    });
    dom::listen_forever(&dom::id("files-all"), "change", |_: web_sys::Event| {
        with(|ui| {
            if ui.files.picked.len() == ui.files.names.len() {
                ui.files.picked.clear();
            } else {
                ui.files.picked = ui.files.names.iter().cloned().collect();
            }
            ui.open_files();
        });
    });
    dom::listen_forever(&dom::id("files-picked"), "click", |e: web_sys::Event| {
        let Some(op) = dom::hit(&e, "[data-op]").and_then(|b| b.get_attribute("data-op")) else {
            return;
        };
        match op.as_str() {
            "copy" => copy_or_move("copy"),
            "move" => copy_or_move("rename"),
            "zip" => with(|ui| download_zip(&ui.picked_paths())),
            "delete" => {
                let mut count = 0;
                with(|ui| count = ui.files.picked.len());
                let body =
                    "<p>They will be deleted for good. A folder goes with everything in it.</p>";
                sheet::ask(
                    &format!("Delete {}?", fmt::plural(count, "item")),
                    body,
                    "Delete",
                    true,
                    || {
                        with(|ui| {
                            let paths = ui.picked_paths();
                            ui.files_do(
                                json!({ "op": "delete", "paths": paths }),
                                "They were not deleted.",
                            );
                        });
                    },
                );
            }
            _ => with(|ui| {
                ui.files.picked.clear();
                ui.open_files();
            }),
        }
    });
    dom::listen_forever(&dom::id("sheet-body"), "click", |e: web_sys::Event| {
        let Some(button) = dom::hit(&e, "[data-revoke]") else {
            return;
        };
        let id = button.get_attribute("data-revoke").unwrap_or_default();
        spawn_local(async move {
            let reply = api("DELETE", &format!("/api/files/share?id={id}"), Body::None).await;
            if report(reply, "The link was not revoked.") {
                if let Some(row) = button.closest(".share").ok().flatten() {
                    row.remove();
                }
                let left = dom::id("sheet-body")
                    .query_selector(".share")
                    .ok()
                    .flatten();
                if left.is_none() {
                    dom::id("sheet-body").set_inner_html(NO_LINKS);
                }
                with(|ui| ui.say("Link revoked", None));
            }
        });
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
    // The zip frame loads only when the server answered with an error
    // instead of a download.
    dom::listen_forever(&dom::id("files-zip"), "load", |_: web_sys::Event| {
        let text = dom::id("files-zip")
            .unchecked_into::<web_sys::HtmlIFrameElement>()
            .content_document()
            .and_then(|d| d.body())
            .map(|b| b.text_content().unwrap_or_default())
            .unwrap_or_default();
        if text.trim().is_empty() {
            return;
        }
        let reply = serde_json::from_str::<Value>(&text).map(|body| (400, body));
        report(reply.map_err(drop), "The zip was not made.");
    });
    dom::listen_forever(&dom::id("files-new"), "click", |_: web_sys::Event| {
        sheet::ask_text("New text file", "Name", "notes.txt", "Create", |name| {
            let mut path = String::new();
            with(|ui| path = join(&ui.files.path, &name));
            // A name already taken opens that file instead of emptying it.
            spawn_local(async move {
                let url = at(format!("/api/files/text?path={}", encode(&path)));
                match api("GET", &url, Body::None).await {
                    Ok((200, body)) => {
                        with(|ui| ui.say(&format!("{name} is already there, so it opened"), None));
                        edit(path, body["text"].as_str().unwrap_or_default(), false);
                    }
                    Ok((400, body))
                        if body["error"]
                            .as_str()
                            .is_some_and(|e| e.contains("does not exist")) =>
                    {
                        edit(path, "", true)
                    }
                    other => {
                        report(other, "That name cannot be used.");
                    }
                }
            });
        });
    });
    dom::listen_forever(&dom::id("files-links"), "click", |_: web_sys::Event| {
        show_links()
    });
    // An emptied box shows the folder again, without Enter.
    dom::listen_forever(&dom::id("files-search"), "input", |_: web_sys::Event| {
        let empty = dom::input("files-search").value().is_empty();
        dom::id("files-clear").set_hidden(empty);
        if empty {
            with(|ui| ui.open_files());
        }
    });
    dom::listen_forever(&dom::id("files-clear"), "click", |_: web_sys::Event| {
        with(|ui| ui.open_files());
        let _ = dom::input("files-search").focus();
    });
    dom::listen_forever(&dom::id("files-find"), "submit", |e: web_sys::Event| {
        e.prevent_default();
        let query = dom::input("files-search").value().trim().to_owned();
        with(|ui| {
            if query.is_empty() {
                ui.open_files();
            } else {
                ui.search_files(query);
            }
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
