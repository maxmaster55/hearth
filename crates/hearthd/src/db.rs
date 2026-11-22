//! What Hearth adds to the shared database: metric history, pinned apps,
//! what each managed app was installed from, file share links, and Samba
//! and remote shares.
//!
//! All SQL lives here and in `hearth_kit::db`.

use std::collections::HashSet;

pub use hearth_kit::db::Db;
use hearth_proto::{HistoryPoint, Range, SmbShare};
use rusqlite::{params, OptionalExtension};

/// Schema changes, applied in order. Append; never edit one that has shipped.
/// The first is `hearth_kit::base_schema!()` plus Hearth's own tables, kept
/// as one literal because databases in the field ran it that way.
pub const MIGRATIONS: &[&str] = &[
    "
    CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
    CREATE TABLE sessions (token_hash TEXT PRIMARY KEY, expires INTEGER NOT NULL) WITHOUT ROWID;
    CREATE TABLE events (
        id INTEGER PRIMARY KEY,
        time INTEGER NOT NULL,
        app TEXT,
        text TEXT NOT NULL
    );
    CREATE TABLE samples (
        time INTEGER PRIMARY KEY,
        cpu REAL NOT NULL,
        mem REAL NOT NULL,
        net_down REAL NOT NULL,
        net_up REAL NOT NULL,
        temp REAL
    ) WITHOUT ROWID;
    CREATE TABLE pins (app TEXT PRIMARY KEY) WITHOUT ROWID;
",
    "
    CREATE TABLE engines (app TEXT PRIMARY KEY, engine TEXT NOT NULL) WITHOUT ROWID;
",
    "
    CREATE TABLE sources (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        kind TEXT NOT NULL,
        url_or_path TEXT NOT NULL,
        etag TEXT,
        fetched_at INTEGER,
        error TEXT
    );
",
    "
    CREATE TABLE installed (app TEXT PRIMARY KEY, text TEXT NOT NULL, store_text TEXT) WITHOUT ROWID;
",
    "
    CREATE TABLE shares (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        token_hash TEXT NOT NULL UNIQUE,
        path TEXT NOT NULL,
        expires INTEGER NOT NULL,
        write INTEGER NOT NULL DEFAULT 0
    );
",
    "
    CREATE TABLE samba_shares (
        id INTEGER PRIMARY KEY,
        name TEXT NOT NULL UNIQUE COLLATE NOCASE,
        path TEXT NOT NULL,
        read_only INTEGER NOT NULL,
        guest INTEGER NOT NULL,
        users TEXT NOT NULL
    );
    CREATE TABLE samba_users (name TEXT PRIMARY KEY) WITHOUT ROWID;
    CREATE TABLE remote_shares (
        target TEXT PRIMARY KEY,
        source TEXT NOT NULL,
        credentials TEXT NOT NULL
    ) WITHOUT ROWID;
",
    "
    CREATE TABLE users (name TEXT PRIMARY KEY, hash TEXT NOT NULL) WITHOUT ROWID;
    ALTER TABLE sessions ADD COLUMN user TEXT;
",
    "
    CREATE TABLE cloud_drives (name TEXT PRIMARY KEY, provider TEXT NOT NULL) WITHOUT ROWID;
",
    "
    CREATE TABLE backup_schedules (
        app TEXT PRIMARY KEY,
        every TEXT NOT NULL,
        last INTEGER NOT NULL
    ) WITHOUT ROWID;
",
];

const KEEP_SAMPLES_SECS: u64 = 8 * 86_400;
/// How many points a history chart gets, whatever its range.
const HISTORY_POINTS: u64 = 120;

/// One reading of the machine, for the history charts.
pub struct Sample {
    pub time: u64,
    pub cpu: f32,
    /// Memory in use, 0 to 100.
    pub mem: f32,
    /// Megabits per second.
    pub net_down: f32,
    pub net_up: f32,
    pub temp_c: Option<f32>,
}

/// The compose file Hearth wrote for a managed app.
#[derive(Clone, Debug, PartialEq)]
pub struct Installed {
    /// The file as written, to tell an admin's later edit from it.
    pub text: String,
    /// The store's file it came from, to tell when the store changes.
    /// `None` for an app that did not come from a store.
    pub store: Option<String>,
}

/// A link that shares one file or folder under `--files` without a login.
#[derive(Clone, Debug, PartialEq)]
pub struct Share {
    pub id: i64,
    /// Relative to the shared folder.
    pub path: String,
    /// Seconds since the Unix epoch.
    pub expires: u64,
    /// Whether the link may add files to a shared folder.
    pub write: bool,
}

/// A share on another machine. Its login is in the file at `credentials`
/// (mount.cifs's format, mode 0600), never in the database; empty for a
/// guest login.
#[derive(Clone, Debug, PartialEq)]
pub struct Remote {
    pub target: String,
    pub source: String,
    pub credentials: String,
}

/// Hearth's own tables.
pub trait Store {
    fn add_sample(&self, sample: &Sample);
    fn history(&self, range: Range, now: u64) -> Vec<HistoryPoint>;
    fn pins(&self) -> HashSet<String>;
    fn set_pin(&self, app: &str, pinned: bool);
    /// `kiri` or `docker`: the engine a managed app was installed on.
    fn app_engine(&self, app: &str) -> Option<String>;
    /// Records the engine, or forgets it with `None`.
    fn set_app_engine(&self, app: &str, engine: Option<&str>);
    /// What Hearth last wrote for a managed app.
    fn installed_file(&self, app: &str) -> Option<Installed>;
    /// Records what was written, or forgets it with `None`.
    fn set_installed_file(&self, app: &str, installed: Option<&Installed>);
    /// Stores a share link by the hash of its token; returns its id.
    fn add_share(&self, token_hash: &str, path: &str, expires: u64, write: bool) -> Option<i64>;
    /// The links still live at `now`. Expired ones are deleted on the way.
    fn shares(&self, now: u64) -> Vec<Share>;
    /// The live link with this token hash.
    fn share_by_hash(&self, token_hash: &str, now: u64) -> Option<Share>;
    /// Revokes a link; false when there was none with that id.
    fn remove_share(&self, id: i64) -> bool;
    /// Revokes the links to `path` and to anything inside it.
    fn remove_shares_under(&self, path: &str);
    /// The Samba shares, in the order they were added.
    fn samba_shares(&self) -> Vec<SmbShare>;
    /// Replaces every Samba share with `shares`.
    fn set_samba_shares(&self, shares: &[SmbShare]) -> bool;
    /// The people whose Samba password Hearth has set.
    fn samba_users(&self) -> HashSet<String>;
    fn add_samba_user(&self, name: &str);
    fn remotes(&self) -> Vec<Remote>;
    fn add_remote(&self, remote: &Remote) -> bool;
    fn remove_remote(&self, target: &str) -> bool;
    /// Cloud drives, as (name, provider). Their logins are in rclone's config files.
    /// Apps backed up on their own: (app, `daily` or `weekly`, when the
    /// period last began, Unix seconds).
    fn backup_schedules(&self) -> Vec<(String, String, u64)>;
    /// Sets an app's schedule, counting from `since`; `None` turns it off.
    fn set_backup_schedule(&self, app: &str, every: Option<&str>, since: u64);
    fn clouds(&self) -> Vec<(String, String)>;
    fn add_cloud(&self, name: &str, provider: &str) -> bool;
    fn remove_cloud(&self, name: &str) -> bool;
    /// The people who can log in, by name.
    fn users(&self) -> Vec<String>;
    fn user_hash(&self, name: &str) -> Option<String>;
    /// Adds a person. False when the name is taken or the write failed.
    fn add_user(&self, name: &str, hash: &str) -> bool;
    /// Replaces a person's hash. False when there is no such person.
    fn set_user_hash(&self, name: &str, hash: &str) -> bool;
    /// Removes a person, their sessions and their Samba mark.
    fn remove_user(&self, name: &str) -> bool;
    /// Gives a session to a person. False when the person is gone.
    fn bind_session(&self, token_hash: &str, name: &str) -> bool;
    /// The person a session belongs to, while they still exist.
    fn session_user(&self, token_hash: &str) -> Option<String>;
    /// Logs out a person's devices but the one holding `keep`.
    fn drop_user_sessions_except(&self, name: &str, keep: &str);
    /// Gives sessions that belong to nobody to the only person, if there is
    /// one: those from before names existed.
    fn claim_old_sessions(&self);
    /// Makes the one password from before names existed the person `name`'s,
    /// in one step, so a crash cannot lose it.
    fn adopt_legacy_hash(&self, name: &str);
}

fn share_row(row: &rusqlite::Row) -> rusqlite::Result<Share> {
    Ok(Share {
        id: row.get(0)?,
        path: row.get(1)?,
        expires: row.get(2)?,
        write: row.get(3)?,
    })
}

impl Store for Db {
    fn add_sample(&self, sample: &Sample) {
        self.run("add sample", |c| {
            c.execute(
                "INSERT OR REPLACE INTO samples (time, cpu, mem, net_down, net_up, temp)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    sample.time,
                    sample.cpu,
                    sample.mem,
                    sample.net_down,
                    sample.net_up,
                    sample.temp_c
                ],
            )?;
            c.execute(
                "DELETE FROM samples WHERE time < ?1",
                [sample.time.saturating_sub(KEEP_SAMPLES_SECS)],
            )
        });
    }

    /// The last `range` up to `now`, averaged into evenly spaced buckets.
    fn history(&self, range: Range, now: u64) -> Vec<HistoryPoint> {
        let bucket = (range.seconds() / HISTORY_POINTS).max(1);
        self.run("read history", |c| {
            let mut statement = c.prepare(
                "SELECT (time / ?1) * ?1, AVG(cpu), AVG(mem), AVG(net_down), AVG(net_up), AVG(temp)
                 FROM samples WHERE time > ?2 GROUP BY 1 ORDER BY 1",
            )?;
            let rows = statement.query_map(
                params![bucket, now.saturating_sub(range.seconds())],
                |row| {
                    Ok(HistoryPoint {
                        time: row.get(0)?,
                        cpu: row.get(1)?,
                        mem: row.get(2)?,
                        net_down: row.get(3)?,
                        net_up: row.get(4)?,
                        temp_c: row.get(5)?,
                    })
                },
            )?;
            rows.collect()
        })
        .unwrap_or_default()
    }

    // ---- Pinned apps

    fn pins(&self) -> HashSet<String> {
        self.run("read pins", |c| {
            let mut statement = c.prepare("SELECT app FROM pins")?;
            let rows = statement.query_map([], |row| row.get(0))?;
            rows.collect()
        })
        .unwrap_or_default()
    }

    fn set_pin(&self, app: &str, pinned: bool) {
        self.run("write pin", |c| {
            if pinned {
                c.execute("INSERT OR IGNORE INTO pins (app) VALUES (?1)", [app])
            } else {
                c.execute("DELETE FROM pins WHERE app = ?1", [app])
            }
        });
    }

    // ---- Which engine runs a managed app

    fn app_engine(&self, app: &str) -> Option<String> {
        self.run("read app engine", |c| {
            c.query_row("SELECT engine FROM engines WHERE app = ?1", [app], |row| {
                row.get(0)
            })
            .optional()
        })
        .flatten()
    }

    fn set_app_engine(&self, app: &str, engine: Option<&str>) {
        self.run("write app engine", |c| match engine {
            Some(engine) => c.execute(
                "INSERT OR REPLACE INTO engines (app, engine) VALUES (?1, ?2)",
                [app, engine],
            ),
            None => c.execute("DELETE FROM engines WHERE app = ?1", [app]),
        });
    }

    fn installed_file(&self, app: &str) -> Option<Installed> {
        self.run("read installed file", |c| {
            c.query_row(
                "SELECT text, store_text FROM installed WHERE app = ?1",
                [app],
                |row| {
                    Ok(Installed {
                        text: row.get(0)?,
                        store: row.get(1)?,
                    })
                },
            )
            .optional()
        })
        .flatten()
    }

    fn set_installed_file(&self, app: &str, installed: Option<&Installed>) {
        self.run("write installed file", |c| match installed {
            Some(installed) => c.execute(
                "INSERT OR REPLACE INTO installed (app, text, store_text) VALUES (?1, ?2, ?3)",
                params![app, installed.text, installed.store],
            ),
            None => c.execute("DELETE FROM installed WHERE app = ?1", [app]),
        });
    }

    // ---- Share links

    fn add_share(&self, token_hash: &str, path: &str, expires: u64, write: bool) -> Option<i64> {
        self.run("add share", |c| {
            c.execute(
                "INSERT INTO shares (token_hash, path, expires, write) VALUES (?1, ?2, ?3, ?4)",
                params![token_hash, path, expires, write],
            )?;
            Ok(c.last_insert_rowid())
        })
    }

    fn shares(&self, now: u64) -> Vec<Share> {
        self.run("read shares", |c| {
            c.execute("DELETE FROM shares WHERE expires <= ?1", [now])?;
            let mut statement =
                c.prepare("SELECT id, path, expires, write FROM shares ORDER BY id")?;
            let rows = statement.query_map([], share_row)?;
            rows.collect()
        })
        .unwrap_or_default()
    }

    fn share_by_hash(&self, token_hash: &str, now: u64) -> Option<Share> {
        self.run("read share", |c| {
            c.query_row(
                "SELECT id, path, expires, write FROM shares WHERE token_hash = ?1 AND expires > ?2",
                params![token_hash, now],
                share_row,
            )
            .optional()
        })
        .flatten()
    }

    fn remove_share(&self, id: i64) -> bool {
        self.run("remove share", |c| {
            c.execute("DELETE FROM shares WHERE id = ?1", [id])
        })
        .is_some_and(|n| n > 0)
    }

    fn remove_shares_under(&self, path: &str) {
        self.run("remove shares", |c| {
            // substr, not LIKE, so a name with % or _ matches only itself.
            c.execute(
                "DELETE FROM shares WHERE path = ?1 OR substr(path, 1, length(?1) + 1) = ?1 || '/'",
                [path],
            )
        });
    }

    // ---- Samba and remote shares

    fn samba_shares(&self) -> Vec<SmbShare> {
        self.run("read samba shares", |c| {
            let mut statement = c.prepare(
                "SELECT name, path, read_only, guest, users FROM samba_shares ORDER BY id",
            )?;
            let rows = statement.query_map([], |row| {
                let users: String = row.get(4)?;
                Ok(SmbShare {
                    name: row.get(0)?,
                    path: row.get(1)?,
                    read_only: row.get(2)?,
                    guest: row.get(3)?,
                    users: users.split_whitespace().map(str::to_owned).collect(),
                })
            })?;
            rows.collect()
        })
        .unwrap_or_default()
    }

    fn set_samba_shares(&self, shares: &[SmbShare]) -> bool {
        self.run("write samba shares", |c| {
            let tx = c.unchecked_transaction()?;
            tx.execute("DELETE FROM samba_shares", [])?;
            for share in shares {
                tx.execute(
                    "INSERT INTO samba_shares (name, path, read_only, guest, users) VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![share.name, share.path, share.read_only, share.guest, share.users.join(" ")],
                )?;
            }
            tx.commit()
        })
        .is_some()
    }

    fn samba_users(&self) -> HashSet<String> {
        self.run("read samba users", |c| {
            let mut statement = c.prepare("SELECT name FROM samba_users")?;
            let rows = statement.query_map([], |row| row.get(0))?;
            rows.collect()
        })
        .unwrap_or_default()
    }

    fn add_samba_user(&self, name: &str) {
        self.run("add samba user", |c| {
            c.execute(
                "INSERT OR IGNORE INTO samba_users (name) VALUES (?1)",
                [name],
            )
        });
    }

    fn remotes(&self) -> Vec<Remote> {
        self.run("read remote shares", |c| {
            let mut statement =
                c.prepare("SELECT target, source, credentials FROM remote_shares ORDER BY target")?;
            let rows = statement.query_map([], |row| {
                Ok(Remote {
                    target: row.get(0)?,
                    source: row.get(1)?,
                    credentials: row.get(2)?,
                })
            })?;
            rows.collect()
        })
        .unwrap_or_default()
    }

    fn add_remote(&self, remote: &Remote) -> bool {
        self.run("add remote share", |c| {
            c.execute(
                "INSERT INTO remote_shares (target, source, credentials) VALUES (?1, ?2, ?3)",
                params![remote.target, remote.source, remote.credentials],
            )
        })
        .is_some()
    }

    fn remove_remote(&self, target: &str) -> bool {
        self.run("remove remote share", |c| {
            c.execute("DELETE FROM remote_shares WHERE target = ?1", [target])
        })
        .is_some_and(|n| n > 0)
    }

    fn backup_schedules(&self) -> Vec<(String, String, u64)> {
        self.run("read backup schedules", |c| {
            let mut statement =
                c.prepare("SELECT app, every, last FROM backup_schedules ORDER BY app")?;
            let rows = statement.query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
            rows.collect()
        })
        .unwrap_or_default()
    }

    fn set_backup_schedule(&self, app: &str, every: Option<&str>, since: u64) {
        self.run("write backup schedule", |c| match every {
            Some(every) => c.execute(
                "INSERT INTO backup_schedules (app, every, last) VALUES (?1, ?2, ?3)
                 ON CONFLICT (app) DO UPDATE SET every = excluded.every, last = excluded.last",
                params![app, every, since],
            ),
            None => c.execute("DELETE FROM backup_schedules WHERE app = ?1", [app]),
        });
    }

    fn clouds(&self) -> Vec<(String, String)> {
        self.run("read cloud drives", |c| {
            let mut statement =
                c.prepare("SELECT name, provider FROM cloud_drives ORDER BY name")?;
            let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect()
        })
        .unwrap_or_default()
    }

    fn add_cloud(&self, name: &str, provider: &str) -> bool {
        self.run("add cloud drive", |c| {
            c.execute(
                "INSERT INTO cloud_drives (name, provider) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
                [name, provider],
            )
        })
        .is_some_and(|n| n > 0)
    }

    fn remove_cloud(&self, name: &str) -> bool {
        self.run("remove cloud drive", |c| {
            c.execute("DELETE FROM cloud_drives WHERE name = ?1", [name])
        })
        .is_some_and(|n| n > 0)
    }

    // ---- People

    fn users(&self) -> Vec<String> {
        self.run("read users", |c| {
            let mut statement = c.prepare("SELECT name FROM users ORDER BY name")?;
            let rows = statement.query_map([], |row| row.get(0))?;
            rows.collect()
        })
        .unwrap_or_default()
    }

    fn user_hash(&self, name: &str) -> Option<String> {
        self.run("read user", |c| {
            c.query_row("SELECT hash FROM users WHERE name = ?1", [name], |row| {
                row.get(0)
            })
            .optional()
        })
        .flatten()
    }

    fn add_user(&self, name: &str, hash: &str) -> bool {
        self.run("add user", |c| {
            c.execute(
                "INSERT INTO users (name, hash) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
                [name, hash],
            )
        })
        .is_some_and(|n| n > 0)
    }

    fn set_user_hash(&self, name: &str, hash: &str) -> bool {
        self.run("write user", |c| {
            c.execute("UPDATE users SET hash = ?2 WHERE name = ?1", [name, hash])
        })
        .is_some_and(|n| n > 0)
    }

    fn remove_user(&self, name: &str) -> bool {
        self.run("remove user", |c| {
            let tx = c.unchecked_transaction()?;
            let gone = tx.execute("DELETE FROM users WHERE name = ?1", [name])?;
            tx.execute("DELETE FROM sessions WHERE user = ?1", [name])?;
            tx.execute("DELETE FROM samba_users WHERE name = ?1", [name])?;
            tx.commit()?;
            Ok(gone)
        })
        .is_some_and(|n| n > 0)
    }

    fn bind_session(&self, token_hash: &str, name: &str) -> bool {
        // One statement, so a person removed meanwhile gets no session.
        self.run("bind session", |c| {
            c.execute(
                "UPDATE sessions SET user = ?2 WHERE token_hash = ?1
                 AND EXISTS (SELECT 1 FROM users WHERE name = ?2)",
                [token_hash, name],
            )
        })
        .is_some_and(|n| n > 0)
    }

    fn session_user(&self, token_hash: &str) -> Option<String> {
        self.run("read session user", |c| {
            c.query_row(
                "SELECT users.name FROM sessions JOIN users ON users.name = sessions.user
                 WHERE sessions.token_hash = ?1",
                [token_hash],
                |row| row.get(0),
            )
            .optional()
        })
        .flatten()
    }

    fn drop_user_sessions_except(&self, name: &str, keep: &str) {
        self.run("drop user sessions", |c| {
            c.execute(
                "DELETE FROM sessions WHERE user = ?1 AND token_hash != ?2",
                [name, keep],
            )
        });
    }

    fn adopt_legacy_hash(&self, name: &str) {
        self.run("adopt the old password", |c| {
            let tx = c.unchecked_transaction()?;
            tx.execute(
                "INSERT INTO users (name, hash) SELECT ?1, value FROM meta WHERE key = ?2",
                [name, hearth_kit::auth::LEGACY_HASH_KEY],
            )?;
            tx.execute(
                "DELETE FROM meta WHERE key = ?1",
                [hearth_kit::auth::LEGACY_HASH_KEY],
            )?;
            tx.commit()
        });
    }

    fn claim_old_sessions(&self) {
        self.run("claim sessions", |c| {
            c.execute(
                "UPDATE sessions SET user = (SELECT name FROM users)
                 WHERE user IS NULL AND (SELECT COUNT(*) FROM users) = 1",
                [],
            )
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_is_bucketed_and_bounded() {
        let db = Db::in_memory(MIGRATIONS);
        let now = 1_000_000;
        for i in 0..360u64 {
            let cpu = if i < 180 { 10.0 } else { 30.0 };
            db.add_sample(&Sample {
                time: now - 3_600 + i * 10 + 10,
                cpu,
                mem: 50.0,
                net_down: 1.0,
                net_up: 0.5,
                temp_c: None,
            });
        }
        let points = db.history(Range::Hour, now);
        // An hour in 120 buckets is 30 s each: three 10 s samples per bucket.
        assert!(
            (119..=121).contains(&points.len()),
            "{} points",
            points.len()
        );
        assert!(
            (points[0].cpu - 10.0).abs() < 0.01 && (points.last().unwrap().cpu - 30.0).abs() < 0.01
        );
        assert!(points.iter().all(|p| p.temp_c.is_none()));
        // A sample outside the range is not returned.
        assert!(db.history(Range::Hour, now + 7_200).is_empty());
    }

    #[test]
    fn pins_toggle() {
        let db = Db::in_memory(MIGRATIONS);
        db.set_pin("jellyfin", true);
        db.set_pin("jellyfin", true);
        assert!(db.pins().contains("jellyfin"));
        db.set_pin("jellyfin", false);
        assert!(db.pins().is_empty());
    }

    #[test]
    fn an_app_remembers_its_engine() {
        let db = Db::in_memory(MIGRATIONS);
        assert_eq!(db.app_engine("plex"), None);
        db.set_app_engine("plex", Some("docker"));
        assert_eq!(db.app_engine("plex").as_deref(), Some("docker"));
        db.set_app_engine("plex", None);
        assert_eq!(db.app_engine("plex"), None);
    }

    #[test]
    fn a_share_lives_until_it_expires_or_is_revoked() {
        let db = Db::in_memory(MIGRATIONS);
        let id = db.add_share("hash", "music", 100, false).unwrap();
        let share = db.share_by_hash("hash", 50).unwrap();
        assert_eq!(
            (share.id, share.path.as_str(), share.write),
            (id, "music", false)
        );
        assert!(db.share_by_hash("other", 50).is_none());
        assert!(db.share_by_hash("hash", 100).is_none());
        assert_eq!(db.shares(50).len(), 1);
        assert!(db.remove_share(id));
        assert!(!db.remove_share(id));
        db.add_share("old", "x", 10, true);
        assert!(db.shares(20).is_empty());
        for (hash, path) in [
            ("a", "music"),
            ("b", "music/one.mp3"),
            ("c", "music2"),
            ("d", "m_sic/x"),
        ] {
            db.add_share(hash, path, 100, false);
        }
        db.remove_shares_under("music");
        let left: Vec<_> = db.shares(50).into_iter().map(|s| s.path).collect();
        assert_eq!(left, ["music2", "m_sic/x"]);
    }

    #[test]
    fn samba_shares_are_replaced_whole_and_keep_their_order() {
        let db = Db::in_memory(MIGRATIONS);
        let share = |name: &str, users: &[&str]| SmbShare {
            name: name.into(),
            path: format!("/DATA/{name}"),
            read_only: false,
            guest: users.is_empty(),
            users: users.iter().map(|u| u.to_string()).collect(),
        };
        let shares = [share("media", &["alice", "bob"]), share("drop", &[])];
        assert!(db.set_samba_shares(&shares));
        assert_eq!(db.samba_shares(), shares);
        assert!(db.set_samba_shares(&shares[1..]));
        assert_eq!(db.samba_shares(), &shares[1..]);
        // One name, whatever its case: Samba would join the two.
        assert!(!db.set_samba_shares(&[share("a", &[]), share("A", &[])]));
        assert_eq!(
            db.samba_shares(),
            &shares[1..],
            "a failed write changes nothing"
        );
        db.add_samba_user("alice");
        db.add_samba_user("alice");
        assert_eq!(db.samba_users().len(), 1);
        let remote = Remote {
            target: "/mnt/hearth/nas".into(),
            source: "//nas/films".into(),
            credentials: "/var/lib/hearth/cifs/nas.cred".into(),
        };
        assert!(db.add_remote(&remote) && !db.add_remote(&remote));
        assert_eq!(db.remotes(), [remote.clone()]);
        assert!(db.remove_remote(&remote.target) && db.remotes().is_empty());
    }

    #[test]
    fn people_own_their_sessions() {
        let db = Db::in_memory(MIGRATIONS);
        db.add_session("old", 4_000_000_000, 0);
        assert!(db.add_user("alice", "h1"));
        db.claim_old_sessions();
        assert_eq!(db.session_user("old").as_deref(), Some("alice"));
        assert!(db.add_user("bob", "h2") && !db.add_user("alice", "h3"));
        assert!(db.set_user_hash("alice", "h3") && !db.set_user_hash("carol", "h4"));
        assert_eq!(db.users(), ["alice", "bob"]);
        assert_eq!(db.user_hash("alice").as_deref(), Some("h3"));
        for (token, user) in [("a2", "alice"), ("b1", "bob")] {
            db.add_session(token, 4_000_000_000, 0);
            assert!(db.bind_session(token, user));
        }
        db.add_session("c1", 4_000_000_000, 0);
        assert!(!db.bind_session("c1", "carol"), "nobody named carol");
        db.drop_user_sessions_except("alice", "a2");
        assert!(!db.session_is_live("old", 1) && db.session_is_live("a2", 1));
        assert!(db.session_is_live("b1", 1), "bob stays logged in");
        db.add_samba_user("bob");
        assert!(db.remove_user("bob") && !db.remove_user("bob"));
        assert!(!db.session_is_live("b1", 1) && db.samba_users().is_empty());
        assert_eq!(db.users(), ["alice"]);
    }
}
