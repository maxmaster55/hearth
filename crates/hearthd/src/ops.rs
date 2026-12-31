//! What each command from a browser does.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use hearth_proto::{App, Change, ClientMsg, Level, Offer, PowerAction, ServerMsg, Setup};
use tokio::process::Command;

use crate::db::{Installed, Store};
use crate::docker::{self, Docker, Engine};
use crate::engine::{self, Side};
use crate::sources::{self, Sources};
use crate::{
    accounts, apps, asroot, backups, cloud, copies, disks, news, notify, now, preflight, runline, setup, shares,
    store, update, Shared,
};

pub const NOTIFY_KEY: &str = "notify_url";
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
        ClientMsg::Restore { .. } => Some("nothing was restored"),
        ClientMsg::Watch { .. }
        | ClientMsg::Pin { .. }
        | ClientMsg::History { .. }
        | ClientMsg::Store
        | ClientMsg::AddSource { .. }
        | ClientMsg::RemoveSource { .. }
        | ClientMsg::RefreshSources
        | ClientMsg::Offer { .. }
        | ClientMsg::Setup { .. }
        | ClientMsg::GetCompose { .. }
        | ClientMsg::PreviewCustom { .. }
        | ClientMsg::CloneApp { .. }
        | ClientMsg::Power { .. }
        | ClientMsg::SetNotify { .. }
        | ClientMsg::TestNotify
        | ClientMsg::DismissAlerts { .. }
        | ClientMsg::RestoreAlerts { .. }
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
        | ClientMsg::Backups { .. }
        | ClientMsg::SetBackupSchedule { .. }
        | ClientMsg::BackupCopies
        | ClientMsg::SetBackupCopies { .. }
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
            // Not in the middle of a backup, a restore or an update.
            let _busy = shared.jobs.claim(&id)?;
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
            // The rest was started by hand, and is updated by hand.
            let (ours, by_hand): (Vec<App>, Vec<App>) = waiting.into_iter().partition(|a| a.stack);
            let results = {
                let shared = shared.clone();
                tokio::task::spawn_blocking(move || {
                    ours.iter()
                        .map(|app| update(&shared, app))
                        .collect::<Vec<_>>()
                })
                .await
                .map_err(|e| e.to_string())?
            };
            let started = results.iter().filter(|result| result.is_ok()).count();
            let skipped: Vec<String> = results.into_iter().filter_map(Result::err).collect();
            let by_hand: Vec<&str> = by_hand.iter().map(|app| app.name.as_str()).collect();
            let text = updating(started, &by_hand, &skipped);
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
                let _ = refresh_sources(shared, false);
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
            refresh_sources(shared, false)?;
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
        ClientMsg::Offer { id } => {
            let shared = shared.clone();
            // It reads every store.
            let found = tokio::task::spawn_blocking({
                let id = id.clone();
                move || offer(&shared, &id)
            });
            // Said of this app by name: the page may wait behind a command
            // whose own error is about something else.
            Ok(match found.await.map_err(|e| e.to_string())? {
                Ok(reply) => reply,
                Err(text) => vec![ServerMsg::NoOffer { id, text }],
            })
        }
        ClientMsg::Setup { id, seq, text, changes } => {
            let shared = shared.clone();
            // It looks at folders, and one on a disk that sleeps takes a while.
            let setup = tokio::task::spawn_blocking(move || set_up(&shared, id, text, &changes))
                .await
                .map_err(|e| e.to_string())??;
            Ok(vec![ServerMsg::Setup(Setup { seq, ..setup })])
        }
        ClientMsg::Install { id, compose, changes } => install(shared, id, compose, &changes),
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
        ClientMsg::Backup { id } => {
            backups::backup(shared, &id, false).map(|text| vec![ServerMsg::Notice { text }])
        }
        ClientMsg::Backups { id } => backups::page(shared, &id),
        ClientMsg::SetBackupSchedule { id, every } => backups::set_schedule(shared, &id, every),
        ClientMsg::Restore { id, file, copy } => backups::restore(shared, &id, &file, &copy),
        ClientMsg::BackupCopies => copies::page(shared).await,
        ClientMsg::SetBackupCopies { to } => copies::set(shared, to).await,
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
        ClientMsg::DismissAlerts { keys } => {
            shared.alerts.dismiss(&keys);
            shared.refresh_alerts();
            Ok(Vec::new())
        }
        ClientMsg::RestoreAlerts { keys } => {
            shared.alerts.restore(&keys);
            shared.refresh_alerts();
            Ok(Vec::new())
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

/// What an update of everything does: how many apps it `started`, which are
/// not Hearth's to update, and why others were skipped.
fn updating(started: usize, by_hand: &[&str], skipped: &[String]) -> String {
    let mut said = Vec::new();
    if started > 0 {
        said.push(format!("Updating {started} {}.", plural(started, "app")));
    }
    match by_hand {
        [] => {}
        [name] => said.push(not_compose(name)),
        [first @ .., last] => said.push(format!(
            "{} and {last} were not created with Compose, so Hearth cannot recreate them. Update them the way you created them.",
            first.join(", ")
        )),
    }
    said.extend(skipped.iter().cloned());
    if said.is_empty() {
        return "Everything is up to date.".into();
    }
    said.join(" ")
}

fn not_compose(name: &str) -> String {
    format!("{name} was not created with Compose, so Hearth cannot recreate it. Update it the way you created it.")
}

fn plural(count: usize, word: &str) -> String {
    if count == 1 {
        word.to_owned()
    } else {
        format!("{word}s")
    }
}

pub(crate) fn find(shared: &Shared, id: &str) -> Result<App, String> {
    shared
        .snapshot
        .borrow()
        .apps
        .iter()
        .find(|a| a.id == id)
        .cloned()
        .ok_or_else(|| "That app no longer exists.".to_owned())
}

pub(crate) fn container_ids(app: &App) -> Vec<String> {
    app.containers.iter().map(|c| c.id.clone()).collect()
}

async fn refreshed(shared: &Arc<Shared>) -> Reply {
    // The poll would catch up in a few seconds; this makes the page settle now.
    let _ = shared.refresh_apps().await;
    Ok(Vec::new())
}

/// The compose file of an app Hearth manages, or why it has none.
pub(crate) fn managed_file(shared: &Shared, id: &str) -> Result<PathBuf, String> {
    if !apps::valid_id(id) {
        return Err("That is not an app Hearth manages.".into());
    }
    apps::compose_file(&shared.config.stacks.join(id)).ok_or_else(|| {
        "Hearth does not manage this app: its compose file is not in the stacks folder.".into()
    })
}

/// The store page: every app from every source, and the sources.
pub fn store_reply(shared: &Shared) -> ServerMsg {
    let installed = apps::scan_stacks(&shared.config.stacks);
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
pub fn refresh_sources(shared: &Arc<Shared>, quiet: bool) -> Result<(), String> {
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
            .run_task("Downloading app stores".into(), quiet, move |say| {
                sources::refresh(&db, &data, say)
            })
            .await;
        drop(claim);
        // Reading every store is file work: off the async threads.
        let reply = {
            let shared = shared.clone();
            let read = move || {
                store::forget_gone();
                store_reply(&shared)
            };
            tokio::task::spawn_blocking(read).await
        };
        if let Ok(reply) = reply {
            // No receivers just means no browser is open.
            let _ = shared.wire.send(reply);
        }
        let checked = shared.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let new = note_store_updates(&checked);
            news::updates_found(&checked, &new);
        })
        .await;
        let _ = shared.refresh_apps().await;
    });
    Ok(())
}

/// Runs a job on an app in the background. `then` runs afterwards with
/// whether it succeeded; the app list is refreshed either way.
pub(crate) fn spawn_job(
    shared: &Arc<Shared>,
    id: &str,
    title: String,
    steps: Vec<Command>,
    then: impl FnOnce(&Arc<Shared>, bool) + Send + 'static,
) -> Result<(), String> {
    spawn_work(shared, id, move |shared| async move {
        let ok = shared.jobs.run(title, steps).await;
        then(&shared, ok);
    })
}

/// `spawn_job` for an install or update whose bind folders `make_folders`
/// was refused: they are created as root first, as a job of their own, so
/// a missing image is named there.
fn spawn_job_with_folders(
    shared: &Arc<Shared>,
    id: &str,
    (title, name): (String, &str),
    (docker, folders): (Docker, Vec<PathBuf>),
    steps: Vec<Command>,
    then: impl FnOnce(&Arc<Shared>, bool) + Send + 'static,
) -> Result<(), String> {
    if folders.is_empty() {
        return spawn_job(shared, id, title, steps, then);
    }
    let made = format!("Creating folders for {name}");
    spawn_work(shared, id, move |shared| async move {
        let owner = shared.config.owner;
        let make = async {
            for folder in &folders {
                asroot::make_folder(&docker, folder, owner).await?;
            }
            Ok(())
        };
        let ok = shared.jobs.run_future(made, false, make).await && shared.jobs.run(title, steps).await;
        then(&shared, ok);
    })
}

/// Runs `work` on an app in the background, holding the app for its
/// length; the app list is refreshed afterwards. `work` makes its own jobs.
pub(crate) fn spawn_work<F>(
    shared: &Arc<Shared>,
    id: &str,
    work: impl FnOnce(Arc<Shared>) -> F + Send + 'static,
) -> Result<(), String>
where
    F: std::future::Future<Output = ()> + Send + 'static,
{
    // Claim now, so a second click is refused instead of queued. The same
    // claim goes into the task: nothing can slip in between.
    let claim = shared.jobs.claim(id)?;
    let shared = shared.clone();
    tokio::spawn(async move {
        work(shared.clone()).await;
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
        let steps = vec![shared.compose_up(id, &file)];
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
    // Starting an app in the middle of its backup or restore would have it
    // write files while they are copied.
    let busy = shared.jobs.claim(id)?;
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
    drop(busy);
    refreshed(shared).await
}

/// Pulls newer images for a Compose app and recreates what changed. An app
/// whose store has a new file takes that file first.
fn update(shared: &Arc<Shared>, app: &App) -> Result<(), String> {
    let files = {
        let containers = shared.containers.read().unwrap();
        let stacks = &shared.config.stacks;
        if apps::compose_path(&app.id, &containers, stacks).is_none() {
            return Err(not_compose(&app.name));
        }
        apps::compose_files(&app.id, &containers, stacks)
            .map_err(|e| format!("{} was not updated: {e}.", app.name))?
    };
    let file = files[0].clone();
    let (taken, folders) = if shared.store_updates.read().unwrap().contains(&app.id) {
        // Held while the file changes, so no other job runs on the app.
        let _busy = shared.jobs.claim(&app.id)?;
        let (installed, folders) = take_store_file(shared, app, &file)?;
        (Some(installed), folders)
    } else {
        (None, Vec::new())
    };
    let side = shared.side_for(&app.id);
    let steps = [vec!["pull"], vec!["up", "--detach", "--remove-orphans"]]
        .iter()
        .map(|args| shared.compose_files(side, &app.id, &files, args))
        .collect();
    let (name, id) = (app.name.clone(), app.id.clone());
    spawn_job_with_folders(
        shared,
        &app.id,
        (format!("Updating {}", app.name), &app.name),
        (shared.docker_for(&app.id).clone(), folders),
        steps,
        move |shared, ok| {
            if !ok {
                // The store's file stays written; a retry finds it already
                // in place and takes it as is.
                shared.emit(Some(&name), format!("Updating {name} failed"));
                return;
            }
            let how = match taken {
                Some(installed) => {
                    shared.db.set_installed_file(&id, Some(&installed));
                    shared.store_updates.write().unwrap().remove(&id);
                    " to its store's new compose file"
                }
                None => "",
            };
            forget_updates(shared, &id);
            shared.emit(Some(&name), format!("{name} updated{how}"));
        },
    )
}

/// Unmarks the images an app ran before its update, but not one that
/// another app still runs: that app has not been updated.
fn forget_updates(shared: &Shared, id: &str) {
    let containers = shared.containers.read().unwrap();
    let (own, others): (Vec<_>, Vec<_>) =
        containers.iter().partition(|c| apps::app_id(c) == id);
    let mut updatable = shared.updatable.write().unwrap();
    for container in own {
        let key = container.update_key();
        if !others.iter().any(|c| c.update_key() == key) {
            updatable.remove(key);
        }
    }
    drop(updatable);
    news::keep_updates(shared);
}

/// Writes the store's newer compose file over a managed app's, the way an
/// edit is saved. Only a file that is still the store's own, as installed,
/// is replaced: an admin's edit is never overwritten, since Hearth does not
/// merge YAML. The settings the store's page offers are the exception: a
/// port, folder or variable chosen there is chosen in the new file too.
/// Returns what to record once the app is up on the new file, and the
/// folders `make_folders` left to root.
fn take_store_file(
    shared: &Arc<Shared>,
    app: &App,
    file: &Path,
) -> Result<(Installed, Vec<PathBuf>), String> {
    let stacks = apps::scan_stacks(&shared.config.stacks);
    let stack = stacks.iter().find(|stack| stack.id == app.id);
    let entry = stack
        .and_then(|stack| store::entry_for_stack(&shared.catalogs(), stack))
        .ok_or_else(|| format!("{} is no longer in any store.", app.name))?;
    let current = std::fs::read_to_string(file)
        .map_err(|e| format!("Cannot read {}: {e}", file.display()))?;
    let dir = file.parent().unwrap_or(file);
    let host = host(shared, &app.id, dir, shared.side_for(&app.id));
    let record = shared.db.installed_file(&app.id);
    // The new file with the settings chosen before, if those are all that
    // tells the installed file from the store's.
    let carried = record.as_ref().and_then(|record| {
        setup::carry(record.store.as_deref()?, &record.text, &entry.text, &host)
    });
    let installed = |text: &str| Installed {
        text: text.to_owned(),
        store: Some(entry.text.clone()),
    };
    // Already the new file: an admin copied it, or a failed update wrote it.
    if current == entry.text || carried.as_ref() == Some(&current) {
        return Ok((installed(&current), Vec::new()));
    }
    let untouched = record.is_some_and(|record| record.text == current);
    let Some(new) = carried.filter(|_| untouched) else {
        return Err(format!(
            "{}'s compose file is not the store's file as installed (it was changed at install or since), so Hearth does not write the store's new file over it. Open the file to compare it with the store's, or remove the app and install it again.",
            app.name
        ));
    };
    if let Some(reason) = entry.meta.unavailable_reason() {
        return Err(reason);
    }
    store::check_compose(&new)?;
    fits_engine(shared, &app.id, &new)?;
    let folders = make_folders(&preflight::check(&new, &host)?)?;
    write_compose(file, &new)?;
    Ok((installed(&new), folders))
}

/// Finds the managed apps whose store file changed since Hearth installed
/// them, and reads what the stores call their apps. An app installed before
/// Hearth kept a record takes the store's current file as its baseline
/// when its file still matches it; one that does not is left alone, since
/// there is no telling which side changed. Returns the apps that had no
/// update until now.
fn note_store_updates(shared: &Shared) -> HashSet<String> {
    shared.load_titles();
    let stacks = apps::scan_stacks(&shared.config.stacks);
    // With no app folders there, such as before their disk is mounted,
    // nothing was looked at.
    if stacks.is_empty() {
        return HashSet::new();
    }
    let files = store::files(&shared.catalogs(), &stacks);
    let mut found = HashSet::new();
    // The folders and not the app list, which is empty until Docker answers.
    for id in stacks.into_iter().map(|stack| stack.id) {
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
    news::take_in(shared, None, Some(found))
}

/// Compares each image in use with what its registry serves now.
pub async fn check_updates(shared: &Arc<Shared>) {
    let mut new = {
        let shared = shared.clone();
        let noted = tokio::task::spawn_blocking(move || note_store_updates(&shared));
        noted.await.unwrap_or_default()
    };
    // The scheduled pass and a click share this. A down or too-old engine
    // is skipped; the next pass asks again.
    if shared.docker().api_version().await.is_err() {
        news::updates_found(shared, &new);
        let _ = shared.refresh_apps().await;
        return;
    }
    // Each image is read from the engine that runs it: Kiri and Docker
    // Engine keep separate image stores.
    let mut images: Vec<(Side, String, String)> = shared
        .containers
        .read()
        .unwrap()
        .iter()
        .map(|c| (c.side, c.image.clone(), c.update_key().to_owned()))
        .collect();
    images.sort();
    images.dedup();
    let known = shared.updatable.read().unwrap().clone();
    let mut found = HashSet::new();
    // Each registry is asked once per image, however many apps run it.
    let mut served = std::collections::HashMap::new();
    for (side, image, key) in &images {
        let docker = shared.engines.get(*side);
        // By the image the container runs. Not every engine still knows one
        // whose name has moved on; then by the name.
        let mut local = docker.local_digests(key).await;
        if local.is_empty() && key != image {
            local = docker.local_digests(image).await;
        }
        // No registry digest means it was built here; there is nothing to compare.
        if local.is_empty() {
            continue;
        }
        if !served.contains_key(image) {
            served.insert(image.clone(), shared.docker().remote_digest(image).await);
        }
        match &served[image] {
            Ok(remote) if !local.contains(remote) => {
                found.insert(key.clone());
            }
            Ok(_) => {}
            // Without the plugin no image can be checked: say so once.
            Err(e) if docker::missing_buildx(e) => {
                use std::sync::atomic::Ordering;
                if !shared.buildx_reported.swap(true, Ordering::Relaxed) {
                    shared.emit(
                        None,
                        "Hearth cannot check images for updates: the docker CLI has no buildx plugin. Install docker-buildx (Kiri's full package includes it).",
                    );
                }
                found.extend(known.iter().cloned());
                break;
            }
            // A registry that did not answer, or limits how often it is
            // asked, says nothing new: what was known still holds.
            Err(_) => {
                if known.contains(key) {
                    found.insert(key.clone());
                }
            }
        }
    }
    // With nothing listed, such as before the first look, nothing was checked.
    if !images.is_empty() {
        new.extend(news::take_in(shared, Some(found), None));
    }
    news::updates_found(shared, &new);
    let _ = shared.refresh_apps().await;
}

/// Everything a store app's page shows.
fn offer(shared: &Shared, id: &str) -> Reply {
    let stacks = apps::scan_stacks(&shared.config.stacks);
    let (app, entry) = store::offer(&shared.catalogs(), &stacks, shared.engines.state(), id)
        .ok_or("That app is no longer in a store.")?;
    let setup = set_up(shared, id.to_owned(), entry.text, &[])?;
    let meta = entry.meta;
    Ok(vec![ServerMsg::Offer(Box::new(Offer {
        app,
        version: meta.version.unwrap_or_default(),
        developer: meta.developer.unwrap_or_default(),
        links: meta.links,
        screenshots: meta.screenshots,
        architectures: meta.architectures,
        setup,
    }))])
}

/// What `changes` make of `text`, and whether app `id` could be installed
/// from that. A change that cannot be made is shown on its setting as typed.
fn set_up(shared: &Shared, id: String, text: String, changes: &[Change]) -> Result<Setup, String> {
    if !apps::valid_id(&id) {
        return Err("That is not an app's name.".into());
    }
    let dir = shared.config.stacks.join(&id);
    let mut setup = Setup {
        path: dir.join(apps::COMPOSE_NAMES[0]).display().to_string(),
        id,
        text,
        ..Setup::default()
    };
    if let Err(problem) = store::check_compose(&setup.text) {
        setup.problem = problem;
        return Ok(setup);
    }
    setup.problem = made_elsewhere(shared, &setup.id).unwrap_or_default();
    let state = shared.engines.state();
    let side = |text: &str| state.place(text).map(|placement| placement.side);
    let on = host(shared, &setup.id, &dir, side(&setup.text).unwrap_or(Side::Main));
    let refused = match setup::change(&setup.text, changes, &on) {
        Ok((text, refused)) => {
            setup.text = text;
            refused
        }
        Err(problem) => {
            setup.problem = problem;
            Vec::new()
        }
    };
    match setup::read(&setup.text, &on) {
        Ok(services) => setup.services = services,
        Err(problem) => setup.problem = problem,
    }
    let settings = || setup.services.iter().flat_map(|service| &service.settings);
    // The install's own checks, for what no one setting is to blame for.
    if setup.problem.is_empty() && settings().all(|setting| setting.problem.is_empty()) {
        setup.problem = side(&setup.text)
            .and_then(|_| preflight::check(&setup.text, &on).map(drop))
            .err()
            .unwrap_or_default();
    }
    for refused in refused {
        let mut settings = setup.services.iter_mut().flat_map(|service| &mut service.settings);
        if let Some(setting) = settings.find(|setting| setting.key == refused.change.key) {
            setting.value = refused.change.value;
            setting.problem = refused.why;
            setting.instead.clear();
        }
    }
    Ok(setup)
}

/// Says so when containers of an app called `id` are on this server though
/// its folder has no compose file. Compose tells apps apart by name only, so
/// an install would put the store's app in the place of that one.
fn made_elsewhere(shared: &Shared, id: &str) -> Option<String> {
    let there = shared.containers.read().unwrap().iter().any(|c| apps::app_id(c) == id);
    (there && apps::compose_file(&shared.config.stacks.join(id)).is_none()).then(|| {
        format!("An app called {id} is already on this server, and Hearth did not install it. This one would take its place. Remove that one first.")
    })
}

fn install(shared: &Arc<Shared>, id: String, compose: String, changes: &[Change]) -> Reply {
    let Some(found) = store::entry(&shared.catalogs(), &id) else {
        return Err("That app is not in the catalog.".into());
    };
    let stacks = apps::scan_stacks(&shared.config.stacks);
    // A stack already in this folder is installed, including one an older
    // Hearth wrote under the folder name. Say that before suggesting the
    // compose name, which would only be refused as a second copy.
    if stacks.iter().any(|stack| stack.id == id) {
        return Err("That app is already installed.".into());
    }
    // An install is named by the compose name. The older folder id only
    // recognizes a stack a previous Hearth installed; it is not a second
    // way to install.
    if id != found.id {
        return Err(format!(
            "{id} is an older folder name. Install this app as {}.",
            found.id
        ));
    }
    // The older folder is this app only when its compose name is the new
    // id. Another stack that merely reused the folder name is left alone.
    if let Some(legacy) = &found.legacy_id {
        if stacks
            .iter()
            .any(|stack| stack.id == *legacy && store::stack_is_app(&found, stack))
        {
            return Err(format!(
                "This app is already installed as {legacy}. Installing it again would start a second copy."
            ));
        }
    }
    if let Some(reason) = found.meta.unavailable_reason() {
        return Err(reason);
    }
    if let Some(reason) = made_elsewhere(shared, &id) {
        return Err(reason);
    }
    store::check_compose(&compose)?;
    let side = shared.engines.state().place(&compose)?.side;
    let on = host(shared, &id, &shared.config.stacks.join(&id), side);
    let (compose, refused) = setup::change(&compose, changes, &on)?;
    if let Some(refused) = refused.first() {
        // The key is the service, the kind of setting, and its name.
        let name = refused.change.key.splitn(3, '/').last().unwrap_or_default();
        return Err(format!("{name}: {}", refused.why));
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
    // Held while the file is written, so a job on the app never sees it
    // change, and a refusal leaves nothing behind.
    let busy = shared.jobs.claim(&id)?;
    // The file as confirmed decides the engine, not the catalog's copy.
    let state = shared.engines.state();
    let placement = state.place(&compose)?;
    let plan = preflight::check(&compose, &host(shared, &id, &dir, placement.side))?;
    // Folders first: if one cannot be made, no compose file is left behind
    // to mark the app as installed. One only root may make is made in the
    // job, which can wait for the image.
    let folders = make_folders(&plan)?;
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
        .unwrap_or_else(|| shared.app_name(&id));
    // `--wait` fails the job when a container stays unhealthy or stops,
    // instead of reporting an install that is not really up.
    let steps = vec![shared.compose_on(placement.side, &id, &file, &["up", "--detach", "--wait"])];
    let title = name.clone();
    if let Some(note) = &placement.note {
        shared.emit(Some(&name), note.clone());
    }
    drop(busy);
    spawn_job_with_folders(
        shared,
        &id,
        (format!("Installing {name}"), &name),
        (shared.engines.get(placement.side).clone(), folders),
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
    // Refused before the file changes, not after, while a job runs.
    let busy = shared.jobs.claim(&id)?;
    write_compose(&file, &text)?;
    drop(busy);
    let name = find(shared, &id)
        .map(|a| a.name)
        .unwrap_or_else(|_| shared.app_name(&id));
    let steps = vec![shared.compose_up(&id, &file)];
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
/// The file keeps its mode: one closed to others can hold passwords.
fn write_compose(file: &Path, text: &str) -> Result<(), String> {
    let temp = file.with_extension("tmp");
    std::fs::write(&temp, text)
        .and_then(|()| match std::fs::metadata(file) {
            Ok(old) => std::fs::set_permissions(&temp, old.permissions()),
            Err(_) => Ok(()),
        })
        .and_then(|()| std::fs::rename(&temp, file))
        .map_err(|e| format!("Cannot write {}: {e}", file.display()))
}

/// Creates the bind folders a preflight plan allows. Returns those Hearth
/// was not allowed to create (a folder above is a container's), for
/// `asroot::make_folder`; any other failure stops the install.
fn make_folders(plan: &preflight::Plan) -> Result<Vec<PathBuf>, String> {
    let mut refused = Vec::new();
    for folder in &plan.create {
        match std::fs::create_dir_all(folder) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                refused.push(folder.clone());
            }
            Err(e) => return Err(format!("Cannot create {}: {e}", folder.display())),
        }
    }
    Ok(refused)
}

/// What `preflight` checks app `id` against, for a stack in `dir` on `side`.
fn host(shared: &Shared, id: &str, dir: &Path, side: Side) -> preflight::Host {
    let (mut taken, mut own) = (Vec::new(), Vec::new());
    let apps = &shared.snapshot.borrow().apps;
    for container in shared.containers.read().unwrap().iter() {
        let app = apps::app_id(container);
        for map in &container.ports {
            if app == id {
                own.push((map.host, map.proto.clone()));
                continue;
            }
            taken.push(preflight::Taken {
                port: map.host,
                proto: map.proto.clone(),
                by: match apps.iter().find(|a| a.id == app) {
                    Some(known) => known.name.clone(),
                    None => shared.app_name(&app),
                },
            });
        }
    }
    preflight::Host {
        stack: dir.to_owned(),
        data_root: shared.config.data_root.clone(),
        vars: shared.compose_vars(id),
        kiri: side == Side::Main && shared.engines.state().main == engine::Kind::Kiri,
        taken,
        own,
    }
}

fn remove(shared: &Arc<Shared>, id: String, delete_data: bool) -> Reply {
    let file = managed_file(shared, &id)?;
    let name = find(shared, &id)
        .map(|a| a.name)
        .unwrap_or_else(|_| shared.app_name(&id));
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
    // Taken now: once its containers are gone, the engine is only known
    // from the record this clears.
    let docker = shared.docker_for(&id).clone();
    spawn_work(shared, &id, move |shared| async move {
        if !shared.jobs.run(format!("Removing {title}"), steps).await {
            shared.emit(
                Some(&title),
                format!("Removing {title} failed; nothing was deleted"),
            );
            return;
        }
        // `managed_file` proved the id is a plain folder name under stacks.
        let dir = shared.config.stacks.join(&app_id);
        let deleted = if delete_data {
            delete_all(&docker, app_data.iter().chain([&dir])).await
        } else {
            std::fs::remove_file(&file)
                .map_err(|e| format!("Cannot delete {}: {e}.", file.display()))
        };
        // A delete that stopped part way (files a container wrote as
        // another user) can leave the compose file: the app is then
        // still installed, and still needs its engine and its file.
        if deleted.is_ok() || !file.exists() {
            shared.db.set_pin(&app_id, false);
            shared.db.set_app_engine(&app_id, None);
            shared.db.set_installed_file(&app_id, None);
            backups::forget(&shared, &app_id);
            shared.store_updates.write().unwrap().remove(&app_id);
        }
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
                format!("{title} was stopped, but its files could not be deleted. {e}"),
            ),
        }
    })?;
    Ok(vec![ServerMsg::Notice {
        text: format!("Removing {name}."),
    }])
}

/// Deletes each folder in turn, as root where the plain delete is refused,
/// stopping at the first that cannot be deleted.
async fn delete_all(
    docker: &Docker,
    folders: impl Iterator<Item = &PathBuf>,
) -> Result<(), String> {
    for folder in folders {
        asroot::remove_all(docker, folder).await?;
    }
    Ok(())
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
    fn an_update_of_everything_says_what_it_does_and_what_it_leaves() {
        let busy = ["Gitea is busy.".to_owned()];
        assert_eq!(updating(0, &[], &[]), "Everything is up to date.");
        assert_eq!(updating(2, &[], &[]), "Updating 2 apps.");
        assert_eq!(updating(1, &[], &busy), "Updating 1 app. Gitea is busy.");
        assert_eq!(updating(0, &["Pi-hole"], &[]), not_compose("Pi-hole"));
        assert_eq!(
            updating(0, &["Nextcloud", "Pi-hole", "Plex"], &busy),
            "Nextcloud, Pi-hole and Plex were not created with Compose, so Hearth cannot recreate them. Update them the way you created them. Gitea is busy."
        );
    }
}
