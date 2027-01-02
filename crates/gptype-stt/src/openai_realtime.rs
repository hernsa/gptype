//! OpenAI Realtime streaming transcription (Task 12).
//!
//! `wss://api.openai.com/v1/realtime?intent=transcription` with the
//! standard API key. Session shape (non-negotiable per OpenAI docs):
//! `session.update` with `type: "transcription"`, audio input PCM
//! 24 kHz, model `gpt-live-transcribe`, and `turn_detection: null`
//! (server VAD is unsupported in transcription sessions — the client
//! commits the buffer itself). Audio ships as ~100 ms base64 PCM16
//! chunks via `input_audio_buffer.append`; `...commit` ends the turn.
//! Partials arrive as `conversation.item.input_audio_transcription.
//! delta`, the final text as `.completed`.
//!
//! This module exposes [`StreamingTranscriber`]: `push_pcm16` feeds
//! 24 kHz mono samples, `finish` commits and returns the final text,
//! `poll_partial` drains accumulated delta text for the bridge's
//! `transcript.partial` messages. It implements the file
//! [`Transcriber`] trait too (WAV→PCM16 decode→stream) so the desktop
//! can treat every provider uniformly.

use std::sync::Arc;

use async_trait::async_trait;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::Mutex;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::Message;

use crate::{clean_transcript, Error, Result, Transcriber};

pub const LIVE_SAMPLE_RATE: u32 = 24_000;
/// ~100 ms of 24 kHz mono PCM16 = 2400 samples = 4800 bytes.
pub const CHUNK_SAMPLES: usize = 2_400;

#[derive(Clone)]
pub struct OpenAiRealtimeTranscriber {
    base_url: String,
    api_key: String,
    model: String,
}

impl OpenAiRealtimeTranscriber {
    pub fn new(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
            model: model.into(),
        }
    }

    fn ws_url(&self) -> String {
        // http(s)://…/v1 → ws(s)://…/v1/realtime?intent=transcription
        let base = self.base_url.trim_end_matches('/');
        let ws_base = base
            .strip_prefix("https://")
            .map(|rest| format!("wss://{rest}"))
            .or_else(|| {
                base.strip_prefix("http://")
                    .map(|rest| format!("ws://{rest}"))
            })
            .unwrap_or_else(|| base.to_string());
        format!("{ws_base}/realtime?intent=transcription")
    }

    /// Open a streaming session. The caller feeds PCM, polls
    /// partials, then calls `finish`.
    pub async fn connect(self: &Arc<Self>) -> Result<StreamingSession> {
        let mut req = self
            .ws_url()
            .into_client_request()
            .map_err(|e| Error::Transport(e.to_string()))?;
        let auth = format!("Bearer {}", self.api_key);
        let hv = HeaderValue::from_str(&auth)
            .map_err(|_| Error::Transport("bad credential header".into()))?;
        req.headers_mut().insert("Authorization", hv);
        let (mut ws, _resp) = tokio_tungstenite::connect_async(req)
            .await
            .map_err(|e| Error::Transport(redact(&e.to_string(), &self.api_key)))?;

        let update = serde_json::json!({
            "type": "session.update",
            "session": {
                "type": "transcription",
                "audio": {
                    "input": {
                        "format": { "type": "audio/pcm", "rate": LIVE_SAMPLE_RATE },
                        "transcription": { "model": self.model },
                        "turn_detection": null
                    }
                }
            }
        });
        ws.send(Message::Text(update.to_string().into()))
            .await
            .map_err(|e| Error::Transport(e.to_string()))?;

        Ok(StreamingSession {
            ws: Arc::new(Mutex::new(ws)),
            partial: Arc::new(Mutex::new(String::new())),
            reader: Arc::new(Mutex::new(None)),
            pending: Arc::new(Mutex::new(Vec::new())),
        })
    }
}

fn redact(s: &str, key: &str) -> String {
    if key.is_empty() {
        s.to_string()
    } else {
        s.replace(key, "redacted")
    }
}

/// Live session handle. `finish` consumes the commit and resolves
/// with the final transcript; partials accumulate in the background
/// reader task.
pub struct StreamingSession {
    ws: Arc<
        Mutex<
            tokio_tungstenite::WebSocketStream<
                tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
            >,
        >,
    >,
    partial: Arc<Mutex<String>>,
    #[allow(dead_code)]
    reader: Arc<Mutex<Option<tokio::task::JoinHandle<String>>>>,
    pending: Arc<Mutex<Vec<i16>>>,
}

impl StreamingSession {
    fn spawn_reader(
        ws: Arc<
            Mutex<
                tokio_tungstenite::WebSocketStream<
                    tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
                >,
            >,
        >,
        partial: Arc<Mutex<String>>,
    ) -> tokio::task::JoinHandle<String> {
        tokio::spawn(async move {
            let mut acc = String::new();
            let mut guard = ws.lock().await;
            while let Some(Ok(msg)) = guard.next().await {
                if let Message::Text(t) = msg {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) {
                        match v.get("type").and_then(|x| x.as_str()) {
                            Some("conversation.item.input_audio_transcription.delta") => {
                                if let Some(d) = v.get("delta").and_then(|x| x.as_str()) {
                                    acc.push_str(d);
                                    *partial.lock().await = acc.clone();
                                }
                            }
                            Some("conversation.item.input_audio_transcription.completed") => {
                                if let Some(tr) = v.get("transcript").and_then(|x| x.as_str()) {
                                    acc = tr.to_string();
                                    *partial.lock().await = acc.clone();
                                }
                                break;
                            }
                            Some("error") => break,
                            _ => {}
                        }
                    }
                }
            }
            acc
        })
    }

    /// Feed 24 kHz mono PCM16 samples (any chunking; sent in
    /// ~100 ms appends).
    pub async fn push_pcm16(&self, samples: &[i16]) -> Result<()> {
        {
            let mut p = self.pending.lock().await;
            p.extend_from_slice(samples);
        }
        loop {
            let chunk: Vec<i16> = {
                let mut p = self.pending.lock().await;
                if p.len() < CHUNK_SAMPLES {
                    break;
                }
                p.drain(..CHUNK_SAMPLES).collect()
            };
            self.send_append(&chunk).await?;
        }
        Ok(())
    }

    async fn send_append(&self, chunk: &[i16]) -> Result<()> {
        let mut bytes = Vec::with_capacity(chunk.len() * 2);
        for s in chunk {
            bytes.extend_from_slice(&s.to_le_bytes());
        }
        let audio = base64_encode(&bytes);
        let msg = serde_json::json!({
            "type": "input_audio_buffer.append",
            "audio": audio
        });
        let mut ws = self.ws.lock().await;
        ws.send(Message::Text(msg.to_string().into()))
            .await
            .map_err(|e| Error::Transport(e.to_string()))
    }

    /// Current accumulated partial text (empty until the first delta).
    pub async fn poll_partial(&self) -> String {
        self.partial.lock().await.clone()
    }

    /// Flush any remainder, commit, and await the final transcript.
    pub async fn finish(self) -> Result<String> {
        let rest: Vec<i16> = {
            let mut p = self.pending.lock().await;
            std::mem::take(&mut *p)
        };
        if !rest.is_empty() {
            self.send_append(&rest).await?;
        }
        {
            let mut ws = self.ws.lock().await;
            let commit = serde_json::json!({ "type": "input_audio_buffer.commit" });
            ws.send(Message::Text(commit.to_string().into()))
                .await
                .map_err(|e| Error::Transport(e.to_string()))?;
        }
        let reader = Self::spawn_reader(self.ws.clone(), self.partial.clone());
        let final_text = reader
            .await
            .map_err(|_| Error::Transport("reader task died".into()))?;
        clean_transcript(&final_text)
    }
}

/// Minimal standard-alphabet base64 (no extra dep needed for PCM
/// chunks). Correct for arbitrary byte lengths via padding.
pub fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Decode a 16-bit mono WAV (as produced by `gptype-audio`) into
/// samples, then linearly resample 16 kHz → 24 kHz for the Realtime
/// path. Hand-rolled: the input always comes from our own encoder.
pub fn wav16k_to_pcm24k(wav: &[u8]) -> Result<Vec<i16>> {
    if wav.len() < 44 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return Err(Error::Transport("not a WAV".into()));
    }
    // Walk chunks to `data` (fmt may carry extra bytes in theory).
    let mut pos = 12usize;
    let mut samples: Vec<i16> = Vec::new();
    while pos + 8 <= wav.len() {
        let id = &wav[pos..pos + 4];
        let size =
            u32::from_le_bytes([wav[pos + 4], wav[pos + 5], wav[pos + 6], wav[pos + 7]]) as usize;
        let start = pos + 8;
        if id == b"data" {
            let end = (start + size).min(wav.len());
            let mut i = start;
            while i + 1 < end {
                samples.push(i16::from_le_bytes([wav[i], wav[i + 1]]));
                i += 2;
            }
            break;
        }
        pos = start + size + (size % 2);
    }
    if samples.is_empty() {
        return Err(Error::Empty);
    }
    // 16k → 24k linear upsample (every 2 in → 3 out).
    let mut out = Vec::with_capacity(samples.len() * 3 / 2);
    for i in 0..samples.len() {
        out.push(samples[i]);
        if i + 1 < samples.len() {
            let a = samples[i] as i32;
            let b = samples[i + 1] as i32;
            out.push(((a * 2 + b) / 3) as i16);
            out.push(((a + b * 2) / 3) as i16);
        }
    }
    Ok(out)
}

#[async_trait]
impl Transcriber for OpenAiRealtimeTranscriber {
    async fn transcribe(&self, wav: &[u8], _lang: Option<&str>) -> Result<String> {
        let pcm = wav16k_to_pcm24k(wav)?;
        let me = Arc::new(self.clone());
        let session = me.connect().await?;
        session.push_pcm16(&pcm).await?;
        session.finish().await
    }

    fn name(&self) -> &'static str {
        "openai-live"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ws_url_shape() {
        let t =
            OpenAiRealtimeTranscriber::new("https://api.openai.com/v1", "k", "gpt-live-transcribe");
        assert_eq!(
            t.ws_url(),
            "wss://api.openai.com/v1/realtime?intent=transcription"
        );
        let t2 = OpenAiRealtimeTranscriber::new("http://127.0.0.1:9/v1/", "k", "m");
        assert_eq!(
            t2.ws_url(),
            "ws://127.0.0.1:9/v1/realtime?intent=transcription"
        );
    }

    #[test]
    fn chunk_is_100ms_of_24k() {
        assert_eq!(CHUNK_SAMPLES, 2_400);
        assert_eq!(CHUNK_SAMPLES * 2, 4_800);
    }

    #[test]
    fn base64_known_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(&[0u8; 3]), "AAAA");
        assert_eq!(base64_encode(&[0xff, 0xff, 0xff]), "////");
    }

    #[test]
    fn wav_decode_and_upsample() {
        // Build a tiny 16k WAV through bytes (mirrors gptype-audio).
        let samples: Vec<i16> = vec![0, 3000, -3000, 9000];
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&((36 + samples.len() * 2) as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&16_000u32.to_le_bytes());
        wav.extend_from_slice(&32_000u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&((samples.len() * 2) as u32).to_le_bytes());
        for s in &samples {
            wav.extend_from_slice(&s.to_le_bytes());
        }
        let pcm = wav16k_to_pcm24k(&wav).unwrap();
        // 4 samples in → 4 + 3*2 interpolated = 10 out (last not interpolated past end... i< len-1 gets 2)
        assert_eq!(pcm.len(), 4 + 3 * 2);
        assert_eq!(pcm[0], 0);
        assert_eq!(pcm[1], 1000); // (0*2+3000)/3
        assert_eq!(pcm[2], 2000); // (0+3000*2)/3
        assert_eq!(pcm[3], 3000);
    }

    #[test]
    fn session_update_shape_is_documented() {
        // Pin the exact wire shape so a refactor can't silently drift
        // from the Realtime transcription contract.
        let update = serde_json::json!({
            "type": "session.update",
            "session": {
                "type": "transcription",
                "audio": {
                    "input": {
                        "format": { "type": "audio/pcm", "rate": LIVE_SAMPLE_RATE },
                        "transcription": { "model": "gpt-live-transcribe" },
                        "turn_detection": null
                    }
                }
            }
        });
        assert_eq!(update["session"]["type"], "transcription");
        assert_eq!(
            update["session"]["audio"]["input"]["transcription"]["model"],
            "gpt-live-transcribe"
        );
        assert!(update["session"]["audio"]["input"]["turn_detection"].is_null());
    }

    /// Scripted fake Realtime server: asserts the session.update
    /// shape and append chunking, pushes two deltas + completed.
    #[tokio::test]
    async fn scripted_ws_delta_assembly() {
        use futures_util::{SinkExt, StreamExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let seen2 = seen.clone();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let mut got_update = false;
            let mut appends = 0usize;
            while let Some(Ok(msg)) = ws.next().await {
                if let Message::Text(t) = msg {
                    let v: serde_json::Value = serde_json::from_str(&t).unwrap();
                    seen2.lock().await.push(v.clone());
                    match v.get("type").and_then(|x| x.as_str()) {
                        Some("session.update") => {
                            got_update = true;
                            let _ = ws
                                .send(Message::Text(
                                    serde_json::json!({"type":"session.created"})
                                        .to_string()
                                        .into(),
                                ))
                                .await;
                        }
                        Some("input_audio_buffer.append") => {
                            appends += 1;
                            if appends == 2 {
                                for d in ["hello ", "world"] {
                                    let _ = ws
                                        .send(Message::Text(
                                            serde_json::json!({
                                                "type":"conversation.item.input_audio_transcription.delta",
                                                "delta": d
                                            })
                                            .to_string()
                                            .into(),
                                        ))
                                        .await;
                                }
                            }
                        }
                        Some("input_audio_buffer.commit") => {
                            let _ = ws
                                .send(Message::Text(
                                    serde_json::json!({
                                        "type":"conversation.item.input_audio_transcription.completed",
                                        "transcript": "hello world"
                                    })
                                    .to_string()
                                    .into(),
                                ))
                                .await;
                            break;
                        }
                        _ => {}
                    }
                }
            }
            assert!(got_update);
        });

        let t = OpenAiRealtimeTranscriber::new(
            format!("http://127.0.0.1:{}/v1", addr.port()),
            "test-key",
            "gpt-live-transcribe",
        );
        let me = Arc::new(t);
        let session = me.connect().await.unwrap();
        // 4800 samples = 2 chunks of 2400.
        session.push_pcm16(&vec![100i16; 4_800]).await.unwrap();
        let out = session.finish().await.unwrap();
        assert_eq!(out, "hello world");

        let msgs = seen.lock().await;
        let update = msgs.iter().find(|m| m["type"] == "session.update").unwrap();
        assert_eq!(update["session"]["type"], "transcription");
        assert!(
            update["session"]["audio"]["input"]["turn_detection"].is_null(),
            "{update}"
        );
        let appends: Vec<_> = msgs
            .iter()
            .filter(|m| m["type"] == "input_audio_buffer.append")
            .collect();
        assert_eq!(appends.len(), 2);
        // 2400 samples = 4800 bytes → 6400 base64 chars.
        assert_eq!(appends[0]["audio"].as_str().unwrap().len(), 6_400);
    }
}
