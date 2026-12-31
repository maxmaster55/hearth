//! `hearthd --import-casaos DIR`: takes over the apps an existing CasaOS
//! install runs, without recreating their containers. A dry run prints
//! what would happen; `--apply` is a second, separate invocation that does
//! it, so reading the report can never start anything.
//!
//! The rules are in `docs/casaos-parity.md`, "Migration from an existing
//! CasaOS install". In short: the stack id is the Compose project name
//! CasaOS used, because `compose up` under any other name would start a
//! second copy beside the running one; the file is copied unless
//! `--adopt-in-place`; bind folders follow the phase 3 rule, and a missing
//! `/DATA` stops that app; nothing is chowned.

use std::path::{Path, PathBuf};

use crate::db::Db;
use crate::docker::Docker;
use crate::sources::{self, Sources};
use crate::{apps, preflight};

/// What the import is pointed at.
pub struct Options {
    /// CasaOS's state folder, `/var/lib/casaos`, holding `apps/<name>/`.
    pub root: PathBuf,
    /// CasaOS's `app-management.conf`, for the store URLs.
    pub conf: PathBuf,
    /// Hearth's stacks folder; `apps/` itself with `in_place`.
    pub stacks: PathBuf,
    pub data_root: PathBuf,
    /// Hearth's data folder, whose owner apps are told to run as.
    pub data: PathBuf,
    pub owner: (u32, u32),
    /// Leave each file where CasaOS put it.
    pub in_place: bool,
}

/// One app the import would take over.
#[derive(Debug, PartialEq)]
pub struct Adopted {
    pub id: String,
    /// CasaOS's file.
    pub source: PathBuf,
    /// Where Hearth keeps it: a copy, or the same file in place.
    pub target: PathBuf,
    /// Bind folders to create, by the phase 3 rule.
    pub create: Vec<PathBuf>,
}

/// What a dry run found.
#[derive(Debug, Default)]
pub struct Plan {
    pub apps: Vec<Adopted>,
    /// Store URLs to register.
    pub stores: Vec<String>,
    /// The report, one line each.
    pub lines: Vec<String>,
    pub skipped: usize,
}

impl Plan {
    fn skip(&mut self, what: &str, why: impl AsRef<str>) {
        self.skipped += 1;
        self.lines.push(format!("skip   {what}: {}", why.as_ref()));
    }
}

/// Reads CasaOS's apps and store list and decides what to adopt.
/// `taken(id)` says whether Hearth already has a stack by that id.
pub fn plan(options: &Options, taken: impl Fn(&str) -> bool) -> Plan {
    let mut plan = Plan::default();
    let apps_dir = options.root.join("apps");
    let mut folders: Vec<PathBuf> = match std::fs::read_dir(&apps_dir) {
        Ok(entries) => entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect(),
        Err(e) => {
            plan.skip(
                &apps_dir.display().to_string(),
                format!("cannot read it: {e}"),
            );
            return plan;
        }
    };
    folders.sort();
    let data_owner = owner_of(&options.data);
    // What compose will be given. CasaOS runs apps as uid 1000; a file that
    // uses these and gets other values would differ from what runs.
    let (uid, gid) = options.owner;
    plan.lines.push(format!(
        "note   apps get PUID={uid} PGID={gid} TZ={} (from the owner of {} and this system)",
        crate::timezone(),
        options.data.display()
    ));
    if uid == 0 {
        plan.lines.push("note   that is root. Give --data a folder owned by the user CasaOS ran apps as (usually uid 1000), so apps that use $PUID keep running as that user".into());
    }
    let mut seen = std::collections::HashSet::new();
    for folder in folders {
        let folder_name = folder
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let Some(source) = apps::compose_file(&folder) else {
            plan.skip(&folder_name, "no compose file in it");
            continue;
        };
        let text = match std::fs::read_to_string(&source) {
            Ok(text) => text,
            // CasaOS writes its compose files for root alone, and Hearth is
            // not root: say what to do rather than only what failed.
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                plan.skip(
                    &folder_name,
                    format!(
                        "cannot read {}: CasaOS keeps it readable by root only. As root, copy CasaOS's apps folder to one this user owns and import that copy (README, \"Moving from CasaOS\")",
                        source.display()
                    ),
                );
                continue;
            }
            Err(e) => {
                plan.skip(
                    &folder_name,
                    format!("cannot read {}: {e}", source.display()),
                );
                continue;
            }
        };
        let project = project_name(&text, &folder_name);
        if !apps::valid_id(&project) {
            plan.skip(
                &folder_name,
                format!("CasaOS runs it as Compose project {project:?}, which is not a name Hearth can use. Rename the project in CasaOS first; another name would start a second copy"),
            );
            continue;
        }
        let id = project;
        if !seen.insert(id.clone()) {
            plan.skip(
                &folder_name,
                format!("another CasaOS app also runs as Compose project {id}"),
            );
            continue;
        }
        if options.in_place && folder_name != id {
            plan.skip(
                &folder_name,
                format!("its folder is not named {id}, its Compose project, so it cannot be adopted in place. Import without --adopt-in-place to copy it"),
            );
            continue;
        }
        let target_dir = if options.in_place {
            folder.clone()
        } else {
            options.stacks.join(&id)
        };
        // A copy left by an earlier --apply is this same app: adopt it again,
        // so a failed `compose up` can be retried.
        let copied = !options.in_place
            && std::fs::read_to_string(target_dir.join(apps::COMPOSE_NAMES[0])).ok()
                == Some(text.clone());
        if taken(&id) && !copied {
            plan.skip(&id, "Hearth already has an app by that name");
            continue;
        }
        let host = preflight::Host {
            stack: target_dir.clone(),
            data_root: options.data_root.clone(),
            vars: crate::compose_vars(&id, options.owner),
            kiri: false,
            taken: Vec::new(),
            own: Vec::new(),
        };
        // A relative path resolves somewhere else beside the copy: a new,
        // empty folder, or a different one.
        if !options.in_place {
            let here = preflight::Host {
                stack: folder.clone(),
                ..host.clone()
            };
            let theirs = preflight::bind_sources(&text, &here).unwrap_or_default();
            let ours = preflight::bind_sources(&text, &host).unwrap_or_default();
            if let Some((moved, _)) = theirs.iter().zip(&ours).find(|(a, b)| a != b) {
                plan.skip(
                    &id,
                    format!("it keeps data at {}, relative to CasaOS's file; a copy would use another folder. Import with --adopt-in-place", moved.display()),
                );
                continue;
            }
        }
        let create = match preflight::check_binds(&text, &host) {
            Ok(found) => found.create,
            Err(reason) => {
                plan.skip(&id, reason);
                continue;
            }
        };
        let store = apps::Meta::parse(&text)
            .store_id
            .map(|s| format!(", store id {s}"))
            .unwrap_or_default();
        plan.lines.push(format!(
            "adopt  {id}  (Compose project {id}{store}) from {}",
            source.display()
        ));
        for folder in &create {
            plan.lines
                .push(format!("         creates {}", folder.display()));
        }
        // Adopting changes nothing that runs, but the next update or edit
        // recreates the container with Hearth's values.
        if (uid, gid) != CASAOS_OWNER && uses_owner_vars(&text) {
            plan.lines.push(format!(
                "         uses $PUID or $PGID: it ran as {}:{} under CasaOS and gets {uid}:{gid} when it is next recreated. Write the ids into the file to keep them",
                CASAOS_OWNER.0, CASAOS_OWNER.1
            ));
        }
        let app_data = options.data_root.join("AppData").join(&id);
        if let (Some(theirs), Some(ours)) = (owner_of(&app_data), data_owner) {
            if theirs != ours {
                plan.lines.push(format!(
                    "         {} belongs to uid {theirs}, Hearth's data to uid {ours}; Hearth does not change owners",
                    app_data.display()
                ));
            }
        }
        let target = if options.in_place {
            source.clone()
        } else {
            target_dir.join(apps::COMPOSE_NAMES[0])
        };
        plan.apps.push(Adopted {
            id,
            source,
            target,
            create,
        });
    }
    for url in store_urls(&options.conf) {
        match sources::parse_location(&url) {
            Ok((_, location)) if !plan.stores.contains(&location) => {
                plan.lines.push(format!("store  {location}"));
                plan.stores.push(location);
            }
            Ok(_) => {}
            Err(reason) => plan.skip(&format!("store {url}"), reason),
        }
    }
    plan
}

/// The uid and gid CasaOS gives apps as `PUID` and `PGID`
/// (`common/constants.go`, `DefaultPUID`).
const CASAOS_OWNER: (u32, u32) = (1000, 1000);

/// How long one app's `compose up` may take. It only creates what is
/// missing, so this is generous; without it one stuck app stops the import.
const UP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// Whether a compose file takes its user from the manager.
fn uses_owner_vars(text: &str) -> bool {
    ["$PUID", "${PUID", "$PGID", "${PGID"]
        .iter()
        .any(|var| text.contains(var))
}

/// Carries a plan out: copies files, creates folders, records the engine,
/// registers stores, and runs `compose up --no-start` under the same
/// project name, which adopts the containers CasaOS made as they are:
/// running ones keep running, stopped ones stay stopped, none is recreated.
/// Returns the report lines and how many apps failed.
pub async fn apply(
    plan: &Plan,
    options: &Options,
    db: &Db,
    docker: &Docker,
) -> (Vec<String>, usize) {
    let mut lines = Vec::new();
    let mut failed = 0;
    let label = match docker.kind().await {
        Some(kind) => kind.label(),
        None => {
            lines.push("stop   the engine is not answering, so nothing was adopted".into());
            return (lines, plan.apps.len().max(1));
        }
    };
    let known: Vec<String> = db.sources().into_iter().map(|row| row.location).collect();
    for location in &plan.stores {
        if known.contains(location) {
            continue;
        }
        let added = sources::parse_location(location)
            .ok()
            .and_then(|(kind, location)| db.add_source(kind, &location));
        lines.push(match added {
            Some(_) => format!("store  added {location}"),
            None => format!("store  {location} could not be saved"),
        });
    }
    for app in &plan.apps {
        if let Err(reason) = prepare(app, options) {
            failed += 1;
            lines.push(format!("fail   {}: {reason}", app.id));
            continue;
        }
        let file = app.target.to_string_lossy().into_owned();
        let mut up = docker.command(
            &[
                "compose",
                "--project-name",
                &app.id,
                "--file",
                &file,
                "up",
                // An app stopped in CasaOS was stopped on purpose, and
                // starting one can wait on a dependency for ever.
                "--no-start",
                // Adopt what runs; never recreate it because a value differs.
                "--no-recreate",
            ],
            app.target.parent(),
        );
        up.envs(crate::compose_vars(&app.id, options.owner));
        up.kill_on_drop(true);
        let Ok(finished) = tokio::time::timeout(UP_TIMEOUT, up.output()).await else {
            failed += 1;
            lines.push(format!(
                "fail   {}: compose did not finish in {} minutes; run the import again to retry it",
                app.id,
                UP_TIMEOUT.as_secs() / 60
            ));
            continue;
        };
        match finished {
            Ok(out) if out.status.success() => {
                crate::db::Store::set_app_engine(db, &app.id, Some(label));
                lines.push(format!("ok     {}", app.id));
            }
            Ok(out) => {
                failed += 1;
                let reason = String::from_utf8_lossy(&out.stderr);
                let reason = reason
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("compose up failed");
                lines.push(format!("fail   {}: {}", app.id, reason.trim()));
            }
            Err(e) => {
                failed += 1;
                lines.push(format!("fail   {}: cannot run docker: {e}", app.id));
            }
        }
    }
    (lines, failed)
}

/// Folders and the copy, before anything starts.
fn prepare(app: &Adopted, options: &Options) -> Result<(), String> {
    for folder in &app.create {
        std::fs::create_dir_all(folder)
            .map_err(|e| format!("cannot create {}: {e}", folder.display()))?;
    }
    if !options.in_place {
        if let Some(dir) = app.target.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
        }
        std::fs::copy(&app.source, &app.target)
            .map_err(|e| format!("cannot copy to {}: {e}", app.target.display()))?;
    }
    Ok(())
}

/// The Compose project name a file runs as: its `name:` as written (Compose
/// refuses an invalid one rather than fixing it), else its folder,
/// normalised the way Compose does (lower case, only letters, digits, `-`
/// and `_`).
fn project_name(text: &str, folder: &str) -> String {
    let named = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(text)
        .ok()
        .and_then(|doc| doc.get("name")?.as_str().map(str::to_owned));
    match named {
        Some(name) => name,
        None => folder
            .to_lowercase()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect(),
    }
}

/// The `appstore = URL` lines of CasaOS's `app-management.conf`.
fn store_urls(conf: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(conf) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            (key.trim() == "appstore").then(|| value.trim().to_owned())
        })
        .filter(|url| !url.is_empty())
        .collect()
}

#[cfg(unix)]
fn owner_of(path: &Path) -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| m.uid())
}

#[cfg(not(unix))]
fn owner_of(_: &Path) -> Option<u32> {
    None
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

    /// A tree shaped like `/var/lib/casaos` and `/etc/casaos`, copied from
    /// the fixture so the test can add to it.
    fn casaos(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("hearth-adopt-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/casaos");
        copy_tree(&fixture, &dir);
        std::fs::create_dir_all(dir.join("DATA/AppData")).unwrap();
        std::fs::create_dir_all(dir.join("hearth/stacks")).unwrap();
        Scratch(dir)
    }

    fn copy_tree(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap().flatten() {
            let target = to.join(entry.file_name());
            if entry.path().is_dir() {
                copy_tree(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), &target).unwrap();
            }
        }
    }

    fn options(dir: &Path, in_place: bool) -> Options {
        Options {
            root: dir.join("var/lib/casaos"),
            conf: dir.join("etc/casaos/app-management.conf"),
            stacks: if in_place {
                dir.join("var/lib/casaos/apps")
            } else {
                dir.join("hearth/stacks")
            },
            data_root: dir.join("DATA"),
            data: dir.join("hearth"),
            owner: (1000, 1000),
            in_place,
        }
    }

    /// The fixture's files bind `/DATA`; point them at this test's root.
    fn rebase(dir: &Path) {
        for app in std::fs::read_dir(dir.join("var/lib/casaos/apps"))
            .unwrap()
            .flatten()
        {
            let file = app.path().join("docker-compose.yml");
            if let Ok(text) = std::fs::read_to_string(&file) {
                let text = text.replace("/DATA/", &format!("{}/", dir.join("DATA").display()));
                std::fs::write(file, text).unwrap();
            }
        }
    }

    #[test]
    fn a_dry_run_reports_and_changes_nothing() {
        let dir = casaos("dry");
        rebase(&dir.0);
        let plan = plan(&options(&dir.0, false), |id| id == "taken");
        let report = plan.lines.join("\n");
        let ids: Vec<&str> = plan.apps.iter().map(|a| a.id.as_str()).collect();
        // `jellyfin` by its `name:`, `syncthing` by its folder.
        assert_eq!(ids, vec!["jellyfin", "syncthing"], "{report}");
        assert!(report.contains("store id com.example.jellyfin"), "{report}");
        // Skipped, each with its reason.
        assert!(
            report.contains("skip   Bad Name") && report.contains("not a name Hearth can use"),
            "{report}"
        );
        assert!(
            report.contains("skip   taken: Hearth already has"),
            "{report}"
        );
        assert!(
            report.contains("skip   relative: it keeps data at")
                && report.contains("apps/relative/data"),
            "{report}"
        );
        assert_eq!(plan.skipped, 4, "{report}");
        // A missing AppData folder is planned, not made.
        let config = dir.0.join("DATA/AppData/jellyfin/config");
        assert_eq!(
            plan.apps[0].create,
            vec![config.clone(), dir.0.join("DATA/Media")]
        );
        assert!(!config.exists());
        assert!(!dir.0.join("hearth/stacks/jellyfin").exists());
        // Stores: the https zip is kept, the plain-http one is reported.
        assert_eq!(plan.stores, vec!["https://example.com/store/main.zip"]);
        assert!(
            report.contains("skip   store http://example.com/insecure.zip"),
            "{report}"
        );
    }

    #[test]
    fn a_missing_data_root_stops_that_app() {
        let dir = casaos("nodata");
        rebase(&dir.0);
        std::fs::remove_dir_all(dir.0.join("DATA")).unwrap();
        let plan = plan(&options(&dir.0, false), |_| false);
        assert!(plan.apps.iter().all(|a| a.id != "jellyfin"));
        assert!(
            plan.lines
                .iter()
                .any(|l| l.starts_with("skip   jellyfin") && l.contains("does not exist")),
            "{:?}",
            plan.lines
        );
    }

    #[test]
    fn in_place_keeps_the_file_and_needs_the_folder_to_match() {
        let dir = casaos("inplace");
        rebase(&dir.0);
        let plan = plan(&options(&dir.0, true), |_| false);
        let relative = plan
            .apps
            .iter()
            .find(|a| a.id == "relative")
            .expect("relative is adopted in place");
        assert_eq!(relative.target, relative.source);
        // Its folder is `JellyfinFolder`, its project `jellyfin`.
        assert!(
            plan.lines
                .iter()
                .any(|l| l.starts_with("skip   JellyfinFolder") && l.contains("--adopt-in-place")),
            "{:?}",
            plan.lines
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_file_only_root_can_read_says_what_to_do() {
        use std::os::unix::fs::PermissionsExt;
        let dir = casaos("unreadable");
        rebase(&dir.0);
        let file = dir.0.join("var/lib/casaos/apps/syncthing/docker-compose.yml");
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&file).is_ok() {
            return; // Root reads it anyway.
        }
        let plan = plan(&options(&dir.0, false), |_| false);
        assert!(
            plan.lines.iter().any(|l| l.starts_with("skip   syncthing")
                && l.contains("readable by root only")
                && l.contains("copy")),
            "{:?}",
            plan.lines
        );
        assert!(plan.apps.iter().all(|a| a.id != "syncthing"));
    }

    #[test]
    fn an_app_that_takes_its_user_from_the_manager_is_told_when_that_changes() {
        let dir = casaos("puid");
        rebase(&dir.0);
        let file = dir.0.join("var/lib/casaos/apps/syncthing/docker-compose.yml");
        let text = std::fs::read_to_string(&file).unwrap();
        std::fs::write(&file, format!("{text}\n# PUID: $PUID\n")).unwrap();
        // CasaOS's own ids: nothing changes, so nothing is said.
        let same = plan(&options(&dir.0, false), |_| false);
        assert!(
            !same.lines.iter().any(|l| l.contains("uses $PUID")),
            "{:?}",
            same.lines
        );
        let mut other = options(&dir.0, false);
        other.owner = (997, 982);
        let plan = plan(&other, |_| false);
        assert!(
            plan.lines
                .iter()
                .any(|l| l.contains("uses $PUID") && l.contains("1000:1000") && l.contains("997:982")),
            "{:?}",
            plan.lines
        );
    }

    #[cfg(unix)]
    #[test]
    fn app_data_owned_by_someone_else_is_reported_not_changed() {
        use std::os::unix::fs::MetadataExt;
        let dir = casaos("owner");
        rebase(&dir.0);
        let app_data = dir.0.join("DATA/AppData/syncthing");
        std::fs::create_dir_all(&app_data).unwrap();
        // Only root can give a folder away; otherwise compare against a
        // data folder that reads as someone else's by using `/`.
        let mut options = options(&dir.0, false);
        if std::fs::metadata("/").unwrap().uid() != std::fs::metadata(&app_data).unwrap().uid() {
            options.data = PathBuf::from("/");
        } else {
            options.data = PathBuf::from("/proc/1");
            if std::fs::metadata(&options.data).map(|m| m.uid()).ok()
                == std::fs::metadata(&app_data).ok().map(|m| m.uid())
            {
                return; // Nothing on this machine is owned by someone else.
            }
        }
        let before = std::fs::metadata(&app_data).unwrap().uid();
        let plan = plan(&options, |_| false);
        assert!(
            plan.lines
                .iter()
                .any(|l| l.contains("AppData/syncthing belongs to uid")
                    && l.contains("does not change owners")),
            "{:?}",
            plan.lines
        );
        assert_eq!(std::fs::metadata(&app_data).unwrap().uid(), before);
    }

    #[test]
    fn project_names_follow_compose() {
        assert_eq!(
            project_name("name: Jelly.Fin\nservices: {}\n", "x"),
            "Jelly.Fin"
        );
        assert_eq!(project_name("services: {}\n", "Big_Bear-1"), "big_bear-1");
    }
}
