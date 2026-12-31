//! `hearthd` serves the Hearth UI and streams live host state to it.
//!
//! One task samples the machine every second, others poll Docker, and every
//! browser tab gets its own WebSocket fed from them all.

mod accounts;
mod adopt;
mod agent;
mod alerts;
mod appnames;
mod apps;
mod asroot;
mod backups;
mod cloud;
mod copies;
mod db;
mod disks;
mod docker;
mod engine;
mod fileops;
mod files;
mod host;
mod news;
mod ops;
mod preflight;
mod privileged;
mod runline;
mod setup;
mod shares;
mod smart;
mod sources;
mod store;
mod term;
mod update;
mod ws;

use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use axum::extract::DefaultBodyLimit;
use axum::routing::{any, get, post};
use axum::Router;
use hearth_proto::{App, Caps, DiskHealth, Event, Level, ServerMsg, Snapshot};
use tokio::process::Command;
use tokio::sync::{broadcast, watch};
use tower_http::services::ServeDir;

use alerts::Alerts;
use db::{Db, Store};
use docker::{Docker, Engine, Inspected, Usage};
use engine::{Engines, Side};
use hearth_kit::jobs::Jobs;
pub use hearth_kit::now;
use hearth_kit::{auth, data_dir, die, jobs, notify};
use sources::Sources;

/// How many events a newly connected browser is shown.
const EVENT_BACKLOG: usize = 30;
/// Where the problems that are current, and what was dismissed, are kept.
const ALERTS_KEY: &str = "alerts";
const APP_POLL: Duration = Duration::from_secs(3);
const STATS_POLL: Duration = Duration::from_secs(5);
const UPDATE_CHECK: Duration = Duration::from_secs(6 * 3600);
const SOURCE_REFRESH: Duration = Duration::from_secs(12 * 3600);
const SMART_CHECK: Duration = Duration::from_secs(30 * 60);
/// Largest file the browser may upload in one request. `files::save_new`
/// counts it; the router's limit covers the bodies read whole.
const MAX_UPLOAD: usize = 2 * 1024 * 1024 * 1024;
/// File actions, share requests and zip selections: a few paths in JSON.
const SMALL_BODY: usize = 1024 * 1024;
/// A text file the editor saves (1 MiB) as JSON, with room for escapes.
const TEXT_BODY: usize = 8 * 1024 * 1024;

pub struct Config {
    pub demo: bool,
    /// One folder per managed app, each holding a compose file.
    pub stacks: PathBuf,
    /// The bundled catalog, always the first source.
    pub catalog: PathBuf,
    /// Hearth's data folder; added stores are cached under `sources/`.
    pub data: PathBuf,
    pub backups: PathBuf,
    /// Where app data lives on a CasaOS-style pool. Missing bind sources
    /// below it are created; it is never created or deleted itself.
    pub data_root: PathBuf,
    /// The folder the file browser is confined to, when it is enabled.
    pub files: Option<PathBuf>,
    pub caps: Caps,
    /// `--app-domain`: each app is named `<id>.<domain>` in nginx, through
    /// hearth-priv.
    pub app_domain: Option<String>,
    /// The line to Hermes, when the Agent page is on.
    pub agent: Option<Arc<agent::Link>>,
    /// User and group that own the data folder; apps are told to run as them.
    pub owner: (u32, u32),
}

pub struct Shared {
    pub snapshot: watch::Sender<Snapshot>,
    /// Messages for every open browser: events, job output.
    pub wire: broadcast::Sender<ServerMsg>,
    pub db: Arc<Db>,
    pub auth: Arc<auth::Auth>,
    /// The CLI pointed at the main engine and at the fallback.
    pub engines: Engines,
    pub jobs: Jobs,
    pub alerts: Alerts,
    /// Apps just said to have started, or to be gone. That says the end of
    /// their crash alert too.
    settled: Mutex<HashSet<String>>,
    pub config: Config,
    /// Docker's containers as of the last poll.
    pub containers: RwLock<Vec<Inspected>>,
    /// Held for the length of [`Shared::refresh_apps`].
    refreshing: tokio::sync::Mutex<()>,
    pub usage: RwLock<HashMap<String, Usage>>,
    /// Images for which the registry has something newer, by
    /// [`Inspected::update_key`].
    pub updatable: RwLock<HashSet<String>>,
    /// Managed apps whose store now offers a different compose file.
    pub store_updates: RwLock<HashSet<String>>,
    /// What the stores call their apps, by [`apps::squashed`] id.
    pub titles: RwLock<HashMap<String, String>>,
    /// The missing buildx plugin was reported; it is said once.
    pub buildx_reported: std::sync::atomic::AtomicBool,
    pub health: RwLock<HashMap<String, DiskHealth>>,
    /// When listing the containers began to fail, while it does.
    pub engine_failing: RwLock<Option<std::time::Instant>>,
    /// When the fallback engine stopped answering while it ran apps.
    pub fallback_failing: RwLock<Option<std::time::Instant>>,
    /// Apps whose last scheduled backup failed, and why.
    pub backup_failures: RwLock<backups::Failures>,
    /// The second place backups are copied to.
    pub copies: copies::State,
    /// A mount, unmount, pool or share change waiting for Keep.
    pub mounts: disks::Staging,
    /// Hearth's own next release.
    pub release: update::State,
    /// Cloud sign-ins under way.
    pub cloud: cloud::State,
    /// The app names last asked of the helper.
    pub app_names: appnames::State,
}

impl Shared {
    /// Records something that happened and tells every browser.
    pub fn emit(&self, app: Option<&str>, text: impl Into<String>) {
        let event = Event {
            time: now(),
            app: app.map(str::to_owned),
            text: text.into(),
        };
        self.db.add_event(&event);
        // No receivers just means no browser is open.
        let _ = self.wire.send(ServerMsg::Event(event));
    }

    /// The main engine, which answers for the whole server: the version
    /// gate, registry lookups, and anything not tied to one app.
    pub fn docker(&self) -> &Docker {
        &self.engines.main
    }

    /// The socket an app runs on: where its containers are, else where it
    /// was installed, else the main engine.
    pub fn side_for(&self, id: &str) -> Side {
        let listed = self
            .containers
            .read()
            .unwrap()
            .iter()
            .find(|c| apps::app_id(c) == id)
            .map(|c| c.side);
        listed.unwrap_or_else(|| {
            self.db
                .app_engine(id)
                .map_or(Side::Main, |label| self.engines.state().side_for(&label))
        })
    }

    /// Every store, the bundled catalog first.
    pub fn catalogs(&self) -> Vec<store::Catalog> {
        sources::catalogs(&self.db, &self.config.catalog, &self.config.data)
    }

    /// What an app that does not say its own name is called: as a store
    /// spells it, else after its id.
    pub fn app_name(&self, id: &str) -> String {
        let titles = self.titles.read().unwrap();
        let title = titles.get(&apps::squashed(id)).cloned();
        title.unwrap_or_else(|| apps::display_name(id))
    }

    /// Reads what the stores call their apps. Every store is read.
    pub fn load_titles(&self) {
        *self.titles.write().unwrap() = store::titles(&self.catalogs());
    }

    /// The CLI for one app's engine.
    pub fn docker_for(&self, id: &str) -> &Docker {
        self.engines.get(self.side_for(id))
    }

    /// The CLI for the engine that listed one container.
    pub fn docker_for_container(&self, container: &str) -> &Docker {
        let side = self
            .containers
            .read()
            .unwrap()
            .iter()
            .find(|c| c.id == container)
            .map_or(Side::Main, |c| c.side);
        self.engines.get(side)
    }

    /// `docker compose` for one app on its engine, with the variables catalog
    /// files expect.
    pub fn compose(&self, id: &str, file: &Path, args: &[&str]) -> Command {
        self.compose_on(self.side_for(id), id, file, args)
    }

    /// `docker compose up` for one app, recreating what changed and
    /// removing services the file no longer has.
    pub fn compose_up(&self, id: &str, file: &Path) -> Command {
        self.compose(id, file, &["up", "--detach", "--remove-orphans"])
    }

    /// `docker compose` for one app on a chosen engine, for an install that
    /// has not recorded its engine yet.
    pub fn compose_on(&self, side: Side, id: &str, file: &Path, args: &[&str]) -> Command {
        self.compose_files(side, id, &[file.to_owned()], args)
    }

    /// `docker compose` for an app made of several files, the first of which
    /// says where the project is.
    pub fn compose_files(
        &self,
        side: Side,
        id: &str,
        files: &[PathBuf],
        args: &[&str],
    ) -> Command {
        let dir = files.first().and_then(|file| file.parent());
        let names: Vec<_> = files.iter().map(|file| file.to_string_lossy()).collect();
        let mut full = vec!["compose", "--project-name", id];
        for name in &names {
            full.extend(["--file", name.as_ref()]);
        }
        full.extend(args);
        let mut command = self.engines.get(side).command(&full, dir);
        let mut vars = self.compose_vars(id);
        if let Some(dir) = dir {
            let theirs = apps::set_in_env_file(dir, &["PUID", "PGID", "TZ"]);
            vars.retain(|(name, _)| !theirs.contains(name));
            for name in theirs {
                // Nor hearthd's own, which would win over the file too.
                command.env_remove(name);
            }
        }
        command.envs(vars);
        command
    }

    /// The variables every compose command for app `id` gets.
    pub fn compose_vars(&self, id: &str) -> Vec<(&'static str, String)> {
        compose_vars(id, self.config.owner)
    }

    /// Asks Docker for its containers and publishes the app list. One at a
    /// time: the poll and a finished job both ask, and whichever answer
    /// came back last would otherwise replace a newer list with an older
    /// one, and report apps as stopped and started that never were.
    pub async fn refresh_apps(self: &Arc<Self>) -> Result<(), String> {
        let _one_at_a_time = self.refreshing.lock().await;
        let state = self.engines.refresh().await;
        let mut containers = self.docker().containers().await?;
        if state.main == engine::Kind::Kiri {
            // Docker Engine runs what Kiri refuses.
            let listed = match state.fallback_live {
                true => self.engines.fallback.containers().await.ok(),
                false => None,
            };
            let more = engine::fallback_containers(
                listed,
                &self.containers.read().unwrap(),
                &mut self.fallback_failing.write().unwrap(),
            );
            containers.extend(more);
        }
        let stacks = apps::scan_stacks(&self.config.stacks);
        let mut apps = apps::assemble(
            &containers,
            &stacks,
            &self.usage.read().unwrap(),
            &self.db.pins(),
            &self.updatable.read().unwrap(),
            |id| self.app_name(id),
        );
        *self.containers.write().unwrap() = containers;
        let store_updates = self.store_updates.read().unwrap().clone();
        for app in &mut apps {
            app.engine = state.label(self.side_for(&app.id)).to_owned();
            app.update |= store_updates.contains(&app.id);
        }
        self.publish_apps(apps);
        // Also when the list did not change: the first pass after a start
        // still has to tell the helper.
        appnames::sync(self);
        self.refresh_alerts();
        Ok(())
    }

    /// Publishes a new app list, and reports what changed as events.
    fn publish_apps(&self, apps: Vec<App>) {
        let previous = self.snapshot.borrow().apps.clone();
        if previous == apps {
            return;
        }
        // The first list after start is not news.
        if !previous.is_empty() {
            let containers = self.containers.read().unwrap();
            // The alert is silent when it is not the first of late.
            let crashed = |app: &App| {
                alerts::crash_code(app, &containers).is_some()
                    && !self.alerts.is_known(&format!("{}{}", alerts::CRASH, app.id))
            };
            for (app, change) in news::app_changes(&previous, &apps, crashed) {
                if matches!(change, news::Change::Started | news::Change::Removed) {
                    self.settled.lock().unwrap().insert(app.id.clone());
                }
                self.emit(Some(&app.name), change.text(app));
            }
        }
        self.snapshot.send_modify(|s| s.apps = apps);
    }

    /// Re-evaluates the alert rules; new and cleared problems become events
    /// and, when an address is set, notifications.
    pub fn refresh_alerts(self: &Arc<Self>) {
        let settled = std::mem::take(&mut *self.settled.lock().unwrap());
        let (found, hold) = {
            let snapshot = self.snapshot.borrow();
            let mut found = alerts::evaluate(&snapshot, &self.containers.read().unwrap());
            found.extend(alerts::backups(&self.backup_failures.read().unwrap(), &snapshot));
            found.extend(alerts::copies(&self.copies.problem()));
            found.extend(alerts::engine(*self.engine_failing.read().unwrap()));
            found.extend(alerts::fallback(*self.fallback_failing.read().unwrap()));
            (found, alerts::hold(&snapshot))
        };
        let (current, change) = self.alerts.apply(found, now(), hold, |_| 0);
        for alert in &change.raised {
            self.emit(None, alert.text.clone());
            self.notify("Hearth alert", &alert.text, alert.level);
        }
        for alert in &change.resolved {
            let text = format!("Resolved: {}", alert.text);
            // A phone hears of the end only of what was urgent.
            if alert.level == Level::Critical {
                self.notify("Hearth", &text, Level::Info);
            }
            let crashed = alert.key.strip_prefix(alerts::CRASH);
            if !crashed.is_some_and(|app| settled.contains(app)) {
                self.emit(None, text);
            }
        }
        self.snapshot.send_if_modified(|s| {
            let changed = s.alerts != current;
            if changed {
                s.alerts = current;
            }
            changed
        });
    }

    /// Pushes a notification in the background, if an address is set.
    pub fn notify(self: &Arc<Self>, title: &str, text: &str, level: Level) {
        let Some(url) = self.db.get(ops::NOTIFY_KEY).filter(|url| !url.is_empty()) else {
            return;
        };
        let host = self.snapshot.borrow().host.clone();
        let title = if host.is_empty() {
            title.to_owned()
        } else {
            format!("{title} ({host})")
        };
        let text = text.to_owned();
        tokio::task::spawn_blocking(move || {
            if let Err(message) = notify::send(&url, &title, &text, level) {
                eprintln!("hearthd: {message}");
            }
        });
    }
}

/// `--import-casaos`: prints the report, and with `--apply` carries it out.
/// Returns the exit code: 0 when nothing was skipped or failed.
async fn import_casaos(
    args: &Args,
    root: &Path,
    stacks: &Path,
    data_root: &Path,
    owner: (u32, u32),
    db: &Db,
) -> i32 {
    // `compose` runs in each app's folder, so a relative path would not
    // name the file from there.
    let absolute = |path: &Path| std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    let (root, stacks) = (absolute(root), absolute(stacks));
    let options = adopt::Options {
        root: root.clone(),
        conf: args.casaos_conf.clone(),
        stacks: if args.in_place {
            root.join("apps")
        } else {
            stacks.to_owned()
        },
        data_root: data_root.to_owned(),
        data: args.data.clone(),
        owner,
        in_place: args.in_place,
    };
    // Hearth's own stacks folder, also when the import keeps files in place.
    let plan = adopt::plan(&options, |id| {
        apps::compose_file(&stacks.join(id)).is_some()
    });
    for line in &plan.lines {
        println!("{line}");
    }
    if !args.apply {
        println!(
            "Dry run: no app or CasaOS file was changed (Hearth's own data folder was set up). Run again with --apply to adopt {} {}.",
            plan.apps.len(),
            if plan.apps.len() == 1 { "app" } else { "apps" }
        );
        return i32::from(plan.skipped > 0);
    }
    // A CasaOS install is dockerd: its containers and project names are
    // there, not on Kiri.
    let docker = Docker::new(args.docker.clone(), Vec::new()).with_host(
        args.docker_host
            .as_deref()
            .unwrap_or("unix:///var/run/docker.sock"),
    );
    let (lines, failed) = adopt::apply(&plan, &options, db, &docker).await;
    for line in &lines {
        println!("{line}");
    }
    if args.in_place {
        println!(
            "Start hearthd with --stacks {} so it manages the files in place.",
            options.stacks.display()
        );
    }
    i32::from(plan.skipped + failed > 0)
}

/// The variables every compose command for app `id` gets, for a data
/// folder owned by `owner`.
pub fn compose_vars(id: &str, owner: (u32, u32)) -> Vec<(&'static str, String)> {
    vec![
        ("AppID", id.to_owned()),
        ("PUID", owner.0.to_string()),
        ("PGID", owner.1.to_string()),
        ("TZ", timezone()),
    ]
}

/// The zone name apps should use, as the system has it configured.
pub fn timezone() -> String {
    std::env::var("TZ")
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/timezone").ok())
        // Newer Debian and Ubuntu ship only the link.
        .or_else(|| {
            let link = std::fs::read_link("/etc/localtime").ok()?;
            let (_, zone) = link.to_str()?.split_once("zoneinfo/")?;
            Some(zone.to_owned())
        })
        .map(|zone| zone.trim().to_owned())
        .filter(|zone| !zone.is_empty())
        .unwrap_or_else(|| "UTC".into())
}

struct Args {
    bind: SocketAddr,
    web: PathBuf,
    data: PathBuf,
    data_root: Option<PathBuf>,
    stacks: Option<PathBuf>,
    catalog: PathBuf,
    docker: PathBuf,
    docker_host: Option<String>,
    fallback_host: String,
    files: Option<PathBuf>,
    demo: bool,
    terminal: bool,
    power: bool,
    mount: bool,
    app_domain: Option<String>,
    agent_url: Option<String>,
    agent_key_file: Option<PathBuf>,
    import_casaos: Option<PathBuf>,
    casaos_conf: PathBuf,
    apply: bool,
    in_place: bool,
}

const HELP: &str = "\
hearthd [options]

  --bind ADDR       address to listen on (default 127.0.0.1:8787)
  --web DIR         folder holding index.html and pkg/ (default ./web)
  --data DIR        where Hearth keeps its database, stacks and backups
                    (default ~/.local/share/hearth)
  --data-root DIR   where app data lives; missing bind sources below it are
                    created (default /DATA when it exists, else DATA/DATA;
                    in --demo, DATA/demo/DATA)
  --stacks DIR      folder of apps, one sub-folder with a compose file each
                    (default DATA/stacks)
  --catalog DIR     app catalog in CasaOS app-store layout (default ./catalog)
  --docker PATH     docker executable to use (default: docker)
  --docker-host URI engine socket, set as DOCKER_HOST (default: the CLI's own,
                    unix:///var/run/docker.sock); unix:///run/kiri/docker.sock is Kiri
  --docker-fallback-host URI
                    Docker Engine for what Kiri refuses, used only when the
                    main engine is Kiri (default: unix:///var/run/docker.sock)
  --demo            simulate Docker with the bundled fake-docker

Moving from CasaOS (prints a report and exits; nothing starts without --apply):
  --import-casaos DIR  adopt the apps in DIR/apps, usually /var/lib/casaos,
                    on Docker Engine (or the engine --docker-host names)
  --casaos-conf FILE  CasaOS's store list (default /etc/casaos/app-management.conf)
  --apply           do what the report said: copy, create folders, compose up
  --adopt-in-place  manage the files where CasaOS keeps them instead of copying

Off unless asked for, because each is as powerful as a root shell:
  --allow-terminal  a web terminal on the host and inside containers
  --files DIR       a file browser confined to DIR
  --allow-power     restart and shut down the machine from the UI, through
                    hearth-priv; /etc/hearth/helper.conf must say
                    allow_power = true as well
  --allow-mount     list disks, mount and unmount them, and turn USB
                    auto-mount on or off, through hearth-priv; helper.conf
                    must say allow_mount = true as well
  --app-domain NAME give each app a name, <app id>.NAME, in the machine's
                    nginx, through hearth-priv, and open apps there;
                    helper.conf must say allow_proxy = true and
                    app_domain = NAME as well
  --agent-url URL   an Agent page that talks to Hermes at URL, a profile's
                    API address; plain http only on this machine
  --agent-key-file FILE
                    the key for that address, on one line; needed with
                    --agent-url

  -V, --version     print the version and exit";

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        bind: "127.0.0.1:8787".parse().unwrap(),
        web: PathBuf::from("web"),
        data: data_dir("hearth"),
        data_root: None,
        stacks: None,
        catalog: PathBuf::from("catalog"),
        docker: PathBuf::from("docker"),
        docker_host: None,
        fallback_host: "unix:///var/run/docker.sock".into(),
        files: None,
        demo: false,
        terminal: false,
        power: false,
        mount: false,
        app_domain: None,
        agent_url: None,
        agent_key_file: None,
        import_casaos: None,
        casaos_conf: PathBuf::from("/etc/casaos/app-management.conf"),
        apply: false,
        in_place: false,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = |what: &str| it.next().ok_or(format!("{arg} needs {what}"));
        match arg.as_str() {
            "--bind" => {
                let text = value("an address, like 0.0.0.0:8787")?;
                args.bind = text.parse().map_err(|e| format!("--bind {text}: {e}"))?;
            }
            "--web" => args.web = value("a folder")?.into(),
            "--data" => args.data = value("a folder")?.into(),
            "--data-root" => args.data_root = Some(value("a folder")?.into()),
            "--stacks" => args.stacks = Some(value("a folder")?.into()),
            "--catalog" => args.catalog = value("a folder")?.into(),
            "--docker" => args.docker = value("a path")?.into(),
            "--docker-host" => args.docker_host = Some(value("a socket URI")?),
            "--docker-fallback-host" => args.fallback_host = value("a socket URI")?,
            "--files" => args.files = Some(value("a folder")?.into()),
            "--demo" => args.demo = true,
            "--import-casaos" => args.import_casaos = Some(value("a folder")?.into()),
            "--casaos-conf" => args.casaos_conf = value("a file")?.into(),
            "--apply" => args.apply = true,
            "--adopt-in-place" => args.in_place = true,
            "--allow-terminal" => args.terminal = true,
            "--allow-power" => args.power = true,
            "--allow-mount" => args.mount = true,
            "--app-domain" => {
                let name = value("a domain, like homeserver")?;
                if !hearth_proto::dns_name(&name) {
                    return Err(format!(
                        "--app-domain {name}: not a plain DNS name (lowercase letters, digits, hyphens and dots)"
                    ));
                }
                args.app_domain = Some(name);
            }
            "--agent-url" => args.agent_url = Some(value("an address")?),
            "--agent-key-file" => args.agent_key_file = Some(value("a file")?.into()),
            "-V" | "--version" => {
                println!("hearthd {}", update::current());
                std::process::exit(0);
            }
            "-h" | "--help" => {
                println!("{HELP}");
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument {other}; try --help")),
        }
    }
    Ok(args)
}

#[tokio::main]
async fn main() {
    hearth_kit::init("hearthd");
    let args = parse_args().unwrap_or_else(|message| die(message));
    if args.demo && args.import_casaos.is_some() {
        die("--import-casaos works on a real engine; it cannot be combined with --demo");
    }
    if args.import_casaos.is_none() && !args.web.join("index.html").is_file() {
        die(format!(
            "no index.html in {}; pass --web or run from the project root",
            args.web.display()
        ));
    }
    if let Err(e) = std::fs::create_dir_all(&args.data) {
        die(format!("cannot create {}: {e}", args.data.display()));
    }
    let db = Arc::new(
        Db::open(&args.data.join("hearth.db"), db::MIGRATIONS)
            .unwrap_or_else(|message| die(message)),
    );

    let agent = match (&args.agent_url, &args.agent_key_file) {
        (Some(url), Some(file)) => Some(Arc::new(
            agent::Link::open(url, file).unwrap_or_else(|message| die(message)),
        )),
        (None, None) => None,
        _ => die("--agent-url and --agent-key-file go together"),
    };

    // Demo mode keeps its own stacks and a simulated Docker, so trying
    // Hearth out never touches real containers.
    let (main_engine, fallback, stacks) = if args.demo {
        let fake = std::env::current_exe()
            .ok()
            .and_then(|exe| Some(exe.parent()?.join("fake-docker")))
            .filter(|path| path.is_file())
            .unwrap_or_else(|| die("--demo needs the fake-docker binary beside hearthd; build it with cargo build -p fake-docker"));
        let state = |name: &str| args.data.join(name).to_string_lossy().into_owned();
        // The fallback is a second simulated engine with its own containers.
        // `FAKE_DOCKER_ENGINE=kiri` in hearthd's environment makes the main
        // one answer as Kiri; the fallback always answers as Docker Engine
        // (see fake-docker for `FAKE_DOCKER_ROLE`).
        (
            Docker::new(
                fake.clone(),
                vec![("FAKE_DOCKER_STATE".into(), state("demo/docker"))],
            ),
            Docker::new(
                fake,
                vec![
                    ("FAKE_DOCKER_STATE".into(), state("demo/docker-fallback")),
                    ("FAKE_DOCKER_ROLE".into(), "fallback".into()),
                ],
            ),
            args.data.join("demo/stacks"),
        )
    } else {
        let cli = Docker::new(args.docker.clone(), Vec::new());
        let main = match &args.docker_host {
            Some(host) => cli.clone().with_host(host),
            None => cli.clone(),
        };
        (
            main,
            cli.with_host(&args.fallback_host),
            args.stacks
                .clone()
                .unwrap_or_else(|| args.data.join("stacks")),
        )
    };
    let backups = args.data.join("backups");
    // An explicit root is the admin's pool and is never created. The
    // defaults inside Hearth's own data folder are Hearth's to create, so a
    // laptop without a pool still works.
    let data_root = match &args.data_root {
        // Absolute and through its links, so binds compare against it.
        Some(root) => root
            .canonicalize()
            .or_else(|_| std::path::absolute(root))
            .unwrap_or_else(|e| die(format!("--data-root {}: {e}", root.display()))),
        None if !args.demo && Path::new("/DATA").is_dir() => PathBuf::from("/DATA"),
        None => {
            let own = args.data.join(if args.demo { "demo/DATA" } else { "DATA" });
            if let Err(e) = std::fs::create_dir_all(&own) {
                die(format!("cannot create {}: {e}", own.display()));
            }
            own
        }
    };
    for dir in [&stacks, &backups] {
        if let Err(e) = std::fs::create_dir_all(dir) {
            die(format!("cannot create {}: {e}", dir.display()));
        }
    }
    let files = args.files.as_ref().map(|dir| {
        dir.canonicalize()
            .unwrap_or_else(|e| die(format!("--files {}: {e}", dir.display())))
    });
    #[cfg(unix)]
    let owner = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(&args.data)
            .map(|m| (m.uid(), m.gid()))
            .unwrap_or((1000, 1000))
    };
    #[cfg(not(unix))]
    let owner = (1000, 1000);

    if let Some(root) = &args.import_casaos {
        std::process::exit(import_casaos(&args, root, &stacks, &data_root, owner, &db).await);
    }

    let people = Arc::new(accounts::People::new(db.clone(), args.mount));
    let auth = Arc::new(auth::Auth::with_accounts(
        db.clone(),
        "hearth_session",
        people,
    ));
    // Only for the default data folder: a custom one is a separate install.
    if args.data == data_dir("hearth") {
        import_legacy_password(&auth);
    }
    if !auth.has_password() {
        eprintln!(
            "hearthd: no password is set yet. Open the page to set one.\n\
             hearthd: from another machine you will be asked for this setup code: {}",
            auth.setup_code()
        );
    }
    // Said once here. The app poll retries the same check, and stays quiet
    // until the engine has answered once, so a down start is not logged twice.
    let engines = Engines::new(main_engine, fallback);
    let engine_down = match engines.main.api_version().await {
        Ok(api) => {
            let state = engines.refresh().await;
            eprintln!("hearthd: Docker API {api} ({}).", state.main.name());
            if state.main == engine::Kind::Kiri && !state.fallback_live {
                eprintln!("hearthd: Docker Engine is not answering on the fallback socket; apps Kiri refuses cannot be installed.");
            }
            false
        }
        Err(err @ Engine::TooOld { .. }) => {
            eprintln!("hearthd: {err}");
            true
        }
        Err(Engine::Down(reason)) => {
            eprintln!(
                "hearthd: Docker is not answering ({reason}). The app list stays empty until it does; --demo simulates it."
            );
            true
        }
    };

    let (snapshot, _) = watch::channel(Snapshot::default());
    let (wire, _) = broadcast::channel(256);
    let backup_failures = backups::load_failures(&db);
    let copies = copies::State::load(&db);
    let (updatable, store_updates) = news::load_updates(&db);
    let alerts = {
        let stored = db.get(ALERTS_KEY);
        let db = db.clone();
        Alerts::new(stored, move |known| {
            db.set(ALERTS_KEY, known);
        })
    };
    let shared = Arc::new(Shared {
        snapshot,
        jobs: {
            let wire = wire.clone();
            Jobs::new(move |job, line| {
                // No receivers just means no browser is open.
                let _ = wire.send(ServerMsg::Job {
                    id: job.id,
                    title: job.title.clone(),
                    state: job.state,
                    line,
                    quiet: job.quiet,
                });
            })
        },
        wire,
        db,
        auth,
        engines,
        alerts,
        settled: Mutex::default(),
        config: Config {
            demo: args.demo,
            stacks,
            catalog: args.catalog.clone(),
            data: args.data.clone(),
            backups,
            data_root,
            caps: Caps {
                terminal: args.terminal,
                files: files.is_some(),
                power: args.power,
                mount: args.mount,
                agent: agent.is_some(),
            },
            agent,
            files,
            app_domain: args.app_domain.clone(),
            owner,
        },
        containers: RwLock::default(),
        refreshing: tokio::sync::Mutex::default(),
        usage: RwLock::default(),
        updatable: RwLock::new(updatable),
        store_updates: RwLock::new(store_updates),
        titles: RwLock::default(),
        buildx_reported: Default::default(),
        health: RwLock::default(),
        engine_failing: RwLock::default(),
        fallback_failing: RwLock::default(),
        backup_failures: RwLock::new(backup_failures),
        copies,
        mounts: disks::staging(),
        release: update::State::default(),
        cloud: cloud::State::default(),
        app_names: appnames::State::default(),
    });

    tokio::spawn(host::sample_loop(shared.clone()));
    tokio::spawn(app_loop(shared.clone(), engine_down));
    tokio::spawn(stats_loop(shared.clone()));
    tokio::spawn(update_loop(shared.clone()));
    tokio::spawn(smart_loop(shared.clone()));
    tokio::spawn(source_loop(shared.clone()));
    tokio::spawn(update::check_loop(shared.clone()));
    tokio::spawn(backup_loop(shared.clone()));
    tokio::spawn(copies::check_loop(shared.clone()));

    let router = Router::new()
        .route("/ws", get(ws::upgrade))
        .route("/ws/term", get(term::upgrade))
        .route(
            "/api/files",
            get(files::list)
                .post(files::act)
                .layer(DefaultBodyLimit::max(SMALL_BODY)),
        )
        .route("/api/files/raw", get(files::download).post(files::upload))
        .route(
            "/api/files/text",
            get(files::read_text)
                .put(files::write_text)
                .layer(DefaultBodyLimit::max(TEXT_BODY)),
        )
        .route("/api/files/size", get(files::size))
        .route("/api/files/search", get(files::search))
        .route(
            "/api/files/archive",
            post(files::archive).layer(DefaultBodyLimit::max(SMALL_BODY)),
        )
        .route(
            "/api/files/share",
            get(files::list_shares)
                .post(files::create_share)
                .delete(files::revoke_share)
                .layer(DefaultBodyLimit::max(SMALL_BODY)),
        )
        .route("/s/{token}", any(files::open_share))
        .route("/api/cloud/{provider}/callback", get(cloud::callback))
        .route(
            "/api/agent/runs",
            post(agent::start).layer(DefaultBodyLimit::max(SMALL_BODY)),
        )
        .route("/api/agent/runs/{run}/events", get(agent::events))
        .route(
            "/api/agent/runs/{run}/approval",
            post(agent::answer).layer(DefaultBodyLimit::max(SMALL_BODY)),
        )
        .route("/api/agent/runs/{run}/stop", post(agent::stop))
        .layer(DefaultBodyLimit::max(MAX_UPLOAD))
        .fallback_service(ServeDir::new(&args.web))
        .with_state(shared.clone())
        .merge(shared.auth.routes());
    hearth_kit::serve(router, args.bind).await;
}

/// Earlier versions kept the password hash in `~/.config/hearth/config.json`.
fn import_legacy_password(auth: &auth::Auth) {
    let Some(home) = std::env::var_os("HOME") else {
        return;
    };
    let path = PathBuf::from(home).join(".config/hearth/config.json");
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let hash = serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|v| v["password_hash"].as_str().map(str::to_owned));
    if let Some(hash) = hash {
        auth.import_hash(&hash);
    }
}

/// Keeps the app list fresh. Commands also refresh it right away.
async fn app_loop(shared: Arc<Shared>, mut failing: bool) {
    // First, so no app is renamed a moment after it is listed.
    let named = shared.clone();
    let _ = tokio::task::spawn_blocking(move || named.load_titles()).await;
    loop {
        match shared.refresh_apps().await {
            Ok(()) => {
                failing = false;
                *shared.engine_failing.write().unwrap() = None;
            }
            Err(e) => {
                shared
                    .engine_failing
                    .write()
                    .unwrap()
                    .get_or_insert_with(std::time::Instant::now);
                // Say it once, not every three seconds.
                if !failing {
                    eprintln!("hearthd: cannot list apps: {e}");
                }
                failing = true;
            }
        }
        tokio::time::sleep(APP_POLL).await;
    }
}

/// Per-container CPU and memory. `docker stats` takes a second or two, so
/// it runs on its own clock.
async fn stats_loop(shared: Arc<Shared>) {
    loop {
        // A down or too-old engine is not asked for stats. The next pass
        // tries the version again, because a failure is not remembered.
        if shared.docker().api_version().await.is_ok() {
            if let Ok(mut usage) = shared.docker().stats().await {
                if shared.engines.state().fallback_live {
                    if let Ok(more) = shared.engines.fallback.stats().await {
                        usage.extend(more);
                    }
                }
                *shared.usage.write().unwrap() = usage;
            }
        }
        tokio::time::sleep(STATS_POLL).await;
    }
}

async fn update_loop(shared: Arc<Shared>) {
    // Let the first container list arrive before asking about its images.
    tokio::time::sleep(Duration::from_secs(20)).await;
    loop {
        ops::check_updates(&shared).await;
        tokio::time::sleep(UPDATE_CHECK).await;
    }
}

/// Downloads the added stores again now and then, like CasaOS's catalog
/// update. A click on the store page does the same at once.
async fn source_loop(shared: Arc<Shared>) {
    tokio::time::sleep(Duration::from_secs(60)).await;
    loop {
        if !shared.db.sources().is_empty() {
            // Already running from a click: this pass is not needed.
            let _ = ops::refresh_sources(&shared, true);
        }
        tokio::time::sleep(SOURCE_REFRESH).await;
    }
}

/// Takes the scheduled backups that are due.
async fn backup_loop(shared: Arc<Shared>) {
    // What a job left when hearthd last stopped, before new ones start.
    backups::recover(&shared).await;
    loop {
        tokio::time::sleep(backups::check_every()).await;
        backups::take_due(&shared);
    }
}

async fn smart_loop(shared: Arc<Shared>) {
    loop {
        let last = shared.health.read().unwrap().clone();
        let health = smart::read_all(last).await;
        *shared.health.write().unwrap() = health;
        tokio::time::sleep(SMART_CHECK).await;
    }
}
