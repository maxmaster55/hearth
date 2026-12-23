//! Reads dnsmasq's query log as it grows: how many names were looked up,
//! how many were blocked, and the most recent lookups.

use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use chrono::{DateTime, Datelike, Local, NaiveDateTime};
use hearth_proto::net::Lookup;

/// Lookups kept for the page.
const KEEP: usize = 200;
/// The log is emptied when it passes this size.
const MAX_LOG_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Default)]
pub struct DnsLog {
    offset: u64,
    pub queries: u64,
    pub blocked: u64,
    recent: VecDeque<Lookup>,
    day: u32,
    /// Whether the log was read before in this run.
    begun: bool,
}

/// The local time dnsmasq wrote in front of a line. It leaves out the year.
fn stamp(line: &str, now: DateTime<Local>) -> Option<DateTime<Local>> {
    let text = format!("{} {}", now.year(), line.get(..15)?);
    let time = NaiveDateTime::parse_from_str(&text, "%Y %b %e %H:%M:%S").ok()?;
    time.and_local_timezone(Local).earliest()
}

/// What one log line says, after dnsmasq's timestamp and process name.
#[derive(Debug, PartialEq)]
enum Line<'a> {
    Query {
        name: &'a str,
        client: &'a str,
    },
    /// An answer from Beacon's own settings that says "nowhere".
    Blocked {
        name: &'a str,
    },
    Other,
}

fn parse(line: &str) -> Line<'_> {
    // `Nov 15 09:26:01 dnsmasq[123]: query[A] example.com from 192.168.1.42`
    let Some((_, rest)) = line.split_once("]: ") else {
        return Line::Other;
    };
    let words: Vec<&str> = rest.split_whitespace().collect();
    match words[..] {
        [kind, name, "from", client] if kind.starts_with("query[") => Line::Query { name, client },
        // Only these: NXDOMAIN and NODATA are what a local name that does
        // not exist, or has no IPv6 address, gets.
        ["config", name, "is", "0.0.0.0" | "::"] => Line::Blocked { name },
        _ => Line::Other,
    }
}

impl DnsLog {
    /// Starts the day's counts again when the date changes.
    pub fn roll(&mut self, day: u32) {
        if day != self.day {
            self.day = day;
            self.queries = 0;
            self.blocked = 0;
        }
    }

    /// Takes in new log text. `name_of` turns a client address into a device name.
    pub fn feed(&mut self, text: &str, now: u64, name_of: &dyn Fn(&str) -> String) {
        for line in text.lines() {
            match parse(line) {
                Line::Query { name, client } => {
                    self.queries += 1;
                    if self.recent.len() == KEEP {
                        self.recent.pop_front();
                    }
                    self.recent.push_back(Lookup {
                        time: now,
                        client: name_of(client),
                        name: name.to_owned(),
                        blocked: false,
                    });
                }
                Line::Blocked { name } => {
                    // The answer follows its question; a name asked for as
                    // both A and AAAA is still one blocked lookup each.
                    if let Some(lookup) = self
                        .recent
                        .iter_mut()
                        .rev()
                        .find(|l| l.name == name && !l.blocked)
                    {
                        lookup.blocked = true;
                        self.blocked += 1;
                    }
                }
                Line::Other => {}
            }
        }
    }

    /// Reads what was appended to the log since the last call.
    pub fn read(&mut self, path: &Path, now: u64, name_of: &dyn Fn(&str) -> String) {
        let Ok(mut file) = std::fs::File::open(path) else {
            return;
        };
        let size = file.metadata().map(|m| m.len()).unwrap_or(0);
        if size < self.offset {
            // It was emptied.
            self.offset = 0;
        }
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return;
        }
        let mut bytes = Vec::new();
        if file.take(4 * 1024 * 1024).read_to_end(&mut bytes).is_err() {
            return;
        }
        // Stop at the last whole line; the rest arrives next time.
        let whole = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
        self.offset += whole as u64;
        let text = String::from_utf8_lossy(&bytes[..whole]);
        if self.begun {
            self.feed(&text, now, name_of);
        } else {
            // The log outlives a restart, and can reach back for days.
            let today = Local::now();
            for line in text.lines() {
                let at = stamp(line, today);
                if let Some(at) = at.filter(|at| at.date_naive() == today.date_naive()) {
                    self.feed(line, at.timestamp() as u64, name_of);
                }
            }
            self.begun = self.offset >= size || whole == 0;
        }
        if size > MAX_LOG_BYTES && self.offset >= size {
            // dnsmasq appends, so emptying the file under it is safe.
            if std::fs::File::create(path).is_ok() {
                self.offset = 0;
            }
        }
    }

    /// Newest first.
    pub fn recent(&self) -> Vec<Lookup> {
        self.recent.iter().rev().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOG: &str = "\
Nov 15 09:26:01 dnsmasq[123]: query[A] example.com from 192.168.1.42
Nov 15 09:26:01 dnsmasq[123]: forwarded example.com to 9.9.9.9
Nov 15 09:26:01 dnsmasq[123]: reply example.com is 93.184.215.14
Nov 15 09:26:02 dnsmasq[123]: query[A] ads.example from 192.168.1.61
Nov 15 09:26:02 dnsmasq[123]: config ads.example is 0.0.0.0
Nov 15 09:26:03 dnsmasq[123]: query[A] router.lan from 192.168.1.61
Nov 15 09:26:03 dnsmasq[123]: config router.lan is 192.168.1.1
";

    #[test]
    fn lines_are_told_apart() {
        assert_eq!(
            parse("Nov 15 09:26:01 dnsmasq[1]: query[AAAA] a.b from fd00::2"),
            Line::Query {
                name: "a.b",
                client: "fd00::2"
            }
        );
        assert_eq!(
            parse("Nov 15 09:26:01 dnsmasq[1]: config a.b is ::"),
            Line::Blocked { name: "a.b" }
        );
        assert_eq!(
            parse("Nov 15 09:26:01 dnsmasq[1]: config a.b is 10.0.0.1"),
            Line::Other
        );
        // A local name that does not exist was not blocked.
        assert_eq!(parse("x dnsmasq[1]: config nas.lan is NXDOMAIN"), Line::Other);
        assert_eq!(parse("garbage"), Line::Other);
    }

    #[test]
    fn lookups_are_counted_and_blocked_ones_marked() {
        let mut log = DnsLog::default();
        log.feed(LOG, 7, &|ip| {
            if ip == "192.168.1.42" {
                "TV".into()
            } else {
                ip.into()
            }
        });
        assert_eq!((log.queries, log.blocked), (3, 1));
        let recent = log.recent();
        assert_eq!(recent[0].name, "router.lan");
        assert!(
            !recent[0].blocked,
            "a local name answered with an address is not blocked"
        );
        assert!(recent[1].blocked && recent[1].client == "192.168.1.61");
        assert_eq!(recent[2].client, "TV");
        log.roll(2);
        assert_eq!((log.queries, log.blocked), (0, 0));
    }

    #[test]
    fn the_file_is_read_incrementally() {
        let path = std::env::temp_dir().join(format!("beacon-dnslog-{}.log", std::process::id()));
        let today = Local::now().format("%b %e").to_string();
        let new = LOG.replace("Nov 15", &today);
        let cut = new.find("09:26:02").unwrap() + 13;
        let old = "Jan  2 03:04:05 dnsmasq[9]: query[A] old.example from 192.168.1.42\n";
        let old = if today == "Jan  2" { String::new() } else { old.repeat(3) };
        let (first, second) = (old + &new[..cut], &new[cut..]);
        std::fs::write(&path, &first).unwrap();
        let mut log = DnsLog::default();
        log.read(&path, 1, &|ip| ip.into());
        // The half-written line is left for later, and other days' lookups
        // are not today's.
        assert_eq!(log.queries, 1);
        std::fs::write(&path, format!("{first}{second}")).unwrap();
        log.read(&path, 2, &|ip| ip.into());
        assert_eq!((log.queries, log.blocked), (3, 1));
        log.read(&path, 3, &|ip| ip.into());
        assert_eq!(log.queries, 3);
        let _ = std::fs::remove_file(&path);
    }
}
