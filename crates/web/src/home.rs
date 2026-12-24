//! The parts of the home page that came after the first dashboard: alerts,
//! pinned apps, the update button and the history chart.

use hearth_proto::{ClientMsg, HistoryPoint, Level, Range};
use hearth_ui::chart::theme as chart_theme;
use wasm_bindgen::JsCast;
use weaver_charts::{AnimatedChart, Chart};
use web_sys::Element;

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

impl Ui {
    pub(crate) fn render_alerts(&mut self) {
        let mut markup = String::new();
        for alert in &self.snap.alerts {
            let (class, icon) = match alert.level {
                Level::Critical => ("alert critical", "octagon-alert"),
                _ => ("alert", "triangle-alert"),
            };
            markup.push_str(&format!(
                r#"<div class="{class}" role="alert"><span class="icon">{}</span><span class="alert-text">{}</span>{}</div>"#,
                dom::icon(icon),
                dom::esc(&alert.text),
                alert_link(&alert.key)
            ));
        }
        dom::id("alerts").set_hidden(markup.is_empty());
        self.html("alerts", markup);
    }

    pub(crate) fn render_pinned(&mut self) {
        let mut markup = String::new();
        for app in self.snap.apps.iter().filter(|a| a.pinned) {
            markup.push_str(&format!(
                r##"<a class="pin{}" href="#app/{}"><span class="mini" aria-hidden="true">{}</span><span class="pin-text"><span class="pin-name">{}</span><span class="pin-use" data-use="{}" aria-hidden="true"></span></span><span class="dot" aria-hidden="true"></span><span class="sr">{}</span></a>"##,
                if app.running() { "" } else { " off" },
                dom::esc(&app.id),
                tiles::mark(&app.name, app.icon.as_deref()),
                dom::esc(&app.name),
                dom::esc(&app.id),
                if app.running() { "running" } else { "stopped" },
            ));
        }
        dom::id("pinned").set_hidden(markup.is_empty());
        self.html("pinned", markup);
        // Filled in afterwards: these move all the time, and markup that
        // changed would load every icon again.
        let uses = dom::id("pinned").query_selector_all("[data-use]");
        for app in self.snap.apps.iter().filter(|a| a.pinned) {
            let Ok(uses) = &uses else { break };
            for i in 0..uses.length() {
                let Some(slot) = uses.item(i).and_then(|n| n.dyn_into::<Element>().ok()) else {
                    continue;
                };
                if slot.get_attribute("data-use").as_deref() == Some(&app.id) {
                    dom::text(&slot, &tiles::usage(app));
                }
            }
        }
    }

    pub(crate) fn render_update_all(&mut self) {
        let waiting = self.snap.apps.iter().filter(|a| a.update).count();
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
