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
        Ok(()) => ws.on_upgrade(move |socket| client(socket, shared)),
        Err(refusal) => refusal,
    }
}

async fn send(socket: &mut WebSocket, msg: &ServerMsg) -> bool {
    let text = serde_json::to_string(msg).expect("protocol messages serialise");
    socket.send(Message::Text(text.into())).await.is_ok()
}

async fn client(mut socket: WebSocket, shared: Arc<Shared>) {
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
        if !send(&mut socket, msg).await {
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
                if !send(&mut socket, &msg).await {
                    return;
                }
            }
            shared_msg = wire.recv() => match shared_msg {
                Ok(msg) => {
                    if !send(&mut socket, &msg).await {
                        return;
                    }
                }
                // A slow tab missed some messages. The draft is the one that
                // must not be stale, so send it again.
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    if !send(&mut socket, &stage::message(&shared)).await {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => return,
            },
            frame = socket.recv() => match frame {
                Some(Ok(Message::Text(text))) => {
                    let replies = match serde_json::from_str::<ClientMsg>(text.as_str()) {
                        Ok(msg) => ops::handle(&shared, msg).await.unwrap_or_else(|text| {
                            // The page may have shown the change already;
                            // the draft says what really holds.
                            vec![ServerMsg::Error { text }, stage::message(&shared)]
                        }),
                        Err(e) => vec![ServerMsg::Error { text: format!("Unreadable command: {e}") }],
                    };
                    for reply in &replies {
                        if !send(&mut socket, reply).await {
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
