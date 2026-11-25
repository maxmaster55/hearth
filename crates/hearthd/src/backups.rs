//! Backups of a managed app's folder (decision 20): taken by hand or on a
//! schedule, the newest few kept, and one put back with Restore.
//!
//! An archive is `<backups>/<id>-<YYYYMMDD-HHMMSS>.tar.gz` holding the
//! folder `<id>/` from the stacks folder, written while the app is stopped
//! so its files are consistent.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use hearth_kit::host;
use hearth_proto::{BackupEvery, BackupFile, ServerMsg};
use tokio::process::Command;

use crate::db::Store;
use crate::docker::Docker;
use crate::ops::{container_ids, find, managed_file, spawn_work};
use crate::{apps, asroot, now, Shared};

type Reply = Result<Vec<ServerMsg>, String>;

/// Backups kept per app; older ones are deleted.
const KEEP: usize = 7;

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

/// `id`'s archives in `dir`, newest first.
fn archives(dir: &Path, id: &str) -> Vec<BackupFile> {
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
                size: meta.len(),
                file,
            })
        })
        .collect();
    // The stamp in the name sorts by time.
    files.sort_by(|a, b| b.file.cmp(&a.file));
    files
}

fn prune(dir: &Path, id: &str) {
    for old in archives(dir, id).iter().skip(KEEP) {
        let _ = std::fs::remove_file(dir.join(&old.file));
    }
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
        files: archives(&shared.config.backups, id),
    }
}

/// Tells every open page what `id`'s backups are now.
fn broadcast(shared: &Shared, id: &str) {
    let _ = shared.wire.send(state(shared, id));
}

pub fn page(shared: &Shared, id: &str) -> Reply {
    managed_file(shared, id)?;
    Ok(vec![state(shared, id)])
}

pub fn set_schedule(shared: &Shared, id: &str, every: BackupEvery) -> Reply {
    managed_file(shared, id)?;
    let name = find(shared, id).map_or_else(|_| apps::display_name(id), |a| a.name);
    if every == every_for(shared, id) {
        // Chosen again, say from another tab: the wait is not started over.
        return Ok(vec![state(shared, id)]);
    }
    // The first one comes a period from now, not at once: switching it on
    // does not stop the app straight away.
    let stored = (every != BackupEvery::Off).then(|| every.name());
    shared.db.set_backup_schedule(id, stored, now());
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
pub fn forget(shared: &Shared, id: &str) {
    shared.db.set_backup_schedule(id, None, 0);
}

/// Archives a managed app's folder (compose file and data) while it is
/// stopped. Returns what to tell the person who asked.
pub fn backup(shared: &Arc<Shared>, id: &str) -> Result<String, String> {
    managed_file(shared, id)?;
    let app = find(shared, id)?;
    let archive = shared
        .config
        .backups
        .join(format!("{id}-{}.tar.gz", stamp(now())));
    let running = container_ids(&app)
        .into_iter()
        .filter(|_| app.running())
        .collect::<Vec<_>>();
    let (name, app_id) = (app.name.clone(), id.to_owned());
    let docker = shared.docker_for(id).clone();
    spawn_work(shared, id, move |shared| async move {
        let title = format!("Backing up {name}");
        let ok = shared
            .jobs
            .run_future(title, take(&shared, &docker, &app_id, &archive, &running))
            .await;
        // Start it again whether or not the archive was written.
        tokio::spawn(async move { docker.start(&running).await });
        if ok {
            prune(&shared.config.backups, &app_id);
            shared.emit(
                Some(&name),
                format!("{name} backed up to {}", archive.display()),
            );
        } else {
            let _ = std::fs::remove_file(&archive);
            shared.emit(Some(&name), format!("Backing up {name} failed"));
        }
        broadcast(&shared, &app_id);
    })?;
    Ok(format!(
        "Backing up {}. It is stopped while its files are copied.",
        app.name
    ))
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
    let mut tar = Command::new("tar");
    tar.arg("--create").arg("--gzip").arg("--file").arg(archive);
    tar.arg("--directory").arg(&shared.config.stacks).arg(id);
    if run(tar).await.is_err() {
        let _ = std::fs::remove_file(archive);
        asroot::archive(docker, &shared.config.stacks, id, archive).await?;
    }
    Ok(())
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
        if backup(shared, &id).is_ok() {
            shared.db.set_backup_schedule(&id, Some(&every), at);
        }
    }
}

/// Puts `file`, one of `id`'s backups, in place of its folder, and starts
/// the app from it. The folder it replaces is kept aside until that works.
pub fn restore(shared: &Arc<Shared>, id: &str, file: &str) -> Reply {
    managed_file(shared, id)?;
    if !is_archive_of(id, file) {
        return Err("That is not one of this app's backups.".into());
    }
    let archive = shared.config.backups.join(file);
    if !archive.is_file() {
        return Err("That backup is no longer there.".into());
    }
    let aside = aside_of(shared, id);
    if aside.exists() {
        return Err(format!(
            "{} is left from an earlier restore. Move it away, then restore again.",
            aside.display()
        ));
    }
    let app = find(shared, id)?;
    let running = if app.running() {
        container_ids(&app)
    } else {
        Vec::new()
    };
    let (app_id, name) = (id.to_owned(), app.name);
    let notice =
        format!("Restoring {name} from {file}. It is stopped while its folder is replaced, then started from the backup.");
    spawn_work(shared, id, move |shared| async move {
        let title = format!("Restoring {name}");
        let ok = shared
            .jobs
            .run_future(title, put_back(&shared, &app_id, &archive, &running))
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
    })?;
    Ok(vec![ServerMsg::Notice { text: notice }])
}

fn aside_of(shared: &Shared, id: &str) -> PathBuf {
    shared.config.stacks.join(format!("{id}.before-restore"))
}

/// Deletes the folder a restore replaced, as root where it must be. If
/// even that fails, the folder is renamed out of the way, so the next
/// restore is not refused, and the admin is told where it is.
async fn set_aside(shared: &Shared, docker: &Docker, id: &str, aside: &Path) {
    if let Err(e) = asroot::remove_all(docker, aside).await {
        let kept = shared
            .config
            .stacks
            .join(format!("{id}.before-restore-{}", stamp(now())));
        let place = match std::fs::rename(aside, &kept) {
            Ok(()) => kept,
            Err(_) => aside.to_owned(),
        };
        shared.emit(
            Some(&apps::display_name(id)),
            format!(
                "The folder the restore replaced could not be deleted, so it is kept at {}. {e}",
                place.display()
            ),
        );
    }
}

/// Runs a command, failing with the end of what it printed to stderr.
async fn run(mut command: Command) -> Result<(), String> {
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

/// The restore job: stop, swap the folder, start. Any failure leaves the
/// old folder in place and the app as it was: running again if it was, and
/// stopped if it was not.
async fn put_back(
    shared: &Shared,
    id: &str,
    archive: &Path,
    running: &[String],
) -> Result<(), String> {
    let docker = shared.docker_for(id).clone();
    docker.stop(running).await?;
    let swapped = swap_in(shared, &docker, id, archive).await;
    let dir = shared.config.stacks.join(id);
    let started = match &swapped {
        Ok(()) => match apps::compose_file(&dir) {
            Some(file) => run(shared.compose_up(id, &file))
                .await
                .map_err(|e| format!("The restored app did not start: {e}")),
            None => Err("The backup has no compose file.".to_owned()),
        },
        Err(e) => Err(e.clone()),
    };
    let aside = aside_of(shared, id);
    let Err(reason) = started else {
        set_aside(shared, &docker, id, &aside).await;
        return Ok(());
    };
    if swapped.is_ok() {
        // What the failed `up` did start is stopped before the old folder
        // comes back.
        if let Some(file) = apps::compose_file(&dir) {
            let _ = run(shared.compose(id, &file, &["stop"])).await;
        }
        // The restored folder goes; the archive still has it. The old one
        // comes back within the same parent, which `hearth` may always do.
        let back = match asroot::remove_all(&docker, &dir).await {
            Ok(()) => std::fs::rename(&aside, &dir).map_err(|e| format!("{e}.")),
            Err(e) => Err(e),
        };
        back.map_err(|e| {
            format!(
                "{reason} Its old folder could not be put back from {}: {e}",
                aside.display()
            )
        })?;
        if !running.is_empty() {
            if let Some(file) = apps::compose_file(&dir) {
                let _ = run(shared.compose_up(id, &file)).await;
            }
        }
    } else {
        let _ = docker.start(running).await;
    }
    Err(reason)
}

/// Unpacks the archive beside the stacks, checks it holds only `<id>/`, and
/// swaps it in for the app's folder, which is kept as `<id>.before-restore`.
///
/// An archive with files of other users is unpacked as root, so they keep
/// their owners and modes; one with only hearthd's own is unpacked plainly,
/// as before. Which one is decided from the archive, before anything moves.
async fn swap_in(shared: &Shared, docker: &Docker, id: &str, archive: &Path) -> Result<(), String> {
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
    let unpacked = shared.config.stacks.join(format!(".restore-{id}"));
    // Left by a restore that was cut short.
    asroot::remove_all(docker, &unpacked).await?;
    std::fs::create_dir(&unpacked)
        .map_err(|e| format!("Cannot make {}: {e}", unpacked.display()))?;
    let into = unpacked
        .to_str()
        .ok_or("The stacks folder's path is not text.")?;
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
    let (dir, aside) = (shared.config.stacks.join(id), aside_of(shared, id));
    let swapped = match unpack {
        // The one entry named `<id>` must be a real folder, not a link.
        Ok(()) if !std::fs::symlink_metadata(unpacked.join(id)).is_ok_and(|m| m.is_dir()) => {
            Err("The backup's folder is not a folder, so it was not restored.".to_owned())
        }
        Ok(()) => match std::fs::rename(&dir, &aside) {
            Err(e) => Err(format!("Cannot move the app's folder aside: {e}")),
            Ok(()) => asroot::rename(docker, &unpacked.join(id), &dir)
                .await
                .map_err(|e| {
                    let _ = std::fs::rename(&aside, &dir);
                    format!("Cannot put the restored folder in place. {e}")
                }),
        },
        Err(e) => Err(e),
    };
    let _ = asroot::remove_all(docker, &unpacked).await;
    swapped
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
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
