//! Pushes alerts to a phone. The request is what ntfy expects (text in the
//! body, title and priority in headers), which plain webhooks also accept.

use std::time::Duration;

use hearth_proto::Level;

/// Returns the address in the form it should be stored, or why it is not one.
pub fn check_url(url: &str) -> Result<String, String> {
    let url = url.trim();
    if url.is_empty() {
        return Ok(String::new());
    }
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"));
    match rest {
        Some(rest) if !rest.is_empty() && !rest.starts_with('/') && !url.contains(char::is_whitespace) => {
            Ok(url.to_owned())
        }
        _ => Err("Enter a web address that starts with https:// or http://, such as https://ntfy.sh/my-topic.".into()),
    }
}

/// Sends one notification. Blocking: call it from `spawn_blocking`.
pub fn send(url: &str, title: &str, text: &str, level: Level) -> Result<(), String> {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .build();
    let agent: ureq::Agent = config.into();
    let (priority, tag) = match level {
        Level::Critical => ("5", "rotating_light"),
        Level::Warn => ("4", "warning"),
        Level::Info => ("3", "white_check_mark"),
    };
    agent
        .post(url)
        .header("Title", title)
        .header("Priority", priority)
        .header("Tags", tag)
        .send(text)
        .map(drop)
        .map_err(|e| format!("The notification was not delivered: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_checked() {
        assert_eq!(
            check_url("  https://ntfy.sh/my-topic "),
            Ok("https://ntfy.sh/my-topic".into())
        );
        assert_eq!(check_url(""), Ok(String::new()));
        for bad in [
            "ntfy.sh/topic",
            "ftp://x",
            "https://",
            "https:///x",
            "http://a b",
        ] {
            assert!(check_url(bad).is_err(), "{bad:?} must be refused");
        }
    }
}
