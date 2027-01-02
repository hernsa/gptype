//! Loopback WebSocket bridge for the extension (Task 9).
//!
//! Binds `127.0.0.1` only. The extension authenticates with the
//! per-install bearer token (`?token=…`, stored in the `bridge-token`
//! file in the config dir, generated on first run). The token is NOT a
//! provider secret — it only proves "same machine, same install".
//! Wrong token → close 4401. Oversized payload → close 4413.
//! Foreign Host header → close 4403 (rebinding/DNS-rebinding guard).
//!
//! Single-client MVP: one extension connection owns the insert slot.
//! Client messages flow out on `events`; server messages sent on
//! `cmds` are forwarded to the connected client (dropped when none —
//! the desktop falls back to OS injection, see Task 10).

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;
use futures_util::{SinkExt, StreamExt};
use gptype_protocol::{ClientMsg, ServerMsg};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, Mutex};

pub const DEFAULT_PORT: u16 = 47321;
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("bridge io: {0}")]
    Io(#[from] std::io::Error),
    #[error("bridge bind {0}: {1}")]
    Bind(String, std::io::Error),
}

/// Load the per-install bridge token, generating the file on first run.
pub fn load_or_create_token(path: &Path) -> Result<String, Error> {
    if let Ok(existing) = std::fs::read_to_string(path) {
        let t = existing.trim().to_string();
        if t.len() >= MIN_TOKEN_LEN {
            return Ok(t);
        }
    }
    let token = generate_token();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, format!("{token}\n"))?;
    Ok(token)
}

/// 256 bits from the OS CSPRNG, hex-encoded. Failing to get randomness is
/// fatal for the token (better no bridge than a guessable one).
fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("OS random number generator unavailable");
    let mut out = String::with_capacity(64);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Tokens from older builds were 32 hex chars from a clock-seeded PRNG and
/// are guessable; anything shorter than a full token is regenerated.
const MIN_TOKEN_LEN: usize = 64;

/// Constant-time equality so a web page cannot time its way to the token.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Exact match on the host part of a `Host` header (port ignored). A
/// prefix match would accept `127.0.0.1.evil.com`, which DNS rebinding uses.
fn host_allowed(host: &str) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        match rest.split_once(']') {
            Some((inner, _)) => format!("[{inner}]"),
            None => return false,
        }
    } else {
        host.split(':').next().unwrap_or("").to_string()
    };
    matches!(name.as_str(), "127.0.0.1" | "localhost" | "[::1]")
}

/// Browser pages always send an `Origin`; only browser *extensions* may
/// connect. Non-browser clients send no `Origin` and are allowed (they
/// still need the token).
fn origin_allowed(origin: Option<&str>) -> bool {
    match origin {
        None => true,
        Some(o) => {
            o.starts_with("chrome-extension://")
                || o.starts_with("moz-extension://")
                || o.starts_with("safari-web-extension://")
        }
    }
}

type ClientSink = futures_util::stream::SplitSink<WebSocket, Message>;

struct BridgeState {
    token: String,
    events: mpsc::Sender<ClientMsg>,
    client: Mutex<Option<ClientSink>>,
}

pub struct BridgeHandle {
    pub addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl BridgeHandle {
    pub fn shutdown(self) {
        self.task.abort();
    }
}

/// Start the bridge. `port = 0` picks an ephemeral port (tests).
/// Returns the bound address plus a handle.
pub async fn start_bridge(
    port: u16,
    token: String,
    events: mpsc::Sender<ClientMsg>,
    mut cmds: mpsc::Receiver<ServerMsg>,
) -> Result<BridgeHandle, Error> {
    let state = Arc::new(BridgeState {
        token,
        events,
        client: Mutex::new(None),
    });

    // Forward server commands to the connected client.
    let fwd_state = state.clone();
    let fwd = tokio::spawn(async move {
        while let Some(msg) = cmds.recv().await {
            let mut slot = fwd_state.client.lock().await;
            if let Some(sink) = slot.as_mut() {
                let _ = sink.send(Message::Text(msg.to_json().into())).await;
            }
            // No client connected: drop (desktop uses OS injection).
        }
    });

    let app = Router::new()
        .route("/ws", get(ws_handler))
        .with_state(state.clone());
    let bind_addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = TcpListener::bind(bind_addr)
        .await
        .map_err(|e| Error::Bind(bind_addr.to_string(), e))?;
    let addr = listener.local_addr()?;
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    // Keep the forwarder alive with the server task.
    let task = {
        let fwd = fwd;
        tokio::spawn(async move {
            tokio::select! {
                _ = task => {}
                _ = &mut { Box::pin(fwd) } => {}
            }
        })
    };
    Ok(BridgeHandle { addr, task })
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<BridgeState>>,
    Query(q): Query<HashMap<String, String>>,
    headers: axum::http::HeaderMap,
) -> impl IntoResponse {
    let host_ok = headers
        .get(axum::http::header::HOST)
        .and_then(|h| h.to_str().ok())
        .is_some_and(host_allowed);
    let origin_ok = origin_allowed(
        headers
            .get(axum::http::header::ORIGIN)
            .and_then(|h| h.to_str().ok()),
    );
    let token_ok = q
        .get("token")
        .is_some_and(|t| ct_eq(t.as_bytes(), state.token.as_bytes()));
    ws.on_upgrade(move |socket| handle_socket(socket, state, host_ok && origin_ok, token_ok))
}

async fn close_with(mut sink: ClientSink, code: u16, reason: &str) {
    let _ = sink
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: reason.to_string().into(),
        })))
        .await;
    let _ = sink.flush().await;
}

async fn handle_socket(socket: WebSocket, state: Arc<BridgeState>, host_ok: bool, token_ok: bool) {
    let (sink, mut stream) = socket.split();
    if !host_ok {
        close_with(sink, 4403, "forbidden host or origin").await;
        return;
    }
    if !token_ok {
        close_with(sink, 4401, "unauthorized").await;
        return;
    }
    {
        // Park the write half in the slot so the forwarder task and
        // error replies can reach this client; reader keeps its half.
        let mut slot = state.client.lock().await;
        *slot = Some(sink);
    }
    while let Some(Ok(msg)) = stream.next().await {
        match msg {
            Message::Text(text) => {
                if text.len() > MAX_PAYLOAD_BYTES {
                    let mut slot = state.client.lock().await;
                    if let Some(s) = slot.take() {
                        close_with(s, 4413, "payload too large").await;
                    }
                    return;
                }
                match ClientMsg::from_json(&text) {
                    Ok(ClientMsg::Ping { .. }) => {
                        // Heartbeat from the extension's service worker.
                        let pong = ServerMsg::Pong {
                            v: gptype_protocol::PROTOCOL_VERSION,
                        };
                        let mut slot = state.client.lock().await;
                        if let Some(s) = slot.as_mut() {
                            let _ = s.send(Message::Text(pong.to_json().into())).await;
                        }
                    }
                    Ok(parsed) => {
                        let _ = state.events.send(parsed).await;
                    }
                    Err(_e) => {
                        let err = ServerMsg::SessionError {
                            v: gptype_protocol::PROTOCOL_VERSION,
                            stage: "protocol".into(),
                            message: "unrecognized message".into(),
                        };
                        let mut slot = state.client.lock().await;
                        if let Some(s) = slot.as_mut() {
                            let _ = s.send(Message::Text(err.to_json().into())).await;
                        }
                    }
                }
            }
            Message::Ping(p) => {
                let mut slot = state.client.lock().await;
                if let Some(s) = slot.as_mut() {
                    let _ = s.send(Message::Pong(p)).await;
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
    let mut slot = state.client.lock().await;
    *slot = None;
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
    use tokio_tungstenite::tungstenite::Message as TMessage;

    async fn start_test_bridge() -> (
        BridgeHandle,
        mpsc::Receiver<ClientMsg>,
        mpsc::Sender<ServerMsg>,
        String,
    ) {
        let (events_tx, events_rx) = mpsc::channel(16);
        let (cmds_tx, cmds_rx) = mpsc::channel(16);
        let token = "test-token-1234".to_string(); // tests bypass load_or_create_token
        let h = start_bridge(0, token.clone(), events_tx, cmds_rx)
            .await
            .unwrap();
        (h, events_rx, cmds_tx, token)
    }

    fn ws_url(addr: SocketAddr, token: &str) -> String {
        format!("ws://127.0.0.1:{}/ws?token={}", addr.port(), token)
    }

    #[tokio::test]
    async fn wrong_token_closes_4401() {
        let (h, _rx, _tx, _tok) = start_test_bridge().await;
        let (mut ws, _) = tokio_tungstenite::connect_async(ws_url(h.addr, "wrong"))
            .await
            .unwrap();
        let got = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
            .await
            .expect("close within timeout")
            .expect("some frame")
            .unwrap();
        match got {
            TMessage::Close(Some(frame)) => {
                assert_eq!(u16::from(frame.code), 4401, "frame: {frame:?}");
            }
            other => panic!("expected close 4401, got {other:?}"),
        }
        let _ = CloseCode::Library(4401u16);
        h.shutdown();
    }

    #[tokio::test]
    async fn oversized_payload_closes_4413() {
        let (h, _rx, _tx, tok) = start_test_bridge().await;
        let (mut ws, _) = tokio_tungstenite::connect_async(ws_url(h.addr, &tok))
            .await
            .unwrap();
        let big = "x".repeat(MAX_PAYLOAD_BYTES + 1);
        ws.send(TMessage::Text(big.into())).await.unwrap();
        let got = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
            .await
            .expect("close within timeout")
            .expect("some frame")
            .unwrap();
        match got {
            TMessage::Close(Some(frame)) => {
                assert_eq!(u16::from(frame.code), 4413, "frame: {frame:?}");
            }
            other => panic!("expected close 4413, got {other:?}"),
        }
        h.shutdown();
    }

    #[tokio::test]
    async fn client_msg_reaches_events_and_server_msg_reaches_client() {
        let (h, mut rx, tx, tok) = start_test_bridge().await;
        let (mut ws, _) = tokio_tungstenite::connect_async(ws_url(h.addr, &tok))
            .await
            .unwrap();
        let hello = ClientMsg::Hello {
            v: 1,
            ext_version: "0.1.0".into(),
        };
        ws.send(TMessage::Text(hello.to_json().into()))
            .await
            .unwrap();
        let ev = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("event within timeout")
            .expect("event present");
        assert_eq!(ev, hello);

        // Give the bridge a beat to park the sink, then push a command.
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        let fin = ServerMsg::TranscriptFinal {
            v: 1,
            text: "hi there".into(),
        };
        tx.send(fin.clone()).await.unwrap();
        let got = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
            .await
            .expect("server msg within timeout")
            .expect("some frame")
            .unwrap();
        match got {
            TMessage::Text(t) => {
                assert_eq!(ServerMsg::from_json(&t).unwrap(), fin);
            }
            other => panic!("expected text frame, got {other:?}"),
        }
        let _req = ws_url(h.addr, &tok).into_client_request().unwrap();
        h.shutdown();
    }

    #[test]
    fn token_file_created_then_reused() {
        let dir = std::env::temp_dir().join(format!("gptype-test-{}", std::process::id()));
        let path = dir.join("bridge-token");
        let _ = std::fs::remove_dir_all(&dir);
        let t1 = load_or_create_token(&path).unwrap();
        assert_eq!(t1.len(), 64);
        assert!(t1.chars().all(|c| c.is_ascii_hexdigit()));
        let t2 = load_or_create_token(&path).unwrap();
        assert_eq!(t1, t2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_short_token_is_regenerated() {
        let dir = std::env::temp_dir().join(format!("gptype-legacy-{}", std::process::id()));
        let path = dir.join("bridge-token");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&path, "0123456789abcdef0123456789abcdef\n").unwrap();
        let t = load_or_create_token(&path).unwrap();
        assert_eq!(t.len(), 64);
        assert_ne!(t, "0123456789abcdef0123456789abcdef");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tokens_are_unique() {
        assert_ne!(generate_token(), generate_token());
    }

    #[test]
    fn host_check_is_exact() {
        assert!(host_allowed("127.0.0.1:47321"));
        assert!(host_allowed("localhost"));
        assert!(host_allowed("[::1]:47321"));
        assert!(!host_allowed("127.0.0.1.evil.com"));
        assert!(!host_allowed("localhost.evil.com:80"));
        assert!(!host_allowed("evil.com"));
        assert!(!host_allowed("[::1"));
    }

    #[test]
    fn origin_check_allows_extensions_only() {
        assert!(origin_allowed(None));
        assert!(origin_allowed(Some("chrome-extension://abcdef")));
        assert!(origin_allowed(Some("moz-extension://abcdef")));
        assert!(!origin_allowed(Some("https://evil.com")));
        assert!(!origin_allowed(Some("http://localhost:3000")));
        assert!(!origin_allowed(Some("null")));
    }

    #[test]
    fn constant_time_compare() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"abcd"));
    }

    #[tokio::test]
    async fn web_page_origin_closes_4403_even_with_valid_token() {
        let (h, _rx, _tx, tok) = start_test_bridge().await;
        let mut req = ws_url(h.addr, &tok).into_client_request().unwrap();
        req.headers_mut()
            .insert("Origin", "https://evil.example".parse().unwrap());
        let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
        let got = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
            .await
            .expect("close within timeout")
            .expect("some frame")
            .unwrap();
        match got {
            TMessage::Close(Some(frame)) => assert_eq!(u16::from(frame.code), 4403),
            other => panic!("expected close 4403, got {other:?}"),
        }
        h.shutdown();
    }

    #[tokio::test]
    async fn extension_origin_is_accepted_and_ping_gets_pong() {
        let (h, mut rx, _tx, tok) = start_test_bridge().await;
        let mut req = ws_url(h.addr, &tok).into_client_request().unwrap();
        req.headers_mut().insert(
            "Origin",
            "chrome-extension://abcdefghijklmnop".parse().unwrap(),
        );
        let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
        let ping = ClientMsg::Ping { v: 1 };
        ws.send(TMessage::Text(ping.to_json().into()))
            .await
            .unwrap();
        let got = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
            .await
            .expect("pong within timeout")
            .expect("some frame")
            .unwrap();
        match got {
            TMessage::Text(t) => {
                assert_eq!(ServerMsg::from_json(&t).unwrap(), ServerMsg::Pong { v: 1 })
            }
            other => panic!("expected pong, got {other:?}"),
        }
        // Heartbeats are answered by the bridge, never forwarded to the app.
        assert!(rx.try_recv().is_err());
        h.shutdown();
    }
}
