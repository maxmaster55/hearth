//! Backups of a managed app's folder (decision 20): taken by hand or on a
//! schedule, the newest few kept, and one put back with Restore.
//!
//! An archive is `<backups>/<id>-<YYYYMMDD-HHMMSS>.tar.gz` holding the
//! folder `<id>/` from the stacks folder, written while the app is stopped
//! so its files are consistent. An app that keeps data in its own folder
//! under the data root (`/DATA/AppData/<id>`, as CasaOS store apps do) has
//! that folder in a second archive beside it, `<id>-<stamp>.data.tar.gz`,
//! also holding `<id>/`. The second is finished first, so an archive that
//! is listed is always whole. Docker volumes and folders elsewhere are not
//! in either; the event says which.
//!
//! `copies` keeps a second copy of the newest ones on another disk, a
//! network share or a cloud drive, and Restore can take one from there.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hearth_kit::host;
use hearth_proto::{BackupEvery, BackupFile, ServerMsg};
use serde::{Deserialize, Serialize};
use tokio::process::Command;

use crate::db::Store;
use crate::docker::Docker;
use crate::ops::{find, managed_file, spawn_work};
use crate::{apps, asroot, copies, now, preflight, Shared};

type Reply = Result<Vec<ServerMsg>, String>;

/// Backups kept per app; older ones are deleted.
pub const KEEP: usize = 7;

/// How often the schedule is looked at. `HEARTH_BACKUP_CHECK_SECS`
/// shortens it, for tests.
pub fn check_every() -> Duration {
    let secs = std::env::var("HEARTH_BACKUP_CHECK_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(60);
    Duration::from_secs(secs)
}

fn period(every: BackupEvery) -> Option<u64> {
    match every {
        BackupEvery::Off => None,
        BackupEvery::Daily => Some(86_400),
        BackupEvery::Weekly => Some(7 * 86_400),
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

/// The Unix time a [`stamp`] says, or `None` when it is not one.
fn unstamp(stamp: &str) -> Option<u64> {
    let part = |from: usize, to: usize| stamp.get(from..to)?.parse::<i64>().ok();
    let (year, month, day) = (part(0, 4)?, part(4, 6)?, part(6, 8)?);
    let (hour, minute, second) = (part(9, 11)?, part(11, 13)?, part(13, 15)?);
    // A calendar date to days since 1970 (Howard Hinnant's days_from_civil).
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let yoe = year.rem_euclid(400);
    let doy = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    u64::try_from(days * 86_400 + hour * 3_600 + minute * 60 + second).ok()
}

/// The app an archive's name says it is of, and when it was taken.
pub fn named(file: &str) -> Option<(&str, u64)> {
    let stem = file.strip_suffix(".tar.gz")?;
    let (id, stamp) = (stem.get(..stem.len().checked_sub(16)?)?, stem.get(stem.len() - 15..)?);
    (apps::valid_id(id) && is_archive_of(id, file)).then_some((id, unstamp(stamp)?))
}

/// Whether `file` is the name of one of `id`'s archives. Only exactly
/// `<id>-<stamp>.tar.gz` is: no other app's (`<id>-two-…`), and nothing
/// with a slash or `..`.
fn is_archive_of(id: &str, file: &str) -> bool {
    let Some(stamp) = file
        .strip_prefix(id)
        .and_then(|rest| rest.strip_prefix('-'))
        .and_then(|rest| rest.strip_suffix(".tar.gz"))
    else {
        return false;
    };
    stamp.len() == 15
        && stamp.char_indices().all(|(i, c)| match i {
            8 => c == '-',
            _ => c.is_ascii_digit(),
        })
}

/// Where the data archive that goes with `archive` is.
pub fn data_archive(archive: &Path) -> PathBuf {
    let name = archive.file_name().unwrap_or_default().to_string_lossy();
    let stem = name.strip_suffix(".tar.gz").unwrap_or(&name);
    archive.with_file_name(format!("{stem}.data.tar.gz"))
}

/// The archive a file in the backups folder belongs to: itself, its data
/// archive, or one that was cut short while it was written.
fn archive_name(file: &str) -> String {
    let whole = file.strip_suffix(".partial").unwrap_or(file);
    match whole.strip_suffix(".data.tar.gz") {
        Some(stem) => format!("{stem}.tar.gz"),
        None => whole.to_owned(),
    }
}

/// `id`'s archives in `dir`, newest first.
pub fn archives(dir: &Path, id: &str) -> Vec<BackupFile> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<BackupFile> = entries
        .flatten()
        .filter_map(|entry| {
            let file = entry.file_name().into_string().ok()?;
            let meta = entry.metadata().ok().filter(|m| m.is_file())?;
            is_archive_of(id, &file).then(|| BackupFile {
                time: meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs()),
                size: meta.len()
                    + std::fs::metadata(data_archive(&dir.join(&file))).map_or(0, |m| m.len()),
                file,
                here: true,
                copy: String::new(),
            })
        })
        .collect();
    // The stamp in the name sorts by time.
    files.sort_by(|a, b| b.file.cmp(&a.file));
    files
}

/// Deletes `id`'s archives beyond the newest [`KEEP`], and what an
/// interrupted backup left. Only while no backup of `id` runs.
fn prune(dir: &Path, id: &str) {
    for old in archives(dir, id).iter().skip(KEEP) {
        let _ = std::fs::remove_file(dir.join(&old.file));
    }
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let Ok(file) = entry.file_name().into_string() else {
            continue;
        };
        let archive = archive_name(&file);
        let extra = file != archive && is_archive_of(id, &archive);
        if extra && (file.ends_with(".partial") || !dir.join(&archive).exists()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Apps whose last scheduled backup failed, and why.
pub type Failures = BTreeMap<String, String>;

/// Where [`Failures`] are kept over a restart.
const FAILURES_KEY: &str = "backup_failures";

pub fn load_failures(db: &crate::db::Db) -> Failures {
    db.get(FAILURES_KEY)
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

/// Records how `id`'s last scheduled backup went; `None` clears it. The
/// alert follows from it.
fn note_failure(shared: &Arc<Shared>, id: &str, reason: Option<String>) {
    {
        let mut failures = shared.backup_failures.write().unwrap();
        let changed = match &reason {
            Some(reason) => failures.insert(id.to_owned(), reason.clone()) != Some(reason.clone()),
            None => failures.remove(id).is_some(),
        };
        if !changed {
            return;
        }
        let json = serde_json::to_string(&*failures).expect("a map of text serialises");
        shared.db.set(FAILURES_KEY, &json);
    }
    shared.refresh_alerts();
}

/// The folder under the data root that is `id`'s own, when its compose file
/// uses it and it is there.
fn data_folder(shared: &Shared, id: &str) -> Option<PathBuf> {
    let file = managed_file(shared, id).ok()?;
    let text = std::fs::read_to_string(&file).ok()?;
    preflight::app_data(&text, id, &host_for(shared, id))
        .filter(|dir| std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()))
}

fn host_for(shared: &Shared, id: &str) -> preflight::Host {
    preflight::Host {
        stack: shared.config.stacks.join(id),
        data_root: shared.config.data_root.clone(),
        vars: shared.compose_vars(id),
        kiri: false,
        taken: Vec::new(),
        own: Vec::new(),
    }
}

/// Paths of the machine itself, which apps bind to look at it.
const SYSTEM: [&str; 6] = ["/etc", "/dev", "/proc", "/sys", "/run", "/var/run"];

/// What an app stores outside the folders a backup holds, in words: named
/// Docker volumes, and folders elsewhere on the server. Empty when nothing.
fn left_out(sources: impl Iterator<Item = String>, held: &[PathBuf]) -> String {
    let mut names = BTreeSet::new();
    let mut unnamed = 0;
    for source in sources {
        if source.is_empty() {
            continue;
        }
        if !source.starts_with('/') {
            // A volume nobody named has 64 hex digits for a name.
            if source.len() == 64 && source.bytes().all(|b| b.is_ascii_hexdigit()) {
                unnamed += 1;
            } else {
                names.insert(format!("the volume {source}"));
            }
            continue;
        }
        let path = Path::new(&source);
        let inside = held.iter().any(|dir| path.starts_with(dir));
        if !inside && !SYSTEM.iter().any(|dir| path.starts_with(dir)) {
            names.insert(source);
        }
    }
    let mut names: Vec<String> = names.into_iter().collect();
    match unnamed {
        0 => {}
        1 => names.push("an unnamed volume".into()),
        n => names.push(format!("{n} unnamed volumes")),
    }
    names.join(", ")
}

fn not_held(shared: &Shared, id: &str) -> String {
    let mut held = vec![shared.config.stacks.join(id)];
    held.extend(data_folder(shared, id));
    for dir in held.clone() {
        held.extend(dir.canonicalize());
    }
    let containers = shared.containers.read().unwrap();
    let sources = containers
        .iter()
        .filter(|c| apps::app_id(c) == id)
        .flat_map(|c| c.mounts.iter().map(|m| m.source.clone()));
    left_out(sources, &held)
}

/// The containers of `app` that are up, to start again afterwards. One that
/// had finished, such as a setup step, is not run a second time.
fn up(app: &hearth_proto::App) -> Vec<String> {
    app.containers
        .iter()
        .filter(|c| matches!(c.state.as_str(), "running" | "restarting" | "paused"))
        .map(|c| c.id.clone())
        .collect()
}

fn every_for(shared: &Shared, id: &str) -> BackupEvery {
    shared
        .db
        .backup_schedules()
        .into_iter()
        .find(|(app, ..)| app == id)
        .map_or(BackupEvery::Off, |(_, every, _)| {
            BackupEvery::from_name(&every)
        })
}

fn state(shared: &Shared, id: &str) -> ServerMsg {
    ServerMsg::Backups {
        id: id.to_owned(),
        every: every_for(shared, id),
        files: shared.copies.merge(id, archives(&shared.config.backups, id)),
    }
}

/// Tells every open page what `id`'s backups are now.
pub fn broadcast(shared: &Shared, id: &str) {
    let _ = shared.wire.send(state(shared, id));
}

pub fn page(shared: &Shared, id: &str) -> Reply {
    managed_file(shared, id)?;
    Ok(vec![state(shared, id)])
}

pub fn set_schedule(shared: &Arc<Shared>, id: &str, every: BackupEvery) -> Reply {
    managed_file(shared, id)?;
    let name = find(shared, id).map_or_else(|_| shared.app_name(id), |a| a.name);
    if every == every_for(shared, id) {
        // Chosen again, say from another tab: the wait is not started over.
        return Ok(vec![state(shared, id)]);
    }
    // The first one comes a period from now, not at once: switching it on
    // does not stop the app straight away.
    let stored = (every != BackupEvery::Off).then(|| every.name());
    shared.db.set_backup_schedule(id, stored, now());
    if every == BackupEvery::Off {
        note_failure(shared, id, None);
    }
    let text = match every {
        BackupEvery::Off => format!("{name} is no longer backed up on its own"),
        BackupEvery::Daily => format!("{name} is backed up every day from now on"),
        BackupEvery::Weekly => format!("{name} is backed up every week from now on"),
    };
    shared.emit(Some(&name), text);
    broadcast(shared, id);
    Ok(Vec::new())
}

/// Forgets a removed app's schedule. Its archives stay.
pub fn forget(shared: &Arc<Shared>, id: &str) {
    shared.db.set_backup_schedule(id, None, 0);
    note_failure(shared, id, None);
}

/// Archives a managed app's folder (compose file and data), and its folder
/// under the data root, while it is stopped. Returns what to tell the
/// person who asked. With `scheduled` nobody is watching, so a failure
/// becomes an alert.
pub fn backup(shared: &Arc<Shared>, id: &str, scheduled: bool) -> Result<String, String> {
    managed_file(shared, id)?;
    let app = find(shared, id)?;
    let archive = shared
        .config
        .backups
        .join(format!("{id}-{}.tar.gz", stamp(now())));
    let running = up(&app);
    let missing = not_held(shared, id);
    let (name, app_id) = (app.name.clone(), id.to_owned());
    let docker = shared.docker_for(id).clone();
    spawn_work(shared, id, move |shared| async move {
        let title = format!("Backing up {name}");
        let mut problem = None;
        let work = async {
            // Written before anything is stopped, so a restart of hearthd
            // while the app is down still knows what to start again.
            let open = Open::Backup { stopped: running.clone() };
            let taken = match journal_update(&journal_path(&shared), &app_id, Some(open)) {
                Ok(()) => take(&shared, &docker, &app_id, &archive, &running).await,
                Err(e) => Err(e),
            };
            // Start it again whether or not the archive was written.
            let started = docker
                .start(&running)
                .await
                .map_err(|e| format!("The app did not start again: {e}"));
            if started.is_ok() {
                if let Err(e) = journal_update(&journal_path(&shared), &app_id, None) {
                    hearth_kit::log!("{e}");
                }
            }
            let done = match (taken, started) {
                (Err(taken), Err(started)) => Err(format!("{taken} {started}")),
                (taken, started) => taken.and(started),
            };
            problem = done.clone().err();
            done
        };
        shared.jobs.run_future(title, scheduled, work).await;
        prune(&shared.config.backups, &app_id);
        let written = archive.is_file();
        let text = if written && missing.is_empty() {
            format!("{name} backed up to {}", archive.display())
        } else if written {
            format!("{name} backed up to {}. Not in the backup: {missing}", archive.display())
        } else {
            format!("Backing up {name} failed")
        };
        shared.emit(Some(&name), text);
        if scheduled && problem.is_some() {
            retry_soon(&shared, &app_id);
        }
        if problem.is_none() || scheduled {
            note_failure(&shared, &app_id, problem);
        }
        broadcast(&shared, &app_id);
        if written {
            // On its own: a long upload does not hold the app.
            tokio::spawn(async move { copies::sync(&shared).await });
        }
    })?;
    let mut said = format!("Backing up {}. It is stopped while its files are copied.", app.name);
    let missing = not_held(shared, id);
    if !missing.is_empty() {
        said.push_str(&format!(" Not in the backup: {missing}."));
    }
    Ok(said)
}

/// The backup job: stop, then archive with the host's `tar`. Files it may
/// not read (a container wrote them as another user) are archived as root
/// instead, from the start, so the archive is never part one and part the
/// other.
async fn take(
    shared: &Shared,
    docker: &Docker,
    id: &str,
    archive: &Path,
    running: &[String],
) -> Result<(), String> {
    // Files copied while an app writes them can be inconsistent.
    docker.stop(running).await?;
    let data = data_archive(archive);
    if let Some(base) = data_folder(shared, id).as_deref().and_then(Path::parent) {
        write_archive(docker, base, id, &data).await?;
    }
    let done = write_archive(docker, &shared.config.stacks, id, archive).await;
    if done.is_err() {
        let _ = std::fs::remove_file(&data);
    }
    done
}

/// Archives `<base>/<id>`. It gets its name only once it is whole.
async fn write_archive(
    docker: &Docker,
    base: &Path,
    id: &str,
    archive: &Path,
) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mut partial = archive.as_os_str().to_owned();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    let mut tar = Command::new("tar");
    tar.arg("--create").arg("--gzip").arg("--file").arg(&partial);
    tar.arg("--directory").arg(base).arg(id);
    let mut done = run(tar).await;
    if done.is_err() {
        let _ = std::fs::remove_file(&partial);
        done = asroot::archive(docker, base, id, &partial).await;
    }
    let done = done.and_then(|()| {
        // An app's files hold its passwords.
        std::fs::set_permissions(&partial, std::fs::Permissions::from_mode(0o600))
            .and_then(|()| std::fs::rename(&partial, archive))
            .map_err(|e| format!("Cannot write {}: {e}.", archive.display()))
    });
    if done.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    done
}

/// Seconds a due backup may keep being refused before it is an alert.
const OVERDUE: u64 = 3600;

/// How long after a failed scheduled backup the next try is made: late
/// enough that a broken app is not stopped over and over, early enough that
/// it is not left a whole period without a backup.
const RETRY: u64 = 3600;

/// The `last` that makes a schedule of `period` seconds due `RETRY` from `at`.
fn retry_stamp(period: u64, at: u64) -> u64 {
    at.saturating_add(RETRY).saturating_sub(period)
}

/// A scheduled backup failed: its next try is in [`RETRY`], not a period.
/// `take_due` had already counted the run. The alert stays until a backup
/// works.
fn retry_soon(shared: &Shared, id: &str) {
    let every = every_for(shared, id);
    // Switched off meanwhile: nothing to try again.
    if let Some(period) = period(every) {
        shared
            .db
            .set_backup_schedule(id, Some(every.name()), retry_stamp(period, now()));
    }
}

/// Takes the backups that are due. An app busy with another job is tried
/// again on the next look.
pub fn take_due(shared: &Arc<Shared>) {
    let at = now();
    for (id, every, last) in shared.db.backup_schedules() {
        let Some(period) = period(BackupEvery::from_name(&every)) else {
            continue;
        };
        if at < last.saturating_add(period) {
            continue;
        }
        // A failure (busy, or its folder away during a restore) is tried
        // again on the next look; removing the app forgets its schedule.
        // Counted before the job starts: a job that fails at once then
        // finds the retry time it sets in place, not overwritten.
        shared.db.set_backup_schedule(&id, Some(&every), at);
        match backup(shared, &id, true) {
            Ok(_) => {}
            Err(reason) => {
                shared.db.set_backup_schedule(&id, Some(&every), last);
                if at >= last.saturating_add(period + OVERDUE) {
                    note_failure(shared, &id, Some(reason));
                }
            }
        }
    }
}

/// Puts `file`, one of `id`'s backups, in place of its folder, and of its
/// folder under the data root when the backup has that, and starts the app
/// from it. What it replaces is kept aside until that works.
///
/// A backup that is only in the second place, in the folder `copy` there, is
/// fetched first. From there an app that is not installed comes back too.
pub fn restore(shared: &Arc<Shared>, id: &str, file: &str, copy: &str) -> Reply {
    let fresh = !copy.is_empty()
        && apps::valid_id(id)
        && std::fs::symlink_metadata(shared.config.stacks.join(id)).is_err();
    if !fresh {
        managed_file(shared, id)?;
    }
    if !is_archive_of(id, file) {
        return Err("That is not one of this app's backups.".into());
    }
    let archive = shared.config.backups.join(file);
    let data = data_archive(&archive);
    let fetch = if archive.is_file() {
        shared.copies.same(copy, file, &archive)?;
        None
    } else {
        Some(
            shared
                .copies
                .find(copy, file)
                .ok_or("That backup is no longer there.")?,
        )
    };
    let has_data = fetch.as_ref().map_or_else(|| data.is_file(), |c| c.data.is_some());
    let mut parts = vec![(shared.config.stacks.clone(), archive.clone())];
    if has_data {
        parts.push((shared.config.data_root.join("AppData"), data));
    }
    for (base, _) in &parts {
        let aside = aside_of(base, id);
        if std::fs::symlink_metadata(&aside).is_ok() {
            return Err(format!(
                "{} is left from an earlier restore. Move it away, then restore again.",
                aside.display()
            ));
        }
    }
    let (app_id, name, running) = match find(shared, id) {
        Ok(_) if fresh => {
            return Err(format!(
                "Containers called {id} are running that Hearth does not manage. Remove them, then restore."
            ))
        }
        Err(_) if fresh => (id.to_owned(), shared.app_name(id), Vec::new()),
        app => {
            let app = app?;
            let running = up(&app);
            (id.to_owned(), app.name, running)
        }
    };
    let mut notice = if fresh {
        format!("Bringing {name} back from {file}.")
    } else {
        format!("Restoring {name} from {file}. It is stopped while its folder is replaced, then started from the backup.")
    };
    if let (1, Some(kept)) = (parts.len(), data_folder(shared, id)) {
        notice.push_str(&format!(
            " This backup does not hold {}, so that folder stays as it is.",
            kept.display()
        ));
    }
    spawn_work(shared, id, move |shared| async move {
        if let Some(copy) = fetch {
            let title = format!("Fetching the backup of {name}");
            if !shared.jobs.run_future(title, false, copies::fetch(&shared, &copy)).await {
                shared.emit(Some(&name), format!("Restoring {name} failed; its backup could not be fetched"));
                return;
            }
        }
        let title = format!("Restoring {name}");
        let ok = shared
            .jobs
            .run_future(title, false, put_back(&shared, &app_id, &parts, &running))
            .await;
        shared.emit(
            Some(&name),
            if ok {
                format!("{name} was restored from {}", archive.display())
            } else {
                format!("Restoring {name} failed; its folder is as it was")
            },
        );
        broadcast(&shared, &app_id);
        if fresh {
            copies::broadcast(&shared).await;
        }
    })?;
    Ok(vec![ServerMsg::Notice { text: notice }])
}

fn aside_of(base: &Path, id: &str) -> PathBuf {
    base.join(format!("{id}.before-restore"))
}

/// Deletes the folder a restore replaced, as root where it must be. If
/// even that fails, the folder is renamed out of the way, so the next
/// restore is not refused, and the admin is told where it is.
async fn set_aside(shared: &Shared, docker: &Docker, id: &str, base: &Path) {
    let aside = aside_of(base, id);
    if let Err(e) = asroot::remove_all(docker, &aside).await {
        let kept = base.join(format!("{id}.before-restore-{}", stamp(now())));
        let place = match std::fs::rename(&aside, &kept) {
            Ok(()) => kept,
            Err(_) => aside,
        };
        shared.emit(
            Some(&shared.app_name(id)),
            format!(
                "The folder the restore replaced could not be deleted, so it is kept at {}. {e}",
                place.display()
            ),
        );
    }
}

/// Runs a command, failing with the end of what it printed to stderr.
pub(crate) async fn run(mut command: Command) -> Result<(), String> {
    let out = command
        .output()
        .await
        .map_err(|e| format!("Could not start: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let tail: Vec<&str> = err.trim().lines().rev().take(3).collect();
    Err(tail.into_iter().rev().collect::<Vec<_>>().join(" "))
}

/// The restore job: stop, swap each folder in `parts` (where it is, and the
/// archive that has it), start. Any failure puts every old folder back and
/// leaves the app as it was: running again if it was, stopped if it was not.
async fn put_back(
    shared: &Shared,
    id: &str,
    parts: &[(PathBuf, PathBuf)],
    running: &[String],
) -> Result<(), String> {
    let docker = shared.docker_for(id).clone();
    let fresh = std::fs::symlink_metadata(shared.config.stacks.join(id)).is_err();
    let journal = journal_path(shared);
    // Written before anything is stopped or moved, for a restart of hearthd.
    let open = Open::Replacing {
        stopped: running.to_vec(),
        bases: parts.iter().map(|(base, _)| base.clone()).collect(),
    };
    journal_update(&journal, id, Some(open))?;
    if let Err(e) = docker.stop(running).await {
        // It may have stopped some of them before it failed.
        return Err(match docker.start(running).await {
            Ok(()) => {
                journal_update(&journal, id, None)?;
                e
            }
            Err(started) => format!("{e} The app did not start again: {started}"),
        });
    }
    let mut swapped: Vec<&Path> = Vec::new();
    let mut failure = None;
    for (base, archive) in parts {
        match swap_in(&docker, base, id, archive).await {
            Ok(()) => swapped.push(base),
            Err(e) => {
                failure = Some(e);
                break;
            }
        }
    }
    let dir = shared.config.stacks.join(id);
    let tried = failure.is_none();
    if tried {
        failure = keep_editable(&docker, &dir).await.err();
    }
    if failure.is_none() {
        failure = match apps::compose_file(&dir) {
            Some(file) => run(shared.compose_up(id, &file))
                .await
                .err()
                .map(|e| format!("The restored app did not start: {e}")),
            None => Some("The backup has no compose file.".to_owned()),
        };
    }
    let Some(reason) = failure else {
        // From here the restore is done: a restart must not undo it.
        journal_update(&journal, id, Some(Open::Replaced))?;
        for base in swapped {
            set_aside(shared, &docker, id, base).await;
        }
        journal_update(&journal, id, None)?;
        return Ok(());
    };
    if tried {
        // What the failed `up` did start is stopped before the old folders
        // come back.
        if let Some(file) = apps::compose_file(&dir) {
            // An app that was not here leaves no containers behind.
            let undo = if fresh { "down" } else { "stop" };
            let _ = run(shared.compose(id, &file, &[undo])).await;
        }
    }
    let mut lost = Vec::new();
    for base in swapped {
        if let Err(e) = swap_out(&docker, base, id).await {
            lost.push(format!(
                "Its old folder could not be put back from {}: {e}",
                aside_of(base, id).display()
            ));
        }
    }
    if !lost.is_empty() {
        return Err(format!("{reason} {}", lost.join(" ")));
    }
    if tried && !running.is_empty() {
        // The failed `up` replaced the containers.
        if let Some(file) = apps::compose_file(&dir) {
            let _ = run(shared.compose_up(id, &file)).await;
        }
    } else {
        let _ = docker.start(running).await;
    }
    journal_update(&journal, id, None)?;
    Err(reason)
}

/// A backup from before a reinstall can have the user id `hearth` had then.
/// The app's files keep it, since a container may have the same id, but the
/// folder and the compose file must be Hearth's to edit.
async fn keep_editable(docker: &Docker, dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let own = asroot::own_ids().0;
    let Some(file) = apps::compose_file(dir) else {
        return Ok(());
    };
    let ours = |path: &Path| std::fs::symlink_metadata(path).is_ok_and(|m| m.uid() == own);
    if own == 0 || (ours(dir) && ours(&file)) {
        return Ok(());
    }
    asroot::own_file(docker, dir, &file).await
}

/// What a job stopped or moved, kept in a small file in the data folder
/// while it runs. hearthd stopping in the middle (a crash, an update) would
/// otherwise leave the app down, or its folder moved aside; at the next
/// start [`recover`] reads it. An older Hearth ignores the file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "job", rename_all = "snake_case")]
enum Open {
    /// A backup stopped these containers, which were running.
    Backup { stopped: Vec<String> },
    /// A restore stopped these, and replaces the folder `<base>/<id>` for
    /// each base, keeping the old one as `<id>.before-restore`.
    Replacing { stopped: Vec<String>, bases: Vec<PathBuf> },
    /// The restore worked; only the kept old folders are left to delete.
    Replaced,
}

const JOURNAL: &str = "job-journal.json";

/// Between looks at whether Docker answers yet, at start-up.
const RECOVER_WAIT: Duration = Duration::from_secs(5);

fn journal_path(shared: &Shared) -> PathBuf {
    shared.config.data.join(JOURNAL)
}

/// Jobs on different apps write the one file.
static JOURNAL_LOCK: Mutex<()> = Mutex::new(());

fn journal_read(path: &Path) -> Result<BTreeMap<String, Open>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text)
            .map_err(|e| format!("{} is not readable, so it was left alone: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(format!("Cannot read {}: {e}", path.display())),
    }
}

/// Sets what `id`'s job has open, or with `None` closes it. On disk before
/// it returns.
fn journal_update(path: &Path, id: &str, open: Option<Open>) -> Result<(), String> {
    use std::io::Write;
    let _guard = JOURNAL_LOCK.lock().unwrap();
    let mut all = journal_read(path)?;
    let changed = match open {
        Some(open) => all.insert(id.to_owned(), open.clone()) != Some(open),
        None => all.remove(id).is_some(),
    };
    if !changed {
        return Ok(());
    }
    let failed = |e: std::io::Error| format!("Cannot write {}: {e}", path.display());
    let mut temp = path.as_os_str().to_owned();
    temp.push(".new");
    let temp = PathBuf::from(temp);
    let text = serde_json::to_string(&all).expect("a map of text serialises");
    let mut file = std::fs::File::create(&temp).map_err(failed)?;
    file.write_all(text.as_bytes()).map_err(failed)?;
    file.sync_all().map_err(failed)?;
    std::fs::rename(&temp, path).map_err(failed)?;
    if let Some(dir) = path.parent() {
        std::fs::File::open(dir).and_then(|d| d.sync_all()).map_err(failed)?;
    }
    Ok(())
}

/// Puts back what a restore moved when hearthd stopped before it was done:
/// where `<id>` is missing the saved folder returns; where the restored one
/// is in place it is set aside under another name, never deleted. Safe to
/// run again, since it acts only on a saved folder that is there.
async fn recover_folders(docker: &Docker, bases: &[PathBuf], id: &str, at: u64) -> Result<Vec<String>, String> {
    let mut said = Vec::new();
    for base in bases {
        let (dir, aside) = (base.join(id), aside_of(base, id));
        if std::fs::symlink_metadata(&aside).is_err() {
            continue;
        }
        if std::fs::symlink_metadata(&dir).is_ok() {
            let kept = base.join(format!("{id}.interrupted-restore-{}", stamp(at)));
            asroot::rename(docker, &dir, &kept).await?;
            said.push(format!("the unfinished restore is kept at {}", kept.display()));
        }
        asroot::rename(docker, &aside, &dir).await?;
        said.push(format!("{} is back in place", dir.display()));
    }
    Ok(said)
}

/// At start-up: finishes what a job left when hearthd stopped in the middle
/// of it. It starts again only the containers the job had stopped, never one
/// the person had stopped, and each entry is dealt with once.
pub async fn recover(shared: &Arc<Shared>) {
    let path = journal_path(shared);
    match journal_read(&path) {
        Ok(open) if open.is_empty() => return,
        Ok(_) => {}
        Err(e) => {
            hearth_kit::log!("{e}");
            return;
        }
    }
    // After a power cut hearthd can be up before Docker. Nothing can be put
    // right until Docker answers, and which engine an app is on is known only
    // then. Scheduled backups wait too; they need Docker as well.
    let mut said = false;
    while let Err(e) = shared.refresh_apps().await {
        if !said {
            hearth_kit::log!("jobs that were cut short are put right once Docker answers: {e}");
            said = true;
        }
        tokio::time::sleep(RECOVER_WAIT).await;
    }
    let ids: Vec<String> = match journal_read(&path) {
        Ok(open) => open.into_keys().collect(),
        Err(e) => {
            hearth_kit::log!("{e}");
            return;
        }
    };
    for id in ids {
        // A job the person started meanwhile has its own record: leave both.
        let Ok(_claim) = shared.jobs.claim(&id) else {
            hearth_kit::log!("{id} is busy, so what was cut short is left to the job that runs");
            continue;
        };
        // Read again under the claim: such a job may have just finished.
        let Some(job) = journal_read(&path).ok().and_then(|mut open| open.remove(&id)) else {
            continue;
        };
        let name = find(shared, &id).map_or_else(|_| shared.app_name(&id), |a| a.name);
        let text = match recover_one(shared, &id, &job).await {
            Ok(said) => format!("hearthd was stopped while {name} was {}; {said}", doing(&job)),
            Err(e) => format!(
                "hearthd was stopped while {name} was {}, and putting it right failed: {e}",
                doing(&job)
            ),
        };
        hearth_kit::log!("{text}");
        shared.emit(Some(&name), text);
        if let Err(e) = journal_update(&path, &id, None) {
            hearth_kit::log!("{e}");
        }
        broadcast(shared, &id);
    }
}

fn doing(job: &Open) -> &'static str {
    match job {
        Open::Backup { .. } => "being backed up",
        Open::Replacing { .. } | Open::Replaced => "being restored",
    }
}

async fn recover_one(shared: &Arc<Shared>, id: &str, job: &Open) -> Result<String, String> {
    let docker = shared.docker_for(id).clone();
    match job {
        Open::Backup { stopped } => {
            docker.start(stopped).await?;
            Ok(format!("{} container(s) were started again", stopped.len()))
        }
        Open::Replaced => Ok("the restore had worked; the folder it replaced is kept for you to delete".into()),
        Open::Replacing { stopped, bases } => {
            let mut said = recover_folders(&docker, bases, id, now()).await?;
            if let Err(e) = docker.start(stopped).await {
                // A failed `up` had replaced them: start the app from its folder.
                let file = apps::compose_file(&shared.config.stacks.join(id));
                match file.filter(|_| !stopped.is_empty()) {
                    Some(file) => run(shared.compose_up(id, &file))
                        .await
                        .map_err(|up| format!("{e} {up}"))?,
                    None => return Err(e),
                }
            }
            said.push(format!("{} container(s) were started again", stopped.len()));
            Ok(said.join("; "))
        }
    }
}

/// Undoes [`swap_in`]: the restored folder goes, since the archive still has
/// it, and the old one, if there was one, comes back.
async fn swap_out(docker: &Docker, base: &Path, id: &str) -> Result<(), String> {
    let (dir, aside) = (base.join(id), aside_of(base, id));
    asroot::remove_all(docker, &dir).await?;
    if std::fs::symlink_metadata(&aside).is_err() {
        return Ok(());
    }
    asroot::rename(docker, &aside, &dir).await
}

/// Unpacks the archive in `base`, checks it holds only `<id>/`, and swaps it
/// in for the app's folder there, which is kept as `<id>.before-restore`.
///
/// An archive with files of other users is unpacked as root, so they keep
/// their owners and modes; one with only hearthd's own is unpacked plainly,
/// as before. Which one is decided from the archive, before anything moves.
async fn swap_in(docker: &Docker, base: &Path, id: &str, archive: &Path) -> Result<(), String> {
    let path = archive.to_str().ok_or("The backup's path is not text.")?;
    let listing = host::output("tar", &["--list", "--gzip", "--file", path]).await?;
    let inside =
        |entry: &str| entry.trim_end_matches('/') == id || entry.starts_with(&format!("{id}/"));
    if listing.lines().any(|entry| !inside(entry)) {
        return Err("The backup holds more than this app's folder, so it was not restored.".into());
    }
    let owners = host::output(
        "tar",
        &[
            "--list",
            "--verbose",
            "--numeric-owner",
            "--gzip",
            "--file",
            path,
        ],
    )
    .await?;
    let as_root = asroot::needs_root(&owners, asroot::own_ids());
    let unpacked = base.join(format!(".restore-{id}"));
    // Left by a restore that was cut short.
    asroot::remove_all(docker, &unpacked).await?;
    match std::fs::create_dir_all(&unpacked) {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            asroot::make_folder(docker, &unpacked, asroot::own_ids()).await?;
        }
        made => made.map_err(|e| format!("Cannot make {}: {e}", unpacked.display()))?,
    }
    let into = unpacked
        .to_str()
        .ok_or("The app's folder has a path that is not text.")?;
    let unpack = if as_root {
        asroot::extract(docker, archive, &unpacked).await
    } else {
        host::output(
            "tar",
            &["--extract", "--gzip", "--file", path, "--directory", into],
        )
        .await
        .map(drop)
    };
    let (dir, aside) = (base.join(id), aside_of(base, id));
    let had = std::fs::symlink_metadata(&dir).is_ok();
    let swapped = match unpack {
        // The one entry named `<id>` must be a real folder, not a link.
        Ok(()) if !std::fs::symlink_metadata(unpacked.join(id)).is_ok_and(|m| m.is_dir()) => {
            Err("The backup's folder is not a folder, so it was not restored.".to_owned())
        }
        Ok(()) => swap(docker, &unpacked.join(id), &dir, had.then_some(&aside)).await,
        Err(e) => Err(e),
    };
    let _ = asroot::remove_all(docker, &unpacked).await;
    swapped
}

/// Moves `dir` to `aside`, when it is there, and `from` to `dir`.
async fn swap(docker: &Docker, from: &Path, dir: &Path, aside: Option<&PathBuf>) -> Result<(), String> {
    if let Some(aside) = aside {
        asroot::rename(docker, dir, aside)
            .await
            .map_err(|e| format!("The app's folder could not be moved aside. {e}"))?;
    }
    let Err(e) = asroot::rename(docker, from, dir).await else {
        return Ok(());
    };
    let mut said = format!("Cannot put the restored folder in place. {e}");
    if let Some(aside) = aside {
        if let Err(e) = asroot::rename(docker, aside, dir).await {
            said.push_str(&format!(" The app's own folder is at {}. {e}", aside.display()));
        }
    }
    Err(said)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_backup_leaves_out_is_named() {
        let held = [PathBuf::from("/stacks/app"), PathBuf::from("/DATA/AppData/app")];
        let left = |sources: &[&str]| left_out(sources.iter().map(|s| s.to_string()), &held);
        assert_eq!(
            left(&[
                "/stacks/app/data",
                "/DATA/AppData/app/config",
                "/var/run/docker.sock",
                "/etc/localtime"
            ]),
            ""
        );
        assert_eq!(
            left(&["db", "/DATA/Media", "/DATA/AppData/app-two", "db", &"0a".repeat(32)]),
            "/DATA/AppData/app-two, /DATA/Media, the volume db, an unnamed volume"
        );
    }

    #[test]
    fn timestamps_for_file_names() {
        assert_eq!(stamp(0), "19700101-000000");
        assert_eq!(stamp(951_782_400), "20000229-000000");
        assert_eq!(stamp(1_794_701_412), "20261115-001012");
        for time in [0, 951_782_399, 951_782_400, 1_794_701_412, 1_835_395_199] {
            assert_eq!(unstamp(&stamp(time)), Some(time));
        }
        assert_eq!(named("my-app-19700102-000001.tar.gz"), Some(("my-app", 86_401)));
        for bad in ["19700102-000001.tar.gz", "-19700102-000001.tar.gz", "a-19700102-000001.data.tar.gz", "é.tar.gz"] {
            assert_eq!(named(bad), None, "{bad}");
        }
    }

    #[test]
    fn archive_names_belong_to_one_app() {
        assert!(is_archive_of("app", "app-20260101-000000.tar.gz"));
        for other in [
            "app-two-20260101-000000.tar.gz",
            "app-20260101-000000.tar",
            "app-2026010-0000000.tar.gz",
            "../app-20260101-000000.tar.gz",
            "app-20260101-000000.tar.gz/..",
            "app-2026/101-000000.tar.gz",
            "other-20260101-000000.tar.gz",
        ] {
            assert!(!is_archive_of("app", other), "{other}");
        }
    }

    #[test]
    fn old_backups_are_pruned_per_app() {
        let dir = std::env::temp_dir().join(format!("hearth-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 1..=9 {
            std::fs::write(dir.join(format!("app-2026010{i}-000000.tar.gz")), "").unwrap();
        }
        // Another app whose name starts the same is not this app's.
        std::fs::write(dir.join("app-two-20200101-000000.tar.gz"), "").unwrap();
        prune(&dir, "app");
        let kept: Vec<String> = archives(&dir, "app").into_iter().map(|b| b.file).collect();
        assert_eq!(kept.len(), KEEP);
        assert_eq!(kept[0], "app-20260109-000000.tar.gz");
        assert_eq!(kept[KEEP - 1], "app-20260103-000000.tar.gz");
        assert!(dir.join("app-two-20200101-000000.tar.gz").exists());

        // A data archive lives as long as its archive, and counts in its size.
        for (file, text) in [
            ("app-20260109-000000.data.tar.gz", "12345"),
            ("app-20250101-000000.data.tar.gz", ""),
            ("app-20260110-000000.data.tar.gz.partial", ""),
            ("app-20260110-000000.tar.gz.partial", ""),
            ("app-two-20260110-000000.tar.gz.partial", ""),
        ] {
            std::fs::write(dir.join(file), text).unwrap();
        }
        prune(&dir, "app");
        assert_eq!(archives(&dir, "app").len(), KEEP);
        assert_eq!(archives(&dir, "app")[0].size, 5);
        assert!(!dir.join("app-20250101-000000.data.tar.gz").exists());
        assert!(!dir.join("app-20260110-000000.data.tar.gz.partial").exists());
        assert!(!dir.join("app-20260110-000000.tar.gz.partial").exists());
        assert!(dir.join("app-two-20260110-000000.tar.gz.partial").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hearth-backups-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_failed_scheduled_backup_is_tried_again_in_an_hour() {
        let day = 86_400;
        let at = 10 * day;
        // Due again one hour from now, whatever the period.
        for period in [day, 7 * day] {
            assert_eq!(retry_stamp(period, at) + period, at + RETRY);
        }
        assert!(RETRY < 86_400);
        // Never before the epoch.
        assert_eq!(retry_stamp(7 * day, 5), 0);
    }

    #[test]
    fn the_journal_survives_and_closes() {
        let dir = scratch("journal");
        let path = dir.join(JOURNAL);
        let open = Open::Backup { stopped: vec!["abc".into()] };
        journal_update(&path, "app", Some(open.clone())).unwrap();
        journal_update(&path, "other", Some(Open::Replaced)).unwrap();
        let all = journal_read(&path).unwrap();
        assert_eq!(all["app"], open);
        assert_eq!(all["other"], Open::Replaced);
        journal_update(&path, "app", None).unwrap();
        journal_update(&path, "app", None).unwrap();
        assert_eq!(journal_read(&path).unwrap().len(), 1);
        // A file that cannot be read is not written over.
        std::fs::write(&path, "{").unwrap();
        assert!(journal_update(&path, "app", Some(Open::Replaced)).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_interrupted_restore_puts_the_saved_folder_back() {
        let dir = scratch("recover");
        let docker = Docker::new(PathBuf::from("/nonexistent-docker"), Vec::new());
        let (stacks, data) = (dir.join("stacks"), dir.join("AppData"));
        for base in [&stacks, &data] {
            std::fs::create_dir_all(base).unwrap();
        }
        // Stacks: stopped between the two renames, so `app` is missing.
        let kept = aside_of(&stacks, "app");
        std::fs::create_dir_all(&kept).unwrap();
        std::fs::write(kept.join("compose.yaml"), "old").unwrap();
        // Data: stopped after both, so the restored folder is there.
        std::fs::create_dir_all(data.join("app")).unwrap();
        std::fs::write(data.join("app/f"), "restored").unwrap();
        std::fs::create_dir_all(aside_of(&data, "app")).unwrap();
        std::fs::write(aside_of(&data, "app").join("f"), "old").unwrap();
        let bases = [stacks.clone(), data.clone()];
        let said = recover_folders(&docker, &bases, "app", 0).await.unwrap();
        assert_eq!(said.len(), 3, "{said:?}");
        assert_eq!(std::fs::read_to_string(stacks.join("app/compose.yaml")).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(data.join("app/f")).unwrap(), "old");
        // Nothing was deleted: the restored folder is kept under another name.
        let unfinished = data.join("app.interrupted-restore-19700101-000000");
        assert_eq!(std::fs::read_to_string(unfinished.join("f")).unwrap(), "restored");
        assert!(!aside_of(&stacks, "app").exists() && !aside_of(&data, "app").exists());
        // Again: nothing left to do, nothing changes.
        assert!(recover_folders(&docker, &bases, "app", 0).await.unwrap().is_empty());
        assert_eq!(std::fs::read_to_string(data.join("app/f")).unwrap(), "old");
        let _ = std::fs::remove_dir_all(dir);
    }
}
