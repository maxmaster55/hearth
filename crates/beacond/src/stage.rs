//! The draft, what is applied, and the minute in between.
//!
//! A change first lands in the draft. Applying puts it on the system and
//! starts a countdown; unless someone presses Keep, the earlier settings
//! come back. A change that cuts the person off from the router therefore
//! undoes itself.

use std::sync::Arc;

use hearth_kit::stage::{apply_or_restore, confirm_time, Staged};
use hearth_proto::net::{Config, ServerMsg};

use crate::db::Store;
use crate::{blocklist, demo, keys, validate, Shared};

const APPLIED_KEY: &str = "applied";
const DRAFT_KEY: &str = "draft";

/// Tests shorten the wait for Keep with this.
const CONFIRM_VAR: &str = "BEACON_CONFIRM_SECS";

pub struct Stage {
    /// What the system is running now, and the change waiting for Keep.
    staged: Staged<Config>,
    pub draft: Config,
}

impl Stage {
    pub fn load(db: &crate::db::Db, demo: bool) -> Stage {
        let read = |key: &str| {
            db.get(key)
                .and_then(|json| serde_json::from_str::<Config>(&json).ok())
                .and_then(|config| validate::check(config).ok())
        };
        let applied = read(APPLIED_KEY).unwrap_or_else(|| {
            if demo {
                // Stored at once: its keys are made up on the spot, and must
                // be the same ones after a restart.
                let sample = demo::sample_config();
                db.set(
                    APPLIED_KEY,
                    &serde_json::to_string(&sample).expect("configurations serialise"),
                );
                sample
            } else {
                Config::default()
            }
        });
        let draft = read(DRAFT_KEY).unwrap_or_else(|| applied.clone());
        Stage {
            staged: Staged::new(applied),
            draft,
        }
    }

    /// What the system is running now.
    pub fn applied(&self) -> &Config {
        self.staged.applied()
    }

    /// The configuration that is known to be good: what was last kept.
    pub fn kept(&self) -> &Config {
        self.staged.kept()
    }
}

/// The server's WireGuard key stays on the server.
fn redact(mut config: Config) -> Config {
    config.vpn.private_key.clear();
    config
}

/// Where things stand, for the page.
pub fn message(shared: &Shared) -> ServerMsg {
    let stage = shared.stage.lock().unwrap();
    let registry = shared.registry.lock().unwrap();
    ServerMsg::Staged(hearth_proto::net::Staged {
        changes: validate::changes(stage.applied(), &stage.draft, &|mac| registry.name_of(mac)),
        applied: redact(stage.applied().clone()),
        draft: redact(stage.draft.clone()),
        confirm: stage.staged.waiting().map(|left| left.as_secs() as u32),
    })
}

fn broadcast(shared: &Shared) {
    // No receivers just means no browser is open.
    let _ = shared.wire.send(message(shared));
}

/// Replaces the draft, after checking it.
pub fn set_draft(shared: &Shared, mut config: Config) -> Result<(), String> {
    {
        let mut stage = shared.stage.lock().unwrap();
        // The page never has the key; an empty one means "the one you hold".
        if keys::public_of(&config.vpn.private_key).is_none() {
            config.vpn.private_key = stage.draft.vpn.private_key.clone();
        }
        if keys::public_of(&config.vpn.private_key).is_none() {
            // Whatever was stored is not a key: start without one.
            config.vpn.private_key.clear();
        }
        if config.vpn.enabled && config.vpn.private_key.is_empty() {
            config.vpn.private_key = keys::pair().0;
        }
        config.vpn.public_key = keys::public_of(&config.vpn.private_key).unwrap_or_default();
        let config = validate::check(config)?;
        let json = serde_json::to_string(&config).expect("configurations serialise");
        if !shared.db.set(DRAFT_KEY, &json) {
            return Err("The change was not saved: the database could not be written.".into());
        }
        stage.draft = config;
    }
    broadcast(shared);
    Ok(())
}

pub fn discard(shared: &Shared) {
    {
        let mut stage = shared.stage.lock().unwrap();
        stage.draft = stage.applied().clone();
        let json = serde_json::to_string(&stage.draft).expect("configurations serialise");
        shared.db.set(DRAFT_KEY, &json);
    }
    broadcast(shared);
}

/// Puts the saved configuration on the system when the server starts, so
/// the router routes after a reboot without anyone opening the page.
pub async fn start(shared: &Arc<Shared>) {
    let config = shared.stage.lock().unwrap().applied().clone();
    let _guard = shared.applying.lock().await;
    match shared.system.apply(&config).await {
        Ok(_) => {}
        Err(message) => hearth_kit::log!("the saved settings were not applied: {message}"),
    }
}

/// Puts the draft on the system and starts the countdown.
pub async fn apply(shared: &Arc<Shared>) -> Result<(), String> {
    let _guard = shared.applying.lock().await;
    let (draft, previous, note) = {
        let stage = shared.stage.lock().unwrap();
        if stage.staged.waiting().is_some() {
            return Err("Press Keep or go back first: the last change is still waiting.".into());
        }
        if stage.draft == *stage.applied() {
            return Err("There is nothing to apply.".into());
        }
        let registry = shared.registry.lock().unwrap();
        let changes =
            validate::changes(stage.applied(), &stage.draft, &|mac| registry.name_of(mac));
        (
            stage.draft.clone(),
            stage.applied().clone(),
            changes.join("; "),
        )
    };
    // Whatever half-happened on a failure, the earlier settings go back.
    if let Err(message) = apply_or_restore(shared.system.apply(&draft), || {
        shared.system.apply(&previous)
    })
    .await
    {
        return Err(format!(
            "That could not be applied, so the earlier settings are still in place. {message}"
        ));
    }
    let wait = confirm_time(CONFIRM_VAR);
    // Only this function applies, under `applying`, after checking nothing
    // waits, so the stage takes it.
    let generation = shared
        .stage
        .lock()
        .unwrap()
        .staged
        .applied_now(draft, note, wait)
        .expect("nothing was waiting");
    *shared.asleep_sent.lock().unwrap() = None;
    broadcast(shared);
    let shared = shared.clone();
    tokio::spawn(async move {
        tokio::time::sleep(wait).await;
        let why = "Nobody pressed Keep in time, so the earlier settings are back.";
        let _ = go_back(&shared, why, Some(generation)).await;
    });
    Ok(())
}

/// Makes what was just applied permanent.
pub async fn keep(shared: &Arc<Shared>) -> Result<(), String> {
    let _guard = shared.applying.lock().await;
    let lists_changed = {
        let mut stage = shared.stage.lock().unwrap();
        let (note, previous) = stage
            .staged
            .keep()
            .ok_or("There is nothing waiting to be kept.")?;
        let applied = stage.applied();
        let json = serde_json::to_string(applied).expect("configurations serialise");
        shared.db.set(APPLIED_KEY, &json);
        shared.db.add_revision(hearth_kit::now(), &note, &json);
        blocklist::sources(applied) != blocklist::sources(&previous)
            || applied.dns.allow != previous.dns.allow
    };
    shared.emit("New settings were applied and kept.");
    if lists_changed {
        shared.lists_changed.notify_one();
    }
    broadcast(shared);
    Ok(())
}

/// Goes back to the settings from before the last apply. The draft stays,
/// so the change can be corrected and tried again.
pub async fn revert(shared: &Arc<Shared>, why: &str) -> Result<(), String> {
    go_back(shared, why, None).await
}

/// Goes back from the waiting change, or, for a timer, only from the change
/// numbered `only`: checked under `applying`, so a change kept and replaced
/// while the timer woke up stays.
async fn go_back(shared: &Arc<Shared>, why: &str, only: Option<u64>) -> Result<(), String> {
    let _guard = shared.applying.lock().await;
    let previous = {
        let mut stage = shared.stage.lock().unwrap();
        match only {
            Some(generation) => stage.staged.take_back_if(generation),
            None => stage.staged.take_back(),
        }
    }
    .ok_or("There is nothing to go back from.")?;
    let result = shared.system.apply(&previous).await;
    *shared.asleep_sent.lock().unwrap() = None;
    shared.emit(why);
    broadcast(shared);
    result
        .map(drop)
        .map_err(|message| format!("Going back failed: {message}"))
}
