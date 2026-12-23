//! File work that needs root, done in a throwaway container on the app's
//! own engine.
//!
//! hearthd runs as `hearth`, but an app's containers write files as root,
//! postgres or whoever their image runs as, and `hearth` cannot read, move
//! or delete those. Whoever can drive the engine can already do anything
//! as root, so the engine stays the trust boundary: nothing here is added
//! to `hearth-priv`, which never works in folders `hearth` can change.
//!
//! Callers try the plain way first; this is for what it refused, so a
//! server where that always works never needs the image or the network.
//! This is the only place that spells out `docker run`. Arguments always
//! go to the container as argv, never into a shell string.

use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use tokio::process::Command;

use crate::docker::{self, Docker};

/// The image the work runs in: small, pinned, and the same one
/// `scripts/check-docker.py` pulls. Its `tar` is BusyBox's, not GNU's:
/// only the options both understand are used.
pub const IMAGE: &str = "busybox:1.36";

/// The user and group hearthd itself runs as: what files it creates are
/// owned by, and so what a plain extract gives every file.
pub fn own_ids() -> (u32, u32) {
    // SAFETY: both only read the calling process's credentials.
    unsafe { (libc::geteuid(), libc::getegid()) }
}

/// `uid:gid`, as `chown` takes it.
fn ids((uid, gid): (u32, u32)) -> String {
    format!("{uid}:{gid}")
}

/// A host path seen inside the container at `inside`.
struct Mount<'a> {
    host: &'a Path,
    inside: &'static str,
    read_only: bool,
}

impl Mount<'_> {
    /// The `--volume` value. Docker splits it at colons, and would take a
    /// relative source for a volume name.
    fn spec(&self) -> Result<OsString, String> {
        let host =
            std::path::absolute(self.host).map_err(|e| format!("{}: {e}.", self.host.display()))?;
        if host.as_os_str().as_encoded_bytes().contains(&b':') {
            return Err(format!(
                "{} has a colon in its path, which Docker cannot mount, so the work that needs root was not done.",
                self.host.display()
            ));
        }
        let mut spec = host.into_os_string();
        spec.push(":");
        spec.push(self.inside);
        if self.read_only {
            spec.push(":ro");
        }
        Ok(spec)
    }
}

/// `docker run --rm --network none --volume ... IMAGE args...`
fn command(docker: &Docker, mounts: &[Mount], args: &[&OsStr]) -> Result<Command, String> {
    let mut command = docker.command(&["run", "--rm", "--network", "none"], None);
    for mount in mounts {
        command.arg("--volume").arg(mount.spec()?);
    }
    command.arg(IMAGE).args(args);
    Ok(command)
}

/// Runs the container. `why` says what needed root, as the start of the
/// sentence that reports a failure.
async fn run(
    docker: &Docker,
    why: &str,
    mounts: &[Mount<'_>],
    args: &[&OsStr],
) -> Result<(), String> {
    let out = command(docker, mounts, args)?
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("{why}, and Docker could not be started to do it as root: {e}."))?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    Err(failure(why, out.status.code(), &stderr))
}

/// The sentence for a failed run. Exit status 125 is Docker's own error,
/// not the command's; after "Unable to find image" it is the download.
fn failure(why: &str, code: Option<i32>, stderr: &str) -> String {
    let reason = docker::reason(stderr).trim_end_matches('.');
    if code == Some(125) && stderr.contains("Unable to find image") {
        format!(
            "{why}. Hearth does that in a small {IMAGE} container, and that image could not be downloaded ({reason}). It is needed only once: connect the server to the internet and try again."
        )
    } else {
        format!("{why}, and doing it as root in a {IMAGE} container failed: {reason}.")
    }
}

/// Where `path` is inside a container that mounts `base` at `inside`.
fn within(inside: &str, base: &Path, path: &Path) -> Option<OsString> {
    let rest = path.strip_prefix(base).ok()?;
    let mut out = OsString::from(inside);
    for part in rest.components() {
        let Component::Normal(name) = part else {
            return None;
        };
        out.push("/");
        out.push(name);
    }
    Some(out)
}

/// The closest folder above `path` (or `path` itself) that exists.
fn existing_ancestor(path: &Path) -> Option<&Path> {
    path.ancestors().find(|p| p.symlink_metadata().is_ok())
}

/// Creates `folder` and the missing folders above it as root, and gives
/// each one it made to `owner`, as a plain create would have.
pub async fn make_folder(docker: &Docker, folder: &Path, owner: (u32, u32)) -> Result<(), String> {
    let why = format!("Hearth may not create {}", folder.display());
    let base =
        existing_ancestor(folder).ok_or_else(|| format!("{why}: nothing above it exists."))?;
    // Every folder from below `base` down to `folder`, outermost first.
    let mut made: Vec<OsString> = folder
        .ancestors()
        .take_while(|p| *p != base)
        .filter_map(|p| within("/target", base, p))
        .collect();
    made.reverse();
    if made.is_empty() {
        return Ok(());
    }
    let owner = ids(owner);
    let mut args: Vec<&OsStr> = [
        "sh",
        "-c",
        r#"owner=$1; shift; mkdir -p "$@" && chown "$owner" "$@""#,
        "sh",
        &owner,
    ]
    .map(OsStr::new)
    .to_vec();
    args.extend(made.iter().map(OsString::as_os_str));
    let mount = Mount {
        host: base,
        inside: "/target",
        read_only: false,
    };
    run(docker, &why, &[mount], &args).await
}

/// Gives `folder` and everything in it to hearthd's own user, for a folder a
/// Hearth installed before this one left under another user id.
pub async fn take_over(docker: &Docker, folder: &Path) -> Result<(), String> {
    let why = format!("{} belongs to another user", folder.display());
    let owner = ids(own_ids());
    let mount = Mount {
        host: folder,
        inside: "/target",
        read_only: false,
    };
    let args = [
        "sh",
        "-c",
        r#"chown -R "$1" /target && chmod -R u+rwX /target"#,
        "sh",
        &owner,
    ]
    .map(OsStr::new);
    run(docker, &why, &[mount], &args).await
}

/// Gives the folder `folder` itself and `file`, right in it, to hearthd's own
/// user, and nothing else in it: the rest is the app's.
pub async fn own_file(docker: &Docker, folder: &Path, file: &Path) -> Result<(), String> {
    let why = format!("{} belongs to another user", folder.display());
    let inside = within("/target", folder, file)
        .ok_or_else(|| format!("{why}, and its path cannot be handed to Docker."))?;
    let owner = ids(own_ids());
    let mount = Mount {
        host: folder,
        inside: "/target",
        read_only: false,
    };
    let args = [
        OsStr::new("chown"),
        OsStr::new("-h"),
        OsStr::new(&owner),
        OsStr::new("/target"),
        &inside,
    ];
    run(docker, &why, &[mount], &args).await
}

/// Deletes `path` and everything in it. The plain delete comes first; what
/// it could not finish (files a container wrote as another user) is
/// deleted as root. A path that is not there is already deleted.
pub async fn remove_all(docker: &Docker, path: &Path) -> Result<(), String> {
    match tokio::fs::remove_dir_all(path).await {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(_) => {}
    }
    let why = format!("{} holds files only root can delete", path.display());
    // The parent is mounted: a mount point itself cannot be deleted.
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(format!("{why}, and it is not a folder Hearth deletes."));
    };
    let mut target = OsString::from("/parent/");
    target.push(name);
    let mount = Mount {
        host: parent,
        inside: "/parent",
        read_only: false,
    };
    run(
        docker,
        &why,
        &[mount],
        &[OsStr::new("rm"), OsStr::new("-rf"), &target],
    )
    .await
}

/// Renames the folder `from` to `to`, which must not exist. Moving a folder
/// to another parent needs write permission on the folder itself, which
/// `hearth` lacks on one a container owns; that move is done as root.
pub async fn rename(docker: &Docker, from: &Path, to: &Path) -> Result<(), String> {
    match std::fs::rename(from, to) {
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {}
        done => {
            return done
                .map_err(|e| format!("Cannot move {} to {}: {e}.", from.display(), to.display()))
        }
    }
    let why = format!("Only root may move {}", from.display());
    let base: PathBuf = common_folder(from, to)
        .ok_or_else(|| format!("{why}, and it is not on the same path as {}.", to.display()))?;
    let (Some(source), Some(target)) = (within("/base", &base, from), within("/base", &base, to))
    else {
        return Err(format!("{why}, and its path cannot be handed to Docker."));
    };
    let mount = Mount {
        host: &base,
        inside: "/base",
        read_only: false,
    };
    // `-T`: never into `to` should it exist after all.
    run(
        docker,
        &why,
        &[mount],
        &[OsStr::new("mv"), OsStr::new("-T"), &source, &target],
    )
    .await
}

/// The deepest folder that holds both paths' parents.
fn common_folder(a: &Path, b: &Path) -> Option<PathBuf> {
    let (a, b) = (a.parent()?, b.parent()?);
    let common: PathBuf = a
        .components()
        .zip(b.components())
        .take_while(|(x, y)| x == y)
        .map(|(x, _)| x)
        .collect();
    (common.as_os_str() != "").then_some(common)
}

/// Writes `archive`, a gzipped tar of `<stacks>/<id>`, reading the stacks
/// as root but never writing to them. The archive is given to hearthd's
/// own user, so listing, restoring and pruning it work as before.
pub async fn archive(
    docker: &Docker,
    stacks: &Path,
    id: &str,
    archive: &Path,
) -> Result<(), String> {
    let why = format!("Some of {id}'s files can only be read as root");
    let (Some(folder), Some(name)) = (archive.parent(), archive.file_name()) else {
        return Err(format!(
            "{why}, and {} is not a file in a folder.",
            archive.display()
        ));
    };
    let mut file = OsString::from("/backups/");
    file.push(name);
    let owner = ids(own_ids());
    let mounts = [
        Mount {
            host: stacks,
            inside: "/stacks",
            read_only: true,
        },
        Mount {
            host: folder,
            inside: "/backups",
            read_only: false,
        },
    ];
    let args = [
        OsStr::new("sh"),
        OsStr::new("-c"),
        OsStr::new(r#"tar -c -z -f "$1" -C "$2" "$3" && chown "$4" "$1""#),
        OsStr::new("sh"),
        &file,
        OsStr::new("/stacks"),
        OsStr::new(id),
        OsStr::new(&owner),
    ];
    run(docker, &why, &mounts, &args).await
}

/// Unpacks `archive` into the folder `into` as root, keeping every
/// file's numeric owner and mode. Names are never mapped through the
/// image's own `/etc/passwd`, which knows nothing of the host's users.
pub async fn extract(docker: &Docker, archive: &Path, into: &Path) -> Result<(), String> {
    let why = "The backup holds files owned by other users, which only root can put back";
    let mounts = [
        Mount {
            host: archive,
            inside: "/backup.tar.gz",
            read_only: true,
        },
        Mount {
            host: into,
            inside: "/into",
            read_only: false,
        },
    ];
    let args = [
        "tar",
        "-x",
        "-z",
        "--numeric-owner",
        "-f",
        "/backup.tar.gz",
        "-C",
        "/into",
    ]
    .map(OsStr::new);
    run(docker, why, &mounts, &args).await
}

/// Whether unpacking as hearthd's own user would change who owns a file
/// in the archive. `listing` is `tar --list --verbose --numeric-owner`,
/// whose second column is `uid/gid`. A line that does not read as that
/// counts as needing root: unpacking as root keeps whatever it is.
pub fn needs_root(listing: &str, own: (u32, u32)) -> bool {
    // Root's own extract keeps owners already.
    if own.0 == 0 {
        return false;
    }
    listing
        .lines()
        .filter(|l| !l.trim().is_empty())
        .any(|line| {
            let owner = line.split_whitespace().nth(1).and_then(|field| {
                let (uid, gid) = field.split_once('/')?;
                Some((uid.parse::<u32>().ok()?, gid.parse::<u32>().ok()?))
            });
            owner != Some(own)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owners_other_than_hearth_need_root() {
        let own = (999, 998);
        let mine = "drwxr-xr-x 999/998          0 2026-11-25 10:00 app/\n\
                    -rw-r--r-- 999/998        120 2026-11-25 10:00 app/compose.yaml\n";
        assert!(!needs_root(mine, own));
        assert!(!needs_root("", own));
        let theirs = format!("{mine}-rw------- 70/70 4096 2026-11-25 10:00 app/db/pg_hba.conf\n");
        assert!(needs_root(&theirs, own));
        // Same user, another group: a plain extract would lose the group.
        assert!(needs_root(
            "-rw-r--r-- 999/0 1 2026-11-25 10:00 app/x\n",
            own
        ));
        // A name with spaces does not move the owner column.
        assert!(!needs_root(
            "-rw-r--r-- 999/998 1 2026-11-25 10:00 app/a b c\n",
            own
        ));
        assert!(needs_root("something else entirely\n", own));
        // Running as root, the plain extract keeps owners.
        assert!(!needs_root(&theirs, (0, 0)));
    }

    #[test]
    fn a_missing_image_is_named() {
        let pulled = failure(
            "Some of app's files can only be read as root",
            Some(125),
            "Unable to find image 'busybox:1.36' locally\ndocker: Error response from daemon: Get \"https://registry-1.docker.io/v2/\": dial tcp: lookup registry-1.docker.io: no such host\nSee 'docker run --help'.\n",
        );
        assert!(pulled.contains("could not be downloaded (docker: Error response from daemon"));
        assert!(pulled.contains("needed only once"));
        let failed = failure(
            "X needs root",
            Some(1),
            "rm: can't remove '/parent/x': Device or resource busy\n",
        );
        assert_eq!(
            failed,
            "X needs root, and doing it as root in a busybox:1.36 container failed: rm: can't remove '/parent/x': Device or resource busy."
        );
    }

    #[test]
    fn paths_inside_the_container() {
        let base = Path::new("/DATA/AppData");
        assert_eq!(
            within("/target", base, Path::new("/DATA/AppData/app/config")),
            Some(OsString::from("/target/app/config"))
        );
        assert_eq!(
            within("/target", base, base),
            Some(OsString::from("/target"))
        );
        assert_eq!(within("/target", base, Path::new("/DATA/Media")), None);
        assert_eq!(
            common_folder(Path::new("/s/.restore-app/app"), Path::new("/s/app")),
            Some(PathBuf::from("/s"))
        );
    }

    #[test]
    fn mounts_refuse_what_docker_would_misread() {
        let spec = |host: &str, read_only| {
            Mount {
                host: Path::new(host),
                inside: "/in",
                read_only,
            }
            .spec()
        };
        assert_eq!(spec("/srv/a b", true).unwrap(), "/srv/a b:/in:ro");
        assert_eq!(spec("/srv/a", false).unwrap(), "/srv/a:/in");
        assert!(spec("/srv/a:b", false).is_err());
        assert!(spec("relative", false)
            .unwrap()
            .to_string_lossy()
            .ends_with("/relative:/in"));
    }
}
