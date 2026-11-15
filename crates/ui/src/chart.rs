//! What the frontends' charts share.

use weaver_charts::Theme;

use crate::dom;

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
