//! Where Hearth mounts, and what: one rule for `hearthd`, which offers a
//! mount, and `hearth-priv`, which checks it again as root.

use std::path::{Path, PathBuf};

/// Where Hearth mounts things, besides the data root.
pub const MOUNT_BASE: &str = "/mnt/hearth";
/// File systems mounted from a disk on this machine.
pub const LOCAL_FS: [&str; 6] = ["ext4", "xfs", "btrfs", "vfat", "exfat", "ntfs"];
/// File systems mounted from a server.
pub const REMOTE_FS: [&str; 2] = ["nfs", "cifs"];

/// Where hearth-priv writes its systemd units.
pub const UNIT_DIR: &str = "/etc/systemd/system";
/// The first line of every unit hearth-priv writes, so it knows its own.
pub const UNIT_MARK: &str = "# Written by hearth-priv. Changes are replaced.";

/// What a pool is mounted with: mergerfs's defaults for a home pool, and,
/// like every Hearth mount, nothing setuid and no devices. A FUSE mount
/// does not inherit those from its branches' mounts.
pub const POOL_OPTIONS: &str =
    "defaults,nosuid,nodev,allow_other,category.create=mfs,moveonenospc=true,minfreespace=1M";

/// systemd's name for a mount unit at `path` (`systemd-escape --path`).
pub fn unit_name(path: &Path) -> String {
    let text = path.to_string_lossy();
    let trimmed = text.trim_matches('/');
    if trimmed.is_empty() {
        return "-.mount".into();
    }
    let mut out = String::new();
    for (i, byte) in trimmed.bytes().enumerate() {
        match byte {
            b'/' => out.push('-'),
            b'.' if i == 0 => out.push_str("\\x2e"),
            b if b.is_ascii_alphanumeric() || b == b':' || b == b'_' || b == b'.' => {
                out.push(b as char)
            }
            b => out.push_str(&format!("\\x{b:02x}")),
        }
    }
    out + ".mount"
}

/// The mount unit of a pool: mergerfs joining `members` at `mount_point`.
/// It needs its members mounted first: without them mergerfs would join
/// empty folders on the system disk, and apps would write there.
pub fn render_pool(mount_point: &Path, members: &[PathBuf]) -> String {
    let what: Vec<String> = members.iter().map(|m| m.display().to_string()).collect();
    format!(
        "{UNIT_MARK}\n[Unit]\nDescription=Hearth pool at {where_}\nRequiresMountsFor={needs}\n\n[Mount]\nWhat={what}\nWhere={where_}\nType=fuse.mergerfs\nOptions={POOL_OPTIONS}\n\n[Install]\nWantedBy=multi-user.target\n",
        where_ = mount_point.display(),
        needs = what.join(" "),
        what = what.join(":"),
    )
}

/// The mount unit that brings a pool's member disk back at boot, by the
/// file system's UUID, which survives a disk changing its `/dev` name.
pub fn render_member(mount_point: &Path, uuid: &str, fstype: &str) -> String {
    format!(
        "{UNIT_MARK}\n[Unit]\nDescription=Hearth pool disk at {where_}\n\n[Mount]\nWhat=/dev/disk/by-uuid/{uuid}\nWhere={where_}\nType={fstype}\nOptions=nosuid,nodev\n\n[Install]\nWantedBy=multi-user.target\n",
        where_ = mount_point.display(),
    )
}

/// Whether a unit [`render_pool`] wrote, rather than a member's.
pub fn is_pool_unit(text: &str) -> bool {
    text.lines().next() == Some(UNIT_MARK) && text.lines().any(|l| l == "Type=fuse.mergerfs")
}

/// The members of a pool, from the unit [`render_pool`] wrote; empty when
/// `text` is not such a unit.
pub fn pool_members(text: &str) -> Vec<String> {
    if !is_pool_unit(text) {
        return Vec::new();
    }
    text.lines()
        .find_map(|line| line.strip_prefix("What="))
        .map(|what| {
            what.split(':')
                .filter(|m| !m.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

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

/// Partition types that hold data, as lsblk's PARTTYPE shows them: GPT's
/// Linux file system and Microsoft basic data, and MBR's Linux, FAT32 and
/// NTFS/exFAT. A boot or firmware partition (BIOS boot, EFI system,
/// Microsoft reserved) is never one, even when it looks empty.
const DATA_PARTTYPES: [&str; 9] = [
    "0fc63daf-8483-4772-8e79-3d69d8477de4",
    "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7",
    "0x83",
    "0x7",
    "0x07",
    "0xb",
    "0x0b",
    "0xc",
    "0x0c",
];

/// Whether a partition of this type is one Hearth may format.
pub fn data_partition(parttype: &str) -> bool {
    DATA_PARTTYPES.contains(&parttype.to_ascii_lowercase().as_str())
}

/// The group whose members Samba may serve: people's accounts, which the
/// admin adds to it. Hearth never shares with anyone else.
pub const SHARE_GROUP: &str = "hearth-share";

/// Where cloud drives are mounted, one folder per drive, by
/// `rclone@<name>.service` (`scripts/rclone@.service`). A drive's name is
/// an [`account_name`], which systemd and rclone both take as it is.
pub const CLOUD_BASE: &str = "/mnt/hearth/cloud";

/// Where `scripts/install.sh` puts hearthd and its data. Self-update only
/// replaces an install laid out like this.
pub const INSTALL_BIN: &str = "/usr/local/bin/hearthd";
pub const INSTALL_DATA: &str = "/var/lib/hearth";
/// The checked release hearthd leaves for the helper, in its data folder.
pub const UPDATE_FILE: &str = "update/hearth.tar.gz";
/// The largest release tarball hearthd downloads and the helper takes.
pub const MAX_RELEASE: u64 = 256 * 1024 * 1024;

/// The members of [`SHARE_GROUP`] whose accounts have uid 1000 and up and
/// are not `nobody`, from the text of `/etc/group` and `/etc/passwd`.
pub fn share_people(group: &str, passwd: &str) -> Vec<String> {
    let members: Vec<&str> = group
        .lines()
        .find_map(|line| {
            let fields: Vec<&str> = line.split(':').collect();
            (fields.len() == 4 && fields[0] == SHARE_GROUP).then(|| fields[3])
        })
        .map(|list| list.split(',').filter(|m| !m.is_empty()).collect())
        .unwrap_or_default();
    passwd
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(':');
            let name = fields.next()?;
            let uid: u32 = fields.nth(1)?.parse().ok()?;
            (uid >= 1000 && uid != 65534 && members.contains(&name)).then(|| name.to_owned())
        })
        .collect()
}

/// What an account Hearth creates carries in `/etc/passwd`'s comment
/// field, so Hearth deletes only accounts it made.
pub const ACCOUNT_MARK: &str = "Hearth account";
/// The home and shell of an account Hearth creates. A person can change
/// their own comment with `chfn`, but not their home, so all three mark it.
pub const ACCOUNT_HOME: &str = "/nonexistent";
pub const ACCOUNT_SHELL: &str = "/usr/sbin/nologin";

/// A name a person can have: in Hearth, in Samba and as a Unix account.
pub fn account_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 31
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// The accounts in `/etc/passwd`'s text, and of them the ones Hearth made.
pub fn passwd_accounts(passwd: &str) -> (Vec<String>, Vec<String>) {
    let mut all = Vec::new();
    let mut made = Vec::new();
    for line in passwd.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() < 7 || fields[0].is_empty() {
            continue;
        }
        all.push(fields[0].to_owned());
        if fields[4] == ACCOUNT_MARK && fields[5] == ACCOUNT_HOME && fields[6] == ACCOUNT_SHELL {
            made.push(fields[0].to_owned());
        }
    }
    (all, made)
}

/// Whether `name` can name a Samba share: letters, digits, spaces, `_`
/// and `-`, starting with a letter or digit, and not one of the sections
/// with a meaning of their own in `smb.conf`.
pub fn share_name(name: &str) -> bool {
    let shaped = name.len() <= 31
        && name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | '-'));
    let special = ["global", "homes", "printers", "print$", "ipc$"]
        .iter()
        .any(|s| name.eq_ignore_ascii_case(s));
    shaped && !special
}

/// Refuses a folder with anything in it, which a mount there would hide.
pub fn empty_or_missing(target: &Path) -> Result<(), String> {
    match std::fs::read_dir(target).map(|mut entries| entries.next().is_none()) {
        Ok(true) => Ok(()),
        Ok(false) => Err(format!(
            "{} is not empty, and mounting there would hide what is in it",
            target.display()
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(format!("{} is not a folder", target.display())),
    }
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
    fn unit_names_match_systemd_escape() {
        assert_eq!(
            unit_name(Path::new("/mnt/hearth/pool")),
            "mnt-hearth-pool.mount"
        );
        assert_eq!(unit_name(Path::new("/DATA")), "DATA.mount");
        assert_eq!(
            unit_name(Path::new("/mnt/my disk-1")),
            "mnt-my\\x20disk\\x2d1.mount"
        );
        assert_eq!(unit_name(Path::new("/.hidden")), "\\x2ehidden.mount");
    }

    #[test]
    fn a_pool_unit_reads_back_and_has_the_casaos_options() {
        let members = [
            PathBuf::from("/mnt/hearth/a"),
            PathBuf::from("/mnt/hearth/b"),
        ];
        let text = render_pool(Path::new("/DATA"), &members);
        assert_eq!(pool_members(&text), ["/mnt/hearth/a", "/mnt/hearth/b"]);
        assert!(text.contains("RequiresMountsFor=/mnt/hearth/a /mnt/hearth/b\n"));
        let member = render_member(&members[0], "1234-ABCD", "exfat");
        assert!(!is_pool_unit(&member) && pool_members(&member).is_empty());
        assert!(member.contains("What=/dev/disk/by-uuid/1234-ABCD\n"));
        assert!(pool_members("[Mount]\nWhat=/x:/y\n").is_empty(), "not ours");
        // LocalStorage's OpenAPI `Merge` example, all of it.
        let options = text
            .lines()
            .find_map(|l| l.strip_prefix("Options="))
            .unwrap();
        for wanted in
            "defaults,allow_other,category.create=mfs,moveonenospc=true,minfreespace=1M".split(',')
        {
            assert!(options.split(',').any(|o| o == wanted), "{wanted}");
        }
    }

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
        assert!(data_partition("0FC63DAF-8483-4772-8E79-3D69D8477DE4") && data_partition("0x83"));
        // BIOS boot, EFI system: never formatted, however empty they look.
        assert!(!data_partition("21686148-6449-6e6f-744e-656564454649"));
        assert!(!data_partition("c12a7328-f81f-11d2-ba4b-00a0c93ec93b"));
        assert!(!data_partition(""));
    }

    #[test]
    fn share_people_and_names() {
        let group = "hearth-share:x:1001:alice,bob,root,svc\nusers:x:100:carol\n";
        let passwd = "root:x:0:0::/root:/bin/sh\nalice:x:1000:1000::/home/alice:/bin/sh\nbob:x:1001:1001::/home/bob:/bin/sh\nsvc:x:998:998::/:/sbin/nologin\ncarol:x:1002:1002::/:/bin/sh\n";
        assert_eq!(share_people(group, passwd), ["alice", "bob"]);
        assert!(share_people("", passwd).is_empty());
        assert!(share_name("Media") && share_name("my films-2"));
        assert!(account_name("alice") && account_name("a_b-1"));
        for bad in ["", "Alice", "1a", "-a", "a b", &"a".repeat(32)] {
            assert!(!account_name(bad), "{bad:?}");
        }
        let passwd =
            format!("{passwd}dana:x:1003:1003:{ACCOUNT_MARK}:/nonexistent:/usr/sbin/nologin\nerin:x:1004:1004:{ACCOUNT_MARK}:/home/erin:/bin/sh\n");
        let (all, made) = passwd_accounts(&passwd);
        assert!(all.contains(&"root".to_owned()) && all.contains(&"dana".to_owned()));
        assert_eq!(made, ["dana"], "erin set the comment herself with chfn");
        for bad in ["", "global", "IPC$", " x", "a]\n[b", "x/y"] {
            assert!(!share_name(bad), "{bad:?}");
        }
    }
}
