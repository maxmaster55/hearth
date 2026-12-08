//! The web terminal: a real pseudo-terminal bridged to a WebSocket. Off
//! unless `--allow-terminal` is given, because it is a shell on the server.
//!
//! Binary frames carry bytes both ways. A text frame from the browser is a
//! resize: `{"cols": 120, "rows": 30}`.

use std::io::{Read, Write};
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use serde::Deserialize;
use tokio::sync::mpsc;

use crate::Shared;

#[derive(Deserialize)]
pub struct Target {
    /// A container id, or empty for a shell on the host.
    #[serde(default)]
    container: String,
}

#[derive(Deserialize)]
struct Resize {
    cols: u16,
    rows: u16,
}

pub async fn upgrade(
    socket: WebSocketUpgrade,
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(target): Query<Target>,
) -> Response {
    if let Err(refusal) = shared.auth.guard(&headers) {
        return refusal;
    }
    if !shared.config.caps.terminal {
        return StatusCode::FORBIDDEN.into_response();
    }
    let command = if target.container.is_empty() {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
        let mut command = CommandBuilder::new(shell);
        if let Some(home) = std::env::var_os("HOME") {
            command.cwd(home);
        }
        command
    } else {
        // Only containers Docker actually listed; the id goes on a command line.
        // Logs and the terminal are covered because the app list stays empty while the engine is down or too old.
        let known = shared
            .containers
            .read()
            .unwrap()
            .iter()
            .any(|c| c.id == target.container);
        if !known {
            return StatusCode::NOT_FOUND.into_response();
        }
        let docker = shared.docker_for_container(&target.container);
        let mut command = CommandBuilder::new(docker.bin());
        // Prefer bash where the image has it.
        command.args([
            "exec",
            "--interactive",
            "--tty",
            &target.container,
            "sh",
            "-c",
        ]);
        command.arg("command -v bash >/dev/null 2>&1 && exec bash || exec sh");
        for (key, value) in docker.env() {
            command.env(key, value);
        }
        command
    };
    socket.on_upgrade(move |socket| bridge(socket, command, shared, headers))
}

/// How often an idle terminal checks that its session still holds.
const SESSION_CHECK: std::time::Duration = std::time::Duration::from_secs(5);

/// A shell, for as long as the session that opened it holds. A logout, a
/// password change elsewhere or a removed account ends the session, and
/// with it the shell: within `SESSION_CHECK` when idle, at once on input.
async fn bridge(
    mut socket: WebSocket,
    mut command: CommandBuilder,
    shared: Arc<Shared>,
    headers: HeaderMap,
) {
    command.env("TERM", "xterm-256color");
    let size = PtySize {
        rows: 24,
        cols: 80,
        pixel_width: 0,
        pixel_height: 0,
    };
    let opened = native_pty_system().openpty(size).and_then(|pair| {
        let child = pair.slave.spawn_command(command)?;
        let reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;
        Ok((pair.master, child, reader, writer))
    });
    let (master, mut child, mut reader, mut writer) = match opened {
        Ok(parts) => parts,
        Err(e) => {
            let text = format!("\r\nCould not start a shell: {e}\r\n");
            let _ = socket.send(Message::Binary(text.into_bytes().into())).await;
            return;
        }
    };

    // The pty's ends are blocking, so each gets a thread and a channel.
    let (out_tx, mut out_rx) = mpsc::channel::<Vec<u8>>(64);
    std::thread::spawn(move || {
        let mut buffer = [0u8; 8192];
        while let Ok(read) = reader.read(&mut buffer) {
            if read == 0 || out_tx.blocking_send(buffer[..read].to_vec()).is_err() {
                break;
            }
        }
    });
    let (in_tx, mut in_rx) = mpsc::channel::<Vec<u8>>(64);
    std::thread::spawn(move || {
        while let Some(bytes) = in_rx.blocking_recv() {
            if writer
                .write_all(&bytes)
                .and_then(|()| writer.flush())
                .is_err()
            {
                break;
            }
        }
    });

    let mut check = tokio::time::interval(SESSION_CHECK);
    loop {
        tokio::select! {
            _ = check.tick() => {
                if !shared.auth.is_authed(&headers) {
                    break;
                }
            }
            output = out_rx.recv() => match output {
                Some(bytes) => {
                    if socket.send(Message::Binary(bytes.into())).await.is_err() {
                        break;
                    }
                }
                // The shell exited.
                None => break,
            },
            frame = socket.recv() => match frame {
                // Keystrokes from an ended session never reach the shell.
                Some(Ok(_)) if !shared.auth.is_authed(&headers) => break,
                Some(Ok(Message::Binary(bytes))) => {
                    if in_tx.send(bytes.to_vec()).await.is_err() {
                        break;
                    }
                }
                Some(Ok(Message::Text(text))) => {
                    if let Ok(resize) = serde_json::from_str::<Resize>(text.as_str()) {
                        let size = PtySize {
                            rows: resize.rows.clamp(2, 500),
                            cols: resize.cols.clamp(2, 1000),
                            pixel_width: 0,
                            pixel_height: 0,
                        };
                        let _ = master.resize(size);
                    }
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
        }
    }
    // Closing the tab must not leave a shell running on the server.
    let _ = child.kill();
    let _ = child.wait();
}
