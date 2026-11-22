//! What a request may do, decided against the machine as the helper reads
//! it now. A request names an operation and its fields; it never names a
//! program or carries unit or config text. Each operation becomes a list of
//! [`Step`]s with programs from a fixed table and argument lists built here.

use std::path::{Component, Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

/// Where Hearth mounts things, besides the data root.
pub const MOUNT_BASE: &str = "/mnt/hearth";
/// Systemd units the helper writes.
pub const UNIT_DIR: &str = "/etc/systemd/system";
/// The first line of every unit the helper writes, so it knows its own.
pub const UNIT_MARK: &str = "# Written by hearth-priv. Changes are replaced.";
/// The Samba file the helper owns, and the one line that includes it.
pub const SAMBA_FILE: &str = "/etc/samba/hearth.conf";
pub const SAMBA_MAIN: &str = "/etc/samba/smb.conf";
pub const SAMBA_INCLUDE: &str = "include = /etc/samba/hearth.conf";
pub const FUSE_CONF: &str = "/etc/fuse.conf";

const FILESYSTEMS: [&str; 8] = [
    "ext4", "xfs", "btrfs", "vfat", "exfat", "ntfs", "nfs", "cifs",
];
const MOUNT_OPTIONS: [&str; 6] = ["defaults", "ro", "rw", "noexec", "nosuid", "nodev"];
/// What a pool is mounted with: mergerfs's own defaults for a home pool.
const POOL_OPTIONS: &str =
    "defaults,allow_other,category.create=mfs,moveonenospc=true,minfreespace=1M";

/// One request. Unknown operations and unknown fields are refused; the
/// operations without fields are empty struct variants so that holds for
/// them too.
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Mount {
        source: String,
        target: String,
        fstype: String,
        #[serde(default)]
        options: Vec<String>,
    },
    Umount {
        target: String,
    },
    /// Every pool Hearth wants; units for pools not named are removed.
    WriteMount {
        pools: Vec<Pool>,
    },
    /// Every share Hearth wants, written whole to the helper's own file.
    SambaConf {
        shares: Vec<Share>,
    },
    Smbpasswd {
        username: String,
        password: String,
    },
    Smbcontrol {},
    MkfsExt4 {
        device: String,
        /// The device path again, typed by the admin (decision 13).
        confirm: String,
    },
    Power {
        action: String,
    },
    DaemonReload {},
    RestartUnit {
        unit: String,
    },
    FuseAllowOther {},
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pool {
    pub mount_point: String,
    pub members: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Share {
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub users: Vec<String>,
    #[serde(default)]
    pub read_only: bool,
}

/// The programs the helper may run. A step names one of these, never a
/// path; the helper finds it with kit's `find`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Program {
    Mount,
    Umount,
    Smbpasswd,
    Smbcontrol,
    MkfsExt4,
    Systemctl,
}

impl Program {
    pub fn name(self) -> &'static str {
        match self {
            Program::Mount => "mount",
            Program::Umount => "umount",
            Program::Smbpasswd => "smbpasswd",
            Program::Smbcontrol => "smbcontrol",
            Program::MkfsExt4 => "mkfs.ext4",
            Program::Systemctl => "systemctl",
        }
    }
}

/// One thing the helper does.
#[derive(Debug, PartialEq)]
pub enum Step {
    Run {
        program: Program,
        args: Vec<String>,
        /// Sent on standard input and never logged (a password).
        stdin: Option<String>,
    },
    Mkdir(PathBuf),
    Write {
        path: PathBuf,
        text: String,
    },
    /// Writes these pool units and removes the helper's units not named.
    SyncPools {
        units: Vec<(String, String)>,
    },
    /// Adds `line` to the end of `path` unless a line already equals it.
    AddLine {
        path: PathBuf,
        line: String,
    },
}

impl Step {
    /// What the step does, for the log. Standard input is left out.
    pub fn describe(&self) -> String {
        match self {
            Step::Run { program, args, .. } => {
                format!("run {} {}", program.name(), args.join(" "))
            }
            Step::Mkdir(path) => format!("create {}", path.display()),
            Step::Write { path, .. } => format!("write {}", path.display()),
            Step::SyncPools { units } => format!(
                "write pool units {}",
                units
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Step::AddLine { path, line } => format!("add \"{line}\" to {}", path.display()),
        }
    }
}

/// `/etc/hearth/helper.conf`, written by the installer as root.
#[derive(Debug, Default, PartialEq)]
pub struct Conf {
    pub data_root: Option<PathBuf>,
    pub stacks: Option<PathBuf>,
    pub allow_power: bool,
}

impl Conf {
    /// `key = value` lines; `#` starts a comment. Unknown keys are ignored.
    pub fn parse(text: &str) -> Conf {
        let mut conf = Conf::default();
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "data_root" if value.starts_with('/') => conf.data_root = Some(value.into()),
                "stacks" if value.starts_with('/') => conf.stacks = Some(value.into()),
                "allow_power" => conf.allow_power = value == "true",
                _ => {}
            }
        }
        conf
    }
}

/// The machine as the helper just read it.
pub struct Machine {
    /// `lsblk --json --paths --output NAME,TYPE,FSTYPE,MOUNTPOINTS`.
    pub lsblk: Value,
    /// `findmnt --json --list --output TARGET,SOURCE,FSTYPE`.
    pub findmnt: Value,
    pub conf: Conf,
    /// The units in [`UNIT_DIR`] that carry [`UNIT_MARK`].
    pub own_units: Vec<String>,
}

/// One block device from lsblk.
struct Block {
    name: String,
    kind: String,
    mounted: bool,
    children: bool,
}

impl Machine {
    fn blocks(&self) -> Vec<Block> {
        fn walk(devices: &Value, out: &mut Vec<Block>) {
            for device in devices.as_array().into_iter().flatten() {
                // Newer lsblk lists `mountpoints`, older `mountpoint`.
                let mounted = device["mountpoints"]
                    .as_array()
                    .is_some_and(|points| points.iter().any(|p| p.is_string()))
                    || device["mountpoint"].is_string();
                let children = &device["children"];
                out.push(Block {
                    name: device["name"].as_str().unwrap_or_default().to_owned(),
                    kind: device["type"].as_str().unwrap_or_default().to_owned(),
                    mounted,
                    children: children.as_array().is_some_and(|c| !c.is_empty()),
                });
                walk(children, out);
            }
        }
        let mut out = Vec::new();
        walk(&self.lsblk["blockdevices"], &mut out);
        out
    }

    fn mounted_at(&self, target: &Path) -> bool {
        self.findmnt["filesystems"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|fs| fs["target"].as_str().map(Path::new) == Some(target))
    }
}

/// A field that becomes part of an argument: no NUL, no line break, no
/// leading `-` (it would read as an option), no `..`.
fn plain(what: &str, value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.contains(['\0', '\n', '\r'])
        || value.starts_with('-')
        || value.split('/').any(|part| part == "..")
    {
        return Err(format!("{what} is not allowed: {value:?}"));
    }
    Ok(())
}

/// A user name Samba and rclone units may carry.
fn username(value: &str) -> Result<(), String> {
    let mut chars = value.chars();
    let ok = value.len() <= 31
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if ok {
        Ok(())
    } else {
        Err(format!("{value:?} is not a user name Hearth allows"))
    }
}

/// An absolute path, made real: the path itself if it exists, else its
/// existing parent plus the last name. Links are resolved, so a link
/// cannot lead somewhere the prefix check would not allow.
fn real(what: &str, value: &str) -> Result<PathBuf, String> {
    plain(what, value)?;
    let path = Path::new(value);
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(format!("{what} must be a full path: {value}"));
    }
    if let Ok(found) = path.canonicalize() {
        return Ok(found);
    }
    let name = path
        .file_name()
        .ok_or_else(|| format!("{what} needs a name"))?;
    let parent = path
        .parent()
        .and_then(|p| p.canonicalize().ok())
        .ok_or_else(|| format!("the folder for {value} does not exist"))?;
    Ok(parent.join(name))
}

/// Whether Hearth may mount at, or unmount, `path`: strictly inside
/// [`MOUNT_BASE`], or the data root or inside it.
fn mount_place(conf: &Conf, path: &Path) -> bool {
    (path.starts_with(MOUNT_BASE) && path != Path::new(MOUNT_BASE))
        || conf
            .data_root
            .as_deref()
            .is_some_and(|root| path.starts_with(root))
}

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

fn render_pool(mount_point: &Path, members: &[PathBuf]) -> String {
    let what: Vec<String> = members.iter().map(|m| m.display().to_string()).collect();
    format!(
        "{UNIT_MARK}\n[Unit]\nDescription=Hearth pool at {where_}\n\n[Mount]\nWhat={what}\nWhere={where_}\nType=fuse.mergerfs\nOptions={POOL_OPTIONS}\n\n[Install]\nWantedBy=multi-user.target\n",
        where_ = mount_point.display(),
        what = what.join(":"),
    )
}

fn render_samba(shares: &[(String, PathBuf, Vec<String>, bool)]) -> String {
    let mut text = String::from("# Written by hearth-priv. Changes are replaced.\n");
    for (name, path, users, read_only) in shares {
        text.push_str(&format!(
            "\n[{name}]\n   path = {}\n   browseable = yes\n   read only = {}\n",
            path.display(),
            if *read_only { "yes" } else { "no" }
        ));
        if !users.is_empty() {
            text.push_str(&format!("   valid users = {}\n", users.join(" ")));
        }
    }
    text
}

/// Turns a request into steps, or says why it is refused.
pub fn plan(request: Request, machine: &Machine) -> Result<Vec<Step>, String> {
    let conf = &machine.conf;
    let run = |program, args: Vec<&str>| Step::Run {
        program,
        args: args.into_iter().map(str::to_owned).collect(),
        stdin: None,
    };
    Ok(match request {
        Request::Mount {
            source,
            target,
            fstype,
            options,
        } => {
            if !FILESYSTEMS.contains(&fstype.as_str()) {
                return Err(format!("{fstype:?} is not a file system Hearth mounts"));
            }
            plain("the source", &source)?;
            match fstype.as_str() {
                "nfs" => {
                    let ok = source.split_once(":/").is_some_and(|(host, _)| {
                        !host.is_empty()
                            && host
                                .chars()
                                .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
                    });
                    if !ok || source.contains([',', ' ']) {
                        return Err(format!("{source:?} is not an NFS export (host:/path)"));
                    }
                }
                "cifs" => {
                    if !source.starts_with("//") || source.contains([',', ' ']) {
                        return Err(format!("{source:?} is not a share (//host/name)"));
                    }
                }
                _ => {
                    let known = machine
                        .blocks()
                        .iter()
                        .any(|block| block.name == source && source.starts_with("/dev/"));
                    if !known {
                        return Err(format!("{source} is not a disk this machine lists"));
                    }
                }
            }
            for option in &options {
                if !MOUNT_OPTIONS.contains(&option.as_str()) {
                    return Err(format!("the mount option {option:?} is not allowed"));
                }
            }
            let target = real("the mount point", &target)?;
            if !mount_place(conf, &target) {
                return Err(format!(
                    "{} is not under {MOUNT_BASE} or the data root",
                    target.display()
                ));
            }
            if machine.mounted_at(&target) {
                return Err(format!(
                    "something is already mounted at {}",
                    target.display()
                ));
            }
            let mut args = vec!["-t".to_owned(), fstype];
            if !options.is_empty() {
                args.extend(["-o".to_owned(), options.join(",")]);
            }
            // `--` ends the options, whatever the names look like.
            args.extend(["--".to_owned(), source, target.display().to_string()]);
            vec![
                Step::Mkdir(target),
                Step::Run {
                    program: Program::Mount,
                    args,
                    stdin: None,
                },
            ]
        }
        Request::Umount { target } => {
            let target = real("the mount point", &target)?;
            let protected = [
                Some(Path::new("/")),
                conf.stacks.as_deref(),
                conf.data_root.as_deref(),
            ];
            if protected.contains(&Some(target.as_path())) {
                return Err(format!("{} is not unmounted from Hearth", target.display()));
            }
            if !mount_place(conf, &target) {
                return Err(format!(
                    "{} is not under {MOUNT_BASE} or the data root",
                    target.display()
                ));
            }
            if !machine.mounted_at(&target) {
                return Err(format!("nothing is mounted at {}", target.display()));
            }
            let target = target.display().to_string();
            vec![run(Program::Umount, vec!["--", &target])]
        }
        Request::WriteMount { pools } => {
            let mut units = Vec::new();
            for pool in pools {
                let point = real("the pool's mount point", &pool.mount_point)?;
                if !mount_place(conf, &point) {
                    return Err(format!(
                        "{} is not under {MOUNT_BASE} or the data root",
                        point.display()
                    ));
                }
                if pool.members.len() < 2 {
                    return Err("A pool needs at least two members.".into());
                }
                let mut members = Vec::new();
                for member in &pool.members {
                    let path = real("a pool member", member)?;
                    // mergerfs splits its list on ':' and options on ','.
                    let text = path.to_string_lossy();
                    if !path.is_dir() || text.contains([':', ',', '=', ' ']) {
                        return Err(format!("{member} cannot be a pool member"));
                    }
                    if !mount_place(conf, &path) || path.starts_with(&point) {
                        return Err(format!("{member} cannot be a member of this pool"));
                    }
                    members.push(path);
                }
                units.push((unit_name(&point), render_pool(&point, &members)));
            }
            vec![Step::SyncPools { units }]
        }
        Request::SambaConf { shares } => {
            let mut checked = Vec::new();
            for share in shares {
                let name_ok = share.name.len() <= 31
                    && share
                        .name
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphanumeric())
                    && share
                        .name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | '-'));
                if !name_ok || share.name.eq_ignore_ascii_case("global") {
                    return Err(format!(
                        "{:?} is not a share name Hearth allows",
                        share.name
                    ));
                }
                let path = real("a share's folder", &share.path)?;
                if !path.is_dir() {
                    return Err(format!("{} is not a folder", share.path));
                }
                for user in &share.users {
                    username(user)?;
                }
                checked.push((share.name, path, share.users, share.read_only));
            }
            vec![
                Step::Write {
                    path: SAMBA_FILE.into(),
                    text: render_samba(&checked),
                },
                Step::AddLine {
                    path: SAMBA_MAIN.into(),
                    line: SAMBA_INCLUDE.into(),
                },
            ]
        }
        Request::Smbpasswd {
            username: user,
            password,
        } => {
            username(&user)?;
            if password.is_empty() || password.contains(['\0', '\n', '\r']) {
                return Err("That password cannot be used.".into());
            }
            // `-s` reads the password twice from standard input.
            vec![Step::Run {
                program: Program::Smbpasswd,
                args: vec!["-a".into(), "-s".into(), user],
                stdin: Some(format!("{password}\n{password}\n")),
            }]
        }
        Request::Smbcontrol {} => vec![run(Program::Smbcontrol, vec!["all", "reload-config"])],
        Request::MkfsExt4 { device, confirm } => {
            plain("the device", &device)?;
            if confirm != device {
                return Err("Type the device path exactly to confirm formatting it.".into());
            }
            let blocks = machine.blocks();
            let block = blocks
                .iter()
                .find(|b| b.name == device && device.starts_with("/dev/"))
                .ok_or_else(|| format!("{device} is not a disk this machine lists"))?;
            if block.kind != "part" || block.mounted || block.children {
                return Err(format!(
                    "{device} is not an unused partition, so it is not formatted"
                ));
            }
            vec![run(Program::MkfsExt4, vec!["-F", "--", &device])]
        }
        Request::Power { action } => {
            if !conf.allow_power {
                return Err(
                    "Power is off in /etc/hearth/helper.conf (allow_power = true turns it on)."
                        .into(),
                );
            }
            match action.as_str() {
                "reboot" | "poweroff" => vec![run(Program::Systemctl, vec![&action])],
                _ => return Err(format!("{action:?} is not a power action")),
            }
        }
        Request::DaemonReload {} => vec![run(Program::Systemctl, vec!["daemon-reload"])],
        Request::RestartUnit { unit } => {
            let rclone = unit
                .strip_prefix("rclone@")
                .and_then(|rest| rest.strip_suffix(".service"))
                .is_some_and(|name| username(name).is_ok());
            let own = machine.own_units.contains(&unit);
            if !(unit == "hearthd.service" || rclone || own) {
                return Err(format!("{unit:?} is not a unit Hearth restarts"));
            }
            vec![run(Program::Systemctl, vec!["restart", "--", &unit])]
        }
        Request::FuseAllowOther {} => vec![Step::AddLine {
            path: FUSE_CONF.into(),
            line: "user_allow_other".into(),
        }],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn machine() -> Machine {
        Machine {
            lsblk: json!({ "blockdevices": [
                { "name": "/dev/sda", "type": "disk", "fstype": null, "mountpoints": [null], "children": [
                    { "name": "/dev/sda1", "type": "part", "fstype": "ext4", "mountpoints": ["/"] },
                    { "name": "/dev/sda2", "type": "part", "fstype": null, "mountpoints": [null] }
                ]},
                { "name": "/dev/sdb1", "type": "part", "fstype": "ext4", "mountpoint": null }
            ]}),
            findmnt: json!({ "filesystems": [
                { "target": "/", "source": "/dev/sda1", "fstype": "ext4" },
                { "target": "/tmp", "source": "tmpfs", "fstype": "tmpfs" }
            ]}),
            conf: Conf {
                data_root: Some("/tmp".into()),
                stacks: None,
                allow_power: false,
            },
            own_units: vec!["mnt-hearth-pool.mount".into()],
        }
    }

    fn ask(json: Value) -> Result<Vec<Step>, String> {
        let request: Request = serde_json::from_value(json).map_err(|e| e.to_string())?;
        plan(request, &machine())
    }

    #[test]
    fn unknown_ops_and_fields_are_refused() {
        assert!(ask(json!({ "op": "shell", "command": "id" })).is_err());
        assert!(ask(json!({ "op": "smbcontrol", "program": "/bin/sh" })).is_err());
        assert!(ask(json!({ "op": "power", "action": "reboot", "args": ["now"] })).is_err());
    }

    #[test]
    fn a_mount_source_must_be_a_listed_disk() {
        let mount = |source: &str| {
            ask(json!({ "op": "mount", "source": source, "target": "/tmp/usb", "fstype": "ext4" }))
        };
        for bad in [
            "/etc/passwd",
            "/dev/../etc/passwd",
            "-oremount",
            "/dev/sdz9",
        ] {
            assert!(mount(bad).is_err(), "{bad} must be refused");
        }
        let steps = mount("/dev/sdb1").unwrap();
        assert_eq!(
            steps[1],
            Step::Run {
                program: Program::Mount,
                args: ["-t", "ext4", "--", "/dev/sdb1", "/tmp/usb"]
                    .map(String::from)
                    .to_vec(),
                stdin: None,
            }
        );
    }

    #[test]
    fn mount_options_and_places_are_checked() {
        let mount = |options: Value, target: &str, fstype: &str| {
            ask(
                json!({ "op": "mount", "source": "/dev/sdb1", "target": target, "fstype": fstype, "options": options }),
            )
        };
        assert!(mount(json!(["suid"]), "/tmp/usb", "ext4").is_err());
        assert!(mount(json!(["ro,suid"]), "/tmp/usb", "ext4").is_err());
        assert!(mount(json!(["nosuid", "ro"]), "/tmp/usb", "ext4").is_ok());
        assert!(mount(json!([]), "/etc", "ext4").is_err());
        assert!(mount(json!([]), "/tmp/../etc", "ext4").is_err());
        assert!(mount(json!([]), "/tmp/usb", "proc").is_err());
        // Something is already mounted at the data root itself here.
        assert!(mount(json!([]), "/tmp", "ext4").is_err());
        assert!(ask(
            json!({ "op": "mount", "source": "nas:/export", "target": "/tmp/nfs", "fstype": "nfs" })
        )
        .is_ok());
        assert!(ask(
            json!({ "op": "mount", "source": "/dev/sdb1", "target": "/tmp/nfs", "fstype": "nfs" })
        )
        .is_err());
    }

    #[test]
    fn unmount_refuses_the_root_and_the_data_root() {
        assert!(ask(json!({ "op": "umount", "target": "/" })).is_err());
        assert!(ask(json!({ "op": "umount", "target": "/tmp" })).is_err());
        assert!(ask(json!({ "op": "umount", "target": "/tmp/not-mounted" })).is_err());
    }

    #[test]
    fn a_pool_unit_is_rendered_by_the_helper() {
        let dir = std::env::temp_dir().join(format!("hearth-priv-pool-{}", std::process::id()));
        for d in ["a", "b", "pool"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        let dir = dir.canonicalize().unwrap();
        let p = |d: &str| dir.join(d).display().to_string();
        let steps = ask(json!({ "op": "write_mount", "pools": [
            { "mount_point": p("pool"), "members": [p("a"), p("b")] }
        ]}))
        .unwrap();
        let Step::SyncPools { units } = &steps[0] else {
            panic!()
        };
        assert_eq!(units[0].0, unit_name(&dir.join("pool")));
        assert!(units[0].1.starts_with(UNIT_MARK));
        assert!(units[0].1.contains(&format!("What={}:{}", p("a"), p("b"))));
        assert!(ask(json!({ "op": "write_mount", "pools": [
            { "mount_point": p("pool"), "members": [p("a"), "/etc"] }
        ]}))
        .is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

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
    fn samba_and_passwords_are_checked_and_never_logged() {
        assert!(ask(
            json!({ "op": "samba_conf", "shares": [{ "name": "media", "path": "/tmp" }] })
        )
        .is_ok());
        for name in ["global", "x]\n[evil", ""] {
            assert!(ask(
                json!({ "op": "samba_conf", "shares": [{ "name": name, "path": "/tmp" }] })
            )
            .is_err());
        }
        assert!(ask(json!({ "op": "samba_conf", "shares": [{ "name": "m", "path": "/tmp", "users": ["Root"] }] })).is_err());
        let steps =
            ask(json!({ "op": "smbpasswd", "username": "alex", "password": "hunter2 secret" }))
                .unwrap();
        assert!(!steps[0].describe().contains("hunter2"));
        assert!(ask(json!({ "op": "smbpasswd", "username": "-alex", "password": "x" })).is_err());
    }

    #[test]
    fn formatting_needs_an_unused_partition_and_its_name_again() {
        let mkfs = |device: &str, confirm: &str| {
            ask(json!({ "op": "mkfs_ext4", "device": device, "confirm": confirm }))
        };
        assert!(mkfs("/dev/sda2", "/dev/sda2").is_ok());
        assert!(mkfs("/dev/sda2", "/dev/sda").is_err());
        assert!(mkfs("/dev/sda1", "/dev/sda1").is_err(), "mounted");
        assert!(
            mkfs("/dev/sda", "/dev/sda").is_err(),
            "a whole disk with partitions"
        );
    }

    #[test]
    fn power_needs_the_helper_conf_and_units_are_allow_listed() {
        assert!(ask(json!({ "op": "power", "action": "reboot" })).is_err());
        let mut m = machine();
        m.conf.allow_power = true;
        let power = |action: &str| {
            plan(
                serde_json::from_value(json!({ "op": "power", "action": action })).unwrap(),
                &m,
            )
        };
        assert!(power("reboot").is_ok() && power("poweroff").is_ok());
        assert!(power("halt").is_err());
        for unit in [
            "hearthd.service",
            "rclone@alex.service",
            "mnt-hearth-pool.mount",
        ] {
            assert!(
                ask(json!({ "op": "restart_unit", "unit": unit })).is_ok(),
                "{unit}"
            );
        }
        for unit in [
            "docker.service",
            "kiri.service",
            "rclone@../x.service",
            "sshd.service",
        ] {
            assert!(
                ask(json!({ "op": "restart_unit", "unit": unit })).is_err(),
                "{unit}"
            );
        }
    }

    #[test]
    fn the_conf_file_is_read() {
        let conf = Conf::parse(
            "data_root = /DATA\n# allow_power = true\nallow_power=true\nstacks = relative\n",
        );
        assert_eq!(
            conf,
            Conf {
                data_root: Some("/DATA".into()),
                stacks: None,
                allow_power: true
            }
        );
    }
}
