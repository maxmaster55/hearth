//! The people who can log in. Each is an admin: there are no roles.
//!
//! Login itself is kit's (`auth.rs`); this is Hearth's [`Accounts`] for it,
//! a `users` table with a name and an Argon2 hash each, and the page's
//! list to add and remove people.
//!
//! With `--allow-mount` and Samba installed, a person's Samba account
//! follows their Hearth password: on create and change the helper makes
//! the Unix account if it is missing (`add_person`) and sets the Samba
//! password from stdin (`shares::set_samba_password`), and on delete it
//! takes both away (`remove_person`). When that fails, the Hearth side is
//! put back, so the two passwords never differ.

use std::sync::Arc;

use hearth_kit::auth::{hash_password, Accounts, Follow, MIN_PASSWORD};
use hearth_kit::db::Db;
use hearth_kit::host::find;
use hearth_kit::places;
use hearth_proto::ServerMsg;
use serde_json::json;

use crate::db::Store;
use crate::privileged::ask;
use crate::{shares, Shared};

/// The first person's name when nobody gave one.
const FIRST: &str = "admin";

type Reply = Result<Vec<ServerMsg>, String>;

/// Hearth's people, for kit's login.
pub struct People {
    db: Arc<Db>,
    /// `--allow-mount`: shares, and so Samba accounts, are on.
    mount: bool,
}

impl People {
    /// Moves the one password from before names existed into the first
    /// person, with the sessions it had.
    pub fn new(db: Arc<Db>, mount: bool) -> People {
        if db.users().is_empty() {
            if let Some(hash) = db.take_legacy_hash() {
                db.put_user(FIRST, &hash);
                db.claim_old_sessions(FIRST);
            }
        }
        People { db, mount }
    }
}

/// Whether Samba accounts follow Hearth's.
fn samba_follows(mount: bool) -> bool {
    mount && find("smbd").is_some()
}

/// Makes `name`'s Samba account match a password just typed.
async fn samba_account(db: &Db, name: &str, password: &str) -> Result<(), String> {
    ask(json!({ "op": "add_person", "username": name }))
        .await
        .map_err(|e| format!("Samba's account for {name} could not be made: {e}"))?;
    shares::set_samba_password(db, name, password).await
}

impl Accounts for People {
    fn has_any(&self) -> bool {
        !self.db.users().is_empty()
    }

    fn find(&self, name: &str) -> Option<(String, String)> {
        let name = if name.is_empty() {
            // Without a name, only when there is one person to mean.
            match self.db.users().as_slice() {
                [only] => only.clone(),
                _ => return None,
            }
        } else {
            name.to_owned()
        };
        self.db.user_hash(&name).map(|hash| (name, hash))
    }

    fn store(&self, name: &str, hash: &str) -> Result<String, String> {
        let name = if name.is_empty() {
            match self.db.users().as_slice() {
                [] => FIRST.to_owned(),
                [only] => only.clone(),
                _ => return Err("give a name".into()),
            }
        } else {
            name.to_owned()
        };
        if !places::account_name(&name) {
            return Err(format!(
                "{name:?} is not a name Hearth takes: up to 31 lowercase letters, digits, - and _, starting with a letter"
            ));
        }
        if self.db.put_user(&name, hash) {
            Ok(name)
        } else {
            Err("the database could not be written".into())
        }
    }

    fn forget(&self, name: &str) {
        self.db.remove_user(name);
    }

    fn bind_session(&self, token_hash: &str, name: &str) {
        self.db.bind_session(token_hash, name);
    }

    fn session_account(&self, token_hash: &str) -> Option<String> {
        self.db.session_user(token_hash)
    }

    fn end_other_sessions(&self, _db: &Db, keep: &str, name: &str) {
        self.db.drop_user_sessions_except(name, keep);
    }

    fn password_set(&self, name: String, password: String) -> Follow {
        let (db, follows) = (self.db.clone(), samba_follows(self.mount));
        Box::pin(async move {
            if follows {
                samba_account(&db, &name, &password).await
            } else {
                Ok(())
            }
        })
    }
}

fn list(shared: &Shared) -> ServerMsg {
    ServerMsg::Accounts {
        names: shared.db.users(),
        samba: samba_follows(shared.config.caps.mount),
    }
}

pub fn page(shared: &Shared) -> Reply {
    Ok(vec![list(shared)])
}

pub async fn add(shared: &Arc<Shared>, name: String, password: String) -> Reply {
    let name = name.trim().to_owned();
    if !places::account_name(&name) {
        return Err(
            "A name is up to 31 lowercase letters, digits, - and _, starting with a letter.".into(),
        );
    }
    if password.chars().count() < MIN_PASSWORD {
        return Err(format!("Use at least {MIN_PASSWORD} characters."));
    }
    if shared.db.user_hash(&name).is_some() {
        return Err(format!("{name} can log in already."));
    }
    let typed = password.clone();
    let hash = tokio::task::spawn_blocking(move || hash_password(&typed))
        .await
        .map_err(|_| "The server was interrupted.".to_owned())??;
    if !shared.db.put_user(&name, &hash) {
        return Err(format!(
            "{name} was not added: the database could not be written."
        ));
    }
    if samba_follows(shared.config.caps.mount) {
        if let Err(e) = samba_account(&shared.db, &name, &password).await {
            shared.db.remove_user(&name);
            return Err(format!("{name} was not added, because {e}"));
        }
    }
    shared.emit(None, format!("{name} can now log in."));
    page(shared)
}

pub async fn remove(shared: &Arc<Shared>, name: String) -> Reply {
    let names = shared.db.users();
    if !names.contains(&name) {
        return Err(format!("Nobody named {name} can log in."));
    }
    if names.len() == 1 {
        return Err(format!(
            "{name} is the last person who can log in, so they stay."
        ));
    }
    if let Some(share) = shares::current(shared)
        .shares
        .iter()
        .find(|s| s.users.contains(&name))
    {
        return Err(format!(
            "The share {} names {name}. Take them off it first.",
            share.name
        ));
    }
    // Only an account Samba serves has anything to take away.
    if samba_follows(shared.config.caps.mount) && shares::people().contains(&name) {
        ask(json!({ "op": "remove_person", "username": name }))
            .await
            .map_err(|e| format!("{name} was not removed: {e}"))?;
    }
    shared.db.remove_user(&name);
    shared.emit(None, format!("{name} can no longer log in."));
    page(shared)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::MIGRATIONS;
    use hearth_kit::auth::LEGACY_HASH_KEY;

    #[test]
    fn the_old_password_becomes_the_first_person() {
        let db = Arc::new(Db::in_memory(MIGRATIONS));
        db.set(LEGACY_HASH_KEY, "$argon2id$old");
        db.add_session("before", 4_000_000_000, 0);
        let people = People::new(db.clone(), false);
        assert_eq!(
            people.find(""),
            Some(("admin".into(), "$argon2id$old".into()))
        );
        assert_eq!(people.session_account("before").as_deref(), Some("admin"));
        assert!(db.get(LEGACY_HASH_KEY).is_none(), "one place for it");
    }

    #[test]
    fn a_name_is_needed_once_there_are_two() {
        let db = Arc::new(Db::in_memory(MIGRATIONS));
        let people = People::new(db.clone(), false);
        assert!(!people.has_any());
        assert_eq!(people.store("", "h1").as_deref(), Ok("admin"));
        assert_eq!(people.store("bob", "h2").as_deref(), Ok("bob"));
        assert!(people.find("").is_none(), "which one?");
        assert!(people.store("", "h3").is_err());
        assert!(people.store("Bob Smith", "h3").is_err());
        assert_eq!(people.find("bob").map(|(_, h)| h).as_deref(), Some("h2"));
        people.forget("bob");
        assert_eq!(people.find("").map(|(n, _)| n).as_deref(), Some("admin"));
    }
}
