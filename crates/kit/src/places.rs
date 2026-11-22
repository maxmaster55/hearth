//! Where Hearth mounts, and what: one rule for `hearthd`, which offers a
//! mount, and `hearth-priv`, which checks it again as root.

use std::path::Path;

/// Where Hearth mounts things, besides the data root.
pub const MOUNT_BASE: &str = "/mnt/hearth";
/// File systems mounted from a disk on this machine.
pub const LOCAL_FS: [&str; 6] = ["ext4", "xfs", "btrfs", "vfat", "exfat", "ntfs"];
/// File systems mounted from a server.
pub const REMOTE_FS: [&str; 2] = ["nfs", "cifs"];

/// Whether Hearth may change what is mounted at `path`: strictly inside
/// [`MOUNT_BASE`], or the data root or inside it.
pub fn mount_place(data_root: Option<&Path>, path: &Path) -> bool {
    (path.starts_with(MOUNT_BASE) && path != Path::new(MOUNT_BASE))
        || data_root.is_some_and(|root| path.starts_with(root))
}

/// Whether a disk may be mounted at `path`: strictly inside
/// [`MOUNT_BASE`], or a folder directly in the data root. Deeper in the
/// data root is a folder of some app's, not a place for a disk.
pub fn disk_place(data_root: Option<&Path>, path: &Path) -> bool {
    (path.starts_with(MOUNT_BASE) && path != Path::new(MOUNT_BASE))
        || data_root.is_some_and(|root| path.parent() == Some(root))
}

/// Whether a block device of `kind` can hold a file system to mount: a
/// partition or volume, or a whole disk without partitions, as some USB
/// sticks are.
pub fn mountable_kind(kind: &str, has_children: bool) -> bool {
    match kind {
        "part" | "crypt" | "lvm" => true,
        "disk" => !has_children,
        _ => false,
    }
}

/// The type to mount with again, from the type `findmnt` reports; `None`
/// when Hearth does not mount that type.
pub fn mount_type(reported: &str) -> Option<&'static str> {
    let base = if reported == "nfs4" { "nfs" } else { reported };
    LOCAL_FS
        .iter()
        .chain(&REMOTE_FS)
        .find(|fs| **fs == base)
        .copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_and_types() {
        let root = Some(Path::new("/DATA"));
        assert!(disk_place(root, Path::new("/mnt/hearth/usb")));
        assert!(disk_place(root, Path::new("/DATA/Media")));
        assert!(!disk_place(root, Path::new("/DATA/Media/Films")));
        assert!(!disk_place(root, Path::new("/DATA")));
        assert!(!disk_place(root, Path::new("/mnt/hearth")));
        assert!(!disk_place(root, Path::new("/mnt/hearthx")));
        assert!(mount_place(root, Path::new("/DATA")));
        assert!(!mount_place(None, Path::new("/media/usb")));
        assert_eq!(mount_type("nfs4"), Some("nfs"));
        assert_eq!(mount_type("exfat"), Some("exfat"));
        assert_eq!(mount_type("fuseblk"), None);
        assert!(mountable_kind("disk", false) && !mountable_kind("disk", true));
        assert!(!mountable_kind("loop", false));
    }
}
