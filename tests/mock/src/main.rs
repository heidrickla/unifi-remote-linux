//! A stand-in for UniFi's backend and relay, with a viewer page. It checks what the agent sends
//! against the specification and keeps a record that the tests read. For tests only.
//!
//! `mock [port]` listens on 127.0.0.1 and prints its address.

use axum::{
    Json, Router,
    body::Bytes,
    extract::{
        Path, State,
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Response},
    routing::{get, post, put},
};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};
use tokio::{net::TcpListener, sync::mpsc};

const PLATFORM: &str = if cfg!(target_os = "macos") {
    "macos"
} else {
    "linux"
};
const AGENT_PREFIX: &str = if cfg!(target_os = "macos") {
    "Northstar/"
} else {
    "unifi-remote-linux/"
};
const DEVICE: &str = "aa:bb:cc:dd:ee:ff";
const TOKEN: &str = "mock-credential";
const HEARTBEAT: u64 = 2;

type Shared = Arc<Mutex<Mock>>;

#[derive(Default)]
struct Mock {
    port: u16,
    /// Setup codes not yet used, and whether each asks for a connection password.
    codes: HashMap<String, bool>,
    /// Registration tokens not yet used.
    tokens: HashMap<String, bool>,
    agent: Option<mpsc::UnboundedSender<Message>>,
    /// The relay turns the agent away.
    away: bool,
    viewers: HashMap<String, mpsc::UnboundedSender<Message>>,
    count: u32,
    /// What the agent sent that the protocol does not allow.
    faults: Vec<String>,
    record: Vec<Value>,
}

impl Mock {
    fn fault(&mut self, what: impl Into<String>) {
        self.faults.push(what.into());
    }

    fn next(&mut self) -> u32 {
        self.count += 1;
        self.count
    }

    fn to_agent(&self, message: &Value) -> bool {
        let text = Message::text(message.to_string());
        self.agent
            .as_ref()
            .is_some_and(|agent| agent.send(text).is_ok())
    }
}

fn lock(mock: &Shared) -> MutexGuard<'_, Mock> {
    mock.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let port: u16 = std::env::args().nth(1).map_or(Ok(0), |p| p.parse())?;
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    let port = listener.local_addr()?.port();
    let mock = Shared::default();
    lock(&mock).port = port;
    let app = Router::new()
        .route("/", get(|| async { Html(include_str!("viewer.html")) }))
        .route("/v1/setup/redeem", post(redeem))
        .route("/v1/agent/register", post(register))
        .route("/v1/agent/access-key", put(access_key))
        .route("/relay", get(relay))
        .route("/viewer", get(viewer))
        .route("/test/{what}", post(test))
        .with_state(mock);
    println!("http://127.0.0.1:{port}");
    axum::serve(listener, app).await?;
    Ok(())
}

fn refuse(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({"error": code}))).into_response()
}

/// The checks every call of the agent has to pass.
fn read(mock: &mut Mock, headers: &HeaderMap, body: &Bytes) -> Value {
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
    };
    if !header("user-agent").starts_with(AGENT_PREFIX) {
        mock.fault("User-Agent");
    }
    if header("accept") != "application/json" || !header("cache-control").contains("no-store") {
        mock.fault("Accept or Cache-Control");
    }
    if headers.contains_key("cookie") {
        mock.fault("a cookie");
    }
    serde_json::from_slice(body).unwrap_or_else(|_| {
        mock.fault("a body that is not JSON");
        Value::Null
    })
}

async fn redeem(State(mock): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    let mock = &mut *lock(&mock);
    let body = read(mock, &headers, &body);
    if body["platform"] != PLATFORM {
        mock.fault("redeem: platform");
    }
    let addresses = body["macAddresses"].as_array().cloned().unwrap_or_default();
    if addresses.is_empty() || addresses.iter().any(|a| a == "00:00:00:00:00:00") {
        mock.fault("redeem: macAddresses");
    }
    let code = body["code"].as_str().unwrap_or_default();
    if code == "wrong-device-code" {
        return refuse(StatusCode::CONFLICT, "wrongDevice");
    }
    let Some(required) = mock.codes.remove(code) else {
        return refuse(StatusCode::GONE, "expired");
    };
    let token = format!("{:A>43}", mock.next());
    mock.tokens.insert(token.clone(), required);
    Json(json!({"registrationToken": token, "expiresAt": "2099-01-01T00:00:00Z", "accessKeyRequired": required}))
        .into_response()
}

async fn register(State(mock): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    let mock = &mut *lock(&mock);
    let body = read(mock, &headers, &body);
    let agent = &body["agent"];
    let digits = |v: &Value| {
        v.as_str().is_some_and(|s| {
            (1..=32).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        })
    };
    if !digits(&agent["version"]) || !digits(&agent["osVersion"]) || agent["platform"] != PLATFORM {
        mock.fault("register: agent");
    }
    if !matches!(agent["arch"].as_str(), Some("x64" | "arm64")) {
        mock.fault("register: arch");
    }
    for capability in ["desktop", "input", "clipboard", "privilegedControl"] {
        let expected = !cfg!(target_os = "macos") || matches!(capability, "desktop" | "input");
        if body["capabilities"][capability].as_bool() != Some(expected) {
            mock.fault(format!("register: {capability}"));
        }
    }
    let token = body["registrationToken"].as_str().unwrap_or_default();
    let Some(required) = mock.tokens.remove(token) else {
        return refuse(StatusCode::BAD_REQUEST, "tokenNotRedeemable");
    };
    let set = body["accessKeyRequired"].as_bool().unwrap_or_default();
    if required && !set {
        mock.fault("register: no password though one was asked for");
    }
    mock.record.push(json!({"registered": set}));
    let relay = format!("ws://127.0.0.1:{}/relay", mock.port);
    let answer = json!({"deviceId": DEVICE, "credential": {"type": "bearer", "token": TOKEN, "issuedAt": "2026-01-01T00:00:00Z"},
        "relay": {"url": relay}, "iceServers": [], "accessKeyRequired": set});
    (StatusCode::CREATED, Json(answer)).into_response()
}

fn authorized(headers: &HeaderMap) -> bool {
    headers.get("authorization").and_then(|v| v.to_str().ok()) == Some(&format!("Bearer {TOKEN}"))
}

async fn access_key(State(mock): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    let mock = &mut *lock(&mock);
    if !authorized(&headers) {
        return refuse(StatusCode::UNAUTHORIZED, "unauthorized");
    }
    let body = read(mock, &headers, &body);
    mock.record
        .push(json!({"accessKeyRequired": body["accessKeyRequired"]}));
    Json(json!({"accessKeyRequired": body["accessKeyRequired"]})).into_response()
}

async fn relay(State(mock): State<Shared>, headers: HeaderMap, up: WebSocketUpgrade) -> Response {
    if !authorized(&headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if lock(&mock).away {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    up.on_upgrade(move |socket| serve_agent(mock, socket))
}

async fn serve_agent(mock: Shared, mut socket: WebSocket) {
    let (to_agent, mut outgoing) = mpsc::unbounded_channel();
    let welcome = json!({"type": "welcome", "deviceId": DEVICE, "heartbeatSeconds": HEARTBEAT});
    let _ = to_agent.send(Message::text(welcome.to_string()));
    {
        let mut mock = lock(&mock);
        mock.agent = Some(to_agent.clone());
        mock.record.push(json!("agent online"));
    }
    let mut beat = tokio::time::interval(std::time::Duration::from_secs(HEARTBEAT));
    loop {
        tokio::select! {
            message = outgoing.recv() => {
                let Some(message) = message else { break };
                let last = matches!(message, Message::Close(_));
                if socket.send(message).await.is_err() || last { break }
            }
            _ = beat.tick() => {
                if socket.send(Message::Ping(Bytes::new())).await.is_err() { break }
            }
            message = socket.recv() => match message {
                Some(Ok(Message::Text(text))) => from_agent(&mut lock(&mock), &text),
                Some(Ok(Message::Binary(_))) => lock(&mock).fault("a binary frame"),
                Some(Ok(Message::Close(_)) | Err(_)) | None => break,
                Some(Ok(_)) => {}
            }
        }
    }
    let mock = &mut *lock(&mock);
    if mock
        .agent
        .as_ref()
        .is_some_and(|a| a.same_channel(&to_agent))
    {
        mock.agent = None;
        mock.record.push(json!("agent offline"));
    }
}

fn from_agent(mock: &mut Mock, text: &str) {
    let Ok(message) = serde_json::from_str::<Value>(text) else {
        return mock.fault("a frame that is not JSON");
    };
    match message["type"].as_str() {
        Some("offer" | "candidate") => {}
        Some("status" | "ready" | "declined" | "ended") => mock.record.push(message.clone()),
        _ => mock.fault(format!("an unknown frame: {}", message["type"])),
    }
    let session = message["session"].as_str().unwrap_or_default();
    if let Some(viewer) = mock.viewers.get(session) {
        let _ = viewer.send(Message::text(text));
    }
}

async fn viewer(State(mock): State<Shared>, up: WebSocketUpgrade) -> Response {
    up.on_upgrade(move |socket| serve_viewer(mock, socket))
}

/// The page's messages are the relay's, without the session: `request`, `answer`, `candidate`, `bye`.
async fn serve_viewer(mock: Shared, mut socket: WebSocket) {
    let (to_viewer, mut outgoing) = mpsc::unbounded_channel();
    let session = {
        let mut mock = lock(&mock);
        let session = format!("ses_mock-{}", mock.next());
        mock.viewers.insert(session.clone(), to_viewer.clone());
        session
    };
    let hello = json!({"type": "session", "session": session, "device": DEVICE});
    let _ = to_viewer.send(Message::text(hello.to_string()));
    loop {
        tokio::select! {
            message = outgoing.recv() => {
                let Some(message) = message else { break };
                if socket.send(message).await.is_err() { break }
            }
            message = socket.recv() => {
                let Some(Ok(message)) = message else { break };
                let Message::Text(text) = message else { continue };
                let Ok(mut message) = serde_json::from_str::<Value>(&text) else { continue };
                message["session"] = json!(session);
                if message["type"] == "request" {
                    message["viewer"] = json!({"id": "viewer-1", "name": "Test Viewer", "address": "192.0.2.7"});
                }
                if !lock(&mock).to_agent(&message) {
                    let offline = json!({"type": "declined", "reason": "offline"});
                    let _ = to_viewer.send(Message::text(offline.to_string()));
                }
            }
        }
    }
    let mock = &mut *lock(&mock);
    mock.viewers.remove(&session);
    mock.to_agent(&json!({"type": "bye", "session": session, "reason": "viewerLeft"}));
}

/// What the tests ask of the stand-in.
async fn test(State(mock): State<Shared>, Path(what): Path<String>, body: Bytes) -> Response {
    let mock = &mut *lock(&mock);
    let close = |code: u16| {
        Message::Close(Some(CloseFrame {
            code,
            reason: "".into(),
        }))
    };
    match what.as_str() {
        "code" => {
            let code = format!("mock-setup-code-{:04}", mock.next());
            mock.codes.insert(code.clone(), &body[..] == b"required");
            code.into_response()
        }
        "send" => {
            let Some(agent) = &mock.agent else {
                return StatusCode::CONFLICT.into_response();
            };
            let _ = agent.send(Message::text(String::from_utf8_lossy(&body).into_owned()));
            StatusCode::OK.into_response()
        }
        "drop" => {
            mock.away = &body[..] == b"away";
            if let Some(agent) = mock.agent.take() {
                let _ = agent.send(close(1011));
            }
            mock.record.push(json!("agent offline"));
            StatusCode::OK.into_response()
        }
        "back" => {
            mock.away = false;
            StatusCode::OK.into_response()
        }
        "record" => Json(
            json!({"record": mock.record, "faults": mock.faults, "online": mock.agent.is_some()}),
        )
        .into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}
