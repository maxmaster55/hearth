//! The draft, what is applied, and the minute in between.
//!
//! A change first lands in the draft. Applying puts it on the system and
//! starts a countdown; unless someone presses Keep, the earlier settings
//! come back. A change that cuts the person off from the router therefore
//! undoes itself.

use std::sync::Arc;

use hearth_kit::stage::{apply_or_restore, confirm_time, Staged};
use hearth_proto::net::{Config, ServerMsg, KEY_KEPT};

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
    /// Why what is applied is not on the system, when it could not be put
    /// there.
    pub trouble: Option<String>,
}

impl Stage {
    pub fn load(db: &crate::db::Db, demo: bool) -> Stage {
        let read = |key: &str| {
            let json = db.get(key)?;
            serde_json::from_str::<Config>(&json)
                .map_err(|e| e.to_string())
                .and_then(validate::check)
                .map_err(|e| hearth_kit::log!("the saved settings ({key}) cannot be used: {e}"))
                .ok()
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
            trouble: None,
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

/// The WireGuard key and the SSH key stay on the server.
fn redact(mut config: Config) -> Config {
    config.vpn.private_key.clear();
    if !config.tunnel.private_key.is_empty() {
        config.tunnel.private_key = KEY_KEPT.into();
    }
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
        if config.tunnel.private_key == KEY_KEPT {
            config.tunnel.private_key = stage.draft.tunnel.private_key.clone();
        }
        let config = validate::check(config)?;
        validate::conflicts(&config)?;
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

/// Puts `config` on the system. The caller holds `applying`.
async fn put_on(shared: &Shared, config: &Config) -> Result<(), String> {
    let result = shared.system.apply(config).await.map(drop);
    // The rules were loaded anew, also when a later step failed: nobody is
    // in their bedtime until the clock is looked at again.
    *shared.asleep_sent.lock().unwrap() = None;
    result
}

/// Seconds between further tries at putting on what should be on already. A
/// try makes the ports take up their settings again, so there is no end to
/// how much good it does, but one to how often.
const TRIES: [u64; 4] = [5, 15, 60, 300];

/// Records whether what is applied is on the system. If it is not, that is
/// an alert, and it is tried a few more times: at boot, a network card or
/// systemd-networkd can come up after Beacon.
fn settle(shared: &Arc<Shared>, result: Result<(), String>) {
    let failed = result.is_err();
    shared.stage.lock().unwrap().trouble = result.err();
    if !failed || !shared.system.can_apply() {
        return;
    }
    let shared = shared.clone();
    tokio::spawn(async move {
        for wait in TRIES {
            tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
            let _guard = shared.applying.lock().await;
            let config = {
                let stage = shared.stage.lock().unwrap();
                if stage.trouble.is_none() {
                    return;
                }
                stage.applied().clone()
            };
            let result = put_on(&shared, &config).await;
            let done = result.is_ok();
            shared.stage.lock().unwrap().trouble = result.err();
            if done {
                shared.emit("The settings are on the router now.");
                return;
            }
        }
    });
}

/// Puts the saved configuration on the system when the server starts, so
/// the router routes after a reboot without anyone opening the page.
pub async fn start(shared: &Arc<Shared>) {
    let config = shared.stage.lock().unwrap().applied().clone();
    let _guard = shared.applying.lock().await;
    let result = put_on(shared, &config).await;
    if let Err(message) = &result {
        hearth_kit::log!("the saved settings were not applied: {message}");
    }
    settle(shared, result);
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
    let mut restored = Ok(());
    let attempt = apply_or_restore(put_on(shared, &draft), async || {
        restored = put_on(shared, &previous).await;
    })
    .await;
    if let Err(message) = attempt {
        let but = match &restored {
            Ok(()) => "That could not be applied, so the earlier settings are still in place.",
            Err(_) => "That could not be applied, and neither could the earlier settings. Beacon tries those again.",
        };
        settle(shared, restored);
        return Err(format!("{but} {message}"));
    }
    settle(shared, Ok(()));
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
        if stage.staged.waiting().is_none() {
            return Err("There is nothing waiting to be kept.".into());
        }
        let json = serde_json::to_string(stage.applied()).expect("configurations serialise");
        if !shared.db.set(APPLIED_KEY, &json) {
            return Err("The settings were not kept: the database could not be written. Check that the disk is not full.".into());
        }
        let (note, previous) = stage.staged.keep().expect("something was waiting");
        let applied = stage.applied();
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
    let result = put_on(shared, &previous).await;
    settle(shared, result.clone());
    let said = result.map_err(|message| {
        format!("Going back to the earlier settings failed. Beacon tries again. {message}")
    });
    // Nobody may be there to read an answer, so it is an event either way.
    shared.emit(said.as_ref().err().map_or(why, String::as_str));
    broadcast(shared);
    said
}
