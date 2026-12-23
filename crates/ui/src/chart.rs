//! What the frontends' charts share.

use weaver_charts::Theme;

use crate::dom;

/// The figures a chart is read for: where its line ends, its average and
/// its peak, as the inside of a `<dl>`.
pub fn figures(values: &[f64], unit: &str) -> String {
    let Some(latest) = values.last() else {
        return String::new();
    };
    let average = values.iter().sum::<f64>() / values.len() as f64;
    let peak = values.iter().copied().fold(f64::MIN, f64::max);
    [("Latest", *latest), ("Average", average), ("Peak", peak)]
        .map(|(name, value)| {
            format!(
                "<div><dt>{name}</dt><dd>{value:.0}<small>{}</small></dd></div>",
                dom::esc(unit.trim())
            )
        })
        .concat()
}

/// A chart theme taken from the page's own colours, so it follows the theme.
pub fn theme() -> Theme {
    let root = dom::doc().document_element().expect("has a root");
    let style = dom::window().get_computed_style(&root).ok().flatten();
    let color = |name: &str, fallback: &str| {
        style
            .as_ref()
            .and_then(|s| s.get_property_value(name).ok())
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| fallback.to_owned())
    };
    Theme {
        background: None,
        grid: color("--s2", "#d5e4e8"),
        axis: color("--s2", "#d5e4e8"),
        label: color("--mut", "#3f484b"),
        track: color("--s2", "#d5e4e8"),
        value: color("--ink", "#171c1e"),
        series: vec![color("--p", "#006879"), color("--mut", "#3f484b")],
        font: "Roboto Flex, system-ui, sans-serif".into(),
    }
}
