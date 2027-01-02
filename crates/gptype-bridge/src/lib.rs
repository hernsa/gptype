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
        if !t.is_empty() {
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

fn generate_token() -> String {
    // No rand dependency in this crate: seed a xorshift from time+pid.
    // The token only gates loopback access alongside the Host check;
    // it is not a credential against a local attacker.
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e37_79b9_7f4a_7c15);
    let mut state = nanos ^ ((std::process::id() as u64) << 32) ^ 0xa5a5_1234_5678_9abc;
    let mut out = String::with_capacity(32);
    while out.len() < 32 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.push_str(&format!("{state:08x}"));
    }
    out.truncate(32);
    out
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
        .map(|h| h.starts_with("127.0.0.1") || h.starts_with("localhost") || h.starts_with("[::1]"))
        .unwrap_or(false);
    let token_ok = q.get("token").is_some_and(|t| t == &state.token);
    ws.on_upgrade(move |socket| handle_socket(socket, state, host_ok, token_ok))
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
        close_with(sink, 4403, "forbidden host").await;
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
        let token = "test-token-1234".to_string();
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
        assert_eq!(t1.len(), 32);
        let t2 = load_or_create_token(&path).unwrap();
        assert_eq!(t1, t2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
