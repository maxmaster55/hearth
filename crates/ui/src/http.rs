//! Plain HTTP requests to the server, for the few things that are not on the
//! WebSocket: login, and file transfers.

use serde_json::Value;
use wasm_bindgen::JsCast;
use wasm_bindgen::JsValue;
use wasm_bindgen_futures::JsFuture;
use web_sys::{Request, RequestInit, Response};

use crate::dom;

/// What a request carries.
pub enum Body {
    None,
    Json(Value),
    /// A file or other raw bytes, sent as they are.
    Raw(JsValue),
}

/// One request to the server: the status and the reply parsed as JSON.
pub async fn api(method: &str, path: &str, body: Body) -> Result<(u16, Value), ()> {
    let init = RequestInit::new();
    init.set_method(method);
    match &body {
        Body::None => {}
        Body::Json(value) => init.set_body(&JsValue::from_str(&value.to_string())),
        Body::Raw(raw) => init.set_body(raw),
    }
    let request = Request::new_with_str_and_init(path, &init).map_err(drop)?;
    if matches!(body, Body::Json(_)) {
        request
            .headers()
            .set("Content-Type", "application/json")
            .map_err(drop)?;
    }
    let response: Response = JsFuture::from(dom::window().fetch_with_request(&request))
        .await
        .map_err(drop)?
        .unchecked_into();
    let text = JsFuture::from(response.text().map_err(drop)?)
        .await
        .map_err(drop)?;
    let parsed = serde_json::from_str(&text.as_string().unwrap_or_default()).unwrap_or(Value::Null);
    Ok((response.status(), parsed))
}
