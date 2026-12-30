//! One app's page: what it is made of, what it is doing, its backups, and
//! its logs.

use hearth_proto::{App, AppDetail, AppState, BackupEvery, BackupFile, ClientMsg, ContainerDetail};

use crate::{dom, fmt, parts, shapes, sheet, store, tiles, with, Ui};

/// Log lines kept on the page; older ones scroll away.
const KEEP_LINES: usize = 1500;

#[derive(Default)]
pub(crate) struct Page {
    /// How many nodes the log view holds, to know when to trim.
    batches: Vec<usize>,
    lines: usize,
    knob: Option<u32>,
    cpu: Option<u32>,
    mem: Option<u32>,
    shown_for: String,
}

fn state_text(app: &App) -> &'static str {
    match app.state {
        AppState::Running => "Running",
        AppState::Partial => "Partly running",
        AppState::Stopped => "Stopped",
        AppState::Restarting => "Restarting over and over",
    }
}

/// Docker's word for how a container is, as the page says it.
fn state_word(raw: &str) -> &str {
    match raw {
        "running" => "Running",
        "restarting" => "Restarting",
        "paused" => "Paused",
        "created" | "exited" | "dead" => "Stopped",
        other => other,
    }
}

fn container_markup(c: &ContainerDetail) -> String {
    let list = |items: Vec<String>| {
        if items.is_empty() {
            "None".to_owned()
        } else {
            items.join("<br>")
        }
    };
    let ports = list(
        c.ports
            .iter()
            .map(|p| format!("{} to {}/{}", p.host, p.container, dom::esc(&p.proto)))
            .collect(),
    );
    let mounts = list(
        c.mounts
            .iter()
            .map(|m| {
                format!(
                    "<code>{}</code> as <code>{}</code>",
                    dom::esc(&m.source),
                    dom::esc(&m.target)
                )
            })
            .collect(),
    );
    let env: String = c
        .env
        .iter()
        .map(|(key, value)| {
            format!(
                "<dt><code>{}</code></dt><dd><code>{}</code></dd>",
                dom::esc(key),
                dom::esc(value)
            )
        })
        .collect();
    let state_class = if matches!(c.state.as_str(), "running" | "restarting") {
        c.state.as_str()
    } else {
        ""
    };
    let mut extra = String::new();
    let started = js_sys::Date::parse(&c.started_at);
    if c.state == "running" && started.is_finite() && started > 0.0 {
        extra.push_str(&format!(
            "<dt>Running since</dt><dd>{}</dd>",
            fmt::when((started / 1000.0) as u64)
        ));
    }
    if c.restart_count > 0 {
        extra.push_str(&format!("<dt>Restarts</dt><dd>{}</dd>", c.restart_count));
    }
    if c.state == "exited" && c.exit_code != 0 {
        extra.push_str(&format!("<dt>Exit code</dt><dd>{}</dd>", c.exit_code));
    }
    format!(
        r#"<div class="container"><h3>{name}<span class="state {state_class}" title="{raw}">{state}</span></h3>
<dl class="facts"><dt>Image</dt><dd><code>{image}</code></dd><dt>Ports</dt><dd>{ports}</dd><dt>Storage</dt><dd>{mounts}</dd><dt>Restart policy</dt><dd>{policy}</dd><dt>Networks</dt><dd>{networks}</dd>{extra}</dl>
<details class="env"><summary>Environment ({count})</summary><dl class="facts">{env}</dl></details></div>"#,
        name = dom::esc(&c.name),
        state = dom::esc(state_word(&c.state)),
        raw = dom::esc(&c.state),
        image = dom::esc(&c.image),
        policy = dom::esc(if c.restart_policy.is_empty() {
            "no"
        } else {
            &c.restart_policy
        }),
        networks = dom::esc(&c.networks.join(", ")),
        count = c.env.len(),
    )
}

/// A log line with Docker's nanosecond timestamp cut down to the local time
/// of day. An app of several containers names one first: `web-1 | stamp text`.
/// A line without a timestamp is left alone.
fn short_stamp(line: &str) -> String {
    let (name, line) = match line.split_once(" | ") {
        Some((name, rest)) if !name.contains(' ') => (format!("{name} | "), rest),
        _ => (String::new(), line),
    };
    let Some((stamp, rest)) = line.split_once(' ') else {
        return format!("{name}{line}");
    };
    let dated = stamp.len() >= 20 && stamp.as_bytes()[10] == b'T' && stamp.ends_with('Z');
    let time = js_sys::Date::parse(stamp);
    if !dated || !time.is_finite() {
        return format!("{name}{line}");
    }
    let date = js_sys::Date::new(&time.into());
    format!(
        "{name}{:02}:{:02}:{:02}  {rest}",
        date.get_hours(),
        date.get_minutes(),
        date.get_seconds()
    )
}

impl Ui {
    fn shown_app(&self) -> Option<&App> {
        if self.page != "app" {
            return None;
        }
        self.snap.apps.iter().find(|a| a.id == self.arg)
    }

    /// The app page was opened, or switched to another app.
    pub(crate) fn open_app(&mut self) {
        dom::id("app-logs").set_inner_html("");
        dom::id("app-logs-empty").set_hidden(false);
        self.html("app-containers", String::new());
        self.app_page.batches.clear();
        self.app_page.lines = 0;
        self.app_page.shown_for.clear();
        self.send(&ClientMsg::Watch {
            id: Some(self.arg.clone()),
        });
        self.render_app();
    }

    pub(crate) fn close_app(&mut self) {
        self.send(&ClientMsg::Watch { id: None });
    }

    /// Brings the page in line with the latest snapshot.
    pub(crate) fn render_app(&mut self) {
        let Some(app) = self.shown_app().cloned() else {
            // Removed while its page was open, or a stale link.
            if self.page == "app" && self.entered && self.online {
                dom::go("apps");
            }
            return;
        };
        let first = self.app_page.shown_for != app.id;
        if first {
            self.app_page.shown_for.clone_from(&app.id);
            dom::id("app-backups-panel").set_hidden(!app.managed);
            self.html("app-backups", String::new());
            dom::select("app-backup-every").set_value("off");
            if app.managed {
                self.load(ClientMsg::BackupCopies);
                self.load(ClientMsg::Backups { id: app.id.clone() });
            }
            let outline = shapes::Morph::new(&shapes::cookie(), &shapes::cookie()).points(0.0);
            let avatar = dom::id("app-avatar");
            avatar.set_class_name(&format!("avatar big t{}", tiles::tone(&app.id)));
            avatar.set_inner_html(&format!(
                r#"<svg viewBox="-0.08 -0.08 1.16 1.16"><polygon points="{outline}"></polygon></svg><b>{}</b>"#,
                tiles::mark(&app.name, app.icon.as_deref())
            ));
        }
        dom::text(&dom::id("app-name"), &app.name);
        let kind = if app.containers.len() > 1 {
            format!(
                "{}, {}",
                app.category,
                fmt::plural(app.containers.len(), "container")
            )
        } else {
            app.category.clone()
        };
        // The engine is only worth naming once Kiri is in the picture, when
        // some apps may run on Docker Engine beside it.
        let kiri_here = self.snap.apps.iter().any(|a| a.engine == "kiri");
        let engine = match app.engine.as_str() {
            "kiri" => " Runs on Kiri.",
            "docker" if kiri_here => " Runs on Docker Engine.",
            _ => "",
        };
        // With app names on, the name it answers at.
        let named = match app
            .port
            .and(hearth_proto::app_host(&app.id, &self.app_domain))
        {
            Some(host) => format!(" At {host}."),
            None => String::new(),
        };
        // The badge on its tile leads here, so say why there is no button.
        let by_hand = if app.update && !app.stack {
            " A newer version is ready. This app was not created with Compose, so update it the way you created it."
        } else {
            ""
        };
        dom::text(
            &dom::id("app-sub"),
            &format!("{}. {kind}.{engine}{named}{by_hand}", state_text(&app)),
        );

        // The tile holds what the person last asked for, which may be ahead
        // of the server for a moment.
        let on = self
            .tiles
            .iter()
            .find(|t| t.id == app.id)
            .map_or(app.running(), |t| t.running);
        let switch = dom::id("app-switch");
        dom::attr(&switch, "aria-checked", if on { "true" } else { "false" });
        dom::attr(
            &switch,
            "aria-label",
            &format!("{} {}", if on { "Stop" } else { "Start" }, app.name),
        );
        let knob = *self.app_page.knob.get_or_insert_with(|| {
            self.anim
                .spring(0.0, "expressive", tiles::slide(dom::id("app-knob")))
        });
        self.anim.to(knob, if on { 1.0 } else { 0.0 });

        let open = dom::id("app-open");
        match Some(&app)
            .filter(|_| on)
            .and_then(|app| tiles::open_href(app, &self.app_domain))
        {
            Some(href) => {
                dom::attr(&open, "href", &href);
                open.set_hidden(false);
            }
            None => open.set_hidden(true),
        }

        let cpu = *self.app_page.cpu.get_or_insert_with(|| {
            let element = dom::id("app-cpu");
            let mut bar = parts::leds(&dom::id("app-cpu-bar"));
            self.anim.spring(0.0, "default", move |v| {
                dom::text(&element, &format!("{:.1}", v.max(0.0)));
                bar(v / 100.0);
            })
        });
        self.anim.to(cpu, f64::from(app.cpu));
        let mem = *self.app_page.mem.get_or_insert_with(|| {
            let (element, unit) = (dom::id("app-mem"), dom::id("app-mem-unit"));
            let mut bar = parts::leds(&dom::id("app-mem-bar"));
            // Of all the memory in the machine.
            let total = (self.snap.mem_total as f64 / 1_048_576.0).max(1.0);
            self.anim.spring(0.0, "default", move |megabytes| {
                let megabytes = megabytes.max(0.0);
                bar(megabytes / total);
                if megabytes >= 1024.0 {
                    dom::text(&element, &format!("{:.1}", megabytes / 1024.0));
                    dom::text(&unit, "GB");
                } else {
                    dom::text(&element, &format!("{megabytes:.0}"));
                    dom::text(&unit, "MB");
                }
            })
        });
        self.anim.to(mem, app.mem as f64 / 1_048_576.0);

        // Only what applies to this app right now is offered.
        let mut actions = String::new();
        let mut action = |name: &str, label: &str, class: &str| {
            let icon = dom::icon(match name {
                "update" => "download",
                "restart" => "rotate-cw",
                "pin" => "pin",
                "terminal" => "square-terminal",
                "edit" => "file-code",
                "clone" => "copy",
                "backup" => "archive",
                "remove" => "trash-2",
                _ => "",
            });
            // An update is the one thing here that waits for the person.
            let class = if name == "update" {
                "primary small".to_owned()
            } else {
                format!("more {class}")
            };
            actions.push_str(&format!(
                r#"<button class="{class}" data-act="{name}" type="button"><span class="icon" aria-hidden="true">{icon}</span>{label}</button>"#
            ));
        };
        // Hearth can only update the apps it can create again.
        if app.update && app.stack {
            action("update", "Update", "");
        }
        if on {
            action("restart", "Restart", "");
        }
        action(
            "pin",
            if app.pinned {
                "Unpin from Home"
            } else {
                "Pin to Home"
            },
            "",
        );
        if self.caps.terminal && on && !app.containers.is_empty() {
            action("terminal", "Open a terminal", "");
        }
        if app.managed {
            action("edit", "Edit compose file", "");
            action("clone", "Clone", "");
            action("backup", "Back up", "");
            action("remove", "Remove", "danger");
        }
        self.html("app-actions", actions);
        if first && self.entered {
            self.rise_page(0.025);
        }
    }

    pub(crate) fn on_app_detail(&mut self, detail: AppDetail) {
        if self.page != "app" || detail.id != self.arg {
            return;
        }
        let mut markup: String = detail.containers.iter().map(container_markup).collect();
        if detail.containers.is_empty() {
            markup = r#"<p class="empty">This app is down, so it has no containers. Switch it on to create them.</p>"#.into();
        }
        if let Some(path) = &detail.compose_path {
            markup.push_str(&format!(
                r#"<p class="path">Compose file: <code>{}</code></p>"#,
                dom::esc(path)
            ));
        }
        self.html("app-containers", markup);
    }

    /// The backups panel: how often, and each archive with Restore.
    pub(crate) fn on_backups(&mut self, id: &str, every: BackupEvery, files: Vec<BackupFile>) {
        if self.page != "app" || id != self.arg {
            return;
        }
        dom::select("app-backup-every").set_value(every.name());
        let place = self.copies.place_name();
        let own = &self.copies.folder;
        let mut rows: String = files
            .iter()
            .map(|b| {
                let whose = if b.copy == *own {
                    String::new()
                } else {
                    format!(", from {}", b.copy)
                };
                let kept = match (b.here, b.copy.is_empty()) {
                    (true, true) => "on this server".to_owned(),
                    (true, false) => format!("on this server and {place}"),
                    _ => format!("only on {place}{whose}"),
                };
                format!(
                    r#"<div class="source"><div><div class="tile-name">{}</div><p>{}, {}</p></div><button class="more" data-restore="{}" data-copy="{}" data-when="{}" type="button">Restore</button></div>"#,
                    dom::esc(&fmt::day_time(b.time)),
                    fmt::size(b.size),
                    dom::esc(&kept),
                    dom::esc(&b.file),
                    dom::esc(&b.copy),
                    dom::esc(&fmt::day_time(b.time)),
                )
            })
            .collect();
        if rows.is_empty() {
            rows = r#"<p class="empty">No backups yet. Back up keeps its folder, compose file and data, while it is stopped.</p>"#.into();
        }
        self.html("app-backups", rows);
    }

    pub(crate) fn on_log(&mut self, id: &str, lines: Vec<String>) {
        if self.page != "app" || id != self.arg || lines.is_empty() {
            return;
        }
        let view = dom::id("app-logs");
        dom::id("app-logs-empty").set_hidden(true);
        // Stay at the bottom only if the reader was already there.
        let at_bottom = view.scroll_height() - view.scroll_top() - view.client_height() < 40;
        let mut text = lines
            .iter()
            .map(|line| short_stamp(line))
            .collect::<Vec<_>>()
            .join("\n");
        text.push('\n');
        let _ = view.append_child(&dom::doc().create_text_node(&text));
        self.app_page.batches.push(lines.len());
        self.app_page.lines += lines.len();
        while self.app_page.lines > KEEP_LINES && self.app_page.batches.len() > 1 {
            self.app_page.lines -= self.app_page.batches.remove(0);
            if let Some(oldest) = view.first_child() {
                let _ = view.remove_child(&oldest);
            }
        }
        if at_bottom {
            view.set_scroll_top(view.scroll_height());
        }
    }

    fn app_action(&mut self, action: &str) {
        let Some(app) = self.shown_app().cloned() else {
            return;
        };
        let id = app.id.clone();
        match action {
            "switch" => self.toggle(&id),
            "restart" => self.request(ClientMsg::Restart { id }),
            "update" => self.request(ClientMsg::Update { id }),
            "pin" => self.request(ClientMsg::Pin {
                id,
                pinned: !app.pinned,
            }),
            "backup" => self.request(ClientMsg::Backup { id }),
            "edit" => {
                self.compose_for = Some(store::Purpose::Edit);
                self.request(ClientMsg::GetCompose { id, store: false });
            }
            "clone" => sheet::ask_text(
                &format!("Clone {}", app.name),
                "Name for the copy. Its compose file is copied as it is: change its ports, and any folder that does not use $AppID, or the copy shares the original's data.",
                &format!("{id}-copy"),
                "Continue",
                move |name| {
                    with(|ui| {
                        ui.compose_for = Some(store::Purpose::Custom);
                        ui.request(ClientMsg::CloneApp { id, name });
                    })
                },
            ),
            "terminal" => {
                if let Some(container) = app.containers.first() {
                    dom::go(&format!("terminal/{}", container.id));
                }
            }
            "remove" => {
                let body = format!(
                    r#"<p>{} will be stopped and its containers deleted. Its compose file is deleted too.</p>
<label class="check"><input id="sheet-delete-data" type="checkbox">Also delete its data folder. This cannot be undone.</label>"#,
                    dom::esc(&app.name)
                );
                sheet::ask(
                    &format!("Remove {}?", app.name),
                    &body,
                    "Remove",
                    true,
                    move || {
                        let delete_data = dom::input("sheet-delete-data").checked();
                        with(|ui| ui.request(ClientMsg::Remove { id, delete_data }));
                    },
                );
            }
            _ => {}
        }
    }
}

pub(crate) fn wire() {
    dom::listen_forever(
        &dom::id("app-backup-every"),
        "change",
        |_: web_sys::Event| {
            let every = BackupEvery::from_name(&dom::select("app-backup-every").value());
            with(|ui| {
                let id = ui.arg.clone();
                ui.request(ClientMsg::SetBackupSchedule { id, every });
            });
        },
    );
    dom::listen_forever(&dom::id("app-backups"), "click", |e: web_sys::Event| {
        let Some(button) = dom::hit(&e, "[data-restore]") else {
            return;
        };
        let file = button.get_attribute("data-restore").unwrap_or_default();
        let copy = button.get_attribute("data-copy").unwrap_or_default();
        let when = button.get_attribute("data-when").unwrap_or_default();
        let mut shown = None;
        with(|ui| shown = ui.shown_app().map(|a| (a.id.clone(), a.name.clone())));
        let Some((id, name)) = shown else {
            return;
        };
        let body = format!(
            "<p>{} is stopped, its folder (compose file and data), and its AppData folder if the backup has that, is replaced by the backup from {}, and it is started from that. Changes since then are lost. If it does not start, everything is put back as it was.</p>",
            dom::esc(&name),
            dom::esc(&when),
        );
        sheet::ask(
            &format!("Restore {name} from {when}?"),
            &body,
            "Restore",
            true,
            move || with(|ui| ui.request(ClientMsg::Restore { id, file, copy })),
        );
    });
    dom::listen_forever(&dom::id("app-actions"), "click", |e: web_sys::Event| {
        if let Some(action) = dom::hit(&e, "[data-act]").and_then(|b| b.get_attribute("data-act")) {
            with(|ui| ui.app_action(&action));
        }
    });
    dom::listen_forever(&dom::id("app-switch"), "click", |_: web_sys::Event| {
        with(|ui| ui.app_action("switch"))
    });
    dom::listen_forever(&dom::id("app-logs-clear"), "click", |_: web_sys::Event| {
        with(|ui| {
            dom::id("app-logs").set_inner_html("");
            dom::id("app-logs-empty").set_hidden(false);
            ui.app_page.batches.clear();
            ui.app_page.lines = 0;
        });
    });
}
