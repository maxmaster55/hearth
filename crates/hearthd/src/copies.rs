//! A second copy of backups, somewhere a dead disk does not take it along:
//! another disk or a network share that is mounted, or a cloud drive.
//!
//! In that place, `hearth-backups/<server>/` has this server's archives
//! under the names they have in the backups folder. `<server>` is the host
//! name and six random digits, so two servers never prune each other's, and
//! a reinstalled one finds the folder its old self left.
//!
//! [`sync`] is the one thing that copies: the newest backup of each app that
//! is not there yet, after a backup, when a place is chosen, and every hour
//! for what failed. A folder is only written to while its mount is there:
//! unmounted, it is a plain folder on the disk the copy is meant to survive.
//! A cloud drive is reached with `rclone` itself, not through its mount,
//! which says a file is written before it is uploaded.

use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use hearth_kit::{auth, host};
use hearth_proto::{BackupCopies, BackupFile, CopyPlace, LostApp, ServerMsg};
use tokio::process::Command;

use crate::db::{Db, Store};
use crate::{apps, asroot, backups, cloud, Shared};

type Reply = Result<Vec<ServerMsg>, String>;

/// The folder Hearth makes in the place.
const DIR: &str = "hearth-backups";
/// The settings: the chosen place, this server's folder, the last failure.
const PLACE_KEY: &str = "backup_copies";
const FOLDER_KEY: &str = "backup_copies_folder";
const PROBLEM_KEY: &str = "backup_copies_problem";

/// An archive in the place, with its data archive when it has one.
#[derive(Clone, Debug, PartialEq)]
pub struct Copy {
    /// The server's folder it is in.
    pub folder: String,
    pub file: String,
    pub size: u64,
    pub data: Option<u64>,
}

pub struct State {
    /// This server's folder name.
    folder: String,
    /// What the place held when it was last read.
    list: RwLock<Vec<Copy>>,
    problem: RwLock<String>,
    /// Held while the place is read or written.
    busy: tokio::sync::Mutex<()>,
}

impl State {
    pub fn load(db: &Db) -> State {
        let folder = db.get(FOLDER_KEY).unwrap_or_else(|| {
            let host = sysinfo::System::host_name().unwrap_or_default();
            let name = format!("{}-{}", plain(&host), &auth::new_token()[..6]);
            db.set(FOLDER_KEY, &name);
            name
        });
        State {
            folder,
            list: RwLock::default(),
            problem: RwLock::new(db.get(PROBLEM_KEY).unwrap_or_default()),
            busy: tokio::sync::Mutex::default(),
        }
    }

    pub fn problem(&self) -> String {
        self.problem.read().unwrap().clone()
    }

    pub fn find(&self, folder: &str, file: &str) -> Option<Copy> {
        let list = self.list.read().unwrap();
        list.iter()
            .find(|c| c.folder == folder && c.file == file)
            .cloned()
    }

    /// Refuses when `file` was asked for from another server's folder and
    /// the archive here, of the same name, is a different one.
    pub fn same(&self, folder: &str, file: &str, archive: &Path) -> Result<(), String> {
        let size = |path: &Path| std::fs::metadata(path).ok().map(|m| m.len());
        match self.find(folder, file) {
            Some(copy)
                if folder != self.folder
                    && (Some(copy.size) != size(archive)
                        || copy.data != size(&backups::data_archive(archive))) =>
            {
                Err(format!(
                    "{} is a different backup with the same name. Move it away, then restore again.",
                    archive.display()
                ))
            }
            _ => Ok(()),
        }
    }

    /// `id`'s backups `here` and in the place as one list, newest first.
    pub fn merge(&self, id: &str, here: Vec<BackupFile>) -> Vec<BackupFile> {
        merge(id, here, &self.list.read().unwrap(), &self.folder)
    }
}

fn merge(id: &str, mut files: Vec<BackupFile>, copies: &[Copy], own: &str) -> Vec<BackupFile> {
    for copy in copies {
        let Some((_, time)) = backups::named(&copy.file).filter(|(app, _)| *app == id) else {
            continue;
        };
        let twin = files.iter_mut().find(|f| f.here && f.file == copy.file);
        match twin {
            Some(file) if copy.folder == own => file.copy = copy.folder.clone(),
            _ => files.push(BackupFile {
                file: copy.file.clone(),
                time,
                size: copy.size + copy.data.unwrap_or(0),
                here: false,
                copy: copy.folder.clone(),
            }),
        }
    }
    files.sort_by(|a, b| b.file.cmp(&a.file).then_with(|| a.copy.cmp(&b.copy)));
    files
}

/// A host name as part of a folder name.
fn plain(host: &str) -> String {
    let name: String = host
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(40)
        .collect();
    match name.trim_matches('-') {
        "" => "server".into(),
        name => name.to_owned(),
    }
}

/// Whether a folder in the place can be a server's. The place may be
/// written by others, so its names are checked before they are used.
fn folder_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// The archives among `(folder, file, size)`, whole ones only.
fn collect(found: Vec<(String, String, u64)>) -> Vec<Copy> {
    let size_of = |folder: &str, file: &str| {
        found
            .iter()
            .find(|(d, f, _)| d == folder && f == file)
            .map(|(.., size)| *size)
    };
    found
        .iter()
        .filter(|(folder, file, _)| folder_ok(folder) && backups::named(file).is_some())
        .map(|(folder, file, size)| Copy {
            folder: folder.clone(),
            file: file.clone(),
            size: *size,
            data: size_of(folder, &data_name(file)),
        })
        .collect()
}

fn data_name(file: &str) -> String {
    backups::data_archive(Path::new(file)).display().to_string()
}

/// Somewhere copies go.
#[derive(Clone, Debug, PartialEq)]
enum Place {
    /// A mount point.
    Folder(PathBuf),
    /// A cloud drive's name.
    Cloud(String),
}

impl Place {
    fn from_key(key: &str) -> Option<Place> {
        match key.split_once(':')? {
            ("folder", path) if path.starts_with('/') => Some(Place::Folder(path.into())),
            ("cloud", name) if !name.is_empty() => Some(Place::Cloud(name.into())),
            _ => None,
        }
    }

    fn name(&self) -> String {
        match self {
            Place::Folder(path) => path.display().to_string(),
            Place::Cloud(name) => name.clone(),
        }
    }

    /// Everything Hearth servers have put there.
    async fn list(&self, shared: &Arc<Shared>) -> Result<Vec<Copy>, String> {
        match self {
            Place::Folder(mount) => {
                let (m, s) = (mount.clone(), shared.clone());
                let look = move || {
                    check_mount(&s, &m)?;
                    let local = std::fs::metadata(&m).is_ok_and(|m| disk_of(m.dev()).is_some());
                    read(&m.join(DIR)).map(|(found, locked)| (found, locked, local))
                };
                let (found, locked, local) = blocking(look.clone()).await?;
                // A reinstalled Hearth can have another user id than the one
                // that wrote these. A disk is in this machine alone; on a
                // share the folder may be another server's that is alive.
                if !local || locked.is_empty() {
                    return Ok(collect(found));
                }
                for folder in locked {
                    asroot::take_over(shared.docker(), &folder).await?;
                }
                blocking(look).await.map(|(found, ..)| collect(found))
            }
            Place::Cloud(name) => {
                let at = format!("{name}:{DIR}");
                let args = ["lsjson", "--recursive", "--files-only", "--max-depth", "2", &at];
                match rclone(shared, name, &args).await {
                    Ok(json) => listed(&json).map(collect),
                    // rclone's "directory not found": nothing was copied yet.
                    Err((Some(3), _)) => Ok(Vec::new()),
                    Err((_, reason)) => Err(reason),
                }
            }
        }
    }

    /// Copies one file into this server's folder.
    async fn put(&self, shared: &Arc<Shared>, from: &Path, file: &str) -> Result<(), String> {
        let own = &shared.copies.folder;
        match self {
            Place::Folder(mount) => {
                let dir = mount.join(DIR).join(own);
                let (m, s) = (mount.clone(), shared.clone());
                blocking(move || check_mount(&s, &m)).await?;
                match std::fs::create_dir_all(&dir) {
                    // A disk's top folder is root's.
                    Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                        asroot::make_folder(shared.docker(), &dir, asroot::own_ids()).await?;
                    }
                    made => made.map_err(|e| format!("Cannot make {}: {e}.", dir.display()))?,
                }
                // An app's files hold its passwords. A FAT disk or a share
                // may have no modes to set.
                let _ = std::fs::set_permissions(
                    &dir,
                    std::os::unix::fs::PermissionsExt::from_mode(0o700),
                );
                let (from, to) = (from.to_owned(), dir.join(file));
                blocking(move || copy_file(&from, &to)).await
            }
            Place::Cloud(name) => {
                let from = from.to_str().ok_or("The backup's path is not text.")?;
                let to = format!("{name}:{DIR}/{own}/{file}");
                done(rclone(shared, name, &["copyto", from, &to]).await)
            }
        }
    }

    async fn get(&self, shared: &Arc<Shared>, folder: &str, file: &str, to: &Path) -> Result<(), String> {
        match self {
            Place::Folder(mount) => {
                let from = mount.join(DIR).join(folder).join(file);
                let (mount, to, shared) = (mount.clone(), to.to_owned(), shared.clone());
                blocking(move || {
                    check_mount(&shared, &mount)?;
                    copy_file(&from, &to)
                })
                .await
            }
            Place::Cloud(name) => {
                let partial = partial(to);
                let into = partial.to_str().ok_or("The backup's path is not text.")?;
                let from = format!("{name}:{DIR}/{folder}/{file}");
                let got = done(rclone(shared, name, &["copyto", &from, into]).await).and_then(|()| {
                    std::fs::set_permissions(
                        &partial,
                        std::os::unix::fs::PermissionsExt::from_mode(0o600),
                    )
                    .and_then(|()| std::fs::rename(&partial, to))
                    .map_err(|e| format!("Cannot write {}: {e}.", to.display()))
                });
                if got.is_err() {
                    let _ = std::fs::remove_file(&partial);
                }
                got
            }
        }
    }

    /// Deletes one file from this server's folder.
    async fn delete(&self, shared: &Arc<Shared>, file: &str) -> Result<(), String> {
        let own = &shared.copies.folder;
        match self {
            Place::Folder(mount) => {
                let path = mount.join(DIR).join(own).join(file);
                blocking(move || {
                    std::fs::remove_file(&path)
                        .map_err(|e| format!("Cannot delete {}: {e}.", path.display()))
                })
                .await
            }
            Place::Cloud(name) => {
                let at = format!("{name}:{DIR}/{own}/{file}");
                done(rclone(shared, name, &["deletefile", &at]).await)
            }
        }
    }
}

fn done(ran: Result<String, (Option<i32>, String)>) -> Result<(), String> {
    ran.map(drop).map_err(|(_, reason)| reason)
}

/// File work off the async threads: a disk can be slow, a share gone.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(work)
        .await
        .unwrap_or_else(|e| Err(format!("Stopped: {e}.")))
}

/// Runs rclone with a drive's own config. The error has its exit status.
async fn rclone(
    shared: &Shared,
    name: &str,
    args: &[&str],
) -> Result<String, (Option<i32>, String)> {
    if cloud::folder(shared, name).is_none() {
        return Err((None, format!("There is no cloud drive called {name} any more.")));
    }
    let program = host::find("rclone").ok_or((None, "rclone is not installed.".to_owned()))?;
    let out = Command::new(program)
        .arg("--config")
        .arg(cloud::rclone_conf::path(shared, name))
        .args(args)
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| (None, format!("rclone could not start: {e}.")))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let last = err.trim().lines().last().unwrap_or("it did not say why");
    Err((out.status.code(), format!("rclone could not reach {name}: {last}")))
}

/// `rclone lsjson` of the place as `(folder, file, size)`.
fn listed(json: &str) -> Result<Vec<(String, String, u64)>, String> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct Entry {
        path: String,
        size: i64,
    }
    let entries: Vec<Entry> =
        serde_json::from_str(json).map_err(|e| format!("rclone's list does not read: {e}."))?;
    Ok(entries
        .into_iter()
        .filter_map(|e| {
            let (folder, file) = e.path.split_once('/')?;
            Some((folder.into(), file.into(), u64::try_from(e.size).ok()?))
        })
        .collect())
}

/// The files one folder down from `dir` as `(folder, file, size)`, and the
/// folders that may not be read; nothing when `dir` is not there yet. Links
/// are not followed.
#[allow(clippy::type_complexity)]
fn read(dir: &Path) -> Result<(Vec<(String, String, u64)>, Vec<PathBuf>), String> {
    let failed = |e: std::io::Error| format!("Cannot read {}: {e}.", dir.display());
    let folders = match std::fs::read_dir(dir) {
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Default::default()),
        folders => folders.map_err(failed)?,
    };
    let (mut found, mut locked) = (Vec::new(), Vec::new());
    for folder in folders {
        let folder = folder.map_err(failed)?;
        let Ok(name) = folder.file_name().into_string() else {
            continue;
        };
        if !folder.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let entries = match std::fs::read_dir(folder.path()) {
            Err(e) if e.kind() == ErrorKind::PermissionDenied && folder_ok(&name) => {
                locked.push(folder.path());
                continue;
            }
            entries => entries.into_iter().flatten().flatten(),
        };
        for entry in entries {
            let meta = entry.metadata().ok().filter(|m| m.is_file());
            if let (Ok(file), Some(meta)) = (entry.file_name().into_string(), meta) {
                found.push((name.clone(), file, meta.len()));
            }
        }
    }
    Ok((found, locked))
}

fn partial(path: &Path) -> PathBuf {
    let mut partial = path.as_os_str().to_owned();
    partial.push(".partial");
    partial.into()
}

/// Copies a file, which gets its name only once it is whole and on the disk.
fn copy_file(from: &Path, to: &Path) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    let partial = partial(to);
    let copied = (|| {
        let mut source = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(from)?;
        let want = source.metadata()?.len();
        let _ = std::fs::remove_file(&partial);
        let mut target = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&partial)?;
        let had = std::io::copy(&mut source, &mut target)?;
        target.sync_all()?;
        if had != want || target.metadata()?.len() != want {
            return Err(std::io::Error::other("the copy is not whole"));
        }
        std::fs::rename(&partial, to)
    })();
    copied.map_err(|e| {
        let _ = std::fs::remove_file(&partial);
        format!("Cannot copy {} to {}: {e}.", from.display(), to.display())
    })
}

/// `HEARTH_COPY_MOUNT` names one more mount point to offer, for tests.
fn extra_mount() -> Option<PathBuf> {
    std::env::var_os("HEARTH_COPY_MOUNT").map(PathBuf::from)
}

/// The disk a block device is on, as sysfs has it: a partition's parent.
/// `None` for a share, a pool or anything else without one.
fn disk_of(dev: u64) -> Option<PathBuf> {
    let (major, minor) = (libc::major(dev), libc::minor(dev));
    let at = std::fs::canonicalize(format!("/sys/dev/block/{major}:{minor}")).ok()?;
    if at.join("partition").exists() {
        return at.parent().map(Path::to_owned);
    }
    Some(at)
}

/// Whether `mount` is on another disk than the backups, as far as the
/// machine can tell.
fn elsewhere(backups: &Path, mount: &Path) -> bool {
    let dev = |path: &Path| std::fs::metadata(path).ok().filter(|m| m.is_dir()).map(|m| m.dev());
    let (Some(here), Some(there)) = (dev(backups), dev(mount)) else {
        return false;
    };
    here != there && !matches!((disk_of(here), disk_of(there)), (Some(a), Some(b)) if a == b)
}

fn check_mount(shared: &Shared, mount: &Path) -> Result<(), String> {
    if !cloud::mount_targets().iter().any(|t| Path::new(t) == mount) {
        return Err(format!("{} is not mounted.", mount.display()));
    }
    if !elsewhere(&shared.config.backups, mount) {
        return Err(format!(
            "{} is on the same disk as the backups themselves, or cannot be read.",
            mount.display()
        ));
    }
    Ok(())
}

/// Whether a mount is read-only, such as a CD or a squashfs image.
fn read_only(mount: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(mount.as_os_str().as_bytes()) else {
        return true;
    };
    // SAFETY: `path` is a C string and `stat` is written before it is read.
    unsafe {
        let mut stat = std::mem::MaybeUninit::<libc::statvfs>::uninit();
        libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) != 0
            || stat.assume_init().f_flag & libc::ST_RDONLY != 0
    }
}

/// The disks and shares copies can go to.
fn mounts(shared: &Shared) -> Vec<PathBuf> {
    let offered = |path: &Path| {
        let cloud = path.starts_with(cloud::base())
            || path.starts_with(hearth_kit::places::CLOUD_BASE);
        let usual = ["/mnt", "/media", "/run/media"]
            .iter()
            .any(|base| path.starts_with(base) && path != Path::new(base));
        !cloud
            && (usual || path == shared.config.data_root || extra_mount().as_deref() == Some(path))
    };
    let mut found: Vec<PathBuf> = cloud::mount_targets()
        .into_iter()
        .map(PathBuf::from)
        .filter(|path| offered(path) && elsewhere(&shared.config.backups, path) && !read_only(path))
        .collect();
    found.sort();
    found.dedup();
    found
}

fn chosen(shared: &Shared) -> Option<Place> {
    Place::from_key(&shared.db.get(PLACE_KEY)?)
}

async fn state(shared: &Arc<Shared>) -> ServerMsg {
    let to = shared.db.get(PLACE_KEY).unwrap_or_default();
    let at = shared.clone();
    let mut places: Vec<CopyPlace> = blocking(move || Ok(mounts(&at)))
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|path| CopyPlace {
            key: format!("folder:{}", path.display()),
            name: path.display().to_string(),
            ready: true,
        })
        .collect();
    let rclone = host::find("rclone").is_some();
    places.extend(shared.db.clouds().into_iter().map(|(name, _)| CopyPlace {
        key: format!("cloud:{name}"),
        name,
        ready: rclone,
    }));
    if let Some(place) = Place::from_key(&to).filter(|_| !places.iter().any(|p| p.key == to)) {
        places.push(CopyPlace {
            key: to.clone(),
            name: place.name(),
            ready: false,
        });
    }
    let stacks = &shared.config.stacks;
    let lost = lost(&shared.copies.list.read().unwrap(), |id| {
        std::fs::symlink_metadata(stacks.join(id)).is_ok()
    });
    ServerMsg::BackupCopies(BackupCopies {
        to,
        folder: shared.copies.folder.clone(),
        places,
        problem: shared.copies.problem(),
        lost,
    })
}

/// The newest copy of each app that is not `here`.
fn lost(copies: &[Copy], here: impl Fn(&str) -> bool) -> Vec<LostApp> {
    let mut newest = std::collections::BTreeMap::<&str, LostApp>::new();
    for copy in copies {
        let Some((id, time)) = backups::named(&copy.file).filter(|(id, _)| !here(id)) else {
            continue;
        };
        if newest.get(id).is_none_or(|had| had.time < time) {
            newest.insert(
                id,
                LostApp {
                    id: id.to_owned(),
                    name: apps::display_name(id),
                    file: copy.file.clone(),
                    copy: copy.folder.clone(),
                    time,
                    size: copy.size + copy.data.unwrap_or(0),
                },
            );
        }
    }
    newest.into_values().collect()
}

/// Tells every open page about the place.
pub async fn broadcast(shared: &Arc<Shared>) {
    let message = state(shared).await;
    let _ = shared.wire.send(message);
}

/// Answers at once with what is known, and reads the place again behind it.
pub async fn page(shared: &Arc<Shared>) -> Reply {
    let known = state(shared).await;
    let shared = shared.clone();
    tokio::spawn(async move {
        // A copy under way reads it anyway.
        let Ok(_busy) = shared.copies.busy.try_lock() else {
            return;
        };
        let Some(place) = chosen(&shared) else { return };
        if let Ok(list) = place.list(&shared).await {
            *shared.copies.list.write().unwrap() = list;
            broadcast(&shared).await;
        }
    });
    Ok(vec![known])
}

pub async fn set(shared: &Arc<Shared>, to: String) -> Reply {
    if shared.db.get(PLACE_KEY).unwrap_or_default() == to {
        return Ok(vec![state(shared).await]);
    }
    let place = if to.is_empty() {
        None
    } else {
        let gone = "That place cannot hold backups now. Mount it on the Storage page first.";
        let place = Place::from_key(&to).ok_or(gone)?;
        let ok = match &place {
            Place::Folder(path) => {
                let (path, shared) = (path.clone(), shared.clone());
                blocking(move || Ok(mounts(&shared).contains(&path))).await?
            }
            Place::Cloud(name) => cloud::folder(shared, name).is_some(),
        };
        if !ok {
            return Err(gone.into());
        }
        Some(place)
    };
    shared.db.set(PLACE_KEY, &to);
    shared.copies.list.write().unwrap().clear();
    note(shared, String::new());
    shared.emit(
        None,
        match &place {
            Some(place) => format!("Backups are copied to {} from now on", place.name()),
            None => "Backups are no longer copied to a second place".to_owned(),
        },
    );
    if place.is_some() {
        let shared = shared.clone();
        tokio::spawn(async move { sync(&shared).await });
    }
    broadcast(shared).await;
    Ok(Vec::new())
}

/// Records why copying failed, or with nothing that it did not. The alert
/// follows from it.
fn note(shared: &Arc<Shared>, problem: String) {
    {
        let mut had = shared.copies.problem.write().unwrap();
        if *had == problem {
            return;
        }
        shared.db.set(PROBLEM_KEY, &problem);
        *had = problem;
    }
    shared.refresh_alerts();
}

/// Copies the newest backup of each app to the place, where it is not there
/// yet, and prunes what this server has there.
pub async fn sync(shared: &Arc<Shared>) {
    let _busy = shared.copies.busy.lock().await;
    let Some(place) = chosen(shared) else { return };
    let went = copy_new(shared, &place).await;
    // Another place was chosen meanwhile: its own pass comes next.
    if chosen(shared).as_ref() != Some(&place) {
        shared.copies.list.write().unwrap().clear();
        return;
    }
    note(shared, went.err().unwrap_or_default());
    broadcast(shared).await;
}

async fn copy_new(shared: &Arc<Shared>, place: &Place) -> Result<(), String> {
    let mut list = place.list(shared).await?;
    *shared.copies.list.write().unwrap() = list.clone();
    let own = &shared.copies.folder;
    let mut problem = Ok(());
    for stack in apps::scan_stacks(&shared.config.stacks) {
        if chosen(shared).as_ref() != Some(place) {
            break;
        }
        let id = &stack.id;
        let dir = &shared.config.backups;
        let Some(newest) = backups::archives(dir, id).into_iter().next() else {
            continue;
        };
        let archive = dir.join(&newest.file);
        let data = backups::data_archive(&archive);
        let size = |path: &Path| std::fs::metadata(path).ok().map(|m| m.len());
        let Some(main_size) = size(&archive) else {
            continue;
        };
        let want = Copy {
            folder: own.clone(),
            file: newest.file.clone(),
            size: main_size,
            data: size(&data),
        };
        if list.contains(&want) {
            continue;
        }
        let name = crate::ops::find(shared, id).map_or_else(|_| shared.app_name(id), |a| a.name);
        let mut failed = None;
        let work = async {
            // Its data first: an archive that is listed there is whole.
            let mut put = Ok(());
            if want.data.is_some() {
                put = place.put(shared, &data, &data_name(&want.file)).await;
            }
            if put.is_ok() {
                put = place.put(shared, &archive, &want.file).await;
            }
            failed = put.clone().err();
            put
        };
        let title = format!("Copying the backup of {name} to {}", place.name());
        shared.jobs.run_future(title, true, work).await;
        if let Some(reason) = failed {
            problem = Err(reason);
            continue;
        }
        shared.emit(
            Some(&name),
            format!("The backup of {name} was copied to {}", place.name()),
        );
        list.retain(|c| c.folder != want.folder || c.file != want.file);
        list.push(want);
        for old in beyond(&list, own, id) {
            // The archive first: data without one is not listed.
            if place.delete(shared, &old.file).await.is_err() {
                continue;
            }
            if old.data.is_some() {
                let _ = place.delete(shared, &data_name(&old.file)).await;
            }
            list.retain(|c| *c != old);
        }
        *shared.copies.list.write().unwrap() = list.clone();
        backups::broadcast(shared, id);
    }
    problem
}

/// `id`'s copies in this server's folder past the newest that are kept.
fn beyond(list: &[Copy], own: &str, id: &str) -> Vec<Copy> {
    let mut mine: Vec<Copy> = list
        .iter()
        .filter(|c| c.folder == own && backups::named(&c.file).is_some_and(|(app, _)| app == id))
        .cloned()
        .collect();
    mine.sort_by(|a, b| b.file.cmp(&a.file));
    mine.split_off(mine.len().min(backups::KEEP))
}

/// Brings a copy into the backups folder, its data first, so it can be
/// restored like any other.
pub async fn fetch(shared: &Arc<Shared>, copy: &Copy) -> Result<(), String> {
    let place = chosen(shared).ok_or("Backups are not copied anywhere now.")?;
    let _busy = shared.copies.busy.lock().await;
    let archive = shared.config.backups.join(&copy.file);
    if copy.data.is_some() {
        let data = backups::data_archive(&archive);
        place.get(shared, &copy.folder, &data_name(&copy.file), &data).await?;
    }
    place.get(shared, &copy.folder, &copy.file, &archive).await?;
    if let Some((_, time)) = backups::named(&copy.file) {
        // Shown as when it was taken, not fetched.
        if let Ok(file) = std::fs::File::options().write(true).open(&archive) {
            let _ = file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(time));
        }
    }
    Ok(())
}

/// How often what is not there yet is tried again. `HEARTH_COPY_CHECK_SECS`
/// shortens it, for tests.
pub async fn check_loop(shared: Arc<Shared>) {
    let every = std::env::var("HEARTH_COPY_CHECK_SECS")
        .ok()
        .and_then(|s| s.parse().ok());
    // Disks and the network get a moment to come up after a boot.
    tokio::time::sleep(Duration::from_secs(every.unwrap_or(60))).await;
    loop {
        sync(&shared).await;
        tokio::time::sleep(Duration::from_secs(every.unwrap_or(3600))).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy(folder: &str, file: &str) -> Copy {
        Copy {
            folder: folder.into(),
            file: file.into(),
            size: 10,
            data: None,
        }
    }

    #[test]
    fn a_place_is_read_from_its_key() {
        assert_eq!(
            Place::from_key("folder:/mnt/hearth/usb"),
            Some(Place::Folder("/mnt/hearth/usb".into()))
        );
        assert_eq!(Place::from_key("cloud:photos"), Some(Place::Cloud("photos".into())));
        for bad in ["", "folder:", "folder:mnt", "cloud:", "ftp:x", "/mnt"] {
            assert_eq!(Place::from_key(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_archives_are_read_from_a_place() {
        let json = r#"[
            {"Path":"box-1a2b3c/app-20260101-000000.tar.gz","Name":"x","Size":7,"IsDir":false},
            {"Path":"box-1a2b3c/app-20260101-000000.data.tar.gz","Size":5},
            {"Path":"box-1a2b3c/app-20260102-000000.data.tar.gz","Size":5},
            {"Path":"box-1a2b3c/app-20260102-000000.tar.gz.partial","Size":5},
            {"Path":"../app-20260101-000000.tar.gz","Size":5},
            {"Path":"box/sub/app-20260101-000000.tar.gz","Size":5},
            {"Path":"loose.tar.gz","Size":5}]"#;
        let mut want = copy("box-1a2b3c", "app-20260101-000000.tar.gz");
        (want.size, want.data) = (7, Some(5));
        assert_eq!(listed(json).map(collect), Ok(vec![want]));
        assert!(listed("nope").is_err());
        assert_eq!(plain("My_Box.local"), "myboxlocal");
        assert_eq!(plain("--"), "server");
        assert!(folder_ok("box-1a2b3c") && !folder_ok("-x") && !folder_ok(""));
    }

    #[test]
    fn copies_join_the_list_of_backups() {
        let here = |file: &str| BackupFile {
            file: file.into(),
            time: 1,
            size: 10,
            here: true,
            copy: String::new(),
        };
        let copies = [
            copy("own", "app-20260102-000000.tar.gz"),
            copy("own", "app-20260101-000000.tar.gz"),
            copy("old", "app-20260102-000000.tar.gz"),
            copy("own", "app-two-20260103-000000.tar.gz"),
        ];
        let files = merge(
            "app",
            vec![here("app-20260103-000000.tar.gz"), here("app-20260102-000000.tar.gz")],
            &copies,
            "own",
        );
        let seen: Vec<_> = files.iter().map(|f| (&f.file[4..12], f.here, f.copy.as_str())).collect();
        assert_eq!(
            seen,
            [
                ("20260103", true, ""),
                ("20260102", false, "old"),
                ("20260102", true, "own"),
                ("20260101", false, "own"),
            ]
        );

        let gone = lost(&copies, |id| id == "app-two");
        assert_eq!(gone.len(), 1);
        assert_eq!((gone[0].id.as_str(), &gone[0].file[4..12]), ("app", "20260102"));
        assert!(lost(&copies, |_| true).is_empty());
    }

    #[test]
    fn only_this_servers_old_copies_are_pruned() {
        let mut list: Vec<Copy> = (1..=9)
            .map(|i| copy("own", &format!("app-2026010{i}-000000.tar.gz")))
            .collect();
        list.push(copy("old", "app-20200101-000000.tar.gz"));
        list.push(copy("own", "app-two-20200101-000000.tar.gz"));
        let files: Vec<String> = beyond(&list, "own", "app").into_iter().map(|c| c.file).collect();
        assert_eq!(files, ["app-20260102-000000.tar.gz", "app-20260101-000000.tar.gz"]);
    }
}
