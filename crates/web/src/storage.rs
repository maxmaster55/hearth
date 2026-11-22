//! The storage page's devices: each disk and what is on it, Mount and
//! Unmount, USB auto-mount, and the Keep banner for a change that is undone
//! unless kept. Usage meters above it come with every snapshot (`lib.rs`).

use hearth_proto::{BlockDev, ClientMsg, Storage};
use hearth_ui::{dom, fmt, sheet};

use wasm_bindgen::JsCast;

use crate::{with, Ui};

#[derive(Default)]
pub(crate) struct State {
    pub(crate) storage: Option<Storage>,
    /// When the waiting change is undone, in `Date.now()` milliseconds.
    deadline: f64,
    /// Whether a once-a-second countdown is running.
    ticking: bool,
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
fn device_row(device: &BlockDev, pool: &[String]) -> String {
    let name = if device.label.is_empty() {
        device.path.clone()
    } else {
        format!("{} ({})", device.label, device.path)
    };
    let mut about = vec![if device.fstype.is_empty() {
        "no file system".to_owned()
    } else {
        device.fstype.clone()
    }];
    about.push(fmt::size(device.size));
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
    format!(
        r#"<div class="source"><div><div class="device-name">{}</div><p>{}</p></div><span class="device-actions">{buttons}</span></div>"#,
        dom::esc(&name),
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
        if on {
            self.request(ClientMsg::Storage);
        }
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
            let usb = if disk.usb {
                r#" <span class="badge">USB</span>"#
            } else {
                ""
            };
            rows.push_str(&format!(
                r#"<div class="device"><div class="tile-name">{}{usb}</div><p class="device-size">{}</p>"#,
                dom::esc(&model),
                dom::esc(&fmt::size(disk.size)),
            ));
            // The disk itself, when it holds a file system rather than
            // partitions, then everything on it.
            if !disk.fstype.is_empty() || !disk.mounts.is_empty() {
                rows.push_str(&device_row(disk, &storage.pool));
            }
            for part in storage
                .devices
                .iter()
                .filter(|d| on_disk(&storage, d, &disk.path))
            {
                rows.push_str(&device_row(part, &storage.pool));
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
        self.storage.storage = Some(storage);
        self.sync_keep();
    }

    /// Shows the Keep banner while a change waits, counting down.
    fn sync_keep(&mut self) {
        let change = self.storage.storage.as_ref().and_then(|s| s.change.clone());
        let banner = dom::id("storage-keep");
        let Some(change) = change else {
            banner.set_hidden(true);
            return;
        };
        let left = ((self.storage.deadline - js_sys::Date::now()) / 1000.0).ceil();
        if left <= 0.0 {
            dom::text(
                &dom::id("storage-keep-text"),
                &format!("{}. Undoing…", change.text),
            );
            return;
        }
        banner.set_hidden(false);
        dom::text(
            &dom::id("storage-keep-text"),
            &format!(
                "{}. Keep it within {}, or it is undone.",
                change.text,
                fmt::plural(left as usize, "second")
            ),
        );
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

pub(crate) fn wire() {
    dom::listen_forever(&dom::id("devices"), "click", |e: web_sys::Event| {
        if let Some(button) = dom::hit(&e, "[data-mount]") {
            let device = button.get_attribute("data-mount").unwrap_or_default();
            let folder = button.get_attribute("data-folder").unwrap_or_default();
            let mut base = String::new();
            with(|ui| {
                base = ui
                    .storage
                    .storage
                    .as_ref()
                    .map_or(String::new(), |s| s.mount_base.clone())
            });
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
            let mut base = String::new();
            with(|ui| {
                base = ui
                    .storage
                    .storage
                    .as_ref()
                    .map_or(String::new(), |s| s.mount_base.clone())
            });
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
            let mut members = Vec::new();
            if let Ok(boxes) = dom::doc().query_selector_all("input[name=pool-member]:checked") {
                for i in 0..boxes.length() {
                    if let Some(input) = boxes.item(i) {
                        let input: web_sys::HtmlInputElement = input.unchecked_into();
                        members.push(input.value());
                    }
                }
            }
            with(|ui| ui.request(ClientMsg::SetPool { members }));
        });
    });
    dom::listen_forever(&dom::id("usb-switch"), "click", |_: web_sys::Event| {
        let button = dom::id("usb-switch");
        let on = button.get_attribute("aria-checked").as_deref() != Some("true");
        dom::attr(&button, "aria-busy", "true");
        with(|ui| ui.request(ClientMsg::SetUsbAutomount { on }));
    });
    for (id, keep) in [("storage-keep-yes", true), ("storage-keep-no", false)] {
        dom::listen_forever(&dom::id(id), "click", move |_: web_sys::Event| {
            with(|ui| ui.request(ClientMsg::KeepStorage { keep }));
        });
    }
}
