//! One WebSocket per browser tab: snapshots and shared messages go out,
//! commands come in, and a tab may follow one app's details and logs.

use std::collections::HashMap;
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
/// Commands one tab may have waiting for the one that runs.
const COMMANDS_WAITING: usize = 64;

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
    /// Kept so `lines` stays open while no container prints anything.
    tx: mpsc::Sender<String>,
    /// Per container id: when the container had started, and its reader.
    readers: HashMap<String, (String, JoinSet<()>)>,
}

impl Watch {
    fn start(shared: &Shared, id: String) -> Watch {
        let detail = apps::detail(
            &id,
            &shared.containers.read().unwrap(),
            &shared.config.stacks,
        );
        let (tx, lines) = mpsc::channel(256);
        let mut watch = Watch {
            id,
            detail: AppDetail::default(),
            lines,
            tx,
            readers: HashMap::new(),
        };
        watch.follow(shared, detail);
        watch
    }

    /// Takes the app's new details, and reads the logs of containers that
    /// are new. `docker logs` ends when its container stops, so one that
    /// started again is read again, from that start on.
    fn follow(&mut self, shared: &Shared, detail: AppDetail) {
        self.readers
            .retain(|id, _| detail.containers.iter().any(|c| c.id == *id));
        let several = detail.containers.len() > 1;
        for container in &detail.containers {
            let since = match self.readers.get(&container.id) {
                Some((started, _)) if *started == container.started_at => continue,
                Some(_) => Some(container.started_at.as_str()),
                None => None,
            };
            // Logs and the terminal are covered because the app list stays empty while the engine is down or too old.
            let Ok(mut child) = shared
                .docker_for_container(&container.id)
                .follow_logs(&container.id, LOG_TAIL, since)
            else {
                continue;
            };
            // With several containers, say which one is talking.
            let (inner, mut prefixed) = mpsc::channel::<String>(64);
            jobs::forward(child.stdout.take(), inner.clone());
            jobs::forward(child.stderr.take(), inner);
            let (tx, name) = (self.tx.clone(), container.name.clone());
            let mut reader = JoinSet::new();
            reader.spawn(async move {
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
            self.readers.insert(
                container.id.clone(),
                (container.started_at.clone(), reader),
            );
        }
        self.detail = detail;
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
        // Cannot happen while the watch holds a sender itself.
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

/// Runs a tab's commands one after another, away from the socket: some wait
/// on the engine for many seconds (stopping an app does), and the page must
/// stay live meanwhile. A tab that closes has what it already sent done.
fn run_commands(
    shared: Arc<Shared>,
    headers: HeaderMap,
) -> (mpsc::Sender<ClientMsg>, mpsc::Receiver<Vec<ServerMsg>>) {
    let (tx, mut commands) = mpsc::channel::<ClientMsg>(COMMANDS_WAITING);
    let (reply, replies) = mpsc::channel(COMMANDS_WAITING);
    tokio::spawn(async move {
        while let Some(msg) = commands.recv().await {
            // The session may have ended while this one waited its turn.
            if !shared.auth.is_authed(&headers) {
                return;
            }
            let answer = ops::handle(&shared, msg)
                .await
                .unwrap_or_else(|text| vec![ServerMsg::Error { text }]);
            let _ = reply.send(answer).await;
        }
    });
    (tx, replies)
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
    let (commands, mut replies) = run_commands(shared.clone(), headers.clone());
    // A disk change that waits for Keep is undone soon, whatever page is
    // open. While one is being made its lock is held, and it tells everyone.
    if shared.mounts.try_lock().is_ok_and(|staged| staged.waiting().is_some()) {
        let _ = commands.send(ClientMsg::Storage).await;
    }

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
                if let Some(current) = &mut watch {
                    let detail = apps::detail(&current.id, &shared.containers.read().unwrap(), &shared.config.stacks);
                    if detail != current.detail {
                        current.follow(&shared, detail.clone());
                        if !send_live(&mut socket, &shared, &headers, &ServerMsg::AppDetail(detail)).await {
                            return;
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
                // A slow tab missed some messages. The next snapshot is still
                // right, but a job whose end was missed would run forever on
                // the page, so say where each one stands.
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    for job in shared.jobs.snapshot() {
                        let msg = ServerMsg::Job { id: job.id, title: job.title, state: job.state, line: None, quiet: job.quiet };
                        if !send_live(&mut socket, &shared, &headers, &msg).await {
                            return;
                        }
                    }
                }
                Err(broadcast::error::RecvError::Closed) => return,
            },
            lines = next_lines(&mut watch) => {
                let id = watch.as_ref().map(|w| w.id.clone()).unwrap_or_default();
                if !send_live(&mut socket, &shared, &headers, &ServerMsg::Log { id, lines }).await {
                    return;
                }
            }
            // The channel closes only when the session ended.
            answer = replies.recv() => {
                let Some(answer) = answer else {
                    return;
                };
                for reply in &answer {
                    if !send_live(&mut socket, &shared, &headers, reply).await {
                        return;
                    }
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
                        Ok(msg) => match commands.try_send(msg) {
                            Ok(()) => Vec::new(),
                            Err(_) => vec![ServerMsg::Error { text: "Too much is waiting already. Try again in a moment.".into() }],
                        },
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
