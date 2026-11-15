//! What Beacon adds to the shared database: known devices, traffic history
//! and earlier configurations.
//!
//! All SQL lives here and in `hearth_kit::db`.

pub use hearth_kit::db::Db;
use hearth_proto::net::{HistoryPoint, Revision};
use hearth_proto::Range;
use rusqlite::{params, OptionalExtension};

/// Schema changes, applied in order. Append; never edit one that has shipped.
pub const MIGRATIONS: &[&str] = &[concat!(
    hearth_kit::base_schema!(),
    "
    CREATE TABLE devices (
        mac TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        hostname TEXT NOT NULL,
        ip TEXT NOT NULL,
        first_seen INTEGER NOT NULL,
        last_seen INTEGER NOT NULL,
        seen INTEGER NOT NULL
    ) WITHOUT ROWID;
    CREATE TABLE samples (
        time INTEGER PRIMARY KEY,
        down REAL NOT NULL,
        up REAL NOT NULL,
        latency REAL,
        devices REAL NOT NULL
    ) WITHOUT ROWID;
    CREATE TABLE revisions (
        id INTEGER PRIMARY KEY,
        time INTEGER NOT NULL,
        note TEXT NOT NULL,
        config TEXT NOT NULL
    );
"
)];

const KEEP_SAMPLES_SECS: u64 = 8 * 86_400;
const KEEP_REVISIONS: i64 = 50;
/// How many points a history chart gets, whatever its range.
const HISTORY_POINTS: u64 = 120;

/// What is remembered about a device between runs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stored {
    pub mac: String,
    /// The name the person gave it, or empty.
    pub name: String,
    pub hostname: String,
    pub ip: String,
    pub first_seen: u64,
    pub last_seen: u64,
    /// The person has looked at it.
    pub seen: bool,
}

/// Beacon's own tables.
pub trait Store {
    fn devices(&self) -> Vec<Stored>;
    fn save_device(&self, device: &Stored);
    fn forget_device(&self, mac: &str);
    fn add_sample(&self, point: &HistoryPoint);
    fn history(&self, range: Range, now: u64) -> Vec<HistoryPoint>;
    fn add_revision(&self, time: u64, note: &str, config: &str);
    fn revisions(&self) -> Vec<Revision>;
    fn revision(&self, id: u64) -> Option<String>;
}

impl Store for Db {
    fn devices(&self) -> Vec<Stored> {
        self.run("read devices", |c| {
            let mut statement = c.prepare(
                "SELECT mac, name, hostname, ip, first_seen, last_seen, seen FROM devices",
            )?;
            let rows = statement.query_map([], |row| {
                Ok(Stored {
                    mac: row.get(0)?,
                    name: row.get(1)?,
                    hostname: row.get(2)?,
                    ip: row.get(3)?,
                    first_seen: row.get(4)?,
                    last_seen: row.get(5)?,
                    seen: row.get(6)?,
                })
            })?;
            rows.collect()
        })
        .unwrap_or_default()
    }

    fn save_device(&self, d: &Stored) {
        self.run("save device", |c| {
            c.execute(
                "INSERT INTO devices (mac, name, hostname, ip, first_seen, last_seen, seen)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT (mac) DO UPDATE SET name = excluded.name, hostname = excluded.hostname,
                     ip = excluded.ip, last_seen = excluded.last_seen, seen = excluded.seen",
                params![
                    d.mac,
                    d.name,
                    d.hostname,
                    d.ip,
                    d.first_seen,
                    d.last_seen,
                    d.seen
                ],
            )
        });
    }

    fn forget_device(&self, mac: &str) {
        self.run("forget device", |c| {
            c.execute("DELETE FROM devices WHERE mac = ?1", [mac])
        });
    }

    fn add_sample(&self, p: &HistoryPoint) {
        self.run("add sample", |c| {
            c.execute(
                "INSERT OR REPLACE INTO samples (time, down, up, latency, devices)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![p.time, p.down, p.up, p.latency_ms, p.devices],
            )?;
            c.execute(
                "DELETE FROM samples WHERE time < ?1",
                [p.time.saturating_sub(KEEP_SAMPLES_SECS)],
            )
        });
    }

    /// The last `range` up to `now`, averaged into evenly spaced buckets.
    fn history(&self, range: Range, now: u64) -> Vec<HistoryPoint> {
        let bucket = (range.seconds() / HISTORY_POINTS).max(1);
        self.run("read history", |c| {
            let mut statement = c.prepare(
                "SELECT (time / ?1) * ?1, AVG(down), AVG(up), AVG(latency), AVG(devices)
                 FROM samples WHERE time > ?2 GROUP BY 1 ORDER BY 1",
            )?;
            let rows = statement.query_map(
                params![bucket, now.saturating_sub(range.seconds())],
                |row| {
                    Ok(HistoryPoint {
                        time: row.get(0)?,
                        down: row.get(1)?,
                        up: row.get(2)?,
                        latency_ms: row.get(3)?,
                        devices: row.get(4)?,
                    })
                },
            )?;
            rows.collect()
        })
        .unwrap_or_default()
    }

    fn add_revision(&self, time: u64, note: &str, config: &str) {
        self.run("add revision", |c| {
            c.execute(
                "INSERT INTO revisions (time, note, config) VALUES (?1, ?2, ?3)",
                params![time, note, config],
            )?;
            c.execute(
                "DELETE FROM revisions WHERE id <= (SELECT MAX(id) FROM revisions) - ?1",
                [KEEP_REVISIONS],
            )
        });
    }

    /// Newest first.
    fn revisions(&self) -> Vec<Revision> {
        self.run("read revisions", |c| {
            let mut statement =
                c.prepare("SELECT id, time, note FROM revisions ORDER BY id DESC")?;
            let rows = statement.query_map([], |row| {
                Ok(Revision {
                    id: row.get(0)?,
                    time: row.get(1)?,
                    note: row.get(2)?,
                })
            })?;
            rows.collect()
        })
        .unwrap_or_default()
    }

    fn revision(&self, id: u64) -> Option<String> {
        self.run("read revision", |c| {
            c.query_row("SELECT config FROM revisions WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()
        })
        .flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn devices_are_saved_updated_and_forgotten() {
        let db = Db::in_memory(MIGRATIONS);
        let mut device = Stored {
            mac: "aa:bb:cc:00:11:22".into(),
            hostname: "tv".into(),
            ip: "192.168.1.42".into(),
            first_seen: 10,
            last_seen: 10,
            ..Stored::default()
        };
        db.save_device(&device);
        device.name = "Living-room TV".into();
        device.first_seen = 99;
        device.seen = true;
        db.save_device(&device);
        let stored = db.devices();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].name, "Living-room TV");
        // When it was first seen never changes.
        assert_eq!(stored[0].first_seen, 10);
        assert!(stored[0].seen);
        db.forget_device(&device.mac);
        assert!(db.devices().is_empty());
    }

    #[test]
    fn revisions_come_back_newest_first() {
        let db = Db::in_memory(MIGRATIONS);
        db.add_revision(1, "first", "{}");
        db.add_revision(2, "second", "{\"a\":1}");
        let list = db.revisions();
        assert_eq!(list[0].note, "second");
        assert_eq!(db.revision(list[0].id).as_deref(), Some("{\"a\":1}"));
        assert_eq!(db.revision(999), None);
    }

    #[test]
    fn history_is_bucketed() {
        let db = Db::in_memory(MIGRATIONS);
        let now = 1_000_000;
        for i in 0..360u64 {
            db.add_sample(&HistoryPoint {
                time: now - 3_600 + i * 10 + 10,
                down: 50.0,
                up: 5.0,
                latency_ms: (i % 2 == 0).then_some(12.0),
                devices: 9.0,
            });
        }
        let points = db.history(Range::Hour, now);
        assert!((119..=121).contains(&points.len()));
        assert!((points[5].down - 50.0).abs() < 0.01 && points[5].latency_ms == Some(12.0));
    }
}
