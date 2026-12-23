//! What the file browser does to files, apart from HTTP: copy, move with a
//! copy-then-delete fallback across disks, folder size, name search, and a
//! zip of a selection. Callers pass paths `files::resolve` already confined
//! to the shared folder; nothing here looks outside the paths it is given,
//! and links are copied or zipped as links, never followed.

use std::io::Write;
use std::path::{Path, PathBuf};

/// How deep size and search go below the folder they start in.
pub const MAX_DEPTH: usize = 16;
/// How many entries size and search look at before they stop.
pub const MAX_ENTRIES: usize = 200_000;
/// How many names a search returns.
pub const MAX_RESULTS: usize = 200;

/// Copies a file, a link, or a folder with everything in it, to `to`,
/// which must not exist yet. A copy that fails halfway is removed again.
pub fn copy(from: &Path, to: &Path) -> std::io::Result<()> {
    check_target(from, to, "copied")?;
    let mut created = false;
    copy_tree(from, to, &mut created).inspect_err(|_| {
        // Only what this copy made is removed, never something that got
        // the name first.
        if created {
            let _ = remove(to);
        }
    })
}

/// Refuses a target that exists or lies inside the source.
fn check_target(from: &Path, to: &Path, verb: &str) -> std::io::Result<()> {
    if to.starts_with(from) {
        return Err(std::io::Error::other(format!(
            "a folder cannot be {verb} into itself"
        )));
    }
    if std::fs::symlink_metadata(to).is_ok() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "something with that name is already there",
        ));
    }
    Ok(())
}

/// Copies `from` to `to`, creating each entry only if the name is free.
/// `created` turns true once `to` itself exists because of this call.
fn copy_tree(from: &Path, to: &Path, created: &mut bool) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(from)?;
    if meta.file_type().is_symlink() {
        #[cfg(unix)]
        std::os::unix::fs::symlink(std::fs::read_link(from)?, to)?;
        #[cfg(not(unix))]
        return Err(std::io::Error::other("links cannot be copied here"));
        *created = true;
        Ok(())
    } else if meta.is_dir() {
        std::fs::create_dir(to)?;
        *created = true;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            copy_tree(&entry.path(), &to.join(entry.file_name()), &mut false)?;
        }
        if let Ok(folder) = std::fs::File::open(to) {
            keep_time(&meta, &folder);
        }
        Ok(())
    } else if meta.is_file() {
        let mut source = std::fs::File::open(from)?;
        let mut target = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(to)?;
        *created = true;
        std::io::copy(&mut source, &mut target)?;
        keep_time(&meta, &target);
        target.set_permissions(meta.permissions())
    } else {
        // A pipe or a device would block or never end.
        Err(std::io::Error::other(format!(
            "{} is not a regular file",
            from.display()
        )))
    }
}

/// Gives a copy the time its original was changed, so photos moved to
/// another disk still sort by date. Not every file system can.
fn keep_time(from: &std::fs::Metadata, to: &std::fs::File) {
    if let Ok(time) = from.modified() {
        let _ = to.set_modified(time);
    }
}

/// Moves `from` to `to`, which must not exist yet. A rename across file
/// systems fails with `EXDEV`; then it is copied and the original deleted,
/// and a copy that fails halfway is removed so nothing is left in two places.
pub fn move_path(from: &Path, to: &Path) -> std::io::Result<()> {
    move_with(from, to, |a, b| std::fs::rename(a, b))
}

fn move_with(
    from: &Path,
    to: &Path,
    rename: impl Fn(&Path, &Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    check_target(from, to, "moved")?;
    match rename(from, to) {
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
            copy(from, to)?;
            remove(from)
        }
        other => other,
    }
}

/// Deletes a file, a link, or a folder with everything in it.
pub fn remove(path: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(path)?.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// The bytes under a folder, and whether every entry was counted (false
/// when the depth or entry cap was reached).
pub fn size(path: &Path) -> (u64, bool) {
    let mut total = 0;
    let mut complete = true;
    walk(
        path,
        &mut |_, meta| {
            if meta.is_file() {
                total += meta.len();
            }
            true
        },
        &mut complete,
    );
    (total, complete)
}

/// Paths under `root`, relative to it, whose name contains `query` (any
/// case), each with whether it is a folder, and whether the whole tree was
/// searched.
pub fn search(root: &Path, query: &str) -> (Vec<(String, bool)>, bool) {
    let query = query.to_lowercase();
    let mut found = Vec::new();
    let mut complete = true;
    walk(
        root,
        &mut |entry, meta| {
            let name = entry
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase());
            if name.is_some_and(|n| n.contains(&query)) {
                if let Ok(relative) = entry.strip_prefix(root) {
                    found.push((relative.to_string_lossy().into_owned(), meta.is_dir()));
                }
            }
            found.len() < MAX_RESULTS
        },
        &mut complete,
    );
    if found.len() >= MAX_RESULTS {
        complete = false;
    }
    found.sort();
    (found, complete)
}

/// Visits every entry below `root`, breadth first, without following
/// links, until `visit` returns false or a cap is reached.
fn walk(
    root: &Path,
    visit: &mut dyn FnMut(&Path, &std::fs::Metadata) -> bool,
    complete: &mut bool,
) {
    let mut level = vec![root.to_owned()];
    let mut seen = 0;
    for depth in 0..=MAX_DEPTH {
        let mut next = Vec::new();
        for dir in level {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                seen += 1;
                if seen > MAX_ENTRIES {
                    *complete = false;
                    return;
                }
                let path = entry.path();
                let Ok(meta) = std::fs::symlink_metadata(&path) else {
                    continue;
                };
                if !visit(&path, &meta) {
                    *complete = false;
                    return;
                }
                if meta.is_dir() {
                    if depth == MAX_DEPTH {
                        *complete = false;
                    } else {
                        next.push(path);
                    }
                }
            }
        }
        level = next;
    }
}

/// Writes a zip of `paths` (files or folders, each named by its own name
/// at the top of the archive) to `out`.
pub fn zip(paths: &[PathBuf], out: impl Write + std::io::Seek) -> zip::result::ZipResult<()> {
    let mut writer = zip::ZipWriter::new(out);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .large_file(true);
    let mut used = std::collections::HashSet::new();
    for path in paths {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "files".into());
        // Two selections with one name, from different folders, get "name (2)".
        let mut unique = name.clone();
        let mut n = 1;
        while !used.insert(unique.clone()) {
            n += 1;
            unique = format!("{name} ({n})");
        }
        add(&mut writer, path, &unique, options)?;
    }
    writer.finish()?;
    Ok(())
}

fn add<W: Write + std::io::Seek>(
    writer: &mut zip::ZipWriter<W>,
    path: &Path,
    name: &str,
    options: zip::write::SimpleFileOptions,
) -> zip::result::ZipResult<()> {
    let meta = std::fs::symlink_metadata(path)?;
    // A link could lead outside the shared folder; it is left out.
    if meta.file_type().is_symlink() {
        return Ok(());
    }
    if meta.is_dir() {
        writer.add_directory(format!("{name}/"), options)?;
        let mut children: Vec<_> = std::fs::read_dir(path)?.flatten().collect();
        children.sort_by_key(|c| c.file_name());
        for child in children {
            let child_name = format!("{name}/{}", child.file_name().to_string_lossy());
            add(writer, &child.path(), &child_name, options)?;
        }
    } else if meta.is_file() {
        writer.start_file(name, options)?;
        std::io::copy(&mut std::fs::File::open(path)?, writer)?;
    }
    // Anything else (a pipe, a device) is left out: reading it could block.
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn scratch(name: &str) -> Scratch {
        let dir =
            std::env::temp_dir().join(format!("hearth-fileops-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("a/b")).unwrap();
        std::fs::write(dir.join("a/one.txt"), "one").unwrap();
        std::fs::write(dir.join("a/b/two.txt"), "two!").unwrap();
        Scratch(dir)
    }

    #[test]
    fn a_folder_is_copied_whole_but_not_into_itself() {
        let dir = scratch("copy");
        let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        for path in ["a/one.txt", "a"] {
            let file = std::fs::File::open(dir.0.join(path)).unwrap();
            file.set_modified(old).unwrap();
        }
        copy(&dir.0.join("a"), &dir.0.join("c")).unwrap();
        for path in ["c/one.txt", "c"] {
            let meta = std::fs::metadata(dir.0.join(path)).unwrap();
            assert_eq!(meta.modified().unwrap(), old, "{path}");
        }
        assert_eq!(
            std::fs::read_to_string(dir.0.join("c/b/two.txt")).unwrap(),
            "two!"
        );
        assert!(copy(&dir.0.join("a"), &dir.0.join("a/b/inner")).is_err());
        // An existing target is never overwritten, nor removed on refusal.
        assert!(copy(&dir.0.join("a/one.txt"), &dir.0.join("c/one.txt")).is_err());
        assert_eq!(
            std::fs::read_to_string(dir.0.join("c/one.txt")).unwrap(),
            "one"
        );
    }

    #[test]
    fn a_move_across_disks_copies_then_deletes() {
        let dir = scratch("exdev");
        let cross =
            |_: &Path, _: &Path| Err(std::io::Error::from(std::io::ErrorKind::CrossesDevices));
        move_with(&dir.0.join("a"), &dir.0.join("moved"), cross).unwrap();
        assert!(!dir.0.join("a").exists());
        assert_eq!(
            std::fs::read_to_string(dir.0.join("moved/one.txt")).unwrap(),
            "one"
        );
        // Any other failure is passed on and nothing moves.
        let denied =
            |_: &Path, _: &Path| Err(std::io::Error::from(std::io::ErrorKind::PermissionDenied));
        assert!(move_with(&dir.0.join("moved"), &dir.0.join("again"), denied).is_err());
        assert!(dir.0.join("moved").exists() && !dir.0.join("again").exists());
    }

    #[test]
    fn size_and_search_walk_the_tree() {
        let dir = scratch("walk");
        assert_eq!(size(&dir.0.join("a")), (7, true));
        let (found, complete) = search(&dir.0, "TWO");
        assert_eq!(found, vec![("a/b/two.txt".to_owned(), false)]);
        assert!(complete);
    }

    #[test]
    fn a_zip_holds_each_selection_under_its_name() {
        let dir = scratch("zip");
        let mut out = std::io::Cursor::new(Vec::new());
        zip(
            &[
                dir.0.join("a"),
                dir.0.join("a/one.txt"),
                dir.0.join("a/one.txt"),
            ],
            &mut out,
        )
        .unwrap();
        let mut archive = zip::ZipArchive::new(out).unwrap();
        let mut names: Vec<String> = archive
            .file_names()
            .map(|n| n.unwrap().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "a/",
                "a/b/",
                "a/b/two.txt",
                "a/one.txt",
                "one.txt",
                "one.txt (2)"
            ]
        );
        let mut text = String::new();
        std::io::Read::read_to_string(&mut archive.by_name("a/b/two.txt").unwrap(), &mut text)
            .unwrap();
        assert_eq!(text, "two!");
    }
}
