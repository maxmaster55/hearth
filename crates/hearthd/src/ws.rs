//! One WebSocket per browser tab: snapshots and shared messages go out,
//! commands come in, and a tab may follow one app's details and logs.

use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use hearth_proto::{AppDetail, ClientMsg, ServerMsg, VERSION};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinSet;

use crate::{apps, jobs, ops, Shared, EVENT_BACKLOG};

/// Log lines sent when an app's page opens.
const LOG_TAIL: usize = 200;
/// Most log lines put in one message, so a chatty app cannot stall the socket.
const LOG_BATCH: usize = 200;

pub async fn upgrade(
    ws: WebSocketUpgrade,
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
) -> Response {
    // The socket carries everything, so this is where login is enforced.
    match shared.auth.guard(&headers) {
        Ok(()) => ws.on_upgrade(move |socket| client(socket, shared, headers)),
        Err(refusal) => refusal,
    }
}

async fn send(socket: &mut WebSocket, msg: &ServerMsg) -> bool {
    let text = serde_json::to_string(msg).expect("protocol messages serialise");
    socket.send(Message::Text(text.into())).await.is_ok()
}

/// Sends while the socket's session still holds. A person removed, logged
/// out, or whose password changed elsewhere gets nothing more, and the
/// socket closes; the page then finds no session and shows the login.
async fn send_live(socket: &mut WebSocket, shared: &Shared, headers: &HeaderMap, msg: &ServerMsg) -> bool {
    shared.auth.is_authed(headers) && send(socket, msg).await
}

/// The app a tab is following. Dropping it stops the log readers, which
/// kills their `docker logs` processes.
struct Watch {
    id: String,
    detail: AppDetail,
    lines: mpsc::Receiver<String>,
    _readers: JoinSet<()>,
}

impl Watch {
    fn start(shared: &Shared, id: String) -> Watch {
        let detail = apps::detail(
            &id,
            &shared.containers.read().unwrap(),
            &shared.config.stacks,
        );
        let (tx, lines) = mpsc::channel(256);
        let mut readers = JoinSet::new();
        let several = detail.containers.len() > 1;
        for container in &detail.containers {
            // Logs and the terminal are covered because the app list stays empty while the engine is down or too old.
            let Ok(mut child) = shared
                .docker_for_container(&container.id)
                .follow_logs(&container.id, LOG_TAIL)
            else {
                continue;
            };
            // With several containers, say which one is talking.
            let (inner, mut prefixed) = mpsc::channel::<String>(64);
            jobs::forward(child.stdout.take(), inner.clone());
            jobs::forward(child.stderr.take(), inner);
            let (tx, name) = (tx.clone(), container.name.clone());
            readers.spawn(async move {
                // Owning the child here ties its life to this task.
                let _child = child;
                while let Some(line) = prefixed.recv().await {
                    let line = if several {
                        format!("{name} | {line}")
                    } else {
                        line
                    };
                    if tx.send(line).await.is_err() {
                        break;
                    }
                }
            });
        }
        Watch {
            id,
            detail,
            lines,
            _readers: readers,
        }
    }

    fn container_ids(&self) -> Vec<&str> {
        self.detail
            .containers
            .iter()
            .map(|c| c.id.as_str())
            .collect()
    }
}

/// The next batch of log lines, or never if nothing is being followed.
async fn next_lines(watch: &mut Option<Watch>) -> Vec<String> {
    let Some(watch) = watch else {
        return std::future::pending().await;
    };
    let mut batch = Vec::new();
    match watch.lines.recv().await {
        Some(first) => batch.push(first),
        // Every reader ended (the containers stopped); wait for a re-watch.
        None => return std::future::pending().await,
    }
    while batch.len() < LOG_BATCH {
        match watch.lines.try_recv() {
            Ok(line) => batch.push(line),
            Err(_) => break,
        }
    }
    batch
}

async fn client(mut socket: WebSocket, shared: Arc<Shared>, headers: HeaderMap) {
    let mut snapshots = shared.snapshot.subscribe();
    let mut wire = shared.wire.subscribe();
    let hello = ServerMsg::Hello {
        version: VERSION,
        demo: shared.config.demo,
        events: shared.db.recent_events(EVENT_BACKLOG),
        caps: shared.config.caps,
        app_domain: shared.config.app_domain.clone().unwrap_or_default(),
        notify_url: shared.db.get(ops::NOTIFY_KEY).unwrap_or_default(),
        jobs: shared.jobs.snapshot(),
    };
    if !send(&mut socket, &hello).await {
        return;
    }
    let first = ServerMsg::Snapshot(snapshots.borrow_and_update().clone());
    if !send(&mut socket, &first).await {
        return;
    }
    let mut watch: Option<Watch> = None;

    loop {
        tokio::select! {
            changed = snapshots.changed() => {
                if changed.is_err() {
                    return;
                }
                let msg = ServerMsg::Snapshot(snapshots.borrow_and_update().clone());
                if !send_live(&mut socket, &shared, &headers, &msg).await {
                    return;
                }
                // Keep the followed app's page current, and re-attach the
                // logs when its containers were replaced (after an update).
                if let Some(current) = &watch {
                    let detail = apps::detail(&current.id, &shared.containers.read().unwrap(), &shared.config.stacks);
                    if detail != current.detail {
                        let ids: Vec<&str> = detail.containers.iter().map(|c| c.id.as_str()).collect();
                        let fresh = if ids == current.container_ids() {
                            None
                        } else {
                            Some(Watch::start(&shared, current.id.clone()))
                        };
                        if !send_live(&mut socket, &shared, &headers, &ServerMsg::AppDetail(detail.clone())).await {
                            return;
                        }
                        match fresh {
                            Some(fresh) => watch = Some(fresh),
                            None => watch.as_mut().expect("checked above").detail = detail,
                        }
                    }
                }
            }
            shared_msg = wire.recv() => match shared_msg {
                Ok(msg) => {
                    if !send_live(&mut socket, &shared, &headers, &msg).await {
                        return;
                    }
                }
                // A slow tab missed some messages; the next snapshot is still right.
                Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return,
            },
            lines = next_lines(&mut watch) => {
                let id = watch.as_ref().map(|w| w.id.clone()).unwrap_or_default();
                if !send_live(&mut socket, &shared, &headers, &ServerMsg::Log { id, lines }).await {
                    return;
                }
            }
            frame = socket.recv() => match frame {
                Some(Ok(Message::Text(text))) => {
                    // Nor does such a person's command run.
                    if !shared.auth.is_authed(&headers) {
                        return;
                    }
                    let replies = match serde_json::from_str::<ClientMsg>(text.as_str()) {
                        Ok(ClientMsg::Watch { id }) => {
                            watch = id.map(|id| Watch::start(&shared, id));
                            watch.iter().map(|w| ServerMsg::AppDetail(w.detail.clone())).collect()
                        }
                        Ok(msg) => ops::handle(&shared, msg).await.unwrap_or_else(|text| vec![ServerMsg::Error { text }]),
                        Err(e) => vec![ServerMsg::Error { text: format!("Unreadable command: {e}") }],
                    };
                    for reply in &replies {
                        if !send_live(&mut socket, &shared, &headers, reply).await {
                            return;
                        }
                    }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                Some(Ok(_)) => {}
            },
        }
    }
}
