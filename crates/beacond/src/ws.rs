//! One WebSocket per browser tab: snapshots and shared messages go out,
//! commands come in.

use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use hearth_proto::net::{ClientMsg, ServerMsg, VERSION};
use tokio::sync::broadcast;

use crate::{ops, stage, Shared, EVENT_BACKLOG, NOTIFY_KEY};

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

/// Sends while the socket's session still holds. After a logout or a
/// password change elsewhere the session is gone: nothing more is sent and
/// the socket closes, so an open tab or app cannot keep control.
async fn send_live(
    socket: &mut WebSocket,
    shared: &Shared,
    headers: &HeaderMap,
    msg: &ServerMsg,
) -> bool {
    shared.auth.is_authed(headers) && send(socket, msg).await
}

async fn client(mut socket: WebSocket, shared: Arc<Shared>, headers: HeaderMap) {
    let mut snapshots = shared.snapshot.subscribe();
    let mut wire = shared.wire.subscribe();
    let first = [
        ServerMsg::Hello {
            version: VERSION,
            demo: shared.system.is_demo(),
            events: shared.db.recent_events(EVENT_BACKLOG),
            jobs: shared.jobs.snapshot(),
            notify_url: shared.db.get(NOTIFY_KEY).unwrap_or_default(),
            tools: shared.system.tools(),
        },
        ServerMsg::Snapshot(snapshots.borrow_and_update().clone()),
        stage::message(&shared),
    ];
    for msg in &first {
        if !send_live(&mut socket, &shared, &headers, msg).await {
            return;
        }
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
            }
            shared_msg = wire.recv() => match shared_msg {
                Ok(msg) => {
                    if !send_live(&mut socket, &shared, &headers, &msg).await {
                        return;
                    }
                }
                // A slow tab missed some messages. The draft is the one that
                // must not be stale, so send it again, and say where each job
                // stands, since the end of one may be among them.
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    let jobs = shared.jobs.snapshot().into_iter().map(|job| ServerMsg::Job {
                        id: job.id,
                        title: job.title,
                        state: job.state,
                        line: None,
                    });
                    for msg in jobs.chain([stage::message(&shared)]) {
                        if !send_live(&mut socket, &shared, &headers, &msg).await {
                            return;
                        }
                    }
                }
                Err(broadcast::error::RecvError::Closed) => return,
            },
            frame = socket.recv() => match frame {
                Some(Ok(Message::Text(text))) => {
                    // Nor does a command from an ended session run.
                    if !shared.auth.is_authed(&headers) {
                        return;
                    }
                    let replies = match serde_json::from_str::<ClientMsg>(text.as_str()) {
                        Ok(msg) => ops::handle(&shared, msg).await.unwrap_or_else(|text| {
                            // The page may have shown the change already;
                            // the draft says what really holds.
                            vec![ServerMsg::Error { text }, stage::message(&shared)]
                        }),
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
