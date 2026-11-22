//! What each command from a browser does.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use hearth_proto::{App, ClientMsg, Level, PowerAction, ServerMsg};
use tokio::process::Command;

use crate::db::{Installed, Store};
use crate::docker::{self, Engine};
use crate::engine::{self, Side};
use crate::sources::{self, Sources};
use crate::{
    accounts, apps, cloud, disks, notify, now, preflight, runline, shares, store, update, Shared,
};

pub const NOTIFY_KEY: &str = "notify_url";
/// Backups kept per app; older ones are deleted.
const KEEP_BACKUPS: usize = 5;

type Reply = Result<Vec<ServerMsg>, String>;

/// What did not happen, for a command that would have run Docker or Compose.
fn docker_verb(msg: &ClientMsg) -> Option<&'static str> {
    match msg {
        ClientMsg::SetApp { running: true, .. } => Some("it was not started"),
        ClientMsg::SetApp { running: false, .. } => Some("it was not stopped"),
        ClientMsg::Restart { .. } => Some("it was not restarted"),
        ClientMsg::Update { .. } | ClientMsg::UpdateAll => Some("nothing was updated"),
        ClientMsg::CheckUpdates => Some("the registries were not checked"),
        ClientMsg::Install { .. } | ClientMsg::InstallCustom { .. } => {
            Some("nothing was installed")
        }
        ClientMsg::SaveCompose { .. } => Some("nothing was saved"),
        ClientMsg::Remove { .. } => Some("nothing was removed"),
        ClientMsg::Backup { .. } => Some("nothing was backed up"),
        ClientMsg::Watch { .. }
        | ClientMsg::Pin { .. }
        | ClientMsg::History { .. }
        | ClientMsg::Store
        | ClientMsg::AddSource { .. }
        | ClientMsg::RemoveSource { .. }
        | ClientMsg::RefreshSources
        | ClientMsg::GetCompose { .. }
        | ClientMsg::PreviewCustom { .. }
        | ClientMsg::CloneApp { .. }
        | ClientMsg::Power { .. }
        | ClientMsg::SetNotify { .. }
        | ClientMsg::TestNotify
        | ClientMsg::Storage
        | ClientMsg::Mount { .. }
        | ClientMsg::Unmount { .. }
        | ClientMsg::KeepStorage { .. }
        | ClientMsg::SetUsbAutomount { .. }
        | ClientMsg::SetPool { .. }
        | ClientMsg::SaveShare { .. }
        | ClientMsg::RemoveShare { .. }
        | ClientMsg::SetMacClients { .. }
        | ClientMsg::ImportCasaShares
        | ClientMsg::AddRemote { .. }
        | ClientMsg::ConnectRemote { .. }
        | ClientMsg::RemoveRemote { .. }
        | ClientMsg::Accounts
        | ClientMsg::AddAccount { .. }
        | ClientMsg::RemoveAccount { .. }
        | ClientMsg::HearthRelease
        | ClientMsg::CheckHearth
        | ClientMsg::UpdateHearth
        | ClientMsg::Cloud
        | ClientMsg::ConnectCloud { .. }
        | ClientMsg::MountCloud { .. }
        | ClientMsg::RemoveCloud { .. }
        | ClientMsg::Format { .. } => None,
    }
}

fn refusal(err: &Engine, undone: &str) -> String {
    match err {
        Engine::Down(_) => format!("Docker is not answering, so {undone}."),
        Engine::TooOld { api } => format!(
            "Docker API {api} is too old, so {undone}. Hearth needs {} or newer.",
            docker::MIN_API_VERSION
        ),
    }
}

/// Runs one command. Returns messages for the browser that sent it, or the
/// error to show there.
pub async fn handle(shared: &Arc<Shared>, msg: ClientMsg) -> Reply {
    if let Some(undone) = docker_verb(&msg) {
        if let Err(err) = shared.docker().api_version().await {
            return Err(refusal(&err, undone));
        }
        shared.engines.refresh().await;
    }
    match msg {
        // Following an app is per connection; `ws.rs` handles it.
        ClientMsg::Watch { .. } => Ok(Vec::new()),
        ClientMsg::SetApp { id, running } => set_app(shared, &id, running).await,
        ClientMsg::Restart { id } => {
            let app = find(shared, &id)?;
            shared
                .docker_for(&app.id)
                .restart(&container_ids(&app))
                .await?;
            shared.emit(Some(&app.name), format!("{} restarted", app.name));
            refreshed(shared).await
        }
        ClientMsg::Pin { id, pinned } => {
            find(shared, &id)?;
            shared.db.set_pin(&id, pinned);
            refreshed(shared).await
        }
        ClientMsg::Update { id } => {
            let app = find(shared, &id)?;
            // A store update reads every store and writes a file.
            let shared = shared.clone();
            tokio::task::spawn_blocking(move || update(&shared, &app))
                .await
                .map_err(|e| e.to_string())??;
            Ok(Vec::new())
        }
        ClientMsg::UpdateAll => {
            let waiting: Vec<App> = shared
                .snapshot
                .borrow()
                .apps
                .iter()
                .filter(|a| a.update)
                .cloned()
                .collect();
            let results = {
                let shared = shared.clone();
                tokio::task::spawn_blocking(move || {
                    waiting
                        .iter()
                        .map(|app| update(&shared, app))
                        .collect::<Vec<_>>()
                })
                .await
                .map_err(|e| e.to_string())?
            };
            let mut started = 0;
            let mut skipped = Vec::new();
            for result in results {
                match result {
                    Ok(()) => started += 1,
                    Err(reason) => skipped.push(reason),
                }
            }
            let mut text = match (started, skipped.is_empty()) {
                (0, true) => "Everything is up to date.".to_owned(),
                _ => format!("Updating {started} {}.", plural(started, "app")),
            };
            for reason in skipped {
                text.push(' ');
                text.push_str(&reason);
            }
            Ok(vec![ServerMsg::Notice { text }])
        }
        ClientMsg::CheckUpdates => {
            let shared = shared.clone();
            tokio::spawn(async move { check_updates(&shared).await });
            Ok(vec![ServerMsg::Notice {
                text: "Checking the registries for newer images.".into(),
            }])
        }
        ClientMsg::History { range } => {
            let db = shared.db.clone();
            let points = tokio::task::spawn_blocking(move || db.history(range, now()))
                .await
                .unwrap_or_default();
            Ok(vec![ServerMsg::History { range, points }])
        }
        ClientMsg::Store => Ok(vec![store_reply(shared)]),
        ClientMsg::AddSource { location } => {
            let (kind, location) = sources::parse_location(&location)?;
            if shared
                .db
                .sources()
                .iter()
                .any(|row| row.location == location)
            {
                return Err("That store is already added.".into());
            }
            shared
                .db
                .add_source(kind, &location)
                .ok_or("The store could not be saved.")?;
            if kind == sources::Kind::Zip {
                // A refresh already running may have read the list before
                // this row; the timer's next pass picks it up then.
                let _ = refresh_sources(shared);
            }
            Ok(vec![store_reply(shared)])
        }
        ClientMsg::RemoveSource { id } => {
            if !shared.db.sources().iter().any(|row| row.id == id) {
                return Err(
                    "That store is not in the list; the bundled one cannot be removed.".into(),
                );
            }
            shared.db.remove_source(id);
            // Installed apps keep their own compose files; only the cache goes.
            sources::forget(&shared.config.data, id);
            Ok(vec![store_reply(shared)])
        }
        ClientMsg::RefreshSources => {
            refresh_sources(shared)?;
            Ok(vec![ServerMsg::Notice {
                text: "Downloading the stores again.".into(),
            }])
        }
        ClientMsg::GetCompose { id, store: true } => {
            let text = store::compose(&shared.catalogs(), &id)
                .ok_or("That app is no longer in the catalog.")?;
            Ok(vec![compose_reply(shared, id, text)])
        }
        ClientMsg::GetCompose { id, store: false } => {
            let path = managed_file(shared, &id)?;
            let text = std::fs::read_to_string(&path)
                .map_err(|e| format!("Cannot read {}: {e}", path.display()))?;
            Ok(vec![ServerMsg::Compose {
                id,
                text,
                path: path.display().to_string(),
            }])
        }
        ClientMsg::Install { id, compose } => install(shared, id, compose),
        ClientMsg::PreviewCustom { name, text } => {
            let (id, text) = custom(shared, &name, &text)?;
            Ok(vec![compose_reply(shared, id, text)])
        }
        ClientMsg::InstallCustom { name, text } => {
            let (id, text) = custom(shared, &name, &text)?;
            install_file(shared, id, text, None)
        }
        ClientMsg::CloneApp { id, name } => {
            let text = std::fs::read_to_string(managed_file(shared, &id)?)
                .map_err(|e| format!("Cannot read the compose file: {e}"))?;
            let id = new_app_id(shared, &name)?;
            Ok(vec![compose_reply(shared, id, text)])
        }
        ClientMsg::SaveCompose { id, text } => save_compose(shared, id, text),
        ClientMsg::Remove { id, delete_data } => remove(shared, id, delete_data),
        ClientMsg::Backup { id } => backup(shared, id),
        ClientMsg::Power { action } => power(shared, action).await,
        ClientMsg::Storage => disks::page(shared).await,
        ClientMsg::Mount { device, target } => disks::mount(shared, device, target).await,
        ClientMsg::Unmount { target } => disks::unmount(shared, target).await,
        ClientMsg::KeepStorage { keep } => disks::keep(shared, keep).await,
        ClientMsg::SetUsbAutomount { on } => disks::set_usb(shared, on).await,
        ClientMsg::SetPool { members } => disks::set_pool(shared, members).await,
        ClientMsg::SaveShare {
            previous,
            share,
            passwords,
        } => shares::save(shared, previous, share, passwords).await,
        ClientMsg::RemoveShare { name } => shares::remove(shared, name).await,
        ClientMsg::SetMacClients { on } => shares::set_mac(shared, on).await,
        ClientMsg::ImportCasaShares => shares::import_casaos(shared).await,
        ClientMsg::AddRemote {
            source,
            target,
            username,
            password,
        } => shares::add_remote(shared, source, target, username, password).await,
        ClientMsg::ConnectRemote { target } => shares::connect(shared, target).await,
        ClientMsg::RemoveRemote { target } => shares::remove_remote(shared, target).await,
        ClientMsg::Accounts => accounts::page(shared),
        ClientMsg::HearthRelease => update::page(shared),
        ClientMsg::CheckHearth => update::check_now(shared).await,
        ClientMsg::UpdateHearth => update::apply(shared).await,
        ClientMsg::Cloud => disks::allowed(shared).and_then(|()| cloud::page(shared)),
        ClientMsg::ConnectCloud {
            provider,
            name,
            client_id,
            client_secret,
            origin,
        } => {
            disks::allowed(shared)?;
            cloud::connect(shared, provider, name, client_id, client_secret, origin)
        }
        ClientMsg::MountCloud { name, mount } => {
            disks::allowed(shared)?;
            cloud::set_mounted(shared, name, mount).await
        }
        ClientMsg::RemoveCloud { name } => {
            disks::allowed(shared)?;
            cloud::remove(shared, name).await
        }
        ClientMsg::AddAccount { name, password } => accounts::add(shared, name, password).await,
        ClientMsg::RemoveAccount { name } => accounts::remove(shared, name).await,
        ClientMsg::Format {
            device,
            confirm,
            target,
        } => disks::format(shared, device, confirm, target).await,
        ClientMsg::SetNotify { url } => {
            let url = notify::check_url(&url)?;
            if !shared.db.set(NOTIFY_KEY, &url) {
                return Err("The address was not saved: the database could not be written.".into());
            }
            Ok(vec![ServerMsg::Settings { notify_url: url }])
        }
        ClientMsg::TestNotify => {
            let url = shared
                .db
                .get(NOTIFY_KEY)
                .filter(|u| !u.is_empty())
                .ok_or("Save an address first.")?;
            let sent = tokio::task::spawn_blocking(move || {
                notify::send(
                    &url,
                    "Hearth",
                    "This is a test. Alerts from your server will arrive like this.",
                    Level::Info,
                )
            })
            .await
            .map_err(|_| "The test was interrupted.".to_owned())?;
            sent.map(|()| {
                vec![ServerMsg::Notice {
                    text: "Test notification sent.".into(),
                }]
            })
        }
    }
}

fn plural(count: usize, word: &str) -> String {
    if count == 1 {
        word.to_owned()
    } else {
        format!("{word}s")
    }
}

fn find(shared: &Shared, id: &str) -> Result<App, String> {
    shared
        .snapshot
        .borrow()
        .apps
        .iter()
        .find(|a| a.id == id)
        .cloned()
        .ok_or_else(|| "That app no longer exists.".to_owned())
}

fn container_ids(app: &App) -> Vec<String> {
    app.containers.iter().map(|c| c.id.clone()).collect()
}

async fn refreshed(shared: &Arc<Shared>) -> Reply {
    // The poll would catch up in a few seconds; this makes the page settle now.
    let _ = shared.refresh_apps().await;
    Ok(Vec::new())
}

/// The compose file of an app Hearth manages, or why it has none.
fn managed_file(shared: &Shared, id: &str) -> Result<PathBuf, String> {
    if !apps::valid_id(id) {
        return Err("That is not an app Hearth manages.".into());
    }
    apps::compose_file(&shared.config.stacks.join(id)).ok_or_else(|| {
        "Hearth does not manage this app: its compose file is not in the stacks folder.".into()
    })
}

/// The store page: every app from every source, and the sources.
pub fn store_reply(shared: &Shared) -> ServerMsg {
    let installed: Vec<String> = apps::scan_stacks(&shared.config.stacks)
        .into_iter()
        .map(|s| s.id)
        .collect();
    let apps = store::list(&shared.catalogs(), &installed, shared.engines.state());
    let count = |name: &str| {
        apps.iter()
            .filter(|a| a.sources.first().map(String::as_str) == Some(name))
            .count()
    };
    let sources = sources::describe(
        &shared.db,
        &shared.config.catalog,
        &shared.config.data,
        count,
    );
    ServerMsg::Store { apps, sources }
}

/// Downloads the zip stores as a job, then sends every open page the new
/// store. Used by the timer, by a click, and after a store is added.
pub fn refresh_sources(shared: &Arc<Shared>) -> Result<(), String> {
    const KEY: &str = "store sources";
    drop(
        shared
            .jobs
            .claim(KEY)
            .map_err(|_| "The stores are already being downloaded.")?,
    );
    let shared = shared.clone();
    tokio::spawn(async move {
        let Ok(claim) = shared.jobs.claim(KEY) else {
            return;
        };
        let (db, data) = (shared.db.clone(), shared.config.data.clone());
        shared
            .jobs
            .run_task("Downloading app stores".into(), move |say| {
                sources::refresh(&db, &data, say)
            })
            .await;
        drop(claim);
        // Reading every store is file work: off the async threads.
        let reply = {
            let shared = shared.clone();
            tokio::task::spawn_blocking(move || store_reply(&shared)).await
        };
        if let Ok(reply) = reply {
            // No receivers just means no browser is open.
            let _ = shared.wire.send(reply);
        }
        let checked = shared.clone();
        let _ = tokio::task::spawn_blocking(move || note_store_updates(&checked)).await;
        let _ = shared.refresh_apps().await;
    });
    Ok(())
}

/// Runs a job on an app in the background. `then` runs afterwards with
/// whether it succeeded; the app list is refreshed either way.
fn spawn_job(
    shared: &Arc<Shared>,
    id: &str,
    title: String,
    steps: Vec<Command>,
    then: impl FnOnce(&Arc<Shared>, bool) + Send + 'static,
) -> Result<(), String> {
    // Claim now, so a second click is refused instead of queued.
    drop(shared.jobs.claim(id)?);
    let (shared, id) = (shared.clone(), id.to_owned());
    tokio::spawn(async move {
        let Ok(claim) = shared.jobs.claim(&id) else {
            return;
        };
        let ok = shared.jobs.run(title, steps).await;
        then(&shared, ok);
        // The app is free again before the list refresh, which can be slow.
        drop(claim);
        let _ = shared.refresh_apps().await;
    });
    Ok(())
}

async fn set_app(shared: &Arc<Shared>, id: &str, running: bool) -> Reply {
    let app = find(shared, id)?;
    let ids = container_ids(&app);
    if running && ids.is_empty() {
        // A managed app that was taken down has no containers to start.
        let file = managed_file(shared, id)?;
        let name = app.name.clone();
        let steps = vec![shared.compose(id, &file, &["up", "--detach", "--remove-orphans"])];
        spawn_job(
            shared,
            id,
            format!("Starting {}", app.name),
            steps,
            move |shared, ok| {
                if !ok {
                    shared.emit(Some(&name), format!("{name} could not be started"));
                }
            },
        )?;
        return Ok(Vec::new());
    }
    let docker = shared.docker_for(id);
    let done = if running {
        docker.start(&ids).await
    } else {
        docker.stop(&ids).await
    };
    done.map_err(|e| {
        format!(
            "Could not {} {}: {e}",
            if running { "start" } else { "stop" },
            app.name
        )
    })?;
    refreshed(shared).await
}

/// Pulls newer images for a Compose app and recreates what changed. An app
/// whose store has a new file takes that file first.
fn update(shared: &Arc<Shared>, app: &App) -> Result<(), String> {
    let file = apps::compose_path(&app.id, &shared.containers.read().unwrap(), &shared.config.stacks).ok_or_else(|| {
        format!("{} was not created with Compose, so Hearth cannot recreate it. Update it the way you created it.", app.name)
    })?;
    let taken = if shared.store_updates.read().unwrap().contains(&app.id) {
        // Held while the file changes, so no other job runs on the app.
        let _busy = shared.jobs.claim(&app.id)?;
        Some(take_store_file(shared, app, &file)?)
    } else {
        None
    };
    let steps = vec![
        shared.compose(&app.id, &file, &["pull"]),
        shared.compose(&app.id, &file, &["up", "--detach", "--remove-orphans"]),
    ];
    let (name, id) = (app.name.clone(), app.id.clone());
    let images: Vec<String> = app.containers.iter().map(|c| c.image.clone()).collect();
    spawn_job(
        shared,
        &app.id,
        format!("Updating {}", app.name),
        steps,
        move |shared, ok| {
            if !ok {
                // The store's file stays written; a retry finds it already
                // in place and takes it as is.
                shared.emit(Some(&name), format!("Updating {name} failed"));
                return;
            }
            let mut updatable = shared.updatable.write().unwrap();
            for image in &images {
                updatable.remove(image);
            }
            let how = match taken {
                Some(installed) => {
                    shared.db.set_installed_file(&id, Some(&installed));
                    shared.store_updates.write().unwrap().remove(&id);
                    " to its store's new compose file"
                }
                None => "",
            };
            shared.emit(Some(&name), format!("{name} updated{how}"));
        },
    )
}

/// Writes the store's newer compose file over a managed app's, the way an
/// edit is saved. Only a file that is still the store's own, as installed,
/// is replaced: an admin's edit, at install or later, is never overwritten,
/// since Hearth does not merge YAML. Returns what to record once the app is
/// up on the new file.
fn take_store_file(shared: &Arc<Shared>, app: &App, file: &Path) -> Result<Installed, String> {
    let entry = store::entry(&shared.catalogs(), &app.id)
        .ok_or_else(|| format!("{} is no longer in any store.", app.name))?;
    let new = entry.text;
    let current = std::fs::read_to_string(file)
        .map_err(|e| format!("Cannot read {}: {e}", file.display()))?;
    let installed = Installed {
        text: new.clone(),
        store: Some(new.clone()),
    };
    // Already the new file: an admin copied it, or a failed update wrote it.
    if current == new {
        return Ok(installed);
    }
    let record = shared.db.installed_file(&app.id);
    let unchanged = record
        .as_ref()
        .is_some_and(|r| r.text == current && r.store.as_deref() == Some(current.as_str()));
    if !unchanged {
        return Err(format!(
            "{}'s compose file is not the store's file as installed (it was changed at install or since), so Hearth does not write the store's new file over it. Open the file to compare it with the store's, or remove the app and install it again.",
            app.name
        ));
    }
    if let Some(reason) = entry.meta.unavailable_reason() {
        return Err(reason);
    }
    store::check_compose(&new)?;
    fits_engine(shared, &app.id, &new)?;
    let dir = file.parent().unwrap_or(file);
    let plan = preflight::check(&new, &host(shared, &app.id, dir, shared.side_for(&app.id)))?;
    make_folders(&plan)?;
    write_compose(file, &new)?;
    Ok(installed)
}

/// Finds the managed apps whose store file changed since Hearth installed
/// them, and tells the admin about new ones. An app installed before
/// Hearth kept a record takes the store's current file as its baseline
/// when its file still matches it; one that does not is left alone, since
/// there is no telling which side changed.
pub fn note_store_updates(shared: &Arc<Shared>) {
    let files = store::files(&shared.catalogs());
    let managed: Vec<String> = shared
        .snapshot
        .borrow()
        .apps
        .iter()
        .filter(|a| a.managed)
        .map(|a| a.id.clone())
        .collect();
    let mut found = std::collections::HashSet::new();
    for id in managed {
        let Some(store_text) = files.get(&id) else {
            continue;
        };
        let record = match shared.db.installed_file(&id) {
            Some(record) => record,
            None => {
                let current = apps::compose_file(&shared.config.stacks.join(&id))
                    .and_then(|file| std::fs::read_to_string(file).ok());
                if current.as_deref() == Some(store_text.as_str()) {
                    let baseline = Installed {
                        text: store_text.clone(),
                        store: Some(store_text.clone()),
                    };
                    shared.db.set_installed_file(&id, Some(&baseline));
                }
                continue;
            }
        };
        // Only an app that came from a store follows it.
        if record.store.as_ref().is_some_and(|was| was != store_text) {
            found.insert(id);
        }
    }
    let news = {
        let mut known = shared.store_updates.write().unwrap();
        let news = found.difference(&known).count();
        *known = found;
        news
    };
    if news > 0 {
        shared.emit(
            None,
            format!(
                "The stores have a new compose file for {news} {}",
                plural(news, "app")
            ),
        );
    }
}

/// Compares each image in use with what its registry serves now.
pub async fn check_updates(shared: &Arc<Shared>) {
    {
        let shared = shared.clone();
        let _ = tokio::task::spawn_blocking(move || note_store_updates(&shared)).await;
    }
    // The scheduled pass and a click share this. A down or too-old engine
    // is skipped; the next pass asks again.
    if shared.docker().api_version().await.is_err() {
        let _ = shared.refresh_apps().await;
        return;
    }
    // Each image is read from the engine that runs it: Kiri and Docker
    // Engine keep separate image stores.
    let mut images: Vec<(Side, String)> = shared
        .containers
        .read()
        .unwrap()
        .iter()
        .map(|c| (c.side, c.image.clone()))
        .collect();
    images.sort();
    images.dedup();
    let mut found = std::collections::HashSet::new();
    for (side, image) in images {
        let local = shared.engines.get(side).local_digests(&image).await;
        // No registry digest means it was built here; there is nothing to compare.
        if local.is_empty() {
            continue;
        }
        match shared.docker().remote_digest(&image).await {
            Ok(remote) if !local.contains(&remote) => {
                found.insert(image);
            }
            Ok(_) => {}
            // Without the plugin no image can be checked: say so once.
            Err(e) if docker::missing_buildx(&e) => {
                use std::sync::atomic::Ordering;
                if !shared.buildx_reported.swap(true, Ordering::Relaxed) {
                    shared.emit(
                        None,
                        "Hearth cannot check images for updates: the docker CLI has no buildx plugin. Install docker-buildx (Kiri's full package includes it).",
                    );
                }
                break;
            }
            Err(_) => {}
        }
    }
    let news = {
        let mut updatable = shared.updatable.write().unwrap();
        let news = found.difference(&updatable).count();
        *updatable = found;
        news
    };
    if news > 0 {
        shared.emit(
            None,
            format!(
                "Newer images are available for {news} {}",
                plural(news, "image")
            ),
        );
    }
    let _ = shared.refresh_apps().await;
}

fn install(shared: &Arc<Shared>, id: String, compose: String) -> Reply {
    let Some(found) = store::entry(&shared.catalogs(), &id) else {
        return Err("That app is not in the catalog.".into());
    };
    // The older folder name only names a stack that is already there. A
    // fresh install always uses the compose name.
    let id = if id != found.id && apps::compose_file(&shared.config.stacks.join(&id)).is_none() {
        found.id.clone()
    } else {
        id
    };
    let dir = shared.config.stacks.join(&id);
    if apps::compose_file(&dir).is_some() {
        return Err("That app is already installed.".into());
    }
    // The other name is the compose name or the older folder name. A stack
    // there is this same app; installing again would start a second project.
    let other = if found.id == id {
        found.legacy_id.clone()
    } else {
        Some(found.id.clone())
    };
    if let Some(other) = other {
        if apps::compose_file(&shared.config.stacks.join(&other)).is_some() {
            return Err(format!(
                "This app is already installed as {other}. Installing it again would start a second copy."
            ));
        }
    }
    if let Some(reason) = found.meta.unavailable_reason() {
        return Err(reason);
    }
    install_file(shared, id, compose, Some(found.text))
}

/// A compose file to show before installing it as app `id`.
fn compose_reply(shared: &Shared, id: String, text: String) -> ServerMsg {
    let path = shared.config.stacks.join(&id).join(apps::COMPOSE_NAMES[0]);
    ServerMsg::Compose {
        id,
        text,
        path: path.display().to_string(),
    }
}

/// An id for a new app from what the admin typed: a free stack folder and
/// no containers already under that project name.
fn new_app_id(shared: &Shared, name: &str) -> Result<String, String> {
    let id = store::entry_id(name.trim())
        .filter(|id| apps::valid_id(id))
        .ok_or("Give the app a name made of letters, digits and dashes.")?;
    let running = shared
        .containers
        .read()
        .unwrap()
        .iter()
        .any(|c| apps::app_id(c) == id);
    // A folder whose app was removed with its data kept may be reused.
    if running || apps::compose_file(&shared.config.stacks.join(&id)).is_some() {
        return Err(format!(
            "There is already an app called {id}. Choose another name."
        ));
    }
    Ok(id)
}

/// Pasted text as `(id, compose file)`. A `docker run` line is converted;
/// a compose file is kept as it is. The name falls back to the line's
/// `--name` or image, or to the file's own `name:`.
fn custom(shared: &Shared, name: &str, text: &str) -> Result<(String, String), String> {
    if runline::looks_like_run(text) {
        let run = runline::parse(text)?;
        let name = if name.trim().is_empty() {
            run.suggested_name()
        } else {
            name.to_owned()
        };
        let id = new_app_id(shared, &name)?;
        let file = run.compose(&id);
        return Ok((id, file));
    }
    store::check_compose(text)?;
    let own = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(text)
        .ok()
        .and_then(|doc| doc.get("name")?.as_str().map(str::to_owned));
    let name = match own {
        _ if !name.trim().is_empty() => name.to_owned(),
        Some(own) => own,
        None => return Err("Give the app a name.".into()),
    };
    Ok((new_app_id(shared, &name)?, text.to_owned()))
}

/// Installs compose text as app `id`: the phase 3 checks, then the file
/// exactly as confirmed, then `compose up`.
/// `store` is the store's file the app came from, if it came from one.
fn install_file(shared: &Arc<Shared>, id: String, compose: String, store: Option<String>) -> Reply {
    let dir = shared.config.stacks.join(&id);
    store::check_compose(&compose)?;
    // The file as confirmed decides the engine, not the catalog's copy.
    let state = shared.engines.state();
    let placement = state.place(&compose)?;
    let plan = preflight::check(&compose, &host(shared, &id, &dir, placement.side))?;
    // Folders first: if one cannot be made, no compose file is left behind
    // to mark the app as installed.
    make_folders(&plan)?;
    let file = dir.join(apps::COMPOSE_NAMES[0]);
    std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(&file, &compose))
        .map_err(|e| format!("Cannot write {}: {e}", file.display()))?;
    // What the store's later files are compared against, and what tells an
    // admin's edit apart from the file as installed.
    shared.db.set_installed_file(
        &id,
        Some(&Installed {
            text: compose.clone(),
            store,
        }),
    );
    // Recorded before anything starts, so every later command for this app,
    // including a retry after a failed install, goes to the same engine.
    shared
        .db
        .set_app_engine(&id, Some(state.label(placement.side)));
    let name = apps::Meta::parse(&compose)
        .title
        .unwrap_or_else(|| apps::display_name(&id));
    // `--wait` fails the job when a container stays unhealthy or stops,
    // instead of reporting an install that is not really up.
    let steps = vec![shared.compose_on(placement.side, &id, &file, &["up", "--detach", "--wait"])];
    let title = name.clone();
    if let Some(note) = &placement.note {
        shared.emit(Some(&name), note.clone());
    }
    spawn_job(
        shared,
        &id,
        format!("Installing {name}"),
        steps,
        move |shared, ok| {
            if ok {
                shared.emit(Some(&title), format!("{title} installed"));
            } else {
                // The files stay, so the compose file can be fixed and started.
                shared.emit(
                    Some(&title),
                    format!("Installing {title} failed; its compose file is kept"),
                );
            }
        },
    )?;
    Ok(vec![ServerMsg::Notice {
        text: format!("Installing {name}."),
    }])
}

fn save_compose(shared: &Arc<Shared>, id: String, text: String) -> Reply {
    let file = managed_file(shared, &id)?;
    store::check_compose(&text)?;
    // An app stays on the engine it was installed on; it is never moved, so
    // it can never be running on both.
    fits_engine(shared, &id, &text)?;
    write_compose(&file, &text)?;
    let name = find(shared, &id)
        .map(|a| a.name)
        .unwrap_or_else(|_| apps::display_name(&id));
    let steps = vec![shared.compose(&id, &file, &["up", "--detach", "--remove-orphans"])];
    let title = name.clone();
    spawn_job(
        shared,
        &id,
        format!("Applying changes to {name}"),
        steps,
        move |shared, ok| {
            let outcome = if ok {
                "was changed"
            } else {
                "could not apply its new compose file"
            };
            shared.emit(Some(&title), format!("{title} {outcome}"));
        },
    )?;
    Ok(vec![ServerMsg::Notice {
        text: format!("Saved. Applying it to {name}."),
    }])
}

/// Refuses a file the engine a managed app already runs on would refuse.
/// An app is never moved, so it can never be running on both.
fn fits_engine(shared: &Shared, id: &str, text: &str) -> Result<(), String> {
    let state = shared.engines.state();
    if shared.side_for(id) == Side::Main && state.main == engine::Kind::Kiri {
        if let Some(reason) = engine::kiri_refusal(text) {
            return Err(format!(
                "{reason} This app runs on Kiri. To run it on Docker Engine, remove it and install it again."
            ));
        }
    }
    Ok(())
}

/// Writes beside the file and renames, so a crash never leaves half of it.
fn write_compose(file: &Path, text: &str) -> Result<(), String> {
    let temp = file.with_extension("tmp");
    std::fs::write(&temp, text)
        .and_then(|()| std::fs::rename(&temp, file))
        .map_err(|e| format!("Cannot write {}: {e}", file.display()))
}

/// Creates the bind folders a preflight plan allows.
fn make_folders(plan: &preflight::Plan) -> Result<(), String> {
    for folder in &plan.create {
        std::fs::create_dir_all(folder)
            .map_err(|e| format!("Cannot create {}: {e}", folder.display()))?;
    }
    Ok(())
}

/// What `preflight` checks app `id` against, for a stack in `dir` on `side`.
fn host(shared: &Shared, id: &str, dir: &Path, side: Side) -> preflight::Host {
    let taken = shared
        .containers
        .read()
        .unwrap()
        .iter()
        // The app's own ports are not in the way of a new file for it.
        .filter(|c| apps::app_id(c) != id)
        .flat_map(|c| &c.ports)
        .map(|p| (p.host, p.proto.clone()))
        .collect();
    preflight::Host {
        stack: dir.to_owned(),
        data_root: shared.config.data_root.clone(),
        vars: shared.compose_vars(id),
        kiri: side == Side::Main && shared.engines.state().main == engine::Kind::Kiri,
        taken,
    }
}

fn remove(shared: &Arc<Shared>, id: String, delete_data: bool) -> Reply {
    let file = managed_file(shared, &id)?;
    let name = find(shared, &id)
        .map(|a| a.name)
        .unwrap_or_else(|_| apps::display_name(&id));
    // Read before `down`, while the file is certainly there: the app's own
    // folder under the data root (`/DATA/AppData/<id>`) goes with its data.
    let app_data = if delete_data {
        let dir = shared.config.stacks.join(&id);
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        preflight::app_data(&text, &id, &host(shared, &id, &dir, shared.side_for(&id)))
    } else {
        None
    };
    let steps = vec![shared.compose(&id, &file, &["down", "--remove-orphans"])];
    let (title, app_id) = (name.clone(), id.clone());
    spawn_job(
        shared,
        &id,
        format!("Removing {name}"),
        steps,
        move |shared, ok| {
            if !ok {
                shared.emit(
                    Some(&title),
                    format!("Removing {title} failed; nothing was deleted"),
                );
                return;
            }
            // `managed_file` proved the id is a plain folder name under stacks.
            let dir = shared.config.stacks.join(&app_id);
            let deleted = if delete_data {
                app_data
                    .iter()
                    .filter(|folder| folder.exists())
                    .try_for_each(std::fs::remove_dir_all)
                    .and_then(|()| std::fs::remove_dir_all(&dir))
            } else {
                std::fs::remove_file(&file)
            };
            shared.db.set_pin(&app_id, false);
            shared.db.set_app_engine(&app_id, None);
            shared.db.set_installed_file(&app_id, None);
            shared.store_updates.write().unwrap().remove(&app_id);
            match (deleted, delete_data) {
                (Ok(()), true) => {
                    shared.emit(Some(&title), format!("{title} and its data were removed"))
                }
                (Ok(()), false) => shared.emit(
                    Some(&title),
                    format!("{title} was removed; its data is kept in {}", dir.display()),
                ),
                (Err(e), _) => shared.emit(
                    Some(&title),
                    format!("{title} was stopped, but its files could not be deleted: {e}"),
                ),
            }
        },
    )?;
    Ok(vec![ServerMsg::Notice {
        text: format!("Removing {name}."),
    }])
}

/// Archives a managed app's folder (compose file and data) while it is stopped.
fn backup(shared: &Arc<Shared>, id: String) -> Reply {
    managed_file(shared, &id)?;
    let app = find(shared, &id)?;
    let archive = shared
        .config
        .backups
        .join(format!("{id}-{}.tar.gz", stamp(now())));
    let mut tar = Command::new("tar");
    tar.arg("--create")
        .arg("--gzip")
        .arg("--file")
        .arg(&archive);
    tar.arg("--directory").arg(&shared.config.stacks).arg(&id);
    let running = container_ids(&app)
        .into_iter()
        .filter(|_| app.running())
        .collect::<Vec<_>>();
    let mut steps = Vec::new();
    if !running.is_empty() {
        // Files copied while an app writes them can be inconsistent.
        let mut args = vec!["stop"];
        args.extend(running.iter().map(String::as_str));
        steps.push(shared.docker_for(&id).command(&args, None));
    }
    steps.push(tar);
    let (name, prefix) = (app.name.clone(), format!("{id}-"));
    let docker = shared.docker_for(&id).clone();
    spawn_job(
        shared,
        &id,
        format!("Backing up {}", app.name),
        steps,
        move |shared, ok| {
            // Start it again whether or not the archive was written.
            if !running.is_empty() {
                tokio::spawn(async move { docker.start(&running).await });
            }
            if ok {
                prune_backups(&shared.config.backups, &prefix);
                shared.emit(
                    Some(&name),
                    format!("{name} backed up to {}", archive.display()),
                );
            } else {
                let _ = std::fs::remove_file(&archive);
                shared.emit(Some(&name), format!("Backing up {name} failed"));
            }
        },
    )?;
    Ok(vec![ServerMsg::Notice {
        text: format!(
            "Backing up {}. It is stopped while its files are copied.",
            app.name
        ),
    }])
}

fn prune_backups(dir: &std::path::Path, prefix: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|name| name.starts_with(prefix) && name.ends_with(".tar.gz"))
        .collect();
    // The timestamp in the name sorts oldest first.
    names.sort();
    for old in names.iter().rev().skip(KEEP_BACKUPS) {
        let _ = std::fs::remove_file(dir.join(old));
    }
}

/// A Unix time as "20261115-003012" (UTC), for file names.
fn stamp(unix: u64) -> String {
    let (days, secs) = (unix / 86_400, unix % 86_400);
    // Days since 1970 to a calendar date (Howard Hinnant's civil_from_days).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        secs / 3_600,
        secs % 3_600 / 60,
        secs % 60
    )
}

async fn power(shared: &Arc<Shared>, action: PowerAction) -> Reply {
    if !shared.config.caps.power {
        return Err(
            "Power controls are off. Start hearthd with --allow-power to enable them.".into(),
        );
    }
    let (verb, text) = match action {
        PowerAction::Restart => ("reboot", "The server is restarting"),
        PowerAction::ShutDown => ("poweroff", "The server is shutting down"),
    };
    if shared.config.demo {
        shared.emit(None, format!("{text} (simulated)"));
        return Ok(vec![ServerMsg::Notice {
            text: format!("{text}. In demo mode nothing really happens."),
        }]);
    }
    // Root's work goes through the helper, which also checks that
    // /etc/hearth/helper.conf allows power (decision 23).
    crate::privileged::ask(serde_json::json!({ "op": "power", "action": verb }))
        .await
        .map_err(|e| {
            format!(
                "The server was not {}: {e}",
                if verb == "reboot" {
                    "restarted"
                } else {
                    "shut down"
                }
            )
        })?;
    shared.emit(None, text);
    Ok(vec![ServerMsg::Notice {
        text: format!("{text}."),
    }])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_for_file_names() {
        assert_eq!(stamp(0), "19700101-000000");
        assert_eq!(stamp(951_782_400), "20000229-000000");
        assert_eq!(stamp(1_794_701_412), "20261115-001012");
    }

    #[test]
    fn old_backups_are_pruned_per_app() {
        let dir = std::env::temp_dir().join(format!("hearth-prune-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..8 {
            std::fs::write(dir.join(format!("app-2026010{i}-000000.tar.gz")), "").unwrap();
        }
        std::fs::write(dir.join("other-20200101-000000.tar.gz"), "").unwrap();
        prune_backups(&dir, "app-");
        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left.len(), KEEP_BACKUPS + 1);
        assert_eq!(left[0], "app-20260103-000000.tar.gz");
        assert!(left.contains(&"other-20200101-000000.tar.gz".to_owned()));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
