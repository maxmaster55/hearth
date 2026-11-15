//! Form controls bound to the configuration by path, so a settings page is
//! markup and nothing else.
//!
//! A control names the setting it edits, as in `data-path="wan.mtu"`. When
//! it changes, the draft is turned into JSON, the value is written at that
//! path, and the result is read back as a configuration.

use hearth_proto::net::Config;
use hearth_ui::dom;
use serde_json::Value;

/// Writes `value` at `path` ("wifi.guest.enabled", "routes.0.via").
pub fn set(config: &Config, path: &str, value: Value) -> Result<Config, String> {
    let mut root = serde_json::to_value(config).expect("configurations serialise");
    let mut slot = &mut root;
    for key in path.split('.') {
        slot = match key.parse::<usize>() {
            Ok(index) => slot.get_mut(index),
            Err(_) => slot.get_mut(key),
        }
        .ok_or_else(|| format!("There is no setting called {path}."))?;
    }
    *slot = value;
    serde_json::from_value(root).map_err(|_| "That value does not fit this setting.".to_owned())
}

/// What a control's text means, by its `data-kind`.
pub fn parse(kind: &str, text: &str) -> Result<Value, String> {
    let text = text.trim();
    match kind {
        "int" => text
            .parse::<u64>()
            .map(Value::from)
            .map_err(|_| "Enter a whole number.".to_owned()),
        // Several values in one box, separated by commas, spaces or lines.
        "list" => Ok(Value::from(
            text.split([',', ' ', '\n'])
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>(),
        )),
        _ => Ok(Value::from(text)),
    }
}

/// A labelled text box.
pub fn text(label: &str, path: &str, value: &str, extra: &str) -> String {
    format!(
        r#"<label class="field">{}<input type="text" data-path="{path}" value="{}" autocomplete="off" spellcheck="false" {extra}></label>"#,
        dom::esc(label),
        dom::esc(value)
    )
}

pub fn number(label: &str, path: &str, value: u64) -> String {
    format!(
        r#"<label class="field">{}<input type="text" inputmode="numeric" data-path="{path}" data-kind="int" value="{value}" autocomplete="off"></label>"#,
        dom::esc(label)
    )
}

pub fn password(label: &str, path: &str, value: &str) -> String {
    format!(
        r#"<label class="field">{}<input type="password" data-path="{path}" value="{}" autocomplete="off"></label>"#,
        dom::esc(label),
        dom::esc(value)
    )
}

/// Several values in one box.
pub fn list(label: &str, hint: &str, path: &str, values: &[String]) -> String {
    format!(
        r#"<label class="field">{}<input type="text" data-path="{path}" data-kind="list" value="{}" autocomplete="off" spellcheck="false"><small>{}</small></label>"#,
        dom::esc(label),
        dom::esc(&values.join(", ")),
        dom::esc(hint)
    )
}

/// A choice. `options` are (value, label); `kind` is "" or "int".
pub fn select(
    label: &str,
    path: &str,
    kind: &str,
    current: &str,
    options: &[(String, String)],
) -> String {
    let mut items = String::new();
    // A value the list does not offer still has to show, or it would be
    // silently replaced by the first option.
    if !options.iter().any(|(value, _)| value == current) && !current.is_empty() {
        items.push_str(&format!(
            r#"<option value="{0}" selected>{0}</option>"#,
            dom::esc(current)
        ));
    }
    for (value, text) in options {
        let selected = if value == current { " selected" } else { "" };
        items.push_str(&format!(
            r#"<option value="{}"{selected}>{}</option>"#,
            dom::esc(value),
            dom::esc(text)
        ));
    }
    format!(
        r#"<label class="field">{}<select data-path="{path}" data-kind="{kind}">{items}</select></label>"#,
        dom::esc(label)
    )
}

/// A switch on its own: `attrs` says what a click does.
pub fn switch(label: &str, on: bool, attrs: &str) -> String {
    format!(
        r#"<button class="switch" type="button" role="switch" aria-checked="{on}" aria-label="{}" {attrs}><span class="track"><span class="knob"></span></span></button>"#,
        dom::esc(label)
    )
}

/// A row with a title, an explanation and something to press on the right.
pub fn row(title: &str, about: &str, control: &str) -> String {
    format!(
        r#"<div class="setrow"><div><b>{}</b><p>{}</p></div>{control}</div>"#,
        dom::esc(title),
        dom::esc(about)
    )
}

/// A row whose switch flips the true-or-false setting at `path`.
pub fn toggle(title: &str, about: &str, path: &str, on: bool) -> String {
    row(
        title,
        about,
        &switch(title, on, &format!(r#"data-toggle="{path}""#)),
    )
}

/// One-of-a-few buttons that set the setting at `path`.
pub fn choice(label: &str, path: &str, current: &str, options: &[(&str, &str)]) -> String {
    let buttons: String = options
        .iter()
        .map(|(value, text)| {
            format!(
                r#"<button class="filter" type="button" data-set="{path}" data-value="{value}" aria-pressed="{}">{}</button>"#,
                *value == current,
                dom::esc(text)
            )
        })
        .collect();
    format!(
        r#"<div class="filters" role="group" aria-label="{}">{buttons}</div>"#,
        dom::esc(label)
    )
}

/// A setting's value as the word serde gives it: `Band::G5` is "g5".
pub fn word<T: serde::Serialize>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(Value::String(word)) => word,
        Ok(other) => other.to_string(),
        Err(_) => String::new(),
    }
}
