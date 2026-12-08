//! What a request may do, decided against the machine as the helper reads
//! it now. A request names an operation and its fields; it never names a
//! program or carries unit or config text. Each operation becomes a list of
//! [`Step`]s with programs from a fixed table and argument lists built here.

use std::path::{Component, Path, PathBuf};

use hearth_kit::places::{
    self, render_member, render_pool, unit_name, LOCAL_FS, MOUNT_BASE, REMOTE_FS,
};
pub use hearth_kit::places::{UNIT_DIR, UNIT_MARK};
use serde::Deserialize;
use serde_json::Value;

/// The engines that must not start their containers before the pools are
/// mounted, and the name of the drop-in that says so.
pub const ENGINE_UNITS: [&str; 2] = ["docker.service", "kiri.service"];
pub const POOL_DROPIN: &str = "hearth-pool.conf";
/// The Samba file the helper owns, and the one line that includes it.
pub const SAMBA_FILE: &str = "/etc/samba/hearth.conf";
pub const SAMBA_MAIN: &str = "/etc/samba/smb.conf";
pub const SAMBA_INCLUDE: &str = "include = /etc/samba/hearth.conf";
pub const FUSE_CONF: &str = "/etc/fuse.conf";
/// The nginx file the helper owns: one `server` per app name. It starts
/// with [`UNIT_MARK`], and a file there without it is never replaced.
pub const PROXY_FILE: &str = "/etc/nginx/conf.d/hearth-apps.conf";
/// More names than any one server runs apps.
pub const MAX_SITES: usize = 500;

/// Where the helper unpacks a release: on disk, not in /run's memory, in a
/// folder only root can enter.
pub const UNPACK_DIR: &str = "/var/lib/hearth-priv/update";
/// What an update replaces, and the top folder in the release tarball that
/// holds the new copies.
pub const INSTALLED: [(&str, &str); 3] = [
    ("hearthd", places::INSTALL_BIN),
    ("web", "/usr/local/share/hearth/web"),
    ("catalog", "/usr/local/share/hearth/catalog"),
];
pub const RELEASE_TOP: &str = "hearth";

const MOUNT_OPTIONS: [&str; 6] = ["defaults", "ro", "rw", "noexec", "nosuid", "nodev"];
/// File systems whose folders a server elsewhere controls: their owner and
/// mode say nothing about who can swap them.
const REMOTE: [&str; 5] = ["nfs", "nfs4", "cifs", "smb3", "fuse"];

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
        /// A remote share's login, for `cifs` only. The password reaches
        /// mount.cifs in its environment, never on a command line.
        #[serde(default)]
        username: Option<String>,
        #[serde(default)]
        password: Option<String>,
        /// The user and group a `cifs` share's files show as, so the
        /// account that asked can read and write them.
        #[serde(default)]
        owner: Option<(u32, u32)>,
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
        /// Whether to add the options Macs want (Samba's `fruit` module).
        #[serde(default)]
        mac: bool,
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
    /// Makes sure a person has an account Samba can use: creates it, in
    /// the share group and unable to log in, when there is none.
    AddPerson {
        username: String,
    },
    /// Takes a person's Samba password and account away, when Hearth made
    /// the account. Anyone else's account, and its Samba password, stay.
    RemovePerson {
        username: String,
    },
    /// Turns USB auto-mount on or off: devmon, from the udevil package,
    /// running as `hearth` (what CasaOS's installer sets up).
    UsbAutomount {
        enable: bool,
    },
    /// Mounts a cloud drive through `rclone@<name>.service`, enabled so it
    /// returns after a reboot, or unmounts it and disables the unit.
    CloudMount {
        name: String,
        mount: bool,
    },
    /// Lets FUSE mounts be read by other users (`user_allow_other` in
    /// /etc/fuse.conf), so Samba and containers see a cloud drive.
    FuseAllowOther {},
    /// Installs the release hearthd left at `UPDATE_FILE` in
    /// `INSTALL_DATA` (kit's `places`) over
    /// [`INSTALLED`], keeping each old copy as `.prev`, and restarts
    /// `hearthd.service`. The helper itself is not replaced: only the
    /// installer does that.
    UpdateHearth {},
    /// Every app name Hearth wants, written whole to [`PROXY_FILE`] under
    /// the conf file's `app_domain`, checked with `nginx -t` and loaded.
    AppSites {
        sites: Vec<Site>,
    },
}

impl Request {
    /// Whether this changes disks, mounts, shares or the accounts Samba
    /// uses, which `allow_mount` in the conf file must allow.
    fn storage(&self) -> bool {
        matches!(
            self,
            Request::Mount { .. }
                | Request::Umount { .. }
                | Request::WriteMount { .. }
                | Request::SambaConf { .. }
                | Request::Smbpasswd { .. }
                | Request::Smbcontrol {}
                | Request::MkfsExt4 { .. }
                | Request::AddPerson { .. }
                | Request::RemovePerson { .. }
                | Request::UsbAutomount { .. }
                | Request::CloudMount { .. }
                | Request::FuseAllowOther {}
        )
    }
}

/// The devmon instance that mounts USB disks for Hearth.
pub const DEVMON_UNIT: &str = "devmon@hearth.service";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pool {
    pub mount_point: String,
    pub members: Vec<String>,
}

/// One app name: `<name>.<app_domain>` is passed to the app's port on
/// this machine.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Site {
    pub name: String,
    pub port: u16,
    /// The app itself answers with TLS.
    #[serde(default)]
    pub https: bool,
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
    /// Open to anyone on the network, without a password.
    #[serde(default)]
    pub guest: bool,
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
    Udevadm,
    Groupadd,
    Useradd,
    Userdel,
    Passwd,
    Tar,
    Nginx,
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
            Program::Udevadm => "udevadm",
            Program::Groupadd => "groupadd",
            Program::Useradd => "useradd",
            Program::Userdel => "userdel",
            Program::Passwd => "passwd",
            Program::Tar => "tar",
            Program::Nginx => "nginx",
        }
    }
}

/// A secret a program needs, handed over where `ps` cannot show it.
#[derive(Debug, PartialEq)]
pub enum Secret {
    Stdin(String),
    /// An environment variable of the program alone.
    Env(&'static str, String),
}

/// One thing the helper does.
#[derive(Debug, PartialEq)]
pub enum Step {
    Run {
        program: Program,
        args: Vec<String>,
        /// Never logged, and never in the argument list.
        secret: Option<Secret>,
    },
    Mkdir(PathBuf),
    Write {
        path: PathBuf,
        text: String,
    },
    /// Writes these pool and member units and removes the helper's mount
    /// units not named.
    SyncPools {
        units: Vec<(String, String)>,
    },
    /// Writes `requires` as a drop-in for each of [`ENGINE_UNITS`], or
    /// removes the helper's drop-ins when there is no pool.
    PoolDropins {
        requires: Option<String>,
    },
    /// Adds `line` to the end of `path` unless a line already equals it.
    AddLine {
        path: PathBuf,
        line: String,
    },
    /// Copies the regular file `archive` (never through a symlink) into
    /// `into`, a new folder only root can enter, as `release.tar.gz`.
    TakeArchive {
        archive: PathBuf,
        into: PathBuf,
    },
    /// Copies `from` over `to` (a file or a folder, refusing symlinks),
    /// keeping what was there as `to.prev`.
    Replace {
        from: PathBuf,
        to: PathBuf,
    },
    /// Checks that each of [`INSTALLED`] is in the unpacked release, as a
    /// file or folder like the one it replaces, holding nothing but plain
    /// files and folders, so no replacement starts that cannot finish.
    CheckRelease,
    /// Removes [`UNPACK_DIR`]. The helper also does this when an update
    /// fails partway.
    ClearUnpacked,
    /// Writes `text` to [`PROXY_FILE`] and has `nginx -t` check the whole
    /// configuration; when it fails, puts back what was there before.
    ProxyFile {
        text: String,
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
            Step::PoolDropins { requires } => match requires {
                Some(_) => format!("write {POOL_DROPIN} for {}", ENGINE_UNITS.join(", ")),
                None => format!("remove {POOL_DROPIN} from {}", ENGINE_UNITS.join(", ")),
            },
            Step::SyncPools { units } => format!(
                "write pool units {}",
                units
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Step::AddLine { path, line } => format!("add \"{line}\" to {}", path.display()),
            Step::TakeArchive { archive, into } => {
                format!("copy {} into {}", archive.display(), into.display())
            }
            Step::Replace { from, to } => {
                format!("replace {} with {}", to.display(), from.display())
            }
            Step::CheckRelease => "check the unpacked release".into(),
            Step::ClearUnpacked => format!("remove {UNPACK_DIR}"),
            Step::ProxyFile { .. } => format!("write {PROXY_FILE} and check it with nginx -t"),
        }
    }
}

/// `/etc/hearth/helper.conf`, written by the installer as root.
#[derive(Debug, Default, PartialEq)]
pub struct Conf {
    pub data_root: Option<PathBuf>,
    pub stacks: Option<PathBuf>,
    pub allow_power: bool,
    /// Disks, mounts, pools, shares and Samba accounts.
    pub allow_mount: bool,
    /// Installing a release hearthd downloaded and checked.
    pub allow_update: bool,
    /// Giving each app a name in nginx, under `app_domain`.
    pub allow_proxy: bool,
    /// The domain app names go under, as written; checked when used.
    pub app_domain: Option<String>,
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
                "allow_mount" => conf.allow_mount = value == "true",
                "allow_update" => conf.allow_update = value == "true",
                "allow_proxy" => conf.allow_proxy = value == "true",
                "app_domain" if !value.is_empty() => conf.app_domain = Some(value.into()),
                _ => {}
            }
        }
        conf
    }
}

/// The machine as the helper just read it.
pub struct Machine {
    /// `lsblk --json --paths --output NAME,TYPE,FSTYPE,UUID,PARTTYPE,MOUNTPOINTS`.
    pub lsblk: Value,
    /// `findmnt --json --list --output TARGET,SOURCE,FSTYPE`.
    pub findmnt: Value,
    pub conf: Conf,
    /// The units in [`UNIT_DIR`] that carry [`UNIT_MARK`].
    pub own_units: Vec<String>,
    /// The `.mount` units in [`UNIT_DIR`] that someone else wrote.
    pub foreign_units: Vec<String>,
    /// The helper's own pool units, each with its members.
    pub pools: Vec<(String, Vec<String>)>,
    /// Accounts in the `hearth-share` group with uid 1000 and up: the only
    /// names Samba may grant or set a password for. The admin decides who
    /// is in the group; `hearth` cannot reset anyone else's password.
    pub users: Vec<String>,
    /// Whether a folder can be changed by root alone: not a link, owned by
    /// root, writable by nobody else. Every folder above a path the
    /// helper mounts at, mounts, shares or pools must be, so `hearth`
    /// cannot swap one for a link between the check and the use.
    pub root_only: fn(&Path) -> bool,
    /// Whether `udevil` and `devmon` are installed.
    pub usb_tools: bool,
    /// Every account in `/etc/passwd`, and those Hearth made.
    pub accounts: Vec<String>,
    pub made: Vec<String>,
    /// The accounts Samba has a password for (`pdbedit -L`).
    pub samba_users: Vec<String>,
    /// Whether nginx is installed, with its `conf.d` folder.
    pub nginx: bool,
    /// What [`PROXY_FILE`] holds, if it exists; empty if it cannot be read.
    pub proxy_file: Option<String>,
}

/// One block device from lsblk.
struct Block {
    name: String,
    kind: String,
    /// The file system or signature on it (`crypto_LUKS`, `swap`...).
    fstype: Option<String>,
    uuid: Option<String>,
    parttype: String,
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
                    fstype: device["fstype"]
                        .as_str()
                        .filter(|f| !f.is_empty())
                        .map(str::to_owned),
                    uuid: device["uuid"]
                        .as_str()
                        .filter(|u| !u.is_empty())
                        .map(str::to_owned),
                    parttype: device["parttype"].as_str().unwrap_or_default().to_owned(),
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

    /// Whether `path` lies on a file system a remote server controls.
    fn on_remote(&self, path: &Path) -> bool {
        self.findmnt["filesystems"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|fs| fs["target"].as_str().is_some_and(|t| path.starts_with(t)))
            .max_by_key(|fs| fs["target"].as_str().map_or(0, str::len))
            .and_then(|fs| fs["fstype"].as_str())
            .is_some_and(|kind| {
                let base = kind.split('.').next().unwrap_or(kind);
                REMOTE.contains(&base)
            })
    }

    /// The type of what is mounted at `target`, the latest mount there.
    fn fstype_at(&self, target: &Path) -> Option<&str> {
        self.mount_at(target, "fstype")
    }

    /// A field of the latest mount at `target`.
    fn mount_at(&self, target: &Path, field: &str) -> Option<&str> {
        self.findmnt["filesystems"]
            .as_array()?
            .iter()
            .rev()
            .find(|fs| fs["target"].as_str().map(Path::new) == Some(target))
            .and_then(|fs| fs[field].as_str())
    }

    /// The pool `path` is a member of, if any.
    fn pool_of(&self, path: &Path) -> Option<&str> {
        self.pools
            .iter()
            .find(|(_, members)| members.iter().any(|m| Path::new(m) == path))
            .map(|(unit, _)| unit.as_str())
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

/// A user name Samba and rclone units may carry (kit's rule).
fn username(value: &str) -> Result<(), String> {
    if places::account_name(value) {
        Ok(())
    } else {
        Err(format!("{value:?} is not a user name Hearth allows"))
    }
}

/// An account Samba may use: a valid name in [`Machine::users`]. Root,
/// system accounts and people outside the group are refused, so a share or
/// a Samba password never grants what they can reach.
fn person(machine: &Machine, name: &str) -> Result<(), String> {
    username(name)?;
    if machine.users.iter().any(|u| u == name) {
        Ok(())
    } else {
        Err(format!(
            "{name} is not in the {} group, so Hearth does not share with it",
            places::SHARE_GROUP
        ))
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

/// Whether Hearth may pool, share, or unmount at `path` (kit's rule).
fn mount_place(conf: &Conf, path: &Path) -> bool {
    places::mount_place(conf.data_root.as_deref(), path)
}

/// Refuses a mount point that would hide something: it must be an empty
/// folder, or not exist yet. In the data root it must be one of the root's
/// own folders that already exists, so a mount never invents a folder apps
/// do not know.
fn empty_spot(conf: &Conf, target: &Path) -> Result<(), String> {
    let root = conf.data_root.as_deref();
    if !places::disk_place(root, target) {
        return Err(format!(
            "{} is not a folder in {MOUNT_BASE} or directly in the data root",
            target.display()
        ));
    }
    if target.parent() == root && !target.is_dir() {
        return Err(format!(
            "{} is not an existing folder in the data root",
            target.display()
        ));
    }
    places::empty_or_missing(target)
}

/// Refuses `path` unless every folder above it can be changed by root
/// alone, so what was checked is what gets used, and unless it is on a
/// local file system, where owner and mode mean that.
fn safe_place(machine: &Machine, path: &Path) -> Result<(), String> {
    if path.parent().is_some_and(|above| machine.on_remote(above)) {
        return Err(format!(
            "{} is on a network or FUSE file system, so Hearth cannot check it",
            path.display()
        ));
    }
    for above in path.ancestors().skip(1) {
        if !(machine.root_only)(above) {
            return Err(format!(
                "{} is inside {}, which someone other than root can change",
                path.display(),
                above.display()
            ));
        }
    }
    Ok(())
}

/// A path that goes into a unit or Samba file as it is: no `%`
/// (a systemd specifier), no `\` (a line continuation), no spaces or
/// control characters.
fn file_safe(what: &str, path: &Path) -> Result<(), String> {
    let text = path.to_string_lossy();
    if text
        .chars()
        .any(|c| c == '%' || c == '\\' || c.is_whitespace() || c.is_control())
    {
        return Err(format!(
            "{what} {text:?} has characters Hearth does not write into a unit"
        ));
    }
    Ok(())
}

/// Options from CasaOS's `InitSambaConfig` that Macs want: SMB2 at least,
/// and the `fruit` module for Finder's metadata.
const MAC_OPTIONS: &str = "   min protocol = SMB2\n   ea support = yes\n   vfs objects = fruit streams_xattr\n   fruit:metadata = stream\n   fruit:model = MacSamba\n   fruit:veto_appledouble = no\n   fruit:posix_rename = yes\n   fruit:zero_file_id = yes\n   fruit:wipe_intentionally_left_blank_rfork = yes\n   fruit:delete_empty_adfiles = yes\n";

/// The helper's Samba file, from shares already checked, each with its
/// folder's real path. It never sets `force user`: each person reads and
/// writes as themselves, and a guest as Samba's guest account.
pub fn render_samba(shares: &[Share], mac: bool) -> String {
    let mut text = String::from("# Written by hearth-priv. Changes are replaced.\n");
    let guests = shares.iter().any(|share| share.guest);
    if mac || guests {
        // Before the shares, so they take these as their defaults.
        text.push_str("\n[global]\n");
        if guests {
            text.push_str("   map to guest = bad user\n");
        }
        if mac {
            text.push_str(MAC_OPTIONS);
        }
    }
    for share in shares {
        let yes = |on: bool| if on { "yes" } else { "no" };
        text.push_str(&format!(
            "\n[{}]\n   path = {}\n   browseable = yes\n   read only = {}\n   guest ok = {}\n   invalid users = root\n   follow symlinks = no\n   wide links = no\n",
            share.name,
            share.path,
            yes(share.read_only),
            yes(share.guest),
        ));
        if !share.users.is_empty() {
            text.push_str(&format!("   valid users = {}\n", share.users.join(" ")));
        }
    }
    text
}

/// The variable that carries `Connection` for WebSockets. The machine's
/// own nginx files may define `$connection_upgrade` already, and a second
/// `map` of one name stops nginx, so this one is Hearth's own.
const PROXY_CONNECTION: &str = "$hearth_app_connection";

/// The helper's nginx file, from sites already checked: one `server` per
/// app, answering `<name>.<domain>` on port 80 and passing everything,
/// WebSockets and large uploads included, to the app on this machine. No
/// sites leaves the mark alone.
pub fn render_app_sites(sites: &[Site], domain: &str) -> String {
    let mut text = format!("{UNIT_MARK}\n");
    if sites.is_empty() {
        return text;
    }
    text.push_str(&format!(
        "# One name per Hearth app, under {domain}.\n\nmap $http_upgrade {PROXY_CONNECTION} {{\n    default upgrade;\n    ''      close;\n}}\n"
    ));
    for site in sites {
        let (scheme, tls) = if site.https {
            ("https", "        proxy_ssl_verify off;\n")
        } else {
            ("http", "")
        };
        text.push_str(&format!(
            "
server {{
    listen 80;
    listen [::]:80;
    server_name {name}.{domain};
    client_max_body_size 0;

    location / {{
        proxy_pass {scheme}://127.0.0.1:{port};
{tls}        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection {PROXY_CONNECTION};
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_read_timeout 86400;
        proxy_buffering off;
    }}
}}
",
            name = site.name,
            port = site.port,
        ));
    }
    text
}

/// Checks app names for [`PROXY_FILE`]: each one DNS label that fits
/// under `domain`, none twice, a real port, and not more than
/// [`MAX_SITES`].
fn check_sites(sites: &[Site], domain: &str) -> Result<(), String> {
    if sites.len() > MAX_SITES {
        return Err(format!("More than {MAX_SITES} app names were asked for."));
    }
    for (i, site) in sites.iter().enumerate() {
        if hearth_proto::app_host(&site.name, domain).is_none() {
            return Err(format!(
                "{:?} is not an app name Hearth allows (lowercase letters, digits and hyphens)",
                site.name
            ));
        }
        if sites[..i].iter().any(|s| s.name == site.name) {
            return Err(format!("Two apps are named {}.", site.name));
        }
        if site.port == 0 {
            return Err(format!("{} has no port to pass to.", site.name));
        }
    }
    Ok(())
}

/// A remote share's user name, which goes into the option list: nothing
/// that would end the option or start another, and no `%`, which
/// mount.cifs reads as the start of a password.
fn login_name(value: &str) -> Result<(), String> {
    let ok = !value.is_empty()
        && value.len() <= 64
        && !value.starts_with('-')
        && !value.chars().any(|c| {
            matches!(c, ',' | '=' | '%' | '\\' | '/') || c.is_whitespace() || c.is_control()
        });
    if ok {
        Ok(())
    } else {
        Err(format!(
            "{value:?} is not a user name Hearth sends to a server"
        ))
    }
}

/// Turns a request into steps, or says why it is refused.
pub fn plan(request: Request, machine: &Machine) -> Result<Vec<Step>, String> {
    let conf = &machine.conf;
    let run = |program, args: Vec<&str>| Step::Run {
        program,
        args: args.into_iter().map(str::to_owned).collect(),
        secret: None,
    };
    if request.storage() && !conf.allow_mount {
        return Err(
            "Disks and shares are off in /etc/hearth/helper.conf (allow_mount = true turns them on)."
                .into(),
        );
    }
    Ok(match request {
        Request::Mount {
            source,
            target,
            fstype,
            options,
            username,
            password,
            owner,
        } => {
            if !LOCAL_FS.contains(&fstype.as_str()) && !REMOTE_FS.contains(&fstype.as_str()) {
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
                    let blocks = machine.blocks();
                    let block = blocks
                        .iter()
                        .find(|block| block.name == source && source.starts_with("/dev/"))
                        .ok_or_else(|| format!("{source} is not a disk this machine lists"))?;
                    if !places::mountable_kind(&block.kind, block.children) || block.mounted {
                        return Err(format!("{source} is not an unmounted partition"));
                    }
                    // The type lsblk sees on it, so the kernel is never
                    // asked to read a LUKS or RAID member as something else.
                    if block.fstype.as_deref() != Some(fstype.as_str()) {
                        return Err(format!("{source} does not hold {fstype}"));
                    }
                }
            }
            for option in &options {
                if !MOUNT_OPTIONS.contains(&option.as_str()) {
                    return Err(format!("the mount option {option:?} is not allowed"));
                }
            }
            let cifs = fstype == "cifs";
            if !cifs && (username.is_some() || password.is_some() || owner.is_some()) {
                return Err("only a remote share takes a login".into());
            }
            // A login, else a guest; the password only in mount.cifs's
            // environment (`PASSWD`, mount.cifs(8)).
            let mut login = Vec::new();
            let mut secret = None;
            if cifs {
                match &username {
                    Some(name) => {
                        login_name(name)?;
                        login.push(format!("username={name}"));
                    }
                    None => login.push("guest".to_owned()),
                }
                if let Some(password) = password {
                    if username.is_none() || password.contains(['\0', '\n', '\r']) {
                        return Err("That password cannot be used.".into());
                    }
                    secret = Some(Secret::Env("PASSWD", password));
                }
                if let Some((uid, gid)) = owner {
                    if uid == 0 || gid == 0 {
                        return Err("A share's files are never given to root.".into());
                    }
                    login.extend([format!("uid={uid}"), format!("gid={gid}")]);
                }
            }
            let target = real("the mount point", &target)?;
            safe_place(machine, &target)?;
            file_safe("the mount point", &target)?;
            if machine.mounted_at(&target) {
                return Err(format!(
                    "something is already mounted at {}",
                    target.display()
                ));
            }
            empty_spot(conf, &target)?;
            // Whatever was asked, nothing on it runs as another user or
            // reaches a device: a disk or a server could carry a setuid
            // root program otherwise.
            let mut options: Vec<String> = options
                .into_iter()
                .filter(|o| o != "defaults" && o != "nosuid" && o != "nodev")
                .collect();
            options.extend(["nosuid".to_owned(), "nodev".to_owned()]);
            options.extend(login);
            let mut args = vec!["-t".to_owned(), fstype];
            args.extend(["-o".to_owned(), options.join(",")]);
            // `--` ends the options, whatever the names look like.
            args.extend(["--".to_owned(), source, target.display().to_string()]);
            vec![
                Step::Mkdir(target),
                Step::Run {
                    program: Program::Mount,
                    args,
                    secret,
                },
            ]
        }
        Request::Umount { target } => {
            let target = real("the mount point", &target)?;
            // `/`, and anything that holds the app folders or app data:
            // whether apps run is hearthd's check, so the helper never
            // takes those away at all.
            let holds = |dir: Option<&Path>| dir.is_some_and(|dir| dir.starts_with(&target));
            if target == Path::new("/")
                || holds(conf.stacks.as_deref())
                || holds(conf.data_root.as_deref())
            {
                return Err(format!("{} is not unmounted from Hearth", target.display()));
            }
            if !mount_place(conf, &target) {
                return Err(format!(
                    "{} is not under {MOUNT_BASE} or the data root",
                    target.display()
                ));
            }
            safe_place(machine, &target)?;
            if !machine.mounted_at(&target) {
                return Err(format!("nothing is mounted at {}", target.display()));
            }
            // mergerfs would go on joining the empty folder, on the
            // system disk.
            if let Some(pool) = machine.pool_of(&target) {
                return Err(format!(
                    "{} is in the pool {pool}; take it out of the pool first",
                    target.display()
                ));
            }
            let target = target.display().to_string();
            vec![run(Program::Umount, vec!["--", &target])]
        }
        Request::WriteMount { pools } => {
            let mut pool_units = Vec::new();
            let mut member_units = Vec::new();
            let mut points = Vec::new();
            // Taken over from another mergerfs mount, such as CasaOS's.
            let mut take_over = Vec::new();
            let blocks = machine.blocks();
            for pool in pools {
                let point = real("the pool's mount point", &pool.mount_point)?;
                if !mount_place(conf, &point) {
                    return Err(format!(
                        "{} is not under {MOUNT_BASE} or the data root",
                        point.display()
                    ));
                }
                safe_place(machine, &point)?;
                file_safe("the pool's mount point", &point)?;
                let name = unit_name(&point);
                if machine.foreign_units.contains(&name) {
                    return Err(format!(
                        "{UNIT_DIR}/{name} was written by someone else, so it is not replaced"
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
                    if !mount_place(conf, &path)
                        || path.starts_with(&point)
                        || point.starts_with(&path)
                    {
                        return Err(format!("{member} cannot be a member of this pool"));
                    }
                    safe_place(machine, &path)?;
                    if machine.on_remote(&path) {
                        return Err(format!(
                            "{member} is on a network or FUSE file system, so it cannot be pooled"
                        ));
                    }
                    file_safe("a pool member", &path)?;
                    // A local disk mounted there, which a unit can bring
                    // back at boot by its UUID.
                    let source = machine.mount_at(&path, "source");
                    let fstype = machine.fstype_at(&path).unwrap_or_default();
                    let uuid = blocks
                        .iter()
                        .find(|b| Some(b.name.as_str()) == source)
                        .and_then(|b| b.uuid.as_deref())
                        .filter(|u| u.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'))
                        .filter(|_| LOCAL_FS.contains(&fstype))
                        .ok_or_else(|| format!("{member} is not a mounted local disk"))?;
                    member_units.push((unit_name(&path), render_member(&path, uuid, fstype)));
                    members.push(path);
                }
                let ours = machine.own_units.contains(&name);
                match machine.fstype_at(&point) {
                    Some("fuse.mergerfs") if ours => {}
                    Some("fuse.mergerfs") => {
                        // Every disk the other pool joins stays in, or its
                        // files would vanish from the folder.
                        let source = machine.mount_at(&point, "source").unwrap_or_default();
                        let branches: Vec<&str> = source.split(':').collect();
                        let known = branches.iter().all(|b| b.starts_with('/'));
                        let kept = known
                            && branches
                                .iter()
                                .all(|b| members.iter().any(|m| m == Path::new(b)));
                        if !kept {
                            return Err(format!(
                                "the pool already at {} joins {source}; include all of it, or stop that pool by hand first",
                                point.display()
                            ));
                        }
                        take_over.push(point.clone());
                    }
                    Some(_) => {
                        return Err(format!(
                            "something else is mounted at {}, so no pool goes there",
                            point.display()
                        ))
                    }
                    // A pool would hide what is in the folder; files are
                    // moved by hand first.
                    None => places::empty_or_missing(&point)?,
                }
                pool_units.push((name, render_pool(&point, &members)));
                points.push(point.display().to_string());
            }
            let named = |unit: &String| {
                pool_units
                    .iter()
                    .chain(&member_units)
                    .any(|(name, _)| name == unit)
            };
            let mut steps = vec![
                // The engines' tie to a pool goes before the pool does, so
                // stopping it does not stop them.
                Step::PoolDropins {
                    requires: (!points.is_empty()).then(|| {
                        format!(
                            "{UNIT_MARK}\n[Unit]\nRequiresMountsFor={}\n",
                            points.join(" ")
                        )
                    }),
                },
                run(Program::Systemctl, vec!["daemon-reload"]),
            ];
            for gone in machine
                .own_units
                .iter()
                .filter(|unit| unit.ends_with(".mount") && !named(unit))
            {
                // A pool comes down; a member's disk stays mounted.
                let pool = machine.pools.iter().any(|(unit, _)| unit == gone);
                let args = if pool {
                    vec!["disable", "--now", "--", gone]
                } else {
                    vec!["disable", "--", gone]
                };
                steps.push(run(Program::Systemctl, args));
            }
            for point in &take_over {
                let point = point.display().to_string();
                steps.push(run(Program::Umount, vec!["--", &point]));
            }
            let enable: Vec<String> = member_units.iter().map(|(n, _)| n.clone()).collect();
            let start: Vec<String> = pool_units.iter().map(|(n, _)| n.clone()).collect();
            steps.push(Step::SyncPools {
                units: member_units.into_iter().chain(pool_units).collect(),
            });
            steps.push(run(Program::Systemctl, vec!["daemon-reload"]));
            for name in &enable {
                steps.push(run(Program::Systemctl, vec!["enable", "--", name]));
            }
            for name in &start {
                steps.push(run(Program::Systemctl, vec!["enable", "--", name]));
                // A changed member list takes effect on a fresh mount.
                steps.push(run(Program::Systemctl, vec!["restart", "--", name]));
            }
            steps
        }
        Request::SambaConf { shares, mac } => {
            let mut checked = Vec::new();
            for share in shares {
                if checked
                    .iter()
                    .any(|c: &Share| c.name.eq_ignore_ascii_case(&share.name))
                {
                    return Err(format!("Two shares are named {}.", share.name));
                }
                if !places::share_name(&share.name) {
                    return Err(format!(
                        "{:?} is not a share name Hearth allows",
                        share.name
                    ));
                }
                let path = real("a share's folder", &share.path)?;
                if !path.is_dir() {
                    return Err(format!("{} is not a folder", share.path));
                }
                if !mount_place(conf, &path) {
                    return Err(format!(
                        "{} is not under {MOUNT_BASE} or the data root",
                        path.display()
                    ));
                }
                safe_place(machine, &path)?;
                file_safe("a share's folder", &path)?;
                // A guest share is everyone's; a list of people would shut
                // the guests out again.
                match (share.guest, share.users.is_empty()) {
                    (false, true) => {
                        return Err(format!("Say who may use the share {}.", share.name))
                    }
                    (true, false) => {
                        return Err(format!(
                            "The share {} is open to everyone, so it names no people.",
                            share.name
                        ))
                    }
                    _ => {}
                }
                for user in &share.users {
                    person(machine, user)?;
                }
                checked.push(Share {
                    path: path.display().to_string(),
                    ..share
                });
            }
            vec![
                Step::Write {
                    path: SAMBA_FILE.into(),
                    text: render_samba(&checked, mac),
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
            person(machine, &user)?;
            if password.is_empty() || password.contains(['\0', '\n', '\r']) {
                return Err("That password cannot be used.".into());
            }
            // `-s` reads the password twice from standard input.
            vec![Step::Run {
                program: Program::Smbpasswd,
                args: vec!["-a".into(), "-s".into(), user],
                secret: Some(Secret::Stdin(format!("{password}\n{password}\n"))),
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
            // Anything on it (a file system, encryption, RAID, LVM, swap)
            // means someone's data: format only what holds nothing.
            if let Some(kind) = &block.fstype {
                return Err(format!(
                    "{device} holds {kind}, so it is not formatted. Wipe it by hand if it is really unused."
                ));
            }
            if !places::data_partition(&block.parttype) {
                return Err(format!(
                    "{device} is not a data partition (its type is {:?}), so it is not formatted",
                    block.parttype
                ));
            }
            // No -F: mkfs.ext4 looks at the device itself and asks before
            // writing over anything it finds there. Its input is empty, so
            // it says no, and a signature lsblk had not seen yet is safe.
            // Then udev reads the new file system, so a mount can follow.
            vec![
                run(Program::MkfsExt4, vec!["--", &device]),
                run(Program::Udevadm, vec!["settle", "--timeout=30"]),
            ]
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
        Request::UpdateHearth {} => {
            if !conf.allow_update {
                return Err(
                    "Updates are off in /etc/hearth/helper.conf (allow_update = true turns them on)."
                        .into(),
                );
            }
            let unpacked = Path::new(UNPACK_DIR);
            let archive = unpacked.join("release.tar.gz");
            let mut steps = vec![
                Step::TakeArchive {
                    archive: Path::new(places::INSTALL_DATA).join(places::UPDATE_FILE),
                    into: unpacked.into(),
                },
                Step::Run {
                    program: Program::Tar,
                    args: [
                        "--extract",
                        "--gzip",
                        "--no-same-owner",
                        "--no-same-permissions",
                        "--file",
                    ]
                    .iter()
                    .map(|a| a.to_string())
                    .chain([
                        archive.display().to_string(),
                        "--directory".into(),
                        UNPACK_DIR.into(),
                    ])
                    .collect(),
                    secret: None,
                },
                Step::CheckRelease,
            ];
            for (name, to) in INSTALLED {
                steps.push(Step::Replace {
                    from: unpacked.join(RELEASE_TOP).join(name),
                    to: to.into(),
                });
            }
            steps.push(Step::ClearUnpacked);
            // Without waiting, so this reply reaches hearthd before it stops.
            steps.push(run(
                Program::Systemctl,
                vec!["restart", "--no-block", "--", "hearthd.service"],
            ));
            steps
        }
        Request::CloudMount { name, mount } => {
            username(&name)?;
            let unit = format!("rclone@{name}.service");
            // Enabled, so the drive comes back after a reboot.
            let verb = if mount { "enable" } else { "disable" };
            vec![run(Program::Systemctl, vec![verb, "--now", "--", &unit])]
        }
        Request::AppSites { sites } => {
            if !conf.allow_proxy {
                return Err(
                    "App names are off in /etc/hearth/helper.conf (allow_proxy = true turns them on)."
                        .into(),
                );
            }
            // Only the conf file's domain: the request never names one.
            let domain = conf
                .app_domain
                .as_deref()
                .filter(|domain| hearth_proto::dns_name(domain))
                .ok_or(
                    "App names need app_domain in /etc/hearth/helper.conf, a plain DNS name such as homeserver.",
                )?;
            if !machine.nginx {
                return Err(
                    "App names need nginx, and it is not installed (no nginx program or /etc/nginx/conf.d). Install it, then try again."
                        .into(),
                );
            }
            check_sites(&sites, domain)?;
            let path = Path::new(PROXY_FILE);
            safe_place(machine, path)?;
            if let Some(text) = &machine.proxy_file {
                if text.lines().next() != Some(UNIT_MARK) {
                    return Err(format!(
                        "{PROXY_FILE} was written by someone else, so it is not replaced"
                    ));
                }
            }
            vec![
                Step::ProxyFile {
                    text: render_app_sites(&sites, domain),
                },
                run(Program::Systemctl, vec!["reload", "--", "nginx.service"]),
            ]
        }
        Request::FuseAllowOther {} => vec![Step::AddLine {
            path: FUSE_CONF.into(),
            line: "user_allow_other".into(),
        }],
        Request::RestartUnit { unit } => {
            let own = machine.own_units.contains(&unit);
            if !(unit == "hearthd.service" || own) {
                return Err(format!("{unit:?} is not a unit Hearth restarts"));
            }
            vec![run(Program::Systemctl, vec!["restart", "--", &unit])]
        }
        Request::AddPerson { username: name } => {
            username(&name)?;
            if machine.users.contains(&name) {
                // Already one of the people Samba serves.
                Vec::new()
            } else if machine.accounts.contains(&name) {
                return Err(format!(
                    "An account named {name} already exists and is not in the {} group, so Hearth does not take it over. Add it to the group by hand to share with it.",
                    places::SHARE_GROUP
                ));
            } else {
                vec![
                    run(Program::Groupadd, vec!["-f", places::SHARE_GROUP]),
                    // A uid of 1000 and up, like any person's: the helper
                    // never touches a system account.
                    run(
                        Program::Useradd,
                        vec![
                            "--no-create-home",
                            "--home-dir",
                            places::ACCOUNT_HOME,
                            "--shell",
                            places::ACCOUNT_SHELL,
                            "--comment",
                            places::ACCOUNT_MARK,
                            "--groups",
                            places::SHARE_GROUP,
                            "--",
                            &name,
                        ],
                    ),
                    // No password to log in with, over SSH or anywhere.
                    run(Program::Passwd, vec!["-l", "--", &name]),
                ]
            }
        }
        Request::RemovePerson { username: name } => {
            person(machine, &name)?;
            let mut steps = Vec::new();
            if machine.made.contains(&name) {
                if machine.samba_users.contains(&name) {
                    steps.push(run(Program::Smbpasswd, vec!["-x", &name]));
                }
                steps.push(run(Program::Userdel, vec!["--", &name]));
            }
            steps
        }
        Request::UsbAutomount { enable } => {
            if !machine.usb_tools {
                return Err(
                    "USB auto-mount needs the udevil package (it brings udevil and devmon). Install it, then try again."
                        .into(),
                );
            }
            let verb = if enable { "enable" } else { "disable" };
            vec![run(
                Program::Systemctl,
                vec![verb, "--now", "--", DEVMON_UNIT],
            )]
        }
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
                    { "name": "/dev/sda2", "type": "part", "fstype": null, "parttype": "0fc63daf-8483-4772-8e79-3d69d8477de4", "mountpoints": [null] },
                    { "name": "/dev/sda4", "type": "part", "fstype": null, "parttype": "21686148-6449-6e6f-744e-656564454649", "mountpoints": [null] },
                    { "name": "/dev/sda3", "type": "part", "fstype": "crypto_LUKS", "mountpoints": [null] }
                ]},
                { "name": "/dev/sdb1", "type": "part", "fstype": "ext4", "mountpoint": null },
                { "name": "/dev/sdc", "type": "disk", "fstype": "ext4", "mountpoints": [null] },
                { "name": "/dev/sdd1", "type": "part", "fstype": "ext4", "uuid": "aaaa-1111", "mountpoints": ["/tmp/x"] },
                { "name": "/dev/sde1", "type": "part", "fstype": "ext4", "uuid": "bbbb-2222", "mountpoints": ["/tmp/y"] }
            ]}),
            findmnt: json!({ "filesystems": [
                { "target": "/", "source": "/dev/sda1", "fstype": "ext4" },
                { "target": "/tmp", "source": "tmpfs", "fstype": "tmpfs" },
                { "target": "/tmp/nas", "source": "nas:/x", "fstype": "nfs4" }
            ]}),
            conf: Conf {
                data_root: Some("/tmp".into()),
                stacks: None,
                allow_power: false,
                allow_mount: true,
                allow_update: false,
                allow_proxy: true,
                app_domain: Some("homeserver".into()),
            },
            own_units: vec!["mnt-hearth-pool.mount".into()],
            foreign_units: vec!["mnt-admin.mount".into()],
            pools: vec![("mnt-hearth-pool.mount".into(), vec!["/tmp/pooled".into()])],
            users: vec!["alex".into(), "kim".into()],
            root_only: |path| !path.starts_with("/tmp/open"),
            usb_tools: true,
            accounts: vec!["root".into(), "alex".into(), "bin".into(), "kim".into()],
            made: vec!["alex".into()],
            samba_users: vec!["alex".into(), "kim".into()],
            nginx: true,
            proxy_file: None,
        }
    }

    /// A new, empty folder directly in the fixture's data root (`/tmp`).
    fn spot(name: &str) -> String {
        let dir = std::env::temp_dir().join(format!("hearth-priv-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        dir.canonicalize().unwrap().display().to_string()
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
        let usb = spot("source");
        let mount = |source: &str| {
            ask(json!({ "op": "mount", "source": source, "target": usb, "fstype": "ext4" }))
        };
        for bad in [
            "/etc/passwd",
            "/dev/../etc/passwd",
            "-oremount",
            "/dev/sdz9",
            "/dev/sda",
            "/dev/sda1",
        ] {
            assert!(mount(bad).is_err(), "{bad} must be refused");
        }
        let steps = mount("/dev/sdb1").unwrap();
        assert_eq!(
            steps[1],
            Step::Run {
                program: Program::Mount,
                args: ["-t", "ext4", "-o", "nosuid,nodev", "--", "/dev/sdb1", &usb]
                    .map(String::from)
                    .to_vec(),
                secret: None,
            }
        );
        // A whole disk with a file system and no partitions is mountable.
        assert!(mount("/dev/sdc").is_ok());
        // Only as the type lsblk sees on it.
        let as_vfat =
            ask(json!({ "op": "mount", "source": "/dev/sdb1", "target": usb, "fstype": "vfat" }));
        assert!(as_vfat.unwrap_err().contains("does not hold vfat"));
        std::fs::remove_dir(&usb).unwrap();
    }

    #[test]
    fn a_mount_point_must_be_empty_and_known() {
        let usb = spot("empty");
        let mount = |target: &str| {
            ask(json!({ "op": "mount", "source": "/dev/sdb1", "target": target, "fstype": "ext4" }))
        };
        assert!(mount(&usb).is_ok());
        std::fs::write(Path::new(&usb).join("photo.jpg"), "x").unwrap();
        assert!(mount(&usb).unwrap_err().contains("not empty"));
        // Under the data root, only a folder that is already there.
        assert!(mount("/tmp/hearth-priv-not-made").is_err());
        assert!(mount(&format!("{usb}/deeper")).is_err());
        std::fs::remove_dir_all(&usb).unwrap();
    }

    #[test]
    fn usb_automount_needs_udevil() {
        let steps = ask(json!({ "op": "usb_automount", "enable": true })).unwrap();
        assert_eq!(
            steps[0].describe(),
            format!("run systemctl enable --now -- {DEVMON_UNIT}")
        );
        let mut bare = machine();
        bare.usb_tools = false;
        let request = serde_json::from_value(json!({ "op": "usb_automount", "enable": false }));
        let err = plan(request.unwrap(), &bare).unwrap_err();
        assert!(err.contains("udevil"));
    }

    #[test]
    fn mount_options_and_places_are_checked() {
        let usb = spot("options");
        let usb = usb.as_str();
        let mount = |options: Value, target: &str, fstype: &str| {
            ask(
                json!({ "op": "mount", "source": "/dev/sdb1", "target": target, "fstype": fstype, "options": options }),
            )
        };
        assert!(mount(json!(["suid"]), usb, "ext4").is_err());
        assert!(mount(json!(["ro,suid"]), usb, "ext4").is_err());
        let steps = mount(json!(["ro"]), usb, "ext4").unwrap();
        let Step::Run { args, .. } = &steps[1] else {
            panic!()
        };
        assert_eq!(args[3], "ro,nosuid,nodev", "nosuid and nodev are always on");
        // Under a folder hearth could swap for a link, or on a server.
        assert!(mount(json!([]), "/tmp/open/usb", "ext4").is_err());
        assert!(mount(json!([]), "/tmp/nas/usb", "ext4").is_err());
        assert!(mount(json!([]), "/etc", "ext4").is_err());
        assert!(mount(json!([]), "/tmp/../etc", "ext4").is_err());
        assert!(mount(json!([]), usb, "proc").is_err());
        // Something is already mounted at the data root itself here.
        assert!(mount(json!([]), "/tmp", "ext4").is_err());
        assert!(ask(
            json!({ "op": "mount", "source": "nas:/export", "target": usb, "fstype": "nfs" })
        )
        .is_ok());
        assert!(ask(
            json!({ "op": "mount", "source": "/dev/sdb1", "target": usb, "fstype": "nfs" })
        )
        .is_err());
        std::fs::remove_dir(usb).unwrap();
    }

    #[test]
    fn unmount_refuses_the_root_and_the_data_root() {
        assert!(ask(json!({ "op": "umount", "target": "/" })).is_err());
        let mut m = machine();
        m.findmnt["filesystems"]
            .as_array_mut()
            .unwrap()
            .push(json!({ "target": "/tmp/pooled", "source": "/dev/sdd1", "fstype": "ext4" }));
        let request = serde_json::from_value(json!({ "op": "umount", "target": "/tmp/pooled" }));
        let err = plan(request.unwrap(), &m).unwrap_err();
        assert!(err.contains("in the pool"), "{err}");
        assert!(ask(json!({ "op": "umount", "target": "/tmp" })).is_err());
        assert!(ask(json!({ "op": "umount", "target": "/tmp/not-mounted" })).is_err());
    }

    #[test]
    fn a_pool_unit_is_rendered_by_the_helper() {
        let dir = std::env::temp_dir().join(format!("hearth-priv-pool-{}", std::process::id()));
        for d in ["a", "b", "c", "pool", "full"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        std::fs::write(dir.join("full/old.txt"), "x").unwrap();
        let dir = dir.canonicalize().unwrap();
        let p = |d: &str| dir.join(d).display().to_string();
        // a and b are disks mounted there; c is a plain folder.
        let mut m = machine();
        let mounts = m.findmnt["filesystems"].as_array_mut().unwrap();
        for (d, dev) in [("a", "/dev/sdd1"), ("b", "/dev/sde1")] {
            mounts.push(json!({ "target": p(d), "source": dev, "fstype": "ext4" }));
        }
        let pool = |m: &Machine, point: &str, members: [&str; 2]| {
            let members = members.map(|d| p(d));
            let request = json!({ "op": "write_mount", "pools": [{ "mount_point": p(point), "members": members }] });
            plan(serde_json::from_value(request).unwrap(), m)
        };
        let steps = pool(&m, "pool", ["a", "b"]).unwrap();
        let described: Vec<String> = steps.iter().map(Step::describe).collect();
        let name = unit_name(&dir.join("pool"));
        let (ua, ub) = (unit_name(&dir.join("a")), unit_name(&dir.join("b")));
        assert_eq!(
            described,
            [
                format!("write {POOL_DROPIN} for docker.service, kiri.service"),
                "run systemctl daemon-reload".into(),
                "run systemctl disable --now -- mnt-hearth-pool.mount".to_owned(),
                format!("write pool units {ua}, {ub}, {name}"),
                "run systemctl daemon-reload".into(),
                format!("run systemctl enable -- {ua}"),
                format!("run systemctl enable -- {ub}"),
                format!("run systemctl enable -- {name}"),
                format!("run systemctl restart -- {name}"),
            ],
            "the engines' tie first, the old pool down, then the new one up"
        );
        let Step::SyncPools { units } = &steps[3] else {
            panic!()
        };
        assert!(units[0].1.contains("What=/dev/disk/by-uuid/aaaa-1111\n"));
        let unit = &units[2].1;
        assert!(unit.starts_with(UNIT_MARK));
        assert!(unit.contains(&format!("What={}:{}", p("a"), p("b"))));
        assert!(unit.contains(&format!("RequiresMountsFor={} {}", p("a"), p("b"))));
        assert!(unit.contains("Options=defaults,nosuid,nodev,"));
        // No pools: the drop-ins go, and a member's disk stays mounted.
        m.own_units.push(ua.clone());
        let none = plan(
            serde_json::from_value(json!({ "op": "write_mount", "pools": [] })).unwrap(),
            &m,
        )
        .unwrap();
        let described: Vec<String> = none.iter().map(Step::describe).collect();
        assert_eq!(
            described[0],
            format!("remove {POOL_DROPIN} from docker.service, kiri.service")
        );
        assert!(described.contains(&format!("run systemctl disable -- {ua}")));

        assert!(pool(&m, "pool", ["a", "c"])
            .unwrap_err()
            .contains("not a mounted local disk"));
        assert!(pool(&m, "full", ["a", "b"])
            .unwrap_err()
            .contains("not empty"));
        // Another mergerfs pool there is taken over when every disk it
        // joins stays in; anything else is not.
        let mounts = m.findmnt["filesystems"].as_array_mut().unwrap();
        mounts.push(json!({ "target": p("full"), "source": format!("{}:{}", p("a"), p("c")), "fstype": "fuse.mergerfs" }));
        assert!(pool(&m, "full", ["a", "b"])
            .unwrap_err()
            .contains("include all"));
        let mounts = m.findmnt["filesystems"].as_array_mut().unwrap();
        mounts.push(json!({ "target": p("full"), "source": p("a"), "fstype": "fuse.mergerfs" }));
        let steps = pool(&m, "full", ["a", "b"]).unwrap();
        assert!(steps
            .iter()
            .any(|s| s.describe() == format!("run umount -- {}", p("full"))));
        let mounts = m.findmnt["filesystems"].as_array_mut().unwrap();
        mounts.push(json!({ "target": p("full"), "source": "/dev/sdy", "fstype": "ext4" }));
        assert!(pool(&m, "full", ["a", "b"]).is_err());
        assert!(ask(json!({ "op": "write_mount", "pools": [
            { "mount_point": p("pool"), "members": [p("a"), "/etc"] }
        ]}))
        .is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn samba_and_passwords_are_checked_and_never_logged() {
        let share = |name: &str, path: &str, users: Value| {
            ask(
                json!({ "op": "samba_conf", "shares": [{ "name": name, "path": path, "users": users }] }),
            )
        };
        let steps = share("media", "/tmp", json!(["alex"])).unwrap();
        let Step::Write { text, .. } = &steps[0] else {
            panic!()
        };
        assert!(text.contains("invalid users = root") && text.contains("wide links = no"));
        // Only folders Hearth manages, and only people's accounts.
        assert!(share("r", "/", json!(["alex"])).is_err());
        assert!(share("r", "/tmp", json!([])).is_err(), "nobody named");
        assert!(share("r", "/tmp", json!(["root"])).is_err());
        assert!(ask(json!({ "op": "smbpasswd", "username": "root", "password": "x" })).is_err());
        for name in ["global", "homes", "x]\n[evil", ""] {
            assert!(share(name, "/tmp", json!(["alex"])).is_err());
        }
        assert!(ask(json!({ "op": "samba_conf", "shares": [{ "name": "m", "path": "/tmp", "users": ["Root"] }] })).is_err());
        let steps =
            ask(json!({ "op": "smbpasswd", "username": "alex", "password": "hunter2 secret" }))
                .unwrap();
        assert!(!steps[0].describe().contains("hunter2"));
        assert!(ask(json!({ "op": "smbpasswd", "username": "-alex", "password": "x" })).is_err());
    }

    #[test]
    fn the_samba_file_names_people_and_never_forces_a_user() {
        let share = |name: &str, users: &[&str], read_only: bool, guest: bool| Share {
            name: name.into(),
            path: format!("/DATA/{}{}", &name[..1].to_uppercase(), &name[1..]),
            users: users.iter().map(|u| u.to_string()).collect(),
            read_only,
            guest,
        };
        let shares = [
            share("media", &["alice"], false, false),
            share("drop", &[], true, true),
        ];
        let golden = "# Written by hearth-priv. Changes are replaced.\n\n[global]\n   map to guest = bad user\n\n[media]\n   path = /DATA/Media\n   browseable = yes\n   read only = no\n   guest ok = no\n   invalid users = root\n   follow symlinks = no\n   wide links = no\n   valid users = alice\n\n[drop]\n   path = /DATA/Drop\n   browseable = yes\n   read only = yes\n   guest ok = yes\n   invalid users = root\n   follow symlinks = no\n   wide links = no\n";
        assert_eq!(render_samba(&shares, false), golden);
        assert!(!golden.contains("force user"));
        let mac = render_samba(&shares[..1], true);
        assert!(mac.contains("[global]\n   min protocol = SMB2\n"));
        assert!(mac.contains("fruit:metadata = stream") && !mac.contains("map to guest"));
        assert!(!render_samba(&shares[..1], false).contains("[global]"));
        // Through the request: a guest share names nobody, and the others
        // name somebody.
        let conf = |share: Value| ask(json!({ "op": "samba_conf", "shares": [share] }));
        assert!(conf(json!({ "name": "g", "path": "/tmp", "guest": true })).is_ok());
        assert!(
            conf(json!({ "name": "g", "path": "/tmp", "guest": true, "users": ["alex"] })).is_err()
        );
        let two = ask(json!({ "op": "samba_conf", "shares": [
            { "name": "a", "path": "/tmp", "users": ["alex"] },
            { "name": "A", "path": "/tmp", "users": ["alex"] }
        ]}));
        assert!(two.is_err(), "Samba would merge two sections of one name");
    }

    #[test]
    fn a_remote_share_password_stays_off_the_command_line() {
        let target = spot("cifs");
        let mount = |extra: Value| {
            let mut request = json!({ "op": "mount", "source": "//nas/films", "target": target, "fstype": "cifs" });
            for (key, value) in extra.as_object().unwrap() {
                request[key] = value.clone();
            }
            ask(request)
        };
        let steps =
            mount(json!({ "username": "alex", "password": "hunter2 x", "owner": [999, 998] }))
                .unwrap();
        let Step::Run { args, secret, .. } = &steps[1] else {
            panic!()
        };
        assert_eq!(
            args[3], "nosuid,nodev,username=alex,uid=999,gid=998",
            "{args:?}"
        );
        assert!(!args.join(" ").contains("hunter2") && !steps[1].describe().contains("hunter2"));
        assert_eq!(secret, &Some(Secret::Env("PASSWD", "hunter2 x".into())));
        let Step::Run { args, secret, .. } = &mount(json!({})).unwrap()[1] else {
            panic!()
        };
        assert!(args[3].ends_with(",guest") && secret.is_none());
        for bad in [
            json!({ "username": "a,password=x" }),
            json!({ "username": "alex%hunter2" }),
            json!({ "username": "alex", "owner": [0, 0] }),
            json!({ "username": "-o" }),
            json!({ "password": "only a password" }),
            json!({ "username": "a", "password": "two\nlines" }),
        ] {
            assert!(mount(bad.clone()).is_err(), "{bad}");
        }
        // A disk takes no login.
        let usb = spot("cifs-disk");
        assert!(ask(json!({ "op": "mount", "source": "/dev/sdb1", "target": usb, "fstype": "ext4", "username": "a" })).is_err());
        let _ = std::fs::remove_dir(&target);
        let _ = std::fs::remove_dir(&usb);
    }

    #[test]
    fn people_are_added_and_removed_only_as_hearth_made_them() {
        let steps = ask(json!({ "op": "add_person", "username": "dana" })).unwrap();
        let described: Vec<String> = steps.iter().map(Step::describe).collect();
        assert_eq!(
            described,
            [
                "run groupadd -f hearth-share",
                "run useradd --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin --comment Hearth account --groups hearth-share -- dana",
                "run passwd -l -- dana",
            ]
        );
        // Someone already served needs nothing; an account outside the
        // group, or root, is never taken over.
        assert!(ask(json!({ "op": "add_person", "username": "alex" }))
            .unwrap()
            .is_empty());
        assert!(ask(json!({ "op": "add_person", "username": "bin" })).is_err());
        assert!(ask(json!({ "op": "add_person", "username": "root" })).is_err());
        assert!(ask(json!({ "op": "add_person", "username": "-o" })).is_err());
        let steps = ask(json!({ "op": "remove_person", "username": "alex" })).unwrap();
        let described: Vec<String> = steps.iter().map(Step::describe).collect();
        assert_eq!(described, ["run smbpasswd -x alex", "run userdel -- alex"]);
        // kim's account was there before Hearth: it and its Samba
        // password stay.
        assert!(ask(json!({ "op": "remove_person", "username": "kim" }))
            .unwrap()
            .is_empty());
        assert!(ask(json!({ "op": "remove_person", "username": "root" })).is_err());
        assert!(ask(json!({ "op": "remove_person", "username": "bin" })).is_err());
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
        assert!(mkfs("/dev/sda3", "/dev/sda3").is_err(), "encrypted data");
        assert!(mkfs("/dev/sda4", "/dev/sda4")
            .unwrap_err()
            .contains("not a data partition"));
        let steps = mkfs("/dev/sda2", "/dev/sda2").unwrap();
        assert_eq!(steps[0].describe(), "run mkfs.ext4 -- /dev/sda2", "no -F");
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
        for unit in ["hearthd.service", "mnt-hearth-pool.mount"] {
            assert!(
                ask(json!({ "op": "restart_unit", "unit": unit })).is_ok(),
                "{unit}"
            );
        }
        for unit in [
            "docker.service",
            "kiri.service",
            "rclone@alex.service",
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
            "data_root = /DATA\n# allow_power = true\nallow_power=true\nstacks = relative\nallow_mount = false\nallow_update = true\nallow_proxy = true\napp_domain = homeserver # the server's name\n",
        );
        assert_eq!(
            conf,
            Conf {
                data_root: Some("/DATA".into()),
                stacks: None,
                allow_power: true,
                allow_mount: false,
                allow_update: true,
                allow_proxy: true,
                app_domain: Some("homeserver".into()),
            }
        );
        assert_eq!(Conf::parse("app_domain =\n").app_domain, None);
    }

    #[test]
    fn cloud_drives_mount_through_their_unit() {
        let steps = ask(json!({ "op": "cloud_mount", "name": "photos", "mount": true })).unwrap();
        assert_eq!(
            steps[0].describe(),
            "run systemctl enable --now -- rclone@photos.service"
        );
        let steps = ask(json!({ "op": "cloud_mount", "name": "photos", "mount": false })).unwrap();
        assert_eq!(
            steps[0].describe(),
            "run systemctl disable --now -- rclone@photos.service"
        );
        for bad in ["../x", "-x", "Photos", "a b", "x.service"] {
            assert!(
                ask(json!({ "op": "cloud_mount", "name": bad, "mount": true })).is_err(),
                "{bad}"
            );
        }
        let steps = ask(json!({ "op": "fuse_allow_other" })).unwrap();
        assert_eq!(
            steps[0].describe(),
            "add \"user_allow_other\" to /etc/fuse.conf"
        );
    }

    #[test]
    fn storage_needs_allow_mount() {
        let mut m = machine();
        m.conf.allow_mount = false;
        for request in [
            json!({ "op": "smbcontrol" }),
            json!({ "op": "add_person", "username": "dana" }),
            json!({ "op": "umount", "target": "/mnt/hearth/media" }),
            json!({ "op": "usb_automount", "enable": true }),
            json!({ "op": "cloud_mount", "name": "photos", "mount": true }),
            json!({ "op": "fuse_allow_other" }),
        ] {
            let refused = plan(serde_json::from_value(request.clone()).unwrap(), &m);
            assert!(
                refused.is_err_and(|e| e.contains("allow_mount")),
                "{request}"
            );
        }
        assert!(plan(
            serde_json::from_value(json!({ "op": "daemon_reload" })).unwrap(),
            &m
        )
        .is_ok());
    }

    #[test]
    fn an_update_unpacks_where_only_root_goes_and_keeps_the_old_copies() {
        assert!(ask(json!({ "op": "update_hearth" })).is_err_and(|e| e.contains("allow_update")));
        assert!(ask(json!({ "op": "update_hearth", "archive": "/etc/shadow" })).is_err());
        let mut m = machine();
        m.conf.allow_update = true;
        let steps = plan(
            serde_json::from_value(json!({ "op": "update_hearth" })).unwrap(),
            &m,
        )
        .unwrap();
        let described: Vec<String> = steps.iter().map(Step::describe).collect();
        assert_eq!(
            described,
            [
                "copy /var/lib/hearth/update/hearth.tar.gz into /var/lib/hearth-priv/update",
                "run tar --extract --gzip --no-same-owner --no-same-permissions --file /var/lib/hearth-priv/update/release.tar.gz --directory /var/lib/hearth-priv/update",
                "check the unpacked release",
                "replace /usr/local/bin/hearthd with /var/lib/hearth-priv/update/hearth/hearthd",
                "replace /usr/local/share/hearth/web with /var/lib/hearth-priv/update/hearth/web",
                "replace /usr/local/share/hearth/catalog with /var/lib/hearth-priv/update/hearth/catalog",
                "remove /var/lib/hearth-priv/update",
                "run systemctl restart --no-block -- hearthd.service",
            ]
        );
    }

    fn sites(m: &Machine, sites: Value) -> Result<Vec<Step>, String> {
        let request = serde_json::from_value(json!({ "op": "app_sites", "sites": sites }))
            .map_err(|e| e.to_string())?;
        plan(request, m)
    }

    #[test]
    fn app_names_are_written_checked_and_loaded() {
        let m = machine();
        let steps = sites(&m, json!([{ "name": "hermes", "port": 8642 }])).unwrap();
        let described: Vec<String> = steps.iter().map(Step::describe).collect();
        assert_eq!(
            described,
            [
                format!("write {PROXY_FILE} and check it with nginx -t"),
                "run systemctl reload -- nginx.service".to_owned(),
            ]
        );
        let Step::ProxyFile { text } = &steps[0] else {
            panic!()
        };
        assert!(text.starts_with(UNIT_MARK));
        assert!(text.contains("server_name hermes.homeserver;\n"));
        assert!(text.contains("proxy_pass http://127.0.0.1:8642;\n"));
        assert!(!text.contains("proxy_ssl_verify"));
        // Its own WebSocket variable, never the machine's.
        assert!(text.contains("map $http_upgrade $hearth_app_connection {"));
        assert!(!text.contains("$connection_upgrade"));
        // An app that answers with TLS is reached with TLS.
        let steps = sites(
            &m,
            json!([{ "name": "vault", "port": 8443, "https": true }]),
        )
        .unwrap();
        let Step::ProxyFile { text } = &steps[0] else {
            panic!()
        };
        assert!(
            text.contains("proxy_pass https://127.0.0.1:8443;\n        proxy_ssl_verify off;\n")
        );
        // No apps: the mark alone, still checked and loaded.
        let steps = sites(&m, json!([])).unwrap();
        assert_eq!(
            steps[0],
            Step::ProxyFile {
                text: format!("{UNIT_MARK}\n")
            }
        );
        assert_eq!(steps.len(), 2);
    }

    #[test]
    fn app_names_are_checked() {
        let m = machine();
        for bad in [
            json!([{ "name": "Hermes", "port": 1 }]),
            json!([{ "name": "-x", "port": 1 }]),
            json!([{ "name": "x-", "port": 1 }]),
            json!([{ "name": "a.b", "port": 1 }]),
            json!([{ "name": "a b", "port": 1 }]),
            json!([{ "name": "x;}", "port": 1 }]),
            json!([{ "name": "", "port": 1 }]),
            json!([{ "name": "a".repeat(64), "port": 1 }]),
            json!([{ "name": "x", "port": 0 }]),
            json!([{ "name": "x", "port": 65536 }]),
            json!([{ "name": "x", "port": 1 }, { "name": "x", "port": 2 }]),
            // The request never names a domain, a file or config text.
            json!([{ "name": "x", "port": 1, "domain": "evil.example" }]),
        ] {
            assert!(sites(&m, bad.clone()).is_err(), "{bad}");
        }
        let many: Vec<Value> = (0..=MAX_SITES)
            .map(|i| json!({ "name": format!("app{i}"), "port": 1000 }))
            .collect();
        assert!(sites(&m, json!(many)).is_err());
        assert!(ask(json!({ "op": "app_sites", "sites": [], "domain": "x" })).is_err());
        assert!(sites(&m, json!([{ "name": "x", "port": 65535 }])).is_ok());
    }

    #[test]
    fn app_names_need_the_switch_the_domain_nginx_and_their_own_file() {
        let one = json!([{ "name": "hermes", "port": 8642 }]);
        let mut m = machine();
        m.conf.allow_proxy = false;
        assert!(sites(&m, one.clone()).is_err_and(|e| e.contains("allow_proxy")));
        let mut m = machine();
        for domain in [None, Some("max server"), Some("Max"), Some("x.")] {
            m.conf.app_domain = domain.map(str::to_owned);
            assert!(
                sites(&m, one.clone()).is_err_and(|e| e.contains("app_domain")),
                "{domain:?}"
            );
        }
        let mut m = machine();
        m.nginx = false;
        assert!(sites(&m, one.clone()).is_err_and(|e| e.contains("nginx")));
        // Someone else's file of that name stays as it is; the helper's
        // own is replaced.
        let mut m = machine();
        m.proxy_file = Some("server { listen 80; }\n".into());
        assert!(sites(&m, one.clone()).is_err_and(|e| e.contains("someone else")));
        m.proxy_file = Some(String::new());
        assert!(sites(&m, one.clone()).is_err());
        m.proxy_file = Some(format!("{UNIT_MARK}\nold\n"));
        assert!(sites(&m, one.clone()).is_ok());
        // A conf.d that someone other than root can change is refused.
        let mut m = machine();
        m.root_only = |path| path != Path::new("/etc/nginx/conf.d");
        assert!(sites(&m, one).is_err_and(|e| e.contains("someone other than root")));
    }

    #[test]
    fn the_nginx_file_for_two_apps() {
        let site = |name: &str, port, https| Site {
            name: name.into(),
            port,
            https,
        };
        let text = render_app_sites(
            &[site("hermes", 8642, false), site("vault", 8443, true)],
            "homeserver",
        );
        let golden = r#"# Written by hearth-priv. Changes are replaced.
# One name per Hearth app, under homeserver.

map $http_upgrade $hearth_app_connection {
    default upgrade;
    ''      close;
}

server {
    listen 80;
    listen [::]:80;
    server_name hermes.homeserver;
    client_max_body_size 0;

    location / {
        proxy_pass http://127.0.0.1:8642;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $hearth_app_connection;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_read_timeout 86400;
        proxy_buffering off;
    }
}

server {
    listen 80;
    listen [::]:80;
    server_name vault.homeserver;
    client_max_body_size 0;

    location / {
        proxy_pass https://127.0.0.1:8443;
        proxy_ssl_verify off;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $hearth_app_connection;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_read_timeout 86400;
        proxy_buffering off;
    }
}
"#;
        assert_eq!(text, golden);
    }
}
