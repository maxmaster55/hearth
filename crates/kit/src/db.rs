//! One SQLite file per app: settings, sessions and the activity log live
//! here; an app adds its own tables through its migrations and [`Db::run`].

use std::path::Path;
use std::sync::Mutex;

use hearth_proto::Event;
use rusqlite::{params, Connection, OptionalExtension};

/// The tables this module needs. An app's first migration must start with it.
#[macro_export]
macro_rules! base_schema {
    () => {
        "
    CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
    CREATE TABLE sessions (token_hash TEXT PRIMARY KEY, expires INTEGER NOT NULL) WITHOUT ROWID;
    CREATE TABLE events (
        id INTEGER PRIMARY KEY,
        time INTEGER NOT NULL,
        app TEXT,
        text TEXT NOT NULL
    );
"
    };
}

/// Events beyond this many are dropped, oldest first.
const KEEP_EVENTS: i64 = 2_000;

pub struct Db {
    conn: Mutex<Connection>,
}

impl Db {
    /// Opens the file and applies `migrations` in order. Append to that
    /// list; never edit an entry that has shipped.
    pub fn open(path: &Path, migrations: &[&str]) -> Result<Db, String> {
        let describe = |e: &dyn std::fmt::Display| format!("cannot open {}: {e}", path.display());
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| describe(&e))?;
        }
        let conn = Connection::open(path).map_err(|e| describe(&e))?;
        Self::prepare(conn, migrations).map_err(|e| describe(&e))
    }

    /// A throwaway database, for tests.
    pub fn in_memory(migrations: &[&str]) -> Db {
        Self::prepare(Connection::open_in_memory().unwrap(), migrations).unwrap()
    }

    fn prepare(mut conn: Connection, migrations: &[&str]) -> rusqlite::Result<Db> {
        // WAL keeps readers and the writer out of each other's way and
        // survives a power cut; NORMAL sync is safe with it.
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let done: usize = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        for (index, sql) in migrations.iter().enumerate().skip(done) {
            let tx = conn.transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", index + 1)?;
            tx.commit()?;
        }
        Ok(Db {
            conn: Mutex::new(conn),
        })
    }

    /// Runs `f` on the connection. A failure is logged and becomes `None`:
    /// nothing here is worth taking the server down for.
    pub fn run<T>(
        &self,
        what: &str,
        f: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> Option<T> {
        let conn = self.conn.lock().unwrap();
        f(&conn)
            .map_err(|e| crate::log!("database: {what}: {e}"))
            .ok()
    }

    // ---- Settings ----------------------------------------------------------

    pub fn get(&self, key: &str) -> Option<String> {
        self.run("read setting", |c| {
            c.query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()
        })
        .flatten()
    }

    /// Stores a setting. Returns whether it was written.
    pub fn set(&self, key: &str, value: &str) -> bool {
        self.run("write setting", |c| {
            c.execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                [key, value],
            )
        })
        .is_some()
    }

    // ---- Sessions ----------------------------------------------------------

    pub fn add_session(&self, token_hash: &str, expires: u64, now: u64) {
        self.run("add session", |c| {
            c.execute("DELETE FROM sessions WHERE expires <= ?1", [now])?;
            c.execute(
                "INSERT INTO sessions (token_hash, expires) VALUES (?1, ?2)",
                params![token_hash, expires],
            )
        });
    }

    pub fn session_is_live(&self, token_hash: &str, now: u64) -> bool {
        self.run("check session", |c| {
            c.query_row(
                "SELECT 1 FROM sessions WHERE token_hash = ?1 AND expires > ?2",
                params![token_hash, now],
                |_| Ok(()),
            )
            .optional()
        })
        .flatten()
        .is_some()
    }

    pub fn drop_session(&self, token_hash: &str) {
        self.run("drop session", |c| {
            c.execute("DELETE FROM sessions WHERE token_hash = ?1", [token_hash])
        });
    }

    /// Logs out every device except the one holding `keep`.
    pub fn drop_other_sessions(&self, keep: &str) {
        self.run("drop sessions", |c| {
            c.execute("DELETE FROM sessions WHERE token_hash != ?1", [keep])
        });
    }

    // ---- Activity ----------------------------------------------------------

    pub fn add_event(&self, event: &Event) {
        self.run("add event", |c| {
            c.execute(
                "INSERT INTO events (time, app, text) VALUES (?1, ?2, ?3)",
                params![event.time, event.app, event.text],
            )?;
            c.execute(
                "DELETE FROM events WHERE id <= (SELECT MAX(id) FROM events) - ?1",
                [KEEP_EVENTS],
            )
        });
    }

    /// The newest `count` events, oldest first.
    pub fn recent_events(&self, count: usize) -> Vec<Event> {
        self.run("read events", |c| {
            let mut statement =
                c.prepare("SELECT time, app, text FROM events ORDER BY id DESC LIMIT ?1")?;
            let rows = statement.query_map([count], |row| {
                Ok(Event {
                    time: row.get(0)?,
                    app: row.get(1)?,
                    text: row.get(2)?,
                })
            })?;
            let mut events = rows.collect::<rusqlite::Result<Vec<_>>>()?;
            events.reverse();
            Ok(events)
        })
        .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA: &[&str] = &[crate::base_schema!()];

    #[test]
    fn settings_round_trip() {
        let db = Db::in_memory(SCHEMA);
        assert_eq!(db.get("k"), None);
        assert!(db.set("k", "one"));
        assert!(db.set("k", "two"));
        assert_eq!(db.get("k").as_deref(), Some("two"));
    }

    #[test]
    fn sessions_expire_and_can_be_dropped() {
        let db = Db::in_memory(SCHEMA);
        db.add_session("a", 100, 0);
        db.add_session("b", 100, 0);
        assert!(db.session_is_live("a", 99));
        assert!(!db.session_is_live("a", 100));
        db.drop_other_sessions("a");
        assert!(db.session_is_live("a", 1) && !db.session_is_live("b", 1));
        db.drop_session("a");
        assert!(!db.session_is_live("a", 1));
    }

    #[test]
    fn events_come_back_oldest_first() {
        let db = Db::in_memory(SCHEMA);
        for i in 0..5u64 {
            db.add_event(&Event {
                time: i,
                app: None,
                text: format!("e{i}"),
            });
        }
        let texts: Vec<String> = db.recent_events(3).into_iter().map(|e| e.text).collect();
        assert_eq!(texts, ["e2", "e3", "e4"]);
    }

    #[test]
    fn reopening_keeps_data_and_does_not_rerun_migrations() {
        let path = std::env::temp_dir().join(format!("kit-db-test-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        Db::open(&path, SCHEMA).unwrap().set("k", "v");
        assert_eq!(
            Db::open(&path, SCHEMA).unwrap().get("k").as_deref(),
            Some("v")
        );
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }
}
