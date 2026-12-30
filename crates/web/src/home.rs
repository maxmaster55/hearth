//! The parts of the home page that came after the first dashboard: alerts,
//! pinned apps, the update button and the history chart.

use std::collections::HashMap;

use hearth_proto::{App, ClientMsg, HistoryPoint, Level, Range};
use hearth_ui::chart::theme as chart_theme;
use weaver_charts::{AnimatedChart, Chart};

use crate::{dom, fmt, tiles, Ui};

/// Ask for fresh history this often while the home page is open.
const REFRESH_MS: f64 = 30_000.0;
/// Until there is enough to draw, look again sooner.
const FIRST_REFRESH_MS: f64 = 10_000.0;
const X_LABELS: usize = 6;

pub(crate) struct History {
    pub metric: String,
    pub range: Range,
    points: Vec<HistoryPoint>,
    chart: Option<AnimatedChart>,
    /// What the chart was built for; a change means building it again.
    built_for: (String, Range, usize, i32),
    pub live: bool,
    asked_at: f64,
}

impl Default for History {
    fn default() -> Self {
        History {
            metric: "cpu".into(),
            range: Range::Hour,
            points: Vec::new(),
            chart: None,
            built_for: (String::new(), Range::Hour, 0, 0),
            live: false,
            asked_at: 0.0,
        }
    }
}

/// Where to go about an alert, for the kinds that have a page.
fn alert_link(key: &str) -> String {
    let (kind, about) = key.split_once(':').unwrap_or((key, ""));
    let (page, label) = match kind {
        "disk" | "smart" => ("storage".to_owned(), "See storage"),
        "loop" | "crash" => (format!("app/{about}"), "Open its page"),
        _ => return String::new(),
    };
    format!(
        r##"<a class="more" href="#{}">{label}</a>"##,
        dom::esc(&page)
    )
}

/// The markup of one line in the list of problems. What can change while the
/// problem lasts is not in here, and is put in by [`fill_alert`].
fn alert_row(key: &str, actions: &str) -> String {
    format!(
        r#"<div class="alert" data-key="{}"><span class="icon" aria-hidden="true"></span><span class="alert-text"></span><span class="actions">{actions}</span></div>"#,
        dom::esc(key),
    )
}

fn fill_alert(row: &web_sys::Element, level: Level, icon: &str, text: &str) {
    dom::toggle_class(row, "critical", level == Level::Critical);
    dom::toggle_class(row, "info", level == Level::Info);
    if row.get_attribute("data-look").as_deref() != Some(icon) {
        dom::attr(row, "data-look", icon);
        dom::within(row, ".icon").set_inner_html(&dom::icon(icon));
    }
    dom::text(&dom::within(row, ".alert-text"), text);
}

impl Ui {
    /// Problems, worst first. Several fold into one line until asked for, so
    /// a bad day does not push the rest of the page off the screen.
    pub(crate) fn render_alerts(&mut self) {
        let mut rows = Vec::new();
        let mut looks = Vec::new();
        let open = self.snap.open_alerts().count();
        if open > 1 {
            let critical = self.snap.open_alerts().any(|a| a.level == Level::Critical);
            let level = if critical { Level::Critical } else { Level::Warn };
            rows.push(alert_row(
                "",
                r#"<button class="more" data-unfold-alerts type="button"></button><button class="more" data-dismiss-all type="button">Dismiss all</button>"#,
            ));
            looks.push((level, "bell", format!("{open} things to look at.")));
        }
        let listed = open == 1 || self.alerts_open;
        for alert in self.snap.open_alerts().filter(|_| listed) {
            let icon = match alert.level {
                Level::Critical => "octagon-alert",
                Level::Warn => "triangle-alert",
                Level::Info => "info",
            };
            rows.push(alert_row(
                &alert.key,
                &format!(
                    r#"{}<button class="more" data-dismiss-alert="{}" type="button">Dismiss</button>"#,
                    alert_link(&alert.key),
                    dom::esc(&alert.key)
                ),
            ));
            looks.push((alert.level, icon, alert.text.clone()));
        }
        dom::id("alerts").set_hidden(rows.is_empty());
        for (row, (level, icon, text)) in dom::set_list("alerts", rows).iter().zip(&looks) {
            fill_alert(row, *level, icon, text);
        }
        if open > 1 {
            let unfold = dom::within(&dom::id("alerts"), "[data-unfold-alerts]");
            dom::attr(&unfold, "aria-expanded", if self.alerts_open { "true" } else { "false" });
            dom::text(&unfold, if self.alerts_open { "Show fewer" } else { "Show all" });
        }
        self.announce_alerts();
        self.render_dismissed();
    }

    /// Reads out a problem that is new, or worse, since the last look, on any
    /// page. Those that were there when the page opened are not news.
    fn announce_alerts(&mut self) {
        let now: HashMap<String, Level> =
            self.snap.open_alerts().map(|a| (a.key.clone(), a.level)).collect();
        if let Some(before) = self.alerts_known.as_ref().filter(|before| **before != now) {
            let fresh: Vec<&str> = self
                .snap
                .open_alerts()
                .filter(|a| before.get(&a.key).is_none_or(|was| a.level > *was))
                .map(|a| a.text.as_str())
                .collect();
            // Empty when something only ended or eased, so that the same words
            // are news again when it comes back.
            dom::text(&dom::id("alerts-news"), &fresh.join(" "));
        }
        self.alerts_known = Some(now);
    }

    /// Settings: problems that are still there and were dismissed.
    fn render_dismissed(&mut self) {
        let dismissed = || self.snap.alerts.iter().filter(|a| a.dismissed);
        let rows: Vec<String> = dismissed()
            .map(|alert| {
                format!(
                    r#"<div class="source"><p></p><button class="more" data-restore-alert="{}" type="button">Show again</button></div>"#,
                    dom::esc(&alert.key)
                )
            })
            .collect();
        dom::id("dismissed-panel").set_hidden(rows.is_empty());
        for (row, alert) in dom::set_list("dismissed", rows).iter().zip(dismissed()) {
            dom::text(&dom::within(row, "p"), &alert.text);
        }
    }

    pub(crate) fn render_pinned(&mut self) {
        let pinned: Vec<&App> = self.snap.apps.iter().filter(|a| a.pinned).collect();
        let rows = pinned
            .iter()
            .map(|app| {
                format!(
                    r##"<a class="pin" href="#app/{}"><span class="mini t{}" aria-hidden="true">{}</span><span class="pin-text"><span class="pin-name">{}</span><span class="pin-use" aria-hidden="true"></span></span><span class="dot" aria-hidden="true"></span><span class="sr"></span></a>"##,
                    dom::esc(&app.id),
                    tiles::tone(&app.id),
                    tiles::mark(&app.name, app.icon.as_deref()),
                    dom::esc(&app.name),
                )
            })
            .collect();
        dom::id("pinned").set_hidden(pinned.is_empty());
        // Filled in afterwards: these move all the time, and markup that
        // changed would load the icon again.
        for (pin, app) in dom::set_list("pinned", rows).iter().zip(&pinned) {
            dom::toggle_class(pin, "off", !app.running());
            dom::text(&dom::within(pin, ".pin-use"), &tiles::usage(app));
            dom::text(
                &dom::within(pin, ".sr"),
                if app.running() { "running" } else { "stopped" },
            );
        }
    }

    pub(crate) fn render_update_all(&mut self) {
        // Only what Hearth can recreate: an app made without Compose is updated
        // the way it was made.
        let waiting = self.snap.apps.iter().filter(|a| a.update && a.stack).count();
        let button = dom::id("update-all");
        button.set_hidden(waiting == 0);
        dom::text(&button, &format!("Update {}", fmt::plural(waiting, "app")));
    }

    /// Asks for history if the home page is showing and what we have is old.
    pub(crate) fn refresh_history(&mut self, force: bool) {
        let now = js_sys::Date::now();
        let wait = if self.hist.points.len() < 2 {
            FIRST_REFRESH_MS
        } else {
            REFRESH_MS
        };
        if self.page != "home" || !self.online || (!force && now - self.hist.asked_at < wait) {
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

    /// The series to draw for the chosen metric, and how to label the axis.
    fn history_series(
        &self,
    ) -> (
        Vec<(&'static str, Vec<f64>)>,
        &'static str,
        Option<(f64, f64)>,
    ) {
        let points = plotted(&self.hist.metric, &self.hist.points);
        let of = |f: fn(&HistoryPoint) -> f32| {
            points.iter().map(|p| f64::from(f(p))).collect::<Vec<_>>()
        };
        match self.hist.metric.as_str() {
            "mem" => (vec![("Memory", of(|p| p.mem))], "%", Some((0.0, 100.0))),
            "net" => (
                vec![("Down", of(|p| p.net_down)), ("Up", of(|p| p.net_up))],
                " Mb/s",
                None,
            ),
            "temp" => (
                // Only the readings there were: a gap is not 0 °C.
                vec![("Temperature", points.iter().filter_map(|p| p.temp_c).map(f64::from).collect())],
                " °C",
                None,
            ),
            _ => (vec![("CPU", of(|p| p.cpu))], "%", Some((0.0, 100.0))),
        }
    }

    pub(crate) fn plot_history(&mut self) {
        let no_sensor =
            self.hist.metric == "temp" && self.hist.points.iter().all(|p| p.temp_c.is_none());
        let too_few = plotted(&self.hist.metric, &self.hist.points).len() < 2;
        let empty = dom::id("hist-empty");
        empty.set_hidden(!(too_few || no_sensor));
        dom::id("hist-chart").set_hidden(too_few || no_sensor);
        dom::id("hist-figures").set_hidden(too_few || no_sensor);
        if no_sensor && !too_few {
            dom::text(&empty, "This machine reports no temperature sensor.");
        } else {
            dom::text(
                &empty,
                "History builds up while the server runs. Check back in a few minutes.",
            );
        }
        if too_few || no_sensor {
            self.hist.chart = None;
            return;
        }

        let (series, unit, y_range) = self.history_series();
        dom::set_html(
            "hist-figures",
            hearth_ui::chart::figures(&series[0].1, unit),
        );
        let shown_points = plotted(&self.hist.metric, &self.hist.points);
        let count = shown_points.len();
        // Drawn at the width it has, so the labels stay readable on a phone.
        let width = dom::id("hist-chart").client_width().clamp(280, 1440);
        let key = (self.hist.metric.clone(), self.hist.range, count, width);
        if self.hist.chart.is_none() || self.hist.built_for != key {
            // A few time labels along the bottom; the rest stay blank.
            let shown = if width < 600 { X_LABELS / 2 } else { X_LABELS };
            let step = (count / shown).max(1);
            let labels: Vec<String> = shown_points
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
            if let Some((low, high)) = y_range {
                chart = chart.y_range(low, high);
            }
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
        crate::kick();
    }

    /// Draws the chart again in the colours of the theme just picked.
    pub(crate) fn repaint_history(&mut self) {
        self.hist.live = self.hist.chart.is_some();
        crate::kick();
    }

    /// One animation frame of the chart. Returns whether it is still moving.
    pub(crate) fn draw_history(&mut self, dt: f64) -> bool {
        let Some(chart) = &mut self.hist.chart else {
            self.hist.live = false;
            return false;
        };
        self.hist.live = chart.advance(dt);
        dom::id("hist-chart").set_inner_html(&chart.chart().to_svg_with(&chart_theme()));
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
        crate::with(|ui| {
            dom::press_only(&dom::id("hist-metric"), "data-metric", &metric);
            ui.hist.metric = metric;
            ui.plot_history();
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
        crate::with(|ui| {
            dom::press_only(&dom::id("hist-range"), "data-range", &name);
            ui.hist.range = range;
            ui.refresh_history(true);
        });
    });
    dom::listen_forever(&dom::id("alerts"), "click", |e: web_sys::Event| {
        crate::with(|ui| {
            if dom::hit(&e, "[data-unfold-alerts]").is_some() {
                ui.alerts_open = !ui.alerts_open;
                ui.render_alerts();
                return;
            }
            let keys: Vec<String> = if dom::hit(&e, "[data-dismiss-all]").is_some() {
                ui.snap.open_alerts().map(|a| a.key.clone()).collect()
            } else {
                dom::hit(&e, "[data-dismiss-alert]")
                    .and_then(|b| b.get_attribute("data-dismiss-alert"))
                    .into_iter()
                    .collect()
            };
            if keys.is_empty() {
                return;
            }
            if ui.send(&ClientMsg::DismissAlerts { keys }) {
                ui.say("Dismissed. It comes back only if it gets worse or happens again later.", None);
            } else {
                ui.say("Not connected, so nothing changed. Try again in a moment.", None);
            }
        });
    });
    dom::listen_forever(&dom::id("dismissed"), "click", |e: web_sys::Event| {
        let Some(key) = dom::hit(&e, "[data-restore-alert]").and_then(|b| b.get_attribute("data-restore-alert")) else {
            return;
        };
        crate::with(|ui| ui.request(ClientMsg::RestoreAlerts { keys: vec![key] }));
    });
    dom::listen_forever(&dom::id("update-all"), "click", |_: web_sys::Event| {
        crate::with(|ui| ui.request(ClientMsg::UpdateAll));
    });
}

/// The points a metric is drawn from: for temperature only those with a
/// reading, so a gap is neither a drop to 0 °C nor part of the figures.
fn plotted<'a>(metric: &str, points: &'a [HistoryPoint]) -> Vec<&'a HistoryPoint> {
    points
        .iter()
        .filter(|p| metric != "temp" || p.temp_c.is_some())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(time: u64, temp_c: Option<f32>) -> HistoryPoint {
        HistoryPoint {
            time,
            cpu: 1.0,
            mem: 1.0,
            net_down: 0.0,
            net_up: 0.0,
            temp_c,
        }
    }

    #[test]
    fn missing_temperatures_are_not_zero_degrees() {
        let points = [at(1, None), at(2, Some(50.0)), at(3, None), at(4, Some(60.0))];
        let temps: Vec<f32> = plotted("temp", &points).iter().filter_map(|p| p.temp_c).collect();
        assert_eq!(temps, [50.0, 60.0]);
        // Other metrics keep every point.
        assert_eq!(plotted("cpu", &points).len(), 4);
        // The figures are of the readings only.
        let figures = hearth_ui::chart::figures(&[50.0, 60.0], " °C");
        assert!(figures.contains("<dt>Average</dt><dd>55<small>°C"), "{figures}");
        assert!(figures.contains("<dt>Latest</dt><dd>60<"), "{figures}");
    }
}
