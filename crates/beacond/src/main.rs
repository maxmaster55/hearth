//! `beacond` turns a Linux box into a home router and serves the page that
//! manages it.
//!
//! Settings are edited as a draft, rendered into nftables rules,
//! systemd-networkd units and settings for dnsmasq and hostapd, and applied
//! with a countdown that undoes them unless they are kept.

mod blocklist;
mod db;
mod demo;
mod devices;
mod dnslog;
mod keys;
mod observe;
mod ops;
mod render;
mod stage;
mod system;
mod tunnel;
mod validate;
mod watch;
mod ws;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::routing::get;
use axum::Router;
use hearth_kit::alerts::Alerts;
use hearth_kit::jobs::Jobs;
use hearth_kit::{auth, die, notify};
use hearth_proto::net::{ServerMsg, Snapshot};
use hearth_proto::{Event, Level};
use tokio::sync::{broadcast, watch as watch_channel};
use tower_http::services::ServeDir;

use db::{Db, Store};
use system::System;

/// How many events a newly connected browser is shown.
const EVENT_BACKLOG: usize = 40;
pub const NOTIFY_KEY: &str = "notify_url";

pub struct Shared {
    pub snapshot: watch_channel::Sender<Snapshot>,
    /// Messages for every open browser: events, job output, the draft.
    pub wire: broadcast::Sender<ServerMsg>,
    pub db: Arc<Db>,
    pub auth: Arc<auth::Auth>,
    pub system: System,
    pub jobs: Jobs,
    pub alerts: Alerts,
    pub stage: Mutex<stage::Stage>,
    /// Held while the system is being changed, so applies do not overlap.
    pub applying: tokio::sync::Mutex<()>,
    pub registry: Mutex<devices::Registry>,
    pub dns: Mutex<dnslog::DnsLog>,
    pub line: Mutex<watch::Line>,
    pub tunnel: Mutex<tunnel::Health>,
    /// Held while a remote server is being tried out.
    pub testing: tokio::sync::Mutex<()>,
    /// The bedtime set last given to the firewall; `None` forces a resend.
    pub asleep_sent: Mutex<Option<Vec<String>>>,
    pub lists_changed: tokio::sync::Notify,
    /// Generated files, leases and the DNS log.
    pub run: PathBuf,
    /// The last copy of each blocklist, kept over a restart.
    pub lists: PathBuf,
}

impl Shared {
    /// Records something that happened and tells every browser.
    pub fn emit(&self, text: impl Into<String>) {
        let event = Event {
            time: hearth_kit::now(),
            app: None,
            text: text.into(),
        };
        self.db.add_event(&event);
        // No receivers just means no browser is open.
        let _ = self.wire.send(ServerMsg::Event(event));
    }

    /// Pushes a notification in the background, if an address is set.
    pub fn notify(&self, title: &str, text: &str, level: Level) {
        let Some(url) = self.db.get(NOTIFY_KEY).filter(|url| !url.is_empty()) else {
            return;
        };
        let (title, text) = (title.to_owned(), text.to_owned());
        tokio::task::spawn_blocking(move || {
            if let Err(message) = notify::send(&url, &title, &text, level) {
                hearth_kit::log!("{message}");
            }
        });
    }
}

struct Args {
    bind: SocketAddr,
    web: PathBuf,
    data: Option<PathBuf>,
    demo: bool,
    /// Print the files the saved settings turn into, and exit.
    render: Option<PathBuf>,
    /// Settings to render instead of the saved ones.
    config: Option<PathBuf>,
}

const HELP: &str = "\
beacond [options]

  --bind ADDR    address to listen on (default 127.0.0.1:8788)
  --web DIR      folder holding index.html and pkg/ (default ./web-net)
  --data DIR     where Beacon keeps its database and generated files
                 (default /var/lib/beacon as root, else ~/.local/share/beacon)
  --demo         simulate a home network; nothing real is touched
  --render DIR   write the files the saved settings turn into to DIR, and exit
  --config FILE  with --render: use this settings export instead of the saved ones

Changing the network needs root. Without it, beacond shows the network
but applies nothing.";

fn parse_args() -> Result<Args, String> {
    let mut args = Args {
        bind: "127.0.0.1:8788".parse().unwrap(),
        web: PathBuf::from("web-net"),
        data: None,
        demo: false,
        render: None,
        config: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        let mut value = |what: &str| it.next().ok_or(format!("{arg} needs {what}"));
        match arg.as_str() {
            "--bind" => {
                let text = value("an address, like 0.0.0.0:8788")?;
                args.bind = text.parse().map_err(|e| format!("--bind {text}: {e}"))?;
            }
            "--web" => args.web = value("a folder")?.into(),
            "--data" => args.data = Some(value("a folder")?.into()),
            "--render" => args.render = Some(value("a folder")?.into()),
            "--config" => args.config = Some(value("a file")?.into()),
            "--demo" => args.demo = true,
            "-h" | "--help" => {
                println!("{HELP}");
                std::process::exit(0);
            }
            other => return Err(format!("unknown argument {other}; try --help")),
        }
    }
    Ok(args)
}

/// Writes every generated file for `config` into `dir`, for inspection.
fn render_to(
    config: &hearth_proto::net::Config,
    run: &std::path::Path,
    dir: &std::path::Path,
) -> Result<usize, String> {
    let rendered = render::all(config, run);
    let mut files = vec![
        ("beacon.nft".to_owned(), rendered.nftables),
        ("docker.nft".to_owned(), rendered.docker),
        ("dnsmasq.conf".to_owned(), rendered.dnsmasq),
    ];
    if let Some(text) = rendered.hostapd {
        files.push(("hostapd.conf".to_owned(), text));
    }
    if let Some(text) = rendered.pppd {
        files.push(("pppd.conf".to_owned(), text));
    }
    if let Some(text) = rendered.tunnel {
        files.push(("sing-box.json".to_owned(), text));
    }
    files.extend(rendered.networkd);
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    for (name, text) in &files {
        std::fs::write(dir.join(name), text).map_err(|e| format!("cannot write {name}: {e}"))?;
    }
    Ok(files.len())
}

#[tokio::main]
async fn main() {
    hearth_kit::init("beacond");
    let args = parse_args().unwrap_or_else(|message| die(message));
    let data = args.data.clone().unwrap_or_else(|| {
        if !args.demo && system::is_root() {
            PathBuf::from("/var/lib/beacon")
        } else {
            hearth_kit::data_dir("beacon")
        }
    });
    // The demo keeps its own database: pretend devices are not real history.
    let data = if args.demo { data.join("demo") } else { data };
    let run = data.join("run");
    if let Err(e) = std::fs::create_dir_all(&run) {
        die(format!("cannot create {}: {e}", run.display()));
    }
    let db = Arc::new(
        Db::open(&data.join("beacon.db"), db::MIGRATIONS).unwrap_or_else(|message| die(message)),
    );
    let stage = stage::Stage::load(&db, args.demo);

    if let Some(dir) = &args.render {
        let config = match &args.config {
            Some(file) => std::fs::read_to_string(file)
                .map_err(|e| format!("cannot read {}: {e}", file.display()))
                .and_then(|json| {
                    serde_json::from_str(&json).map_err(|e| format!("{}: {e}", file.display()))
                })
                .and_then(validate::check)
                .unwrap_or_else(|message| die(message)),
            None => stage.applied().clone(),
        };
        match render_to(&config, &run, dir) {
            Ok(count) => {
                println!("Wrote {count} files to {}.", dir.display());
                return;
            }
            Err(message) => die(message),
        }
    }
    if !args.web.join("index.html").is_file() {
        die(format!(
            "no index.html in {}; pass --web or run from the project root",
            args.web.display()
        ));
    }

    let system = if args.demo {
        System::Demo(demo::Demo::new())
    } else {
        let real = system::Real::new(run.clone());
        if !real.is_root() {
            hearth_kit::log!("not running as root: the network is shown but cannot be changed.");
        }
        System::Real(real)
    };
    let auth = Arc::new(auth::Auth::new(db.clone(), "beacon_session"));
    if !auth.has_password() {
        hearth_kit::log!(
            "no password is set yet. Open the page to set one. From another machine you will be asked for this setup code: {}",
            auth.setup_code()
        );
    }

    let (snapshot, _) = watch_channel::channel(Snapshot::default());
    let (wire, _) = broadcast::channel(256);
    let registry =
        devices::Registry::new(db.devices(), devices::Vendors::load(&data.join("oui.txt")));
    let shared = Arc::new(Shared {
        snapshot,
        jobs: {
            let wire = wire.clone();
            Jobs::new(move |id, title, state, line| {
                let _ = wire.send(ServerMsg::Job {
                    id,
                    title,
                    state,
                    line,
                });
            })
        },
        wire,
        db,
        auth,
        system,
        alerts: Alerts::default(),
        stage: Mutex::new(stage),
        applying: tokio::sync::Mutex::new(()),
        registry: Mutex::new(registry),
        dns: Mutex::default(),
        line: Mutex::default(),
        tunnel: Mutex::default(),
        testing: tokio::sync::Mutex::default(),
        asleep_sent: Mutex::new(None),
        lists_changed: tokio::sync::Notify::new(),
        run,
        lists: data.join("lists"),
    });

    stage::start(&shared).await;
    tokio::spawn(watch::observe_loop(shared.clone()));
    tokio::spawn(watch::latency_loop(shared.clone()));
    tokio::spawn(watch::tunnel_loop(shared.clone()));
    tokio::spawn(watch::lists_loop(shared.clone()));
    tokio::spawn(watch::ddns_loop(shared.clone()));

    let router = Router::new()
        .route("/ws", get(ws::upgrade))
        .fallback_service(ServeDir::new(&args.web))
        .with_state(shared.clone())
        .merge(shared.auth.routes());
    hearth_kit::serve(router, args.bind).await;
}
