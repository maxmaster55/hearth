//! The storage page's devices: each disk and what is on it, Mount and
//! Unmount, USB auto-mount, Samba shares, shares on other machines, cloud
//! drives, and the Keep banner for a change that is undone unless kept. Usage meters
//! above it come with every snapshot (`lib.rs`).

use hearth_proto::{BlockDev, ClientMsg, CloudDrive, SambaPassword, SmbShare, Storage};
use hearth_ui::{dom, fmt, sheet};

use wasm_bindgen::JsCast;

use crate::files::provider_title;
use crate::{with, Ui};

/// How long the server waits for Keep.
const KEEP_SECS: f64 = 60.0;

#[derive(Default)]
pub(crate) struct State {
    pub(crate) storage: Option<Storage>,
    /// When the waiting change is undone, in `Date.now()` milliseconds.
    deadline: f64,
    /// Whether a once-a-second countdown is running.
    ticking: bool,
    /// A folder to open the share sheet for once the page's state is in.
    share_next: Option<String>,
}

/// A name a folder can take: the label, else the device's own name.
fn folder_name(device: &BlockDev) -> String {
    let base = device.path.rsplit('/').next().unwrap_or("disk");
    let label: String = device
        .label
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .collect();
    if label.is_empty() {
        base.to_owned()
    } else {
        label
    }
}

/// One line about a device: its file system, size and where it is mounted.
/// `whole` is a disk without partitions, whose name and size are already
/// the heading above the line.
fn device_row(device: &BlockDev, pool: &[String], whole: bool) -> String {
    let name = if device.label.is_empty() {
        device.path.clone()
    } else {
        format!("{} ({})", device.label, device.path)
    };
    let mut about = vec![match (device.fstype.is_empty(), device.mounts.is_empty()) {
        (false, _) => device.fstype.clone(),
        (true, true) if whole => "Empty: no partitions or file system".to_owned(),
        (true, true) => "No file system".to_owned(),
        (true, false) => "Unknown file system".to_owned(),
    }];
    if !whole {
        about.push(fmt::size(device.size));
    }
    let mut buttons = String::new();
    for point in &device.mounts {
        about.push(format!("mounted at {}", point.path));
        // The pool shows the members' files as one folder; the disks
        // themselves stay listed here.
        if pool.contains(&point.path) {
            about.push("in the pool".into());
        }
        // A pool member leaves the pool before it is unmounted.
        if point.hearth && !pool.contains(&point.path) {
            buttons.push_str(&format!(
                r#"<button class="more" data-unmount="{}" type="button">Unmount</button>"#,
                dom::esc(&point.path)
            ));
        }
    }
    if device.formattable {
        buttons.push_str(&format!(
            r#"<button class="more" data-format="{}" data-folder="{}" type="button">Format</button>"#,
            dom::esc(&device.path),
            dom::esc(&folder_name(device))
        ));
    }
    if device.mountable {
        buttons.push_str(&format!(
            r#"<button class="more" data-mount="{}" data-folder="{}" type="button">Mount</button>"#,
            dom::esc(&device.path),
            dom::esc(&folder_name(device))
        ));
    }
    let heading = if whole {
        String::new()
    } else {
        format!(r#"<div class="device-name">{}</div>"#, dom::esc(&name))
    };
    format!(
        r#"<div class="source"><div>{heading}<p>{}</p></div><span class="device-actions">{buttons}</span></div>"#,
        dom::esc(&about.join(" · ")),
    )
}

impl Ui {
    pub(crate) fn open_storage(&mut self) {
        let on = self.caps.mount;
        dom::id("devices").set_hidden(!on);
        dom::id("usb-row").set_hidden(!on);
        dom::id("pool-row").set_hidden(!on);
        dom::id("devices-off").set_hidden(on);
        dom::id("shares-panel").set_hidden(!on);
        dom::id("cloud-panel").set_hidden(!on);
        if on {
            self.load(ClientMsg::Storage);
            self.load(ClientMsg::Cloud);
        }
    }

    /// The cloud drives panel, and the file browser's places.
    pub(crate) fn on_cloud(&mut self, rclone: bool, drives: Vec<CloudDrive>) {
        let mut rows = String::new();
        for drive in &drives {
            let (state, toggle) = if drive.mounted {
                (format!("mounted at {}", drive.path), "Unmount")
            } else {
                ("not mounted".to_owned(), "Mount")
            };
            rows.push_str(&format!(
                r#"<div class="source"><div><div class="device-name">{name}</div><p>{} · {}</p></div><span class="device-actions"><button class="more" data-cloud-mount="{name}" data-on="{}" type="button">{toggle}</button><button class="more danger" data-cloud-remove="{name}" type="button">Remove</button></span></div>"#,
                dom::esc(provider_title(&drive.provider)),
                dom::esc(&state),
                !drive.mounted,
                name = dom::esc(&drive.name),
            ));
        }
        if rows.is_empty() {
            rows = if rclone {
                r#"<p class="empty">No cloud drives. Connect Dropbox, Google Drive or OneDrive to see its files here and in Files.</p>"#
            } else {
                r#"<p class="empty">Cloud drives need the rclone and fuse3 packages.</p>"#
            }
            .into();
        }
        dom::id("cloud-add").set_hidden(!rclone);
        self.html("clouds", rows);
        self.files_places(&drives);
    }

    pub(crate) fn on_storage(&mut self, storage: Storage) {
        self.storage.deadline = storage.change.as_ref().map_or(0.0, |c| {
            js_sys::Date::now() + c.seconds_left as f64 * 1000.0
        });
        let mut rows = String::new();
        for disk in storage.devices.iter().filter(|d| d.parent.is_empty()) {
            let model = if disk.model.is_empty() {
                disk.path.clone()
            } else {
                format!("{} ({})", disk.model, disk.path)
            };
            rows.push_str(&format!(
                r#"<div class="device"><div class="tile-name">{}</div><p class="device-size">{}{}</p>"#,
                dom::esc(&model),
                dom::esc(&fmt::size(disk.size)),
                if disk.usb { " · USB" } else { "" },
            ));
            // The disk itself, when it holds a file system rather than
            // partitions, then everything on it.
            if !disk.fstype.is_empty() || !disk.mounts.is_empty() {
                rows.push_str(&device_row(disk, &storage.pool, true));
            }
            let mut parts = 0;
            for part in storage
                .devices
                .iter()
                .filter(|d| on_disk(&storage, d, &disk.path))
            {
                rows.push_str(&device_row(part, &storage.pool, false));
                parts += 1;
            }
            if parts == 0 && disk.fstype.is_empty() && disk.mounts.is_empty() {
                rows.push_str(&device_row(disk, &storage.pool, true));
            }
            rows.push_str("</div>");
        }
        if rows.is_empty() {
            rows = r#"<p class="empty">No disks found.</p>"#.into();
        }
        self.html("devices", rows);
        dom::text(
            &dom::id("pool-text"),
            &if storage.pool.is_empty() {
                format!(
                    "No pool. Join two or more disks mounted in {} into one folder at {}.",
                    storage.mount_base, storage.data_root
                )
            } else {
                format!("{} joins {}.", storage.data_root, storage.pool.join(", "))
            },
        );
        let usb = dom::id("usb-switch");
        let known = storage.usb_automount.is_some();
        dom::attr(
            &usb,
            "aria-checked",
            if storage.usb_automount == Some(true) {
                "true"
            } else {
                "false"
            },
        );
        let _ = usb.remove_attribute("aria-busy");
        usb.set_hidden(!known);
        dom::text(
            &dom::id("usb-text"),
            if known {
                "USB disks mount on their own under /media/hearth when plugged in."
            } else {
                "USB auto-mount needs the udevil package (it brings devmon). Install it to turn this on."
            },
        );
        self.render_shares(&storage);
        self.storage.storage = Some(storage);
        self.sync_keep();
        if let Some(path) = self.storage.share_next.take() {
            dom::after(0, move || share_sheet(None, path));
        }
    }

    fn render_shares(&mut self, storage: &Storage) {
        let shares = &storage.shares;
        let note = if !shares.samba {
            "Sharing folders needs Samba. Install the samba package to share folders here."
        } else if shares.people.is_empty() {
            "Shares name people's accounts. Add accounts to the hearth-share group to name them here."
        } else {
            ""
        };
        let note_el = dom::id("shares-note");
        dom::text(&note_el, note);
        note_el.set_hidden(note.is_empty());
        dom::id("share-add").set_hidden(!shares.samba);
        dom::id("mac-row").set_hidden(!shares.samba);
        dom::attr(
            &dom::id("mac-switch"),
            "aria-checked",
            if shares.mac { "true" } else { "false" },
        );
        let _ = dom::id("mac-switch").remove_attribute("aria-busy");
        let import = dom::id("share-import");
        import.set_hidden(shares.casaos.is_empty());
        dom::text(
            &import,
            &format!(
                "Import {} from CasaOS",
                fmt::plural(shares.casaos.len(), "share")
            ),
        );
        let mut rows = String::new();
        for share in &shares.shares {
            let who = if share.guest {
                "anyone on the network".to_owned()
            } else if share.users.is_empty() {
                "names nobody yet, so it is not shared".to_owned()
            } else {
                share.users.join(", ")
            };
            let mode = if share.read_only {
                "read-only"
            } else {
                "read and write"
            };
            rows.push_str(&format!(
                r#"<div class="source"><div><div class="device-name">{}</div><p>{} · {} · {}</p></div><span class="device-actions"><button class="more" data-share-edit="{name}" type="button">Edit</button><button class="more danger" data-share-remove="{name}" type="button">Remove</button></span></div>"#,
                dom::esc(&share.name),
                dom::esc(&share.path),
                dom::esc(&who),
                mode,
                name = dom::esc(&share.name),
            ));
        }
        if rows.is_empty() && shares.samba {
            rows = r#"<p class="empty">No folders are shared. Share one here, or from its row in Files.</p>"#.into();
        }
        self.html("shares", rows);
        let mut rows = String::new();
        for remote in &shares.remotes {
            let login = if remote.username.is_empty() {
                "as a guest".to_owned()
            } else {
                format!("as {}", remote.username)
            };
            let target = dom::esc(&remote.target);
            let (state, buttons) = if remote.connected {
                (
                    format!("Connected at {target}"),
                    format!(
                        r#"<button class="more" data-unmount="{target}" type="button">Disconnect</button>"#
                    ),
                )
            } else {
                (
                    format!("Not connected. It mounts at {target}"),
                    format!(
                        r#"<button class="more" data-remote-connect="{target}" type="button">Connect</button><button class="more danger" data-remote-forget="{target}" type="button">Forget</button>"#
                    ),
                )
            };
            rows.push_str(&format!(
                r#"<div class="source"><div><div class="device-name">{}</div><p>{state} · {}</p></div><span class="device-actions">{buttons}</span></div>"#,
                dom::esc(&remote.source),
                dom::esc(&login),
            ));
        }
        if rows.is_empty() {
            rows = if shares.cifs {
                r#"<p class="empty">No shares on other machines. Connect to one to see its files here.</p>"#
            } else {
                r#"<p class="empty">Connecting to a share on another machine needs the cifs-utils package.</p>"#
            }
            .into();
        }
        dom::id("remote-add").set_hidden(!shares.cifs);
        self.html("remotes", rows);
    }

    /// Shows the Keep bar while a change waits, counting down. It is on every
    /// page: the change is undone wherever the person went meanwhile.
    fn sync_keep(&mut self) {
        let change = self.storage.storage.as_ref().and_then(|s| s.change.clone());
        let bar = dom::id("storage-keep");
        let Some(change) = change else {
            bar.set_hidden(true);
            dom::text(&dom::id("storage-keep-news"), "");
            return;
        };
        let left = ((self.storage.deadline - js_sys::Date::now()) / 1000.0)
            .ceil()
            .max(0.0);
        bar.set_hidden(false);
        dom::text(&dom::id("storage-keep-what"), &format!("{}. ", change.text));
        dom::text(&dom::id("storage-keep-text"), &keep_text(left as u64));
        dom::text(
            &dom::id("storage-keep-news"),
            &keep_news(&change.text, left as u64),
        );
        // The ring empties as the time runs out.
        dom::style(
            &dom::within(&bar, ".ring"),
            "--left",
            &format!("{:.0}%", (left / KEEP_SECS * 100.0).min(100.0)),
        );
        if left <= 0.0 {
            return;
        }
        if !self.storage.ticking {
            self.storage.ticking = true;
            dom::after(1000, || {
                with(|ui| {
                    ui.storage.ticking = false;
                    ui.sync_keep();
                })
            });
        }
    }
}

/// What the Keep bar says with `left` seconds to go.
fn keep_text(left: u64) -> String {
    match left {
        0 => "Undoing it now.".to_owned(),
        left => format!("Keep it? It is undone in {left} s."),
    }
}

/// What a screen reader says of that: not every second.
fn keep_news(change: &str, left: u64) -> String {
    match left {
        0 => format!("{change}. Undoing it now."),
        1..=10 => "10 seconds left to press Keep.".to_owned(),
        11..=30 => "30 seconds left to press Keep.".to_owned(),
        _ => format!("{change}. Press Keep within a minute, or it is undone."),
    }
}

/// Whether `device` sits on the disk `disk`, directly or through a
/// partition or volume in between.
fn on_disk(storage: &Storage, device: &BlockDev, disk: &str) -> bool {
    let mut parent = device.parent.as_str();
    // Bounded, in case a list ever loops.
    for _ in 0..8 {
        if parent.is_empty() {
            return false;
        }
        if parent == disk {
            return true;
        }
        parent = storage
            .devices
            .iter()
            .find(|d| d.path == parent)
            .map_or("", |d| d.parent.as_str());
    }
    false
}

/// Where new mounts go, as the server said.
fn mount_base() -> String {
    let mut base = String::new();
    with(|ui| {
        if let Some(storage) = &ui.storage.storage {
            base = storage.mount_base.clone();
        }
    });
    base
}

/// A share name from a folder's last part: what Samba allows of it.
fn share_name_for(path: &str) -> String {
    // A folder still being typed names nothing yet.
    if path.ends_with('/') {
        return String::new();
    }
    let base = path.rsplit('/').next().unwrap_or("");
    base.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | '-'))
        .take(31)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// The values of the ticked boxes named `name`.
fn ticked(name: &str) -> Vec<String> {
    let mut values = Vec::new();
    if let Ok(boxes) = dom::doc().query_selector_all(&format!("input[name={name}]:checked")) {
        for i in 0..boxes.length() {
            if let Some(input) = boxes.item(i) {
                let input: web_sys::HtmlInputElement = input.unchecked_into();
                values.push(input.value());
            }
        }
    }
    values
}

/// Shares a folder from Files: the sheet opens once the page's state (who
/// can be named) is in.
pub(crate) fn share_folder(path: String) {
    with(|ui| {
        ui.storage.share_next = Some(path);
        ui.request(ClientMsg::Storage);
    });
}

/// Asks for a share's name, folder, and who may use it: `existing` to
/// change one, else a new one for `path`.
fn share_sheet(existing: Option<SmbShare>, path: String) {
    let mut people = Vec::new();
    with(|ui| {
        if let Some(storage) = &ui.storage.storage {
            people = storage.shares.people.clone();
        }
    });
    let share = existing.clone().unwrap_or_else(|| SmbShare {
        name: share_name_for(&path),
        path,
        ..SmbShare::default()
    });
    let mut picks = String::new();
    for person in &people {
        let on = share.users.contains(&person.name);
        let hint = if person.samba {
            "Leave empty to keep it"
        } else {
            "Needed the first time"
        };
        picks.push_str(&format!(
            r#"<div class="share-person"><label class="check"><input type="checkbox" name="smb-user" value="{name}"{}>{name}</label><input type="password" data-pass="{name}" placeholder="{hint}" aria-label="Samba password for {name}. {hint}" autocomplete="new-password"></div>"#,
            if on { " checked" } else { "" },
            name = dom::esc(&person.name),
        ));
    }
    if picks.is_empty() {
        picks = "<p>Nobody can be named yet: add people's accounts to the hearth-share group.</p>"
            .into();
    }
    let check = |on: bool| if on { " checked" } else { "" };
    let body = format!(
        r#"<label class="field">Name<input id="smb-name" type="text" value="{}" maxlength="31" autocomplete="off" required></label>
<label class="field">Folder<input id="smb-path" type="text" value="{}" autocomplete="off" required></label>
<label class="check"><input type="checkbox" id="smb-ro"{}>Read-only</label>
<label class="check"><input type="checkbox" id="smb-guest"{}>Anyone on the network, without a password</label>
<p>Or only these people, each with their own Samba password. Hearth keeps only a hash of passwords, so it needs one typed the first time.</p>{picks}"#,
        dom::esc(&share.name),
        dom::esc(&share.path),
        check(share.read_only),
        check(share.guest),
    );
    let previous = existing.map(|s| s.name).unwrap_or_default();
    let title = if previous.is_empty() {
        "Share a folder".to_owned()
    } else {
        format!("Change {previous}")
    };
    sheet::ask(&title, &body, "Save", false, move || {
        let guest = dom::input("smb-guest").checked();
        let users = if guest {
            Vec::new()
        } else {
            ticked("smb-user")
        };
        let mut passwords = Vec::new();
        for user in &users {
            if let Ok(Some(field)) =
                dom::doc().query_selector(&format!(r#"input[data-pass="{}"]"#, dom::esc(user)))
            {
                let field: web_sys::HtmlInputElement = field.unchecked_into();
                if !field.value().is_empty() {
                    passwords.push(SambaPassword {
                        user: user.clone(),
                        password: field.value(),
                    });
                }
            }
        }
        let share = SmbShare {
            name: dom::input("smb-name").value(),
            path: dom::input("smb-path").value(),
            read_only: dom::input("smb-ro").checked(),
            guest,
            users,
        };
        with(|ui| {
            ui.request(ClientMsg::SaveShare {
                previous,
                share,
                passwords,
            })
        });
    });
}

/// Asks where a share on another machine is, its login, and where it goes.
fn remote_sheet() {
    let body = format!(
        r#"<label class="field">Share<input id="remote-source" type="text" placeholder="//server/share" autocomplete="off" spellcheck="false" required></label>
<label class="field">User name (leave empty to connect as a guest)<input id="remote-user" type="text" autocomplete="off" spellcheck="false"></label>
<label class="field">Password<input id="remote-pass" type="password" autocomplete="new-password"></label>
<label class="field">Folder here<input id="remote-target" type="text" value="{}/" data-auto autocomplete="off" required></label>
<p>The login is kept in a file only Hearth can read, not in its database.</p>"#,
        dom::esc(&mount_base())
    );
    sheet::ask("Connect to a share", &body, "Connect", false, || {
        let source = dom::input("remote-source").value();
        let target = dom::input("remote-target").value();
        let username = dom::input("remote-user").value();
        let password = dom::input("remote-pass").value();
        with(|ui| {
            ui.request(ClientMsg::AddRemote {
                source,
                target,
                username,
                password,
            })
        });
    });
}

/// Asks which provider, the drive's name, and the admin's own app's client
/// id and secret; then the browser goes to the provider to sign in.
fn cloud_sheet() {
    let origin = dom::window().location().origin().unwrap_or_default();
    let mut options = String::new();
    for id in ["dropbox", "drive", "onedrive"] {
        options.push_str(&format!(
            r#"<option value="{id}">{}</option>"#,
            provider_title(id)
        ));
    }
    let body = format!(
        r#"<label class="field">Provider<select id="cloud-provider">{options}</select></label>
<label class="field">Name (lowercase letters, digits, - and _)<input id="cloud-name" type="text" maxlength="31" autocomplete="off" spellcheck="false" pattern="\s*[A-Za-z][A-Za-z0-9_\-]*\s*" title="Letters, digits, - and _, starting with a letter" required></label>
<p>Make an app in the provider's developer console, and give it this return address:</p>
<p><code id="cloud-redirect">{0}/api/cloud/dropbox/callback</code></p>
<label class="field">Client id<input id="cloud-id" type="text" autocomplete="off" spellcheck="false" required></label>
<label class="field">Client secret<input id="cloud-secret" type="password" autocomplete="new-password" required></label>
<p>The login is kept in rclone's config, a file only Hearth can read, not in its database.</p>"#,
        dom::esc(&origin)
    );
    sheet::ask(
        "Connect a cloud drive",
        &body,
        "Sign in",
        false,
        move || {
            let msg = ClientMsg::ConnectCloud {
                provider: dom::select("cloud-provider").value(),
                name: dom::input("cloud-name").value().trim().to_lowercase(),
                client_id: dom::input("cloud-id").value(),
                client_secret: dom::input("cloud-secret").value(),
                origin,
            };
            with(|ui| ui.request(msg));
        },
    );
}

/// The share named `name`, as the page has it.
fn share_named(name: &str) -> Option<SmbShare> {
    let mut found = None;
    with(|ui| {
        found = ui.storage.storage.as_ref().and_then(|s| {
            s.shares
                .shares
                .iter()
                .find(|share| share.name == name)
                .cloned()
        });
    });
    found
}

pub(crate) fn wire() {
    dom::listen_forever(&dom::id("devices"), "click", |e: web_sys::Event| {
        if let Some(button) = dom::hit(&e, "[data-mount]") {
            let device = button.get_attribute("data-mount").unwrap_or_default();
            let folder = button.get_attribute("data-folder").unwrap_or_default();
            let base = mount_base();
            sheet::ask_text(
                &format!("Mount {device}"),
                "Folder (an empty one, or a new one)",
                &format!("{base}/{folder}"),
                "Mount",
                move |target| with(|ui| ui.request(ClientMsg::Mount { device, target })),
            );
        } else if let Some(button) = dom::hit(&e, "[data-format]") {
            let device = button.get_attribute("data-format").unwrap_or_default();
            let folder = button.get_attribute("data-folder").unwrap_or_default();
            let base = mount_base();
            let body = format!(
                r#"<p>This makes {0} an empty ext4 disk. It looks unused, but anything on it is gone for good.</p>
<label class="field">Type {0} to confirm<input id="format-confirm" type="text" autocomplete="off" spellcheck="false" required></label>
<label class="field">Then mount it at (leave empty to only format)<input id="format-target" type="text" value="{1}/{2}" autocomplete="off"></label>"#,
                dom::esc(&device),
                dom::esc(&base),
                dom::esc(&folder),
            );
            sheet::ask(
                &format!("Format {device}?"),
                &body,
                "Format",
                true,
                move || {
                    let confirm = dom::input("format-confirm").value();
                    let target = dom::input("format-target").value();
                    with(|ui| {
                        ui.request(ClientMsg::Format {
                            device,
                            confirm,
                            target,
                        })
                    });
                },
            );
        } else if let Some(button) = dom::hit(&e, "[data-unmount]") {
            let target = button.get_attribute("data-unmount").unwrap_or_default();
            sheet::ask(
                &format!("Unmount {target}?"),
                "<p>Apps and shares using it lose it until it is mounted again.</p>",
                "Unmount",
                true,
                move || with(|ui| ui.request(ClientMsg::Unmount { target })),
            );
        }
    });
    dom::listen_forever(&dom::id("pool-edit"), "click", |_: web_sys::Event| {
        let mut picks = String::new();
        with(|ui| {
            let Some(storage) = &ui.storage.storage else {
                return;
            };
            // Disks Hearth mounted in its own folder, and whatever the
            // pool joins now.
            let mut points: Vec<&str> = storage
                .devices
                .iter()
                .flat_map(|d| &d.mounts)
                .map(|m| m.path.as_str())
                .filter(|p| p.starts_with(&format!("{}/", storage.mount_base)))
                .collect();
            for member in &storage.pool {
                if !points.contains(&member.as_str()) {
                    points.push(member);
                }
            }
            for point in points {
                let on = storage.pool.iter().any(|m| m == point);
                picks.push_str(&format!(
                    r#"<label class="check"><input type="checkbox" name="pool-member" value="{}"{}>{}</label>"#,
                    dom::esc(point),
                    if on { " checked" } else { "" },
                    dom::esc(point)
                ));
            }
        });
        if picks.is_empty() {
            picks = "<p>Mount two or more disks first; each one joins the pool by its folder.</p>"
                .into();
        }
        let body = format!(
            "<p>Apps must be stopped. Files stay on their own disks; the pool shows them as one folder. Choose none to remove the pool.</p>{picks}"
        );
        sheet::ask("Choose the pool's disks", &body, "Save", false, || {
            let members = ticked("pool-member");
            with(|ui| ui.request(ClientMsg::SetPool { members }));
        });
    });
    dom::listen_forever(&dom::id("usb-switch"), "click", |_: web_sys::Event| {
        let button = dom::id("usb-switch");
        let on = button.get_attribute("aria-checked").as_deref() != Some("true");
        dom::attr(&button, "aria-busy", "true");
        with(|ui| ui.request(ClientMsg::SetUsbAutomount { on }));
    });
    dom::listen_forever(&dom::id("shares-panel"), "click", |e: web_sys::Event| {
        let named =
            |attr: &str| dom::hit(&e, &format!("[{attr}]")).and_then(|b| b.get_attribute(attr));
        if let Some(name) = named("data-share-edit") {
            if let Some(share) = share_named(&name) {
                let path = share.path.clone();
                share_sheet(Some(share), path);
            }
        } else if let Some(name) = named("data-share-remove") {
            sheet::ask(
                &format!("Stop sharing {name}?"),
                "<p>The folder and its files stay; only the share goes.</p>",
                "Remove",
                true,
                move || with(|ui| ui.request(ClientMsg::RemoveShare { name })),
            );
        } else if let Some(target) = named("data-remote-connect") {
            with(|ui| ui.request(ClientMsg::ConnectRemote { target }));
        } else if let Some(target) = named("data-remote-forget") {
            sheet::ask(
                &format!("Forget the share at {target}?"),
                "<p>Its login is deleted. Connect to it again to bring it back.</p>",
                "Forget",
                true,
                move || with(|ui| ui.request(ClientMsg::RemoveRemote { target })),
            );
        } else if let Some(target) = named("data-unmount") {
            sheet::ask(
                &format!("Disconnect {target}?"),
                "<p>Apps using it lose it until it is connected again.</p>",
                "Disconnect",
                true,
                move || with(|ui| ui.request(ClientMsg::Unmount { target })),
            );
        }
    });
    dom::listen_forever(&dom::id("cloud-panel"), "click", |e: web_sys::Event| {
        if let Some(button) = dom::hit(&e, "[data-cloud-mount]") {
            let name = button.get_attribute("data-cloud-mount").unwrap_or_default();
            let mount = button.get_attribute("data-on").as_deref() == Some("true");
            with(|ui| ui.request(ClientMsg::MountCloud { name, mount }));
        } else if let Some(button) = dom::hit(&e, "[data-cloud-remove]") {
            let name = button
                .get_attribute("data-cloud-remove")
                .unwrap_or_default();
            sheet::ask(
                &format!("Remove {name}?"),
                "<p>It is unmounted and its login is forgotten. Its files stay with the provider.</p>",
                "Remove",
                true,
                move || with(|ui| ui.request(ClientMsg::RemoveCloud { name })),
            );
        } else if dom::hit(&e, "#cloud-add").is_some() {
            cloud_sheet();
        }
    });
    dom::listen_forever(&dom::id("share-add"), "click", |_: web_sys::Event| {
        let base = mount_base();
        share_sheet(None, format!("{base}/"));
    });
    dom::listen_forever(&dom::id("remote-add"), "click", |_: web_sys::Event| {
        remote_sheet()
    });
    dom::listen_forever(&dom::id("share-import"), "click", |_: web_sys::Event| {
        with(|ui| ui.request(ClientMsg::ImportCasaShares));
    });
    dom::listen_forever(&dom::id("mac-switch"), "click", |_: web_sys::Event| {
        let button = dom::id("mac-switch");
        let on = button.get_attribute("aria-checked").as_deref() != Some("true");
        dom::attr(&button, "aria-busy", "true");
        with(|ui| ui.request(ClientMsg::SetMacClients { on }));
    });
    // Files' share sheet offers sharing a folder on the network.
    dom::listen_forever(&dom::id("sheet-body"), "click", |e: web_sys::Event| {
        if let Some(button) = dom::hit(&e, "[data-smb-share]") {
            share_folder(button.get_attribute("data-smb-share").unwrap_or_default());
        }
    });
    // In the cloud sheet, the return address follows the provider.
    dom::listen_forever(&dom::id("sheet-body"), "change", |e: web_sys::Event| {
        if dom::hit(&e, "#cloud-provider").is_some() {
            let origin = dom::window().location().origin().unwrap_or_default();
            let provider = dom::select("cloud-provider").value();
            dom::text(
                &dom::id("cloud-redirect"),
                &format!("{origin}/api/cloud/{provider}/callback"),
            );
        }
    });
    // In the remote share sheet, the folder follows the share's name.
    dom::listen_forever(&dom::id("sheet-body"), "input", |e: web_sys::Event| {
        // Until the folder is typed by hand.
        if dom::hit(&e, "#remote-target").is_some() {
            let _ = dom::id("remote-target").remove_attribute("data-auto");
        }
        if dom::hit(&e, "#remote-source").is_some()
            && dom::id("remote-target").has_attribute("data-auto")
        {
            let name = share_name_for(&dom::input("remote-source").value()).replace(' ', "-");
            dom::input("remote-target").set_value(&format!("{}/{name}", mount_base()));
        }
    });
    for (id, keep) in [("storage-keep-yes", true), ("storage-keep-no", false)] {
        dom::listen_forever(&dom::id(id), "click", move |_: web_sys::Event| {
            with(|ui| ui.request(ClientMsg::KeepStorage { keep }));
        });
    }
}
