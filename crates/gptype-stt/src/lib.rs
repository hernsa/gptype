//! Speech-to-text providers (Tasks 5, 6, 12).
//!
//! `gptype` never trains or runs its own STT model — it is a bridge to
//! GPT talk-to-text. Providers behind [`Transcriber`]:
//!
//! - [`OpenAiFileTranscriber`] — official OpenAI file transcription
//!   (`gpt-transcribe`, POST `/audio/transcriptions`). Supported route;
//!   needs an official OpenAI key (the `openlimits` gateway is dead
//!   for audio: `/models` 403, `/audio/transcriptions` 404).
//! - [`ChatGptBridgeTranscriber`] — ChatGPT/Codex sign-in bridge to the
//!   app's private dictation endpoint. **Unofficial, spike-gated**
//!   (Task 6): until the endpoint shape is verified on the owner's
//!   machine it returns [`Error::Unavailable`] rather than guessing.
//!   Enabling it accepts breakage/account-risk — see README.
//! - [`OpenAiRealtimeTranscriber`] — streaming Realtime transcription
//!   (`gpt-live-transcribe`, Task 12, `openai_realtime` module).
//! - [`MockTranscriber`] — deterministic fake for tests/demos.

use std::sync::Arc;

use async_trait::async_trait;
use gptype_secrets::{resolve, SecretStore, CHATGPT_TOKEN_ACCOUNT, OPENAI_KEY_ACCOUNT};
use serde::Deserialize;

pub mod chatgpt_bridge;
pub mod mock;
pub mod openai_file;
pub mod openai_realtime;

pub use chatgpt_bridge::ChatGptBridgeTranscriber;
pub use mock::MockTranscriber;
pub use openai_file::OpenAiFileTranscriber;
pub use openai_realtime::OpenAiRealtimeTranscriber;

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum Error {
    #[error("provider unavailable: {0}")]
    Unavailable(String),
    #[error("authentication failed (check the provider credential)")]
    Auth,
    #[error("rate limited by provider")]
    RateLimited,
    #[error("provider server error (status {0})")]
    Server(u16),
    #[error("provider http error (status {0})")]
    Http(u16),
    #[error("transport error: {0}")]
    Transport(String),
    #[error("malformed provider response")]
    Parse,
    #[error("empty transcript")]
    Empty,
}

pub type Result<T> = std::result::Result<T, Error>;

/// One-shot file transcription: bounded WAV bytes in, final text out.
#[async_trait]
pub trait Transcriber: Send + Sync {
    async fn transcribe(&self, wav: &[u8], lang: Option<&str>) -> Result<String>;
    fn name(&self) -> &'static str;
}

/// A provider that is deliberately wired but not callable (spike gate,
/// missing credential, …). Always fails with `Unavailable`, never
/// panics and never returns partial text.
#[derive(Debug, Clone)]
pub struct UnavailableTranscriber {
    name: &'static str,
    reason: String,
}

impl UnavailableTranscriber {
    pub fn new(name: &'static str, reason: impl Into<String>) -> Self {
        Self {
            name,
            reason: reason.into(),
        }
    }
}

#[async_trait]
impl Transcriber for UnavailableTranscriber {
    async fn transcribe(&self, _wav: &[u8], _lang: Option<&str>) -> Result<String> {
        Err(Error::Unavailable(self.reason.clone()))
    }

    fn name(&self) -> &'static str {
        self.name
    }
}

/// Provider selection. The desktop maps `gptype-config::ProviderKind`
/// onto this (the stt crate takes no config dependency).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    ChatGptBridge,
    OpenaiFile,
    OpenaiLive,
    Mock,
}

/// Build the provider for local/mock kinds. Credentialled providers
/// are built by the desktop via [`OpenAiFileTranscriber::new`] /
/// [`OpenAiRealtimeTranscriber::new`] after key resolution; this
/// helper covers everything that needs no key.
pub fn build_keyless_transcriber(kind: ProviderKind) -> Arc<dyn Transcriber> {
    match kind {
        ProviderKind::Mock => Arc::new(MockTranscriber::from_env()),
        ProviderKind::ChatGptBridge => Arc::new(ChatGptBridgeTranscriber::default()),
        ProviderKind::OpenaiFile => Arc::new(UnavailableTranscriber::new(
            "openai-file",
            "needs a resolved OpenAI credential (desktop builds it)",
        )),
        ProviderKind::OpenaiLive => Arc::new(UnavailableTranscriber::new(
            "openai-live",
            "needs a resolved OpenAI credential (desktop builds it)",
        )),
    }
}

// --- credential helpers -------------------------------------------------

/// OpenAI key: env var named in config (`api_key_env`) → keyring.
pub fn resolve_openai_key(
    store: &dyn SecretStore,
    api_key_env: &str,
) -> gptype_secrets::Result<Option<String>> {
    resolve(store, OPENAI_KEY_ACCOUNT, Some(api_key_env))
}

/// ChatGPT bridge token: env `GPTYPE_CHATGPT_TOKEN` → keyring.
pub fn resolve_chatgpt_token(
    store: &dyn SecretStore,
) -> gptype_secrets::Result<Option<String>> {
    resolve(store, CHATGPT_TOKEN_ACCOUNT, Some("GPTYPE_CHATGPT_TOKEN"))
}

/// Trim a provider transcript; empty-after-trim is an error, never an
/// empty insert.
pub fn clean_transcript(raw: &str) -> Result<String> {
    let t = raw.trim();
    if t.is_empty() {
        Err(Error::Empty)
    } else {
        Ok(t.to_string())
    }
}

/// Replace every occurrence of `secret` in `text` with "[redacted]".
/// Empty secret is a passthrough. Use on any error string that may
/// have echoed a credential (transport errors can embed URLs/headers).
pub fn redact_secret(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        text.to_string()
    } else {
        text.replace(secret, "[redacted]")
    }
}

/// Map an HTTP status from a provider onto the error taxonomy.
/// The key never appears in any branch.
pub fn status_error(status: u16) -> Error {
    match status {
        401 | 403 => Error::Auth,
        429 => Error::RateLimited,
        500..=599 => Error::Server(status),
        other => Error::Http(other),
    }
}

#[derive(Debug, Deserialize)]
pub struct TranscriptionResponse {
    pub text: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_transcript_trims_and_rejects_empty() {
        assert_eq!(clean_transcript("  hello \n").unwrap(), "hello");
        assert_eq!(clean_transcript("   "), Err(Error::Empty));
        assert_eq!(clean_transcript(""), Err(Error::Empty));
    }

    #[test]
    fn status_mapping() {
        assert_eq!(status_error(401), Error::Auth);
        assert_eq!(status_error(403), Error::Auth);
        assert_eq!(status_error(429), Error::RateLimited);
        assert_eq!(status_error(503), Error::Server(503));
        assert_eq!(status_error(404), Error::Http(404));
    }

    #[tokio::test]
    async fn unavailable_never_returns_text() {
        let t = UnavailableTranscriber::new("x", "not wired");
        let e = t.transcribe(b"wav", None).await.unwrap_err();
        assert!(matches!(e, Error::Unavailable(_)));
    }
}
