//! The WebSocket to the server on the page's own host, at `/ws`.

use wasm_bindgen::prelude::*;
use web_sys::{MessageEvent, WebSocket};

use crate::dom;

pub struct Socket {
    ws: WebSocket,
    _open: Closure<dyn FnMut(web_sys::Event)>,
    _message: Closure<dyn FnMut(MessageEvent)>,
    _close: Closure<dyn FnMut(web_sys::Event)>,
}

impl Socket {
    /// Opens the socket. `None` means it could not even be created.
    pub fn open(on_open: fn(), on_text: fn(String), on_close: fn()) -> Option<Socket> {
        let location = dom::window().location();
        let scheme = if location.protocol().as_deref() == Ok("https:") {
            "wss"
        } else {
            "ws"
        };
        let url = format!("{scheme}://{}/ws", location.host().unwrap_or_default());
        let ws = WebSocket::new(&url).ok()?;
        let open = dom::listen(&ws, "open", move |_: web_sys::Event| on_open());
        let message = dom::listen(&ws, "message", move |e: MessageEvent| {
            if let Some(text) = e.data().as_string() {
                on_text(text);
            }
        });
        let close = dom::listen(&ws, "close", move |_: web_sys::Event| on_close());
        Some(Socket {
            ws,
            _open: open,
            _message: message,
            _close: close,
        })
    }

    /// Sends text. False when the socket is not open.
    pub fn send(&self, text: &str) -> bool {
        self.ws.ready_state() == WebSocket::OPEN && self.ws.send_with_str(text).is_ok()
    }

    pub fn close(&self) {
        let _ = self.ws.close();
    }
}
