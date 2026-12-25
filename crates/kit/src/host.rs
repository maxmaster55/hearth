//! The machine's own programs and files: find a program, run it, write a
//! file with the right mode. Hearth's privileged helper uses these for disks
//! and shares.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use tokio::process::Command;

/// Where system programs live that a service's `PATH` often leaves out.
const SBIN: [&str; 2] = ["/usr/sbin", "/sbin"];

/// The full path of a program on `PATH`, or else in `/usr/sbin` or `/sbin`.
pub fn find(program: &str) -> Option<PathBuf> {
    find_in(
        &std::env::var_os("PATH").unwrap_or_default(),
        &SBIN,
        program,
    )
}

fn find_in(path: &std::ffi::OsStr, then: &[&str], program: &str) -> Option<PathBuf> {
    std::env::split_paths(path)
        .chain(then.iter().map(PathBuf::from))
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}

/// Runs a program and returns what it printed, or why it failed: its error
/// output when it exits with a failure.
pub async fn output(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(find(program).unwrap_or_else(|| program.into()))
        .args(args)
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(format!("{program} {}: {}", args.join(" "), err.trim()))
    }
}

/// Whether this process runs as root.
pub fn is_root() -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self")
        .map(|m| m.uid() == 0)
        .unwrap_or(false)
}

/// Writes a file, readable by its group only when it holds a secret
/// (`0o640`), otherwise by everyone (`0o644`). The text goes to a new file
/// beside it first and replaces the old one in one rename, so a crash or a
/// second writer never leaves half a file.
pub fn write(path: &Path, text: &str, secret: bool) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let describe = |e: std::io::Error| format!("cannot write {}: {e}", path.display());
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let temp = path.with_file_name(format!(".{name}.{}.new", std::process::id()));
    let mode = if secret { 0o640 } else { 0o644 };
    let written = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&temp)?;
        file.write_all(text.as_bytes())?;
        // The mode above is masked by the umask; this one is not.
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        file.sync_all()?;
        std::fs::rename(&temp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written.map_err(describe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_looks_in_sbin_after_path() {
        // A program that is only in /usr/sbin, as on a service's bare PATH.
        let in_sbin = std::fs::read_dir("/usr/sbin")
            .into_iter()
            .flatten()
            .flatten()
            .find(|entry| entry.path().is_file())
            .map(|entry| entry.file_name().to_string_lossy().into_owned());
        let bare = std::ffi::OsStr::new("/nonexistent");
        if let Some(program) = in_sbin {
            assert_eq!(
                find_in(bare, &SBIN, &program),
                Some(PathBuf::from("/usr/sbin").join(&program))
            );
        }
        // The same with a made-up sbin, so it is checked on any host.
        let dir = std::env::temp_dir().join(format!("hearth-kit-find-{}", std::process::id()));
        let sbin = dir.join("sbin");
        std::fs::create_dir_all(&sbin).unwrap();
        std::fs::write(sbin.join("tool"), "").unwrap();
        let sbin_str = sbin.to_string_lossy().into_owned();
        assert_eq!(find_in(bare, &[&sbin_str], "tool"), Some(sbin.join("tool")));
        // PATH comes first.
        std::fs::write(dir.join("tool"), "").unwrap();
        assert_eq!(
            find_in(dir.as_os_str(), &[&sbin_str], "tool"),
            Some(dir.join("tool"))
        );
        assert_eq!(
            find_in(dir.as_os_str(), &SBIN, "tool"),
            Some(dir.join("tool"))
        );
        assert_eq!(find_in(dir.as_os_str(), &SBIN, "no-such-tool-here"), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn output_returns_stdout_or_the_error() {
        assert_eq!(output("sh", &["-c", "echo hi"]).await.unwrap(), "hi\n");
        let err = output("sh", &["-c", "echo broke >&2; exit 3"])
            .await
            .unwrap_err();
        assert!(err.ends_with(": broke"), "{err}");
    }

    #[test]
    fn a_written_secret_is_kept_from_others() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("hearth-kit-write-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, secret, wanted) in [("plain", false, 0o644), ("key", true, 0o640)] {
            let path = dir.join(name);
            write(&path, "text", secret).unwrap();
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, wanted, "{name}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
