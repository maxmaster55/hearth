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
                "<div><dt>{name}</dt><dd>{}<small>{}</small></dd></div>",
                number(value, unit),
                dom::esc(unit.trim())
            )
        })
        .concat()
}

/// A figure with the digits `fmt::rate` shows: a rate under 10 Mb/s keeps a
/// decimal, which one whole number would round away.
fn number(value: f64, unit: &str) -> String {
    if unit.trim() == "Mb/s" && value < 10.0 {
        format!("{value:.1}")
    } else {
        format!("{value:.0}")
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_rates_keep_a_decimal_like_fmt_rate() {
        let text = figures(&[0.4, 2.5, 9.96], " Mb/s");
        assert!(text.contains("<dt>Latest</dt><dd>10.0<"), "{text}");
        assert!(text.contains("<dt>Average</dt><dd>4.3<"), "{text}");
        assert!(figures(&[40.0, 60.0], " Mb/s").contains("<dd>60<"));
        assert!(figures(&[3.4], "%").contains("<dd>3<"));
        assert_eq!(figures(&[], " Mb/s"), "");
    }
}
