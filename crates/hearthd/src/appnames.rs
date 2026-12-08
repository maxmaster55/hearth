//! A name for every app (`--app-domain`): the app `hermes` on a server
//! named under `homeserver` answers at `http://hermes.homeserver/`. nginx
//! on the machine does the passing; `hearth-priv` writes its file
//! (`app_sites`), so this side only decides which names there should be
//! and asks when that changes.

use std::sync::{Arc, Mutex};

use hearth_proto::{app_host, App};
use serde::Serialize;
use serde_json::json;

use crate::{privileged, Shared};

/// One app name, as the helper's `app_sites` request takes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Site {
    pub name: String,
    pub port: u16,
    pub https: bool,
}

/// The names `apps` should have under `domain`: one per app with a port,
/// named by its id when the id is a DNS label (other apps have none).
/// `before` is the last list: a stopped app whose port Docker no longer
/// reports keeps its name, so starting and stopping never rewrites nginx.
/// Sorted by name, so the same apps always make the same list.
pub fn sites(apps: &[App], domain: &str, before: &[Site]) -> Vec<Site> {
    let mut out: Vec<Site> = apps
        .iter()
        .filter(|app| app_host(&app.id, domain).is_some())
        .filter_map(|app| match app.port {
            Some(port) if port != 0 => Some(Site {
                name: app.id.clone(),
                port,
                https: app.scheme == "https",
            }),
            _ if !app.running() => before.iter().find(|s| s.name == app.id).cloned(),
            _ => None,
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// What was asked of the helper, and what it said.
#[derive(Default)]
pub struct State(Mutex<Inner>);

#[derive(Default)]
struct Inner {
    /// The list as last worked out from the apps.
    wanted: Vec<Site>,
    /// The last list the helper took.
    accepted: Option<Vec<Site>>,
    /// The last list it refused, which is not asked again until the list
    /// changes or hearthd restarts, so a refusal is one event.
    failed: Option<Vec<Site>>,
    /// A request is on its way; the next refresh looks again once it is back.
    sending: bool,
}

/// After each app refresh: when names are on and the wanted list differs
/// from what the helper last took, asks it in the background. The refresh
/// never waits on the helper.
pub fn sync(shared: &Arc<Shared>) {
    let Some(domain) = shared.config.app_domain.as_deref() else {
        return;
    };
    let wanted = {
        let snapshot = shared.snapshot.borrow();
        let mut state = shared.app_names.0.lock().unwrap();
        let wanted = sites(&snapshot.apps, domain, &state.wanted);
        state.wanted = wanted.clone();
        let known =
            state.accepted.as_ref() == Some(&wanted) || state.failed.as_ref() == Some(&wanted);
        if state.sending || known {
            return;
        }
        state.sending = true;
        wanted
    };
    let shared = shared.clone();
    tokio::spawn(async move {
        let result = privileged::ask(json!({ "op": "app_sites", "sites": wanted })).await;
        let failed = {
            let mut state = shared.app_names.0.lock().unwrap();
            state.sending = false;
            match result {
                Ok(_) => {
                    state.accepted = Some(wanted);
                    state.failed = None;
                    None
                }
                Err(reason) => {
                    state.failed = Some(wanted);
                    Some(reason)
                }
            }
        };
        if let Some(reason) = failed {
            shared.emit(None, format!("The app names could not be set up: {reason}"));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use hearth_proto::AppState;

    fn app(id: &str, port: Option<u16>, scheme: &str, state: AppState) -> App {
        App {
            id: id.into(),
            port,
            scheme: scheme.into(),
            state,
            ..App::default()
        }
    }

    fn site(name: &str, port: u16, https: bool) -> Site {
        Site {
            name: name.into(),
            port,
            https,
        }
    }

    #[test]
    fn apps_with_a_port_and_a_plain_id_get_a_name() {
        let apps = [
            app("vault", Some(8443), "https", AppState::Running),
            app("hermes", Some(8642), "http", AppState::Running),
            app("no-port", None, "http", AppState::Running),
            app("My_App", Some(9000), "http", AppState::Running),
            app("sleepy", Some(7000), "", AppState::Stopped),
        ];
        assert_eq!(
            sites(&apps, "homeserver", &[]),
            [
                site("hermes", 8642, false),
                site("sleepy", 7000, false),
                site("vault", 8443, true),
            ],
            "sorted, ids that are not DNS labels and apps without a port left out"
        );
        assert!(sites(&apps, "bad domain", &[]).is_empty());
    }

    #[test]
    fn a_stopped_app_keeps_its_name_and_a_removed_one_loses_it() {
        let before = [site("hermes", 8642, false), site("gone", 9000, false)];
        // Docker reports no port for a stopped container.
        let apps = [app("hermes", None, "http", AppState::Stopped)];
        assert_eq!(
            sites(&apps, "homeserver", &before),
            [site("hermes", 8642, false)]
        );
        // A running app without a port has none.
        let apps = [app("hermes", None, "http", AppState::Running)];
        assert!(sites(&apps, "homeserver", &before).is_empty());
        // A changed port is the new one.
        let apps = [app("hermes", Some(8643), "http", AppState::Stopped)];
        assert_eq!(
            sites(&apps, "homeserver", &before),
            [site("hermes", 8643, false)]
        );
    }

    #[test]
    fn the_request_is_what_the_helper_takes() {
        let request = json!({ "op": "app_sites", "sites": [site("vault", 8443, true)] });
        assert_eq!(
            request.to_string(),
            r#"{"op":"app_sites","sites":[{"https":true,"name":"vault","port":8443}]}"#
        );
    }
}
