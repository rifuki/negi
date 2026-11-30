//! What the screen needs from the computer, for the page's guide: whether negi may record the
//! screen and post input, whether screen sharing is on, and, on macOS, opening the right settings.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use tokio::net::TcpStream;

use super::{App, refuse};

fn device(app: &App, headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .and_then(|t| app.store.device(t))
        .map(|d| d.id)
}

/// `GET /api/screen/access`: `{"supported", "record", "control", "sharing"}`, each true or
/// false. On Linux `record` and `control` say whether the compositor, the GPU and the
/// libraries allow live video and input; elsewhere away from macOS, `{"supported": false}`.
pub(super) async fn status(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    if device(&app, &headers).is_none() {
        return refuse(StatusCode::UNAUTHORIZED, "this device is not paired");
    }
    if !cfg!(any(target_os = "macos", target_os = "linux")) {
        return Json(json!({ "supported": false })).into_response();
    }
    let sharing = tokio::time::timeout(Duration::from_millis(500), TcpStream::connect(super::screen::vnc()))
        .await
        .is_ok_and(|c| c.is_ok());
    let (record, control) = asked().await;
    Json(json!({ "supported": true, "record": record, "control": control, "sharing": sharing })).into_response()
}

#[cfg(target_os = "linux")]
async fn asked() -> (bool, bool) {
    use crate::stream::{capture, input};
    tokio::task::spawn_blocking(|| (capture::may_record(), input::may_control(false))).await.unwrap_or((false, false))
}

/// Asked of a new run of this binary: a running process keeps the first answers it got.
#[cfg(not(target_os = "linux"))]
async fn asked() -> (bool, bool) {
    let Ok(exe) = std::env::current_exe() else { return (false, false) };
    let out = tokio::process::Command::new(exe).arg("access").stdin(std::process::Stdio::null()).output().await;
    let said: serde_json::Value = out.ok().and_then(|o| serde_json::from_slice(&o.stdout).ok()).unwrap_or_default();
    (said["record"].as_bool().unwrap_or(false), said["control"].as_bool().unwrap_or(false))
}

#[derive(Deserialize)]
pub(super) struct Open {
    pane: String,
}

/// `POST /api/screen/settings` with `{"pane": "record" | "control" | "sharing" | "reveal"}`:
/// opens that page of System Settings on the Mac, or shows negi in Finder to drag into a list.
pub(super) async fn open(State(app): State<Arc<App>>, headers: HeaderMap, Json(open): Json<Open>) -> Response {
    let Some(id) = device(&app, &headers) else {
        return refuse(StatusCode::UNAUTHORIZED, "this device is not paired");
    };
    if !cfg!(target_os = "macos") {
        return refuse(StatusCode::NOT_FOUND, "only on macOS");
    }
    let target = match open.pane.as_str() {
        "record" => "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture".to_owned(),
        "control" => "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility".to_owned(),
        "sharing" => "x-apple.systempreferences:com.apple.Sharing-Settings.extension".to_owned(),
        "reveal" => match std::env::current_exe() {
            Ok(exe) => exe.to_string_lossy().into_owned(),
            Err(_) => return refuse(StatusCode::INTERNAL_SERVER_ERROR, "negi cannot find itself"),
        },
        _ => return refuse(StatusCode::BAD_REQUEST, "no such pane"),
    };
    let mut command = tokio::process::Command::new("open");
    if open.pane == "reveal" {
        command.arg("-R");
    }
    match command.arg(&target).status().await {
        Ok(s) if s.success() => {
            app.store.audit(&id, &format!("settings opened ({})", open.pane));
            Json(json!({ "ok": true })).into_response()
        }
        _ => refuse(StatusCode::INTERNAL_SERVER_ERROR, "the Mac did not open it"),
    }
}
