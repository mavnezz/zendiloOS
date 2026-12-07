//! `/api/v1/sandboxes/{id}/terminal`: a window of a running sandbox's
//! terminal over a WebSocket (`sandboxes.manage`), as the Docker terminal's
//! (same messages, same origin, the CSRF token as a subprotocol).
//!
//! ```text
//! GET …/terminal?columns=120&rows=40&session=main   (upgraded)
//! → binary frames: what is typed
//! → {"type":"resize","columns":120,"rows":40}
//! ← binary frames: what the programs in the window wrote
//! ← {"type":"ended","reason":"exited"}   then the socket closes
//! ← {"type":"error","message":"…"}       it could not be opened
//! ```
//!
//! A window is a tmux client in the guest attached to the session named
//! (`main` by default, made if there is none): closing the window ends the
//! client only, and what runs in the session goes on.

use std::time::Duration;

use axum::Router;
use axum::extract::ws::{
    CloseFrame, Message, WebSocket, WebSocketUpgrade, rejection::WebSocketUpgradeRejection,
};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::get;
use futures_util::SinkExt;
use serde::Deserialize;
use zendiloos_identity::application::{AuthContext, Credentials};
use zendiloos_identity::domain::Permission;
use zendiloos_kernel::RequestContext;
use zendiloos_sandboxes::application::{SandboxesError, WindowInput, WindowOutput};

use crate::auth::{Auth, check_same_origin, credentials};
use crate::error::ApiError;
use crate::extract::{ApiPath as Path, Client};
use crate::routes::terminal::{TerminalEnd, TerminalMessage, TerminalRequest};
use crate::state::ApiState;

/// How often the session behind an open window is checked again.
const SESSION_CHECK: Duration = Duration::from_secs(60);
/// A ping keeps the reverse proxy from closing a window nothing happens in.
const PING_EVERY: Duration = Duration::from_secs(30);
/// Nothing typed for this long ends the window (its tmux session goes on).
const IDLE_LIMIT: Duration = Duration::from_secs(60 * 60);
/// What is typed or pasted at once.
const MAX_CLIENT_MESSAGE: usize = 64 * 1024;
/// The tmux session a window attaches to unless another is named.
const DEFAULT_SESSION: &str = "main";

pub(crate) fn router() -> Router<ApiState> {
    Router::new().route(&format!("{}/sandboxes/{{id}}/terminal", crate::API_V1), get(upgrade))
}

#[derive(Debug, Deserialize)]
pub(crate) struct WindowParams {
    columns: Option<u16>,
    rows: Option<u16>,
    /// The tmux session: letters, digits, `-` and `_`, 32 at most.
    session: Option<String>,
}

async fn upgrade(
    auth: Auth,
    State(state): State<ApiState>,
    Client(client): Client,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(params): Query<WindowParams>,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Result<Response, ApiError> {
    // The upgrade is a GET, which carries no CSRF token: without this check
    // any page could open a window with the visitor's cookie.
    check_same_origin(&headers)?;
    auth.require(Permission::SandboxesManage)?;
    let upgrade = upgrade.map_err(|rejection| ApiError::BadRequest(rejection.body_text()))?;
    let credentials = credentials(&headers, state.secure_cookies).ok_or(ApiError::Unauthenticated)?;
    Ok(upgrade
        .protocols([crate::auth::SOCKET_PROTOCOL])
        .max_message_size(MAX_CLIENT_MESSAGE)
        .on_upgrade(move |socket| serve(socket, state, credentials, auth.0, client, id, params)))
}

async fn say(socket: &mut WebSocket, message: &TerminalMessage) -> bool {
    let text = serde_json::to_string(message).expect("terminal messages serialize");
    socket.send(Message::Text(text.into())).await.is_ok()
}

async fn end(socket: &mut WebSocket, reason: TerminalEnd) {
    let _ = say(socket, &TerminalMessage::Ended { reason }).await;
    let _ = socket.send(Message::Close(Some(CloseFrame { code: 1000, reason: "ended".into() }))).await;
}

enum Event {
    Output(Option<WindowOutput>),
    Incoming(Option<Result<Message, axum::Error>>),
    Ping,
    CheckSession,
    Idle,
}

async fn serve(
    mut socket: WebSocket,
    state: ApiState,
    credentials: Credentials,
    viewer: AuthContext,
    client: RequestContext,
    id: String,
    params: WindowParams,
) {
    let (columns, rows) = (params.columns.unwrap_or(80), params.rows.unwrap_or(24));
    let session = params.session.unwrap_or_else(|| DEFAULT_SESSION.to_owned());
    let mut terminal =
        match state.sandboxes.open_terminal(&id, columns, rows, &session, &viewer.actor(), &client).await {
            Ok(terminal) => terminal,
            Err(error) => {
                // What went wrong inside stays in the log.
                let message = match error {
                    SandboxesError::Port(error) => {
                        tracing::error!(%error, "cannot open a sandbox's terminal");
                        "the terminal could not be opened".to_owned()
                    }
                    other => other.to_string(),
                };
                let _ = say(&mut socket, &TerminalMessage::Error { message }).await;
                let _ = socket.close().await;
                return;
            }
        };
    let mut ping = tokio::time::interval(PING_EVERY);
    ping.tick().await;
    let mut session_check = tokio::time::interval(SESSION_CHECK);
    session_check.tick().await;
    let mut typed_at = tokio::time::Instant::now();

    loop {
        let event = tokio::select! {
            output = terminal.window.output.recv() => Event::Output(output),
            incoming = socket.recv() => Event::Incoming(incoming),
            _ = ping.tick() => Event::Ping,
            _ = session_check.tick() => Event::CheckSession,
            () = tokio::time::sleep_until(typed_at + IDLE_LIMIT) => Event::Idle,
        };
        match event {
            Event::Output(Some(WindowOutput::Data(data))) => {
                if socket.send(Message::Binary(data.into())).await.is_err() {
                    break;
                }
            }
            Event::Output(Some(WindowOutput::Closed(_)) | None) => {
                end(&mut socket, TerminalEnd::Exited).await;
                break;
            }
            Event::Incoming(Some(Ok(Message::Binary(data)))) => {
                typed_at = tokio::time::Instant::now();
                if terminal.window.input.send(WindowInput::Data(data.to_vec())).await.is_err() {
                    end(&mut socket, TerminalEnd::Exited).await;
                    break;
                }
            }
            Event::Incoming(Some(Ok(Message::Text(text)))) => match serde_json::from_str(&text) {
                Ok(TerminalRequest::Resize { columns, rows }) => {
                    let _ = terminal.window.input.send(WindowInput::Resize { columns, rows }).await;
                }
                Err(error) => {
                    if !say(&mut socket, &TerminalMessage::Error { message: error.to_string() }).await {
                        break;
                    }
                }
            },
            Event::Incoming(Some(Ok(Message::Close(_)))) => {
                let _ = socket.close().await;
                break;
            }
            Event::Incoming(None | Some(Err(_))) => break,
            Event::Incoming(Some(Ok(_))) => {}
            Event::Ping => {
                if socket.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
            }
            Event::CheckSession => match state.identity.authenticate.verify(&credentials).await {
                Ok(fresh) if fresh.can(Permission::SandboxesManage) => {}
                _ => {
                    end(&mut socket, TerminalEnd::Session).await;
                    break;
                }
            },
            Event::Idle => {
                end(&mut socket, TerminalEnd::Idle).await;
                break;
            }
        }
    }
    // Dropping the window closes its tmux client; the session goes on.
    drop(terminal);
}
