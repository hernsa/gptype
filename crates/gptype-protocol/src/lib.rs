//! Versioned JSON messages between the Rust bridge and the browser
//! extension. Every message carries `v` (protocol version, currently 1)
//! and a snake_case `type` tag. `ts-rs` exports these types to
//! `extension/src/shared/protocol.ts` so the extension and the bridge
//! cannot drift.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

pub const PROTOCOL_VERSION: u32 = 1;

fn default_version() -> u32 {
    PROTOCOL_VERSION
}

/// Extension → Rust.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export, export_to = "../../../extension/src/shared/protocol.ts")]
pub enum ClientMsg {
    Hello {
        #[serde(default = "default_version")]
        v: u32,
        ext_version: String,
    },
    SessionStart {
        #[serde(default = "default_version")]
        v: u32,
    },
    SessionStop {
        #[serde(default = "default_version")]
        v: u32,
    },
    EditorFocused {
        #[serde(default = "default_version")]
        v: u32,
        /// "input" | "textarea" | "contenteditable" | "canvas" | "unknown"
        kind: String,
    },
    InsertResult {
        #[serde(default = "default_version")]
        v: u32,
        request_id: String,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Heartbeat; keeps an MV3 service worker (and this socket) alive.
    Ping {
        #[serde(default = "default_version")]
        v: u32,
    },
}

/// Rust → Extension.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
#[ts(export, export_to = "../../../extension/src/shared/protocol.ts")]
pub enum ServerMsg {
    SessionState {
        #[serde(default = "default_version")]
        v: u32,
        /// "idle" | "recording" | "transcribing" | "inserting" | "error"
        state: String,
    },
    TranscriptPartial {
        #[serde(default = "default_version")]
        v: u32,
        text: String,
    },
    TranscriptFinal {
        #[serde(default = "default_version")]
        v: u32,
        text: String,
    },
    InsertRequest {
        #[serde(default = "default_version")]
        v: u32,
        request_id: String,
        text: String,
    },
    SessionError {
        #[serde(default = "default_version")]
        v: u32,
        stage: String,
        message: String,
    },
    /// Reply to [`ClientMsg::Ping`].
    Pong {
        #[serde(default = "default_version")]
        v: u32,
    },
}

impl ClientMsg {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("protocol messages always serialize")
    }
    pub fn from_json(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }
}

impl ServerMsg {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("protocol messages always serialize")
    }
    pub fn from_json(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_round_trip() {
        let m = ClientMsg::Hello {
            v: 1,
            ext_version: "0.1.0".into(),
        };
        let j = m.to_json();
        assert!(j.contains("\"type\":\"hello\""), "{j}");
        assert_eq!(ClientMsg::from_json(&j).unwrap(), m);
    }

    #[test]
    fn ping_pong_round_trip() {
        let p = ClientMsg::Ping { v: 1 };
        assert!(p.to_json().contains("\"type\":\"ping\""));
        assert_eq!(ClientMsg::from_json(&p.to_json()).unwrap(), p);
        let q = ServerMsg::Pong { v: 1 };
        assert!(q.to_json().contains("\"type\":\"pong\""));
        assert_eq!(ServerMsg::from_json(&q.to_json()).unwrap(), q);
    }

    #[test]
    fn session_start_round_trip() {
        let m = ClientMsg::SessionStart { v: 1 };
        let j = m.to_json();
        assert!(j.contains("\"type\":\"session_start\""), "{j}");
        assert_eq!(ClientMsg::from_json(&j).unwrap(), m);
    }

    #[test]
    fn transcript_final_round_trip() {
        let m = ServerMsg::TranscriptFinal {
            v: 1,
            text: "hello world".into(),
        };
        let j = m.to_json();
        assert!(j.contains("\"type\":\"transcript_final\""), "{j}");
        assert_eq!(ServerMsg::from_json(&j).unwrap(), m);
    }

    #[test]
    fn insert_request_round_trip() {
        let m = ServerMsg::InsertRequest {
            v: 1,
            request_id: "r1".into(),
            text: "insert me".into(),
        };
        let j = m.to_json();
        assert!(j.contains("\"type\":\"insert_request\""), "{j}");
        assert_eq!(ServerMsg::from_json(&j).unwrap(), m);
    }

    #[test]
    fn missing_version_defaults_to_current() {
        let m: ClientMsg = serde_json::from_str(r#"{"type":"session_stop"}"#).unwrap();
        assert_eq!(
            m,
            ClientMsg::SessionStop {
                v: PROTOCOL_VERSION
            }
        );
    }

    #[test]
    fn unknown_type_is_error_not_panic() {
        assert!(ClientMsg::from_json(r#"{"type":"bogus"}"#).is_err());
    }
}
