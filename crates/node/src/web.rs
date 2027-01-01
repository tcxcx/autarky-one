use crate::actors::BrainRuntime;
use autarky_core::{FleetId, UiCommand};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use rand_core::{OsRng, RngCore};
use rust_embed::RustEmbed;
use serde::Deserialize;
use std::net::SocketAddr;
use subtle::ConstantTimeEq;
use tokio::net::TcpListener;

const NO_STORE: HeaderValue = HeaderValue::from_static("no-store");
const NO_REFERRER: HeaderValue = HeaderValue::from_static("no-referrer");

#[derive(RustEmbed)]
#[folder = "../../apps/autarky-central/dist"]
struct EmbeddedAssets;

#[derive(Clone)]
pub struct WebAuth {
    cookie_name: String,
    launch_token: String,
    session_cookie: String,
    port: u16,
}

impl WebAuth {
    pub fn generate(fleet_id: &FleetId, port: u16) -> Self {
        Self {
            cookie_name: fleet_id.session_cookie_name(port),
            launch_token: random_hex_32(),
            session_cookie: random_hex_32(),
            port,
        }
    }

    pub fn cookie_name(&self) -> &str {
        &self.cookie_name
    }

    pub fn launch_token(&self) -> &str {
        &self.launch_token
    }

    pub fn launch_url(&self) -> String {
        format!("http://127.0.0.1:{}/?token={}", self.port, self.launch_token)
    }

    fn set_cookie_header(&self) -> HeaderValue {
        HeaderValue::from_str(&format!(
            "{}={}; HttpOnly; SameSite=Strict; Path=/",
            self.cookie_name, self.session_cookie
        ))
        .expect("session cookie header is valid ascii")
    }

    fn host_allowed(&self, headers: &HeaderMap) -> bool {
        let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
            return false;
        };
        let expected_ip = format!("127.0.0.1:{}", self.port);
        let expected_local = format!("localhost:{}", self.port);
        host == expected_ip || host == expected_local
    }

    fn origin_allowed(&self, headers: &HeaderMap) -> bool {
        let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
            return false;
        };
        let expected_ip = format!("http://127.0.0.1:{}", self.port);
        let expected_local = format!("http://localhost:{}", self.port);
        origin == expected_ip || origin == expected_local
    }

    fn matches_launch_token(&self, candidate: &str) -> bool {
        ct_eq(candidate, &self.launch_token)
    }

    fn has_valid_cookie(&self, headers: &HeaderMap) -> bool {
        headers
            .get_all(header::COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|s| s.split(';'))
            .filter_map(|pair| pair.trim().split_once('='))
            .any(|(name, value)| name == self.cookie_name && ct_eq(value, &self.session_cookie))
    }

    fn authorized(&self, headers: &HeaderMap, query_token: Option<&str>) -> AuthKind {
        if self.has_valid_cookie(headers) {
            return AuthKind::Cookie;
        }
        if let Some(tok) = query_token {
            if self.matches_launch_token(tok) {
                return AuthKind::LaunchToken;
            }
        }
        AuthKind::Denied
    }
}

enum AuthKind {
    Cookie,
    LaunchToken,
    Denied,
}

#[derive(Clone)]
struct AppState {
    runtime: BrainRuntime,
    auth: WebAuth,
}

#[derive(Deserialize)]
struct TokenQuery {
    token: Option<String>,
}

pub struct WebServerHandle {
    pub addr: SocketAddr,
    pub launch_token: String,
    pub launch_url: String,
    shutdown_tx: Option<tokio::sync::oneshot::Sender<()>>,
    task: Option<tokio::task::JoinHandle<()>>,
}

impl WebServerHandle {
    pub fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }

    pub async fn shutdown_graceful(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        if let Some(task) = self.task.take() {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(3), task).await;
        }
    }
}

pub async fn start_server(
    bind_addr: SocketAddr,
    runtime: BrainRuntime,
) -> std::io::Result<WebServerHandle> {
    let listener = TcpListener::bind(bind_addr).await?;
    let addr = listener.local_addr()?;
    let fleet_id = runtime.fleet_id().clone();
    let auth = WebAuth::generate(&fleet_id, addr.port());
    let launch_token = auth.launch_token().to_string();
    let launch_url = auth.launch_url();

    let state = AppState { runtime, auth };
    let app = Router::new()
        .route("/", get(handle_index))
        .route("/assets/{*path}", get(handle_asset))
        .route("/api/snapshot", get(handle_snapshot))
        .route("/api/devices/{id}", get(handle_device_detail))
        .route("/ws", get(handle_ws))
        .with_state(state);

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown_rx.await;
            })
            .await;
    });

    Ok(WebServerHandle {
        addr,
        launch_token,
        launch_url,
        shutdown_tx: Some(shutdown_tx),
        task: Some(task),
    })
}

async fn handle_index(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TokenQuery>,
) -> Response {
    if !state.auth.host_allowed(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some(token) = query.token.as_deref() {
        if !state.auth.matches_launch_token(token) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        let mut resp = Response::new(axum::body::Body::empty());
        *resp.status_mut() = StatusCode::FOUND;
        resp.headers_mut()
            .insert(header::LOCATION, HeaderValue::from_static("/"));
        resp.headers_mut()
            .insert(header::SET_COOKIE, state.auth.set_cookie_header());
        resp.headers_mut().insert(header::CACHE_CONTROL, NO_STORE);
        resp.headers_mut()
            .insert(header::REFERRER_POLICY, NO_REFERRER);
        return resp;
    }
    if !state.auth.has_valid_cookie(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let mut resp = serve_embedded("index.html");
    resp.headers_mut().insert(header::CACHE_CONTROL, NO_STORE);
    resp.headers_mut()
        .insert(header::REFERRER_POLICY, NO_REFERRER);
    resp
}

async fn handle_asset(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(path): Path<String>,
) -> Response {
    if !state.auth.host_allowed(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !state.auth.has_valid_cookie(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if path.contains("..") {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let key = format!("assets/{path}");
    serve_embedded(&key)
}

async fn handle_snapshot(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TokenQuery>,
) -> Response {
    if !state.auth.host_allowed(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let auth_kind = state.auth.authorized(&headers, query.token.as_deref());
    if matches!(auth_kind, AuthKind::Denied) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let snapshot = state.runtime.ui_snapshot();
    let body = match serde_json::to_vec(&snapshot) {
        Ok(b) => b,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let mut resp = (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("application/json")),
            (header::CACHE_CONTROL, NO_STORE),
        ],
        body,
    )
        .into_response();
    if matches!(auth_kind, AuthKind::LaunchToken) {
        resp.headers_mut()
            .insert(header::SET_COOKIE, state.auth.set_cookie_header());
    }
    resp
}

async fn handle_device_detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TokenQuery>,
    Path(id): Path<String>,
) -> Response {
    if !state.auth.host_allowed(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let auth_kind = state.auth.authorized(&headers, query.token.as_deref());
    if matches!(auth_kind, AuthKind::Denied) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(detail) = state.runtime.device_detail(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let body = match serde_json::to_vec(&detail) {
        Ok(b) => b,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("application/json")),
            (header::CACHE_CONTROL, NO_STORE),
        ],
        body,
    )
        .into_response()
}

async fn handle_ws(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TokenQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    if !state.auth.host_allowed(&headers) || !state.auth.origin_allowed(&headers) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let auth_kind = state.auth.authorized(&headers, query.token.as_deref());
    if matches!(auth_kind, AuthKind::Denied) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let runtime = state.runtime.clone();
    ws.on_upgrade(move |socket| drive_ws_session(socket, runtime))
}

async fn drive_ws_session(socket: WebSocket, runtime: BrainRuntime) {
    let (mut sender, mut receiver) = socket.split();
    let mut events_rx = runtime.subscribe_events();

    let send_loop = async {
        loop {
            match events_rx.recv().await {
                Ok(event) => {
                    let Ok(text) = serde_json::to_string(&event) else {
                        continue;
                    };
                    if sender.send(Message::Text(text.into())).await.is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    let _ = sender.send(Message::Close(None)).await;
                    break;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    };

    let recv_loop = async {
        while let Some(Ok(message)) = receiver.next().await {
            match message {
                Message::Text(text) => {
                    if let Ok(command) = serde_json::from_str::<UiCommand>(&text) {
                        if matches!(command, UiCommand::TriggerKillSwitch) {
                            let _ = runtime.handle_ui_command(command).await;
                        } else {
                            let rt = runtime.clone();
                            tokio::spawn(async move {
                                let _ = rt.handle_ui_command(command).await;
                            });
                        }
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    };

    tokio::select! {
        _ = send_loop => {}
        _ = recv_loop => {}
    }
}

fn serve_embedded(path: &str) -> Response {
    let Some(asset) = EmbeddedAssets::get(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mime = content_type_for_path(path);
    let content_type = HeaderValue::from_str(&mime)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, content_type)],
        asset.data.into_owned(),
    )
        .into_response()
}

fn content_type_for_path(path: &str) -> String {
    if path.ends_with(".html") {
        "text/html; charset=utf-8".to_string()
    } else if path.ends_with(".js") || path.ends_with(".mjs") {
        "application/javascript".to_string()
    } else if path.ends_with(".css") {
        "text/css".to_string()
    } else if path.ends_with(".svg") {
        "image/svg+xml".to_string()
    } else {
        mime_guess::from_path(path)
            .first_or_octet_stream()
            .essence_str()
            .to_string()
    }
}

fn random_hex_32() -> String {
    let mut buf = [0u8; 32];
    OsRng.fill_bytes(&mut buf);
    let mut out = String::with_capacity(64);
    for byte in buf {
        out.push(HEX[(byte >> 4) as usize]);
        out.push(HEX[(byte & 0x0f) as usize]);
    }
    out
}

const HEX: [char; 16] = [
    '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f',
];

fn ct_eq(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}
