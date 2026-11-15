//! Builds the list of blocked names dnsmasq loads, from hosts files
//! published on the web.

use std::collections::BTreeSet;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use hearth_proto::net::Config;

use crate::validate::name_ok;

const ADS: &str = "https://raw.githubusercontent.com/StevenBlack/hosts/master/hosts";
const ADULT: &str =
    "https://raw.githubusercontent.com/StevenBlack/hosts/master/alternates/porn-only/hosts";
/// No list is allowed to be larger than this.
const MAX_LIST_BYTES: u64 = 64 * 1024 * 1024;

/// The lists this configuration asks for.
pub fn sources(config: &Config) -> Vec<String> {
    let dns = &config.dns;
    let mut urls = Vec::new();
    if dns.block_ads {
        urls.push(ADS.to_owned());
    }
    if dns.block_adult {
        urls.push(ADULT.to_owned());
    }
    urls.extend(dns.lists.iter().cloned());
    urls
}

/// The names in a hosts file: `0.0.0.0 ads.example`, or one name per line.
pub fn parse(text: &str, into: &mut BTreeSet<String>) {
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        let mut words = line.split_whitespace();
        let name = match (words.next(), words.next()) {
            (Some("0.0.0.0" | "127.0.0.1" | "::" | "::1"), Some(name)) => name,
            (Some(name), None) => name,
            _ => continue,
        };
        let name = name.trim_matches('.').to_ascii_lowercase();
        // Hosts files also list the machine's own names.
        let own = matches!(
            name.as_str(),
            "localhost" | "localhost.localdomain" | "local" | "broadcasthost" | "0.0.0.0"
        );
        if !own && name.contains('.') && name_ok(&name) {
            into.insert(name);
        }
    }
}

/// dnsmasq settings that answer "nowhere" for every name, minus `allow`.
pub fn render(names: &BTreeSet<String>, allow: &[String]) -> String {
    let mut out = String::with_capacity(names.len() * 28);
    for name in names.iter().filter(|name| !allow.contains(name)) {
        out.push_str("address=/");
        out.push_str(name);
        out.push_str("/#\n");
    }
    out
}

fn fetch(url: &str) -> Result<String, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .into();
    let mut response = agent.get(url).call().map_err(|e| format!("{url}: {e}"))?;
    let mut text = String::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_LIST_BYTES)
        .read_to_string(&mut text)
        .map_err(|e| format!("{url}: {e}"))?;
    Ok(text)
}

/// Downloads the lists and writes `file`. Returns how many names it holds,
/// whether the file changed, and the lists that could not be fetched. If none could, `file` is left
/// as it was: an old list is better than none.
pub fn build(config: &Config, file: &Path) -> Result<(u64, bool, Vec<String>), String> {
    let urls = sources(config);
    let mut names = BTreeSet::new();
    let mut failed = Vec::new();
    for url in &urls {
        match fetch(url) {
            Ok(text) => parse(&text, &mut names),
            Err(message) => failed.push(message),
        }
    }
    if !urls.is_empty() && failed.len() == urls.len() {
        return Err(failed.join("; "));
    }
    let text = render(&names, &config.dns.allow);
    let count = text.lines().count() as u64;
    if std::fs::read_to_string(file).is_ok_and(|old| old == text) {
        return Ok((count, false, failed));
    }
    // Write beside and rename, so dnsmasq never reads half a file.
    let temp = file.with_extension("new");
    std::fs::write(&temp, text)
        .and_then(|()| std::fs::rename(&temp, file))
        .map_err(|e| format!("cannot write {}: {e}", file.display()))?;
    Ok((count, true, failed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_files_and_plain_lists_are_read() {
        let mut names = BTreeSet::new();
        parse(
            "# comment\n127.0.0.1 localhost\n0.0.0.0 0.0.0.0\n0.0.0.0 Ads.Example.com # tracker\n\
             0.0.0.0 bad_name!.com\nplain.example.org\n192.168.1.1 router\n::1 ip6-localhost\n",
            &mut names,
        );
        assert_eq!(
            names.into_iter().collect::<Vec<_>>(),
            ["ads.example.com", "plain.example.org"]
        );
    }

    #[test]
    fn allowed_names_are_left_out() {
        let names: BTreeSet<String> = ["a.example", "b.example"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            render(&names, &["b.example".to_owned()]),
            "address=/a.example/#\n"
        );
    }

    #[test]
    fn sources_follow_the_switches() {
        let mut config = Config::default();
        assert!(sources(&config).is_empty());
        config.dns.block_ads = true;
        config.dns.lists = vec!["https://example.org/list.txt".into()];
        assert_eq!(sources(&config), [ADS, "https://example.org/list.txt"]);
    }
}
