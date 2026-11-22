//! Asks `hearth-priv` to do something as root. `hearthd` runs as the
//! `hearth` user; the helper listens on a socket only that group can open,
//! takes one JSON request per connection and answers with one JSON reply.

use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

/// Where `hearth-priv.socket` listens. `HEARTH_PRIV_SOCKET` points
/// elsewhere, for tests.
const SOCKET: &str = "/run/hearth/priv.sock";
/// Longer than any request takes; formatting a disk is the slowest.
const WAIT: Duration = Duration::from_secs(30 * 60);

fn socket() -> String {
    std::env::var("HEARTH_PRIV_SOCKET")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| SOCKET.to_owned())
}

/// Sends `request` (`{"op": ..., fields}`) and returns what the helper did,
/// line by line, or why it refused.
pub async fn ask(request: Value) -> Result<Vec<String>, String> {
    ask_how_far(request).await.map_err(|(e, _)| e)
}

/// As [`ask`], and on failure also whether the helper changed anything
/// before it stopped: false for a refusal or a helper that could not be
/// reached, true when it may have (it failed partway, or its answer was
/// lost or late).
pub async fn ask_how_far(request: Value) -> Result<Vec<String>, (String, bool)> {
    let path = socket();
    let exchange = async {
        let mut stream = UnixStream::connect(&path).await.map_err(|e| {
            let text = format!(
                "Cannot reach Hearth's helper at {path} ({e}). Is hearth-priv.socket installed and running?"
            );
            (text, false)
        })?;
        let lost = |e: std::io::Error| (format!("The helper did not answer: {e}"), true);
        stream
            .write_all(format!("{request}\n").as_bytes())
            .await
            .map_err(lost)?;
        // The helper reads to the end of the request.
        stream.shutdown().await.map_err(lost)?;
        let mut reply = String::new();
        stream
            .take(1024 * 1024)
            .read_to_string(&mut reply)
            .await
            .map_err(lost)?;
        Ok::<_, (String, bool)>(reply)
    };
    let reply = tokio::time::timeout(WAIT, exchange)
        .await
        .map_err(|_| ("The helper took too long to answer.".to_owned(), true))??;
    let reply: Value = serde_json::from_str(reply.trim())
        .map_err(|_| ("The helper's answer was not understood.".to_owned(), true))?;
    if reply["ok"] == true {
        Ok(reply["done"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|line| line.as_str().map(str::to_owned))
            .collect())
    } else {
        let changed = reply["done"].as_array().is_some_and(|d| !d.is_empty());
        Err((
            reply["error"]
                .as_str()
                .unwrap_or("The helper refused without a reason.")
                .to_owned(),
            changed,
        ))
    }
}
