//! The overview: the story, the mascot's card, live figures, who is using
//! the most, the connections and the history chart.

use std::collections::VecDeque;

use hearth_proto::net::{
    ClientMsg, Fallback, HistoryPoint, Role, TunnelState, TunnelUse, TUNNEL_IFACE,
};
use hearth_proto::{Level, Range};
use hearth_ui::anim::{bar_spring, number_spring, Anim};
use hearth_ui::{chart, dom, fmt};
use weaver_charts::{AnimatedChart, Chart};

use crate::devices::{blob_of, icon_for};
use crate::App;

const EQ_BARS: usize = 14;
const TALKERS: usize = 5;
/// Ask for fresh history this often while the overview is open.
const REFRESH_MS: f64 = 30_000.0;
/// Until there is enough to draw, look again sooner.
const FIRST_REFRESH_MS: f64 = 10_000.0;
const X_LABELS: usize = 6;

/// The springs behind the overview's figures.
pub(crate) struct View {
    down: u32,
    eq: Vec<u32>,
    down_history: VecDeque<f64>,
    devices: u32,
    block: u32,
    block_bar: u32,
    latency: u32,
    today: u32,
}

impl View {
    pub(crate) fn new(anim: &mut Anim) -> View {
        let (down_el, down_unit) = (dom::id("down-num"), dom::id("down-unit"));
        let down = anim.spring(0.0, "default", move |megabits| {
            // Below 1 Mb/s the figure reads better in kb/s.
            let megabits = megabits.max(0.0);
            if megabits < 1.0 {
                dom::text(&down_el, &format!("{:.0}", megabits * 1000.0));
                dom::text(&down_unit, "kb/s");
            } else {
                let digits = if megabits < 10.0 { 1 } else { 0 };
                dom::text(&down_el, &format!("{megabits:.digits$}"));
                dom::text(&down_unit, "Mb/s");
            }
        });
        let eq_box = dom::id("eq");
        let eq = (0..EQ_BARS)
            .map(|_| {
                let bar = dom::el("span", "");
                let _ = eq_box.append_child(&bar);
                anim.spring(0.04, "expressive", move |v| {
                    dom::style(
                        &bar,
                        "transform",
                        &format!("scaleY({:.3})", v.clamp(0.02, 1.2)),
                    )
                })
            })
            .collect();
        let whole = |anim: &mut Anim, id: &str| {
            let element = dom::id(id);
            anim.spring(0.0, "default", move |v| {
                dom::text(&element, &format!("{:.0}", v.max(0.0)))
            })
        };
        let lat_el = dom::id("lat-num");
        let latency = anim.spring(0.0, "default", move |v| {
            if v > 0.05 {
                dom::text(&lat_el, &format!("{v:.0}"));
            }
        });
        View {
            down,
            eq,
            down_history: VecDeque::new(),
            devices: whole(anim, "dev-num"),
            block: whole(anim, "block-num"),
            block_bar: bar_spring(anim, dom::id("block-bar")),
            latency,
            today: number_spring(anim, "today-num"),
        }
    }
}

pub(crate) struct History {
    metric: String,
    range: Range,
    points: Vec<HistoryPoint>,
    chart: Option<AnimatedChart>,
    /// What the chart was built for; a change means building it again.
    built_for: (String, Range, usize, i32),
    pub(crate) live: bool,
    asked_at: f64,
}

impl Default for History {
    fn default() -> Self {
        History {
            metric: "speed".into(),
            range: Range::Hour,
            points: Vec::new(),
            chart: None,
            built_for: (String::new(), Range::Hour, 0, 0),
            live: false,
            asked_at: 0.0,
        }
    }
}

impl App {
    pub(crate) fn render_overview(&mut self) {
        let snap = &self.snap;
        let internet = &snap.internet;
        let online: Vec<_> = snap.devices.iter().filter(|d| d.online).collect();
        let fresh = snap.devices.iter().filter(|d| d.is_new).count();
        let setup = snap.alerts.iter().any(|a| a.key == "setup");
        // The settings in use, not the draft.
        let tunnel = &self.staged.applied.tunnel;

        // The story.
        dom::text(
            &dom::id("host"),
            if snap.host.is_empty() {
                "Beacon"
            } else {
                &snap.host
            },
        );
        let uptime = dom::id("uptime");
        uptime.set_hidden(snap.uptime_secs < 60);
        dom::text(&uptime, &format!("Up {}", fmt::duration(snap.uptime_secs)));
        let address = dom::id("wan-address");
        address.set_hidden(internet.address.is_empty());
        dom::text(&address, &format!("Internet {}", internet.address));
        let (headline, status) = if setup {
            (
                "Let's set this router up.".to_owned(),
                "Choose the internet port and a home port in Settings, then apply. Until then Beacon only watches.".to_owned(),
            )
        } else if !internet.up {
            (
                "The internet is down.".to_owned(),
                format!(
                    "{} still connected at home. Check the cable to your provider.",
                    if online.len() == 1 {
                        "1 device is".to_owned()
                    } else {
                        format!("{} devices are", online.len())
                    }
                ),
            )
        } else if self.staged.confirm.is_some() {
            (
                "Keep the new settings?".to_owned(),
                "They are running now. Press Keep below, or they are undone when the minute is up."
                    .to_owned(),
            )
        } else if snap.tunnel.state == TunnelState::Down
            && tunnel.fallback == Fallback::Block
            && tunnel.who == TunnelUse::Everyone
        {
            (
                "The remote server is not answering.".to_owned(),
                "Your own connection works, but nothing goes out without the server. Beacon keeps trying.".to_owned(),
            )
        } else {
            let headline = match online.len() {
                0 => "Online. Nobody is home.".to_owned(),
                1 => "Online. One device is home.".to_owned(),
                n => format!("Online. {n} devices are home."),
            };
            let mut status = match internet.latency_ms {
                Some(ms) => format!("The internet answers in {ms:.0} ms."),
                None => "The internet is connected.".to_owned(),
            };
            if snap.tunnel.state == TunnelState::Up {
                status.push_str(match tunnel.who {
                    TunnelUse::Everyone => " Your home goes out through the remote server.",
                    TunnelUse::Chosen => " The devices you chose go out through the remote server.",
                });
            }
            status.push_str(match fresh {
                0 => " Nothing needs you.",
                1 => " One device you have not seen before has joined.",
                _ => " Some devices you have not seen before have joined.",
            });
            (headline, status)
        };
        dom::text(&dom::id("headline"), &headline);
        dom::text(&dom::id("status"), &status);

        // Speed now, and the last half minute as bars.
        let megabits = internet.down * 8.0 / 1e6;
        self.anim.to(self.view.down, megabits);
        dom::text(
            &dom::id("up-text"),
            &format!("{} going up", fmt::rate(internet.up_rate)),
        );
        self.view.down_history.push_back(megabits);
        while self.view.down_history.len() > EQ_BARS {
            self.view.down_history.pop_front();
        }
        let peak = self
            .view
            .down_history
            .iter()
            .copied()
            .fold(1.0f64, f64::max);
        let offset = EQ_BARS - self.view.down_history.len();
        for (index, spring) in self.view.eq.iter().enumerate() {
            let value = index
                .checked_sub(offset)
                .and_then(|i| self.view.down_history.get(i))
                .map_or(0.04, |v| 0.06 + 0.94 * v / peak);
            self.anim.to(*spring, value);
        }

        // Figures.
        self.anim.to(self.view.devices, online.len() as f64);
        dom::text(
            &dom::id("dev-of"),
            &format!("of {} known", snap.devices.len()),
        );
        let wireless = online
            .iter()
            .filter(|d| {
                matches!(
                    d.medium,
                    hearth_proto::net::Medium::Wifi2 | hearth_proto::net::Medium::Wifi5
                )
            })
            .count();
        dom::text(
            &dom::id("dev-foot"),
            &format!("{wireless} on Wi-Fi, {} on cable", online.len() - wireless),
        );
        let share = fmt::fraction(snap.dns.blocked, snap.dns.queries);
        self.anim.to(self.view.block, share * 100.0);
        self.anim.to(self.view.block_bar, share);
        dom::text(
            &dom::id("block-of"),
            &format!("% of {} lookups", fmt::count(snap.dns.queries)),
        );
        match internet.latency_ms {
            Some(ms) => {
                self.anim.to(self.view.latency, ms as f64);
                dom::text(&dom::id("lat-unit"), "ms");
            }
            None => {
                dom::text(&dom::id("lat-num"), "–");
                dom::text(&dom::id("lat-unit"), "");
            }
        }
        dom::text(
            &dom::id("lat-foot"),
            &if internet.latency_ms.is_none() && !setup {
                "No answer to the last ping".to_owned()
            } else {
                format!("{:.0}% of pings lost in the last hour", internet.loss)
            },
        );
        let used = internet.today_down + internet.today_up;
        const GB: f64 = 1_073_741_824.0;
        let (value, unit) = if used as f64 >= GB {
            (used as f64 / GB, "GB")
        } else {
            (used as f64 / 1_048_576.0, "MB")
        };
        self.anim.to(self.view.today, value);
        dom::text(&dom::id("today-unit"), unit);
        dom::text(
            &dom::id("today-foot"),
            &format!(
                "{} down, {} up",
                fmt::size(internet.today_down),
                fmt::size(internet.today_up)
            ),
        );

        // What needs the person.
        let mut alerts = String::new();
        for alert in &snap.alerts {
            let class = match alert.level {
                Level::Critical => "alert critical",
                Level::Warn => "alert",
                Level::Info => "alert info",
            };
            let actions = if let Some(mac) = alert.key.strip_prefix("new:") {
                let mac = dom::esc(mac);
                format!(
                    r##"<span class="actions"><a class="more" href="#device/{mac}">Look at it</a><button class="more" type="button" data-act="block" data-mac="{mac}">Block</button><button class="more" type="button" data-act="seen" data-mac="{mac}">It is fine</button></span>"##
                )
            } else if alert.key == "setup" {
                r##"<span class="actions"><a class="more" href="#settings/internet">Open Settings</a></span>"##.to_owned()
            } else if alert.key == "tunnel" {
                r##"<span class="actions"><a class="more" href="#settings/server">Remote server</a></span>"##.to_owned()
            } else {
                String::new()
            };
            alerts.push_str(&format!(
                r#"<div class="{class}">{}<span class="grow">{}</span>{actions}</div>"#,
                dom::icon(if alert.level == Level::Info {
                    "circle-help"
                } else {
                    "triangle-alert"
                }),
                dom::esc(&alert.text)
            ));
        }
        dom::id("alerts").set_hidden(alerts.is_empty());
        dom::set_html("alerts", alerts);

        // Who is using the most.
        let mut busy: Vec<_> = online.iter().filter(|d| d.down + d.up > 1000.0).collect();
        busy.sort_by(|a, b| (b.down + b.up).total_cmp(&(a.down + a.up)));
        let top = busy.first().map_or(1.0, |d| d.down + d.up);
        let rows: String = busy
            .iter()
            .take(TALKERS)
            .map(|device| {
                format!(
                    r##"<a class="item" href="#device/{mac}"><span class="{blob}">{icon}</span><span class="grow"><b>{name}</b><span class="sub">{sub}</span></span><span class="bar" aria-hidden="true"><i style="transform:scaleX({width:.3})"></i></span><span class="rate">{rate}</span></a>"##,
                    mac = dom::esc(&device.mac),
                    blob = blob_of(&device.mac, true),
                    icon = dom::icon(icon_for(&device.kind)),
                    name = dom::esc(&device.name),
                    sub = dom::esc(&format!("{} · {}", device.ip, crate::devices::medium_word(device))),
                    width = ((device.down + device.up) / top).clamp(0.02, 1.0),
                    rate = fmt::rate(device.down),
                )
            })
            .collect();
        dom::id("talkers-empty").set_hidden(!rows.is_empty());
        dom::set_html("talkers", rows);

        // The connections, by the part each plays.
        let mut links = String::new();
        if snap.tunnel.state != TunnelState::Off {
            let (dot, on, tag) = match snap.tunnel.state {
                TunnelState::Up => ("", " on", "Up"),
                TunnelState::Down => (" off", "", "Not answering"),
                _ => (" off", "", "Connecting"),
            };
            let mut detail = tunnel.host.clone();
            if let Some(ms) = snap.tunnel.latency_ms {
                detail.push_str(&format!(" · {ms:.0} ms"));
            }
            links.push_str(&format!(
                r##"<div class="item"><span class="dot{dot}"></span><a class="grow" href="#settings/server"><b>Remote server</b><span class="sub">{}</span></a><span class="tag{on}">{tag}</span></div>"##,
                dom::esc(&detail),
            ));
        }
        for link in snap
            .links
            .iter()
            .filter(|l| l.role != Role::Other && l.name != TUNNEL_IFACE)
        {
            let (title, tag) = match link.role {
                Role::Internet => ("Internet", if link.up { "Up" } else { "Down" }),
                Role::Home if link.name == hearth_proto::net::LAN_BRIDGE => {
                    ("Home network", "Bridge")
                }
                Role::Home => ("Home port", if link.up { "Connected" } else { "No cable" }),
                Role::Wifi => ("Wi-Fi", if link.up { "On air" } else { "Off" }),
                Role::Guest => ("Guest Wi-Fi", if link.up { "On air" } else { "Off" }),
                Role::Vpn => ("VPN", "WireGuard"),
                Role::Other => ("", ""),
            };
            let mut detail = link.name.clone();
            if let Some(speed) = link.speed_mbit.filter(|_| link.up) {
                detail.push_str(&format!(
                    " · {}",
                    if speed >= 1000 {
                        format!("{} Gb/s", speed / 1000)
                    } else {
                        format!("{speed} Mb/s")
                    }
                ));
            }
            if !link.address.is_empty() {
                detail.push_str(&format!(" · {}", link.address));
            }
            let on = link.up && link.role == Role::Internet;
            links.push_str(&format!(
                r#"<div class="item"><span class="dot{}"></span><span class="grow"><b>{title}</b><span class="sub">{}</span></span><span class="tag{}">{tag}</span></div>"#,
                if link.up { "" } else { " off" },
                dom::esc(&detail),
                if on { " on" } else { "" },
            ));
        }
        if links.is_empty() {
            links = r#"<p class="empty">No network ports have a part to play yet.</p>"#.into();
        }
        dom::set_html("links", links);
    }

    // ---- History ---------------------------------------------------------

    /// Asks for history if the overview is showing and what we have is old.
    pub(crate) fn refresh_history(&mut self, force: bool) {
        let now = js_sys::Date::now();
        let wait = if self.hist.points.len() < 2 {
            FIRST_REFRESH_MS
        } else {
            REFRESH_MS
        };
        if self.page != "overview" || !self.online || (!force && now - self.hist.asked_at < wait) {
            return;
        }
        self.hist.asked_at = now;
        self.send(&ClientMsg::History {
            range: self.hist.range,
        });
    }

    pub(crate) fn on_history(&mut self, range: Range, points: Vec<HistoryPoint>) {
        if range == self.hist.range {
            self.hist.points = points;
            self.plot_history();
        }
    }

    fn plot_history(&mut self) {
        let points = &self.hist.points;
        let too_few = points.len() < 2;
        dom::id("hist-empty").set_hidden(!too_few);
        dom::id("hist-chart").set_hidden(too_few);
        dom::id("hist-figures").set_hidden(too_few);
        if too_few {
            self.hist.chart = None;
            return;
        }
        let of = |f: fn(&HistoryPoint) -> f64| points.iter().map(f).collect::<Vec<f64>>();
        let (series, unit): (Vec<(&str, Vec<f64>)>, &str) = match self.hist.metric.as_str() {
            "latency" => (
                vec![("Latency", of(|p| p.latency_ms.unwrap_or(0.0) as f64))],
                " ms",
            ),
            "devices" => (vec![("Devices online", of(|p| p.devices as f64))], ""),
            _ => (
                vec![("Down", of(|p| p.down as f64)), ("Up", of(|p| p.up as f64))],
                " Mb/s",
            ),
        };
        dom::set_html(
            "hist-figures",
            hearth_ui::chart::figures(&series[0].1, unit),
        );
        let count = points.len();
        // Drawn at the width it has, so the labels stay readable on a phone.
        let width = dom::id("hist-chart").client_width().clamp(280, 1440);
        let key = (self.hist.metric.clone(), self.hist.range, count, width);
        if self.hist.chart.is_none() || self.hist.built_for != key {
            // A few time labels along the bottom; the rest stay blank.
            let shown = if width < 600 { X_LABELS / 2 } else { X_LABELS };
            let step = (count / shown).max(1);
            let labels: Vec<String> = points
                .iter()
                .enumerate()
                .map(|(i, p)| match (i % step == step / 2, self.hist.range) {
                    (false, _) => String::new(),
                    (true, Range::Week) => fmt::weekday(p.time).to_owned(),
                    (true, _) => fmt::clock(p.time),
                })
                .collect();
            let mut chart = Chart::area()
                .size(f64::from(width), if width < 600 { 200.0 } else { 240.0 })
                .smooth(true)
                .legend(series.len() > 1)
                .unit(unit)
                .labels(labels);
            for (name, values) in &series {
                chart = chart.series(*name, values.iter().copied());
            }
            self.hist.chart = Some(AnimatedChart::grow_in(chart));
            self.hist.built_for = key;
        } else if let Some(chart) = &mut self.hist.chart {
            for (index, (_, values)) in series.into_iter().enumerate() {
                chart.set_series(index, values);
            }
        }
        self.hist.live = true;
        hearth_ui::frame::kick();
    }

    /// One animation frame of the chart. Returns whether it is still moving.
    pub(crate) fn draw_history(&mut self, dt: f64) -> bool {
        let Some(chart) = &mut self.hist.chart else {
            self.hist.live = false;
            return false;
        };
        self.hist.live = chart.advance(dt);
        dom::id("hist-chart").set_inner_html(&chart.chart().to_svg_with(&chart::theme()));
        self.hist.live
    }
}

pub(crate) fn wire() {
    dom::listen_forever(&dom::id("hist-metric"), "click", |e: web_sys::Event| {
        let Some(metric) =
            dom::hit(&e, "[data-metric]").and_then(|b| b.get_attribute("data-metric"))
        else {
            return;
        };
        crate::with(|app| {
            dom::press_only(&dom::id("hist-metric"), "data-metric", &metric);
            app.hist.metric = metric;
            app.plot_history();
        });
    });
    dom::listen_forever(&dom::id("hist-range"), "click", |e: web_sys::Event| {
        let Some(name) = dom::hit(&e, "[data-range]").and_then(|b| b.get_attribute("data-range"))
        else {
            return;
        };
        let range = match name.as_str() {
            "day" => Range::Day,
            "week" => Range::Week,
            _ => Range::Hour,
        };
        crate::with(|app| {
            dom::press_only(&dom::id("hist-range"), "data-range", &name);
            app.hist.range = range;
            app.refresh_history(true);
        });
    });
}
