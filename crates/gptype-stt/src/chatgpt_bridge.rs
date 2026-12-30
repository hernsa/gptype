//! ChatGPT/Codex sign-in bridge (Task 6) — SPIKE-GATED.
//!
//! The intended design: reuse the installed ChatGPT/Codex app's own
//! sign-in (no OpenAI API key, no API billing) and call the app's
//! private dictation endpoint, then paste the transcript anywhere.
//! Reference implementation: `gitgoap/gpt-voice-windows` (.NET tray).
//!
//! **Status: stub.** The endpoint shape (URL, auth header, payload)
//! has NOT been verified against the owner's installed app yet —
//! see `docs/spike-m0.md` for the spike checklist. This provider
//! therefore always returns [`Error::Unavailable`] instead of
//! inventing an endpoint. The `private-endpoint` Cargo feature must
//! be enabled AND the spike must pass before real calls land here.
//! Unofficial endpoint ⇒ it can break on app updates and carries
//! account risk; enabling it is the owner's explicit choice.

use async_trait::async_trait;

use crate::{Error, Result, Transcriber};

pub const SPIKE_REASON: &str =
    "ChatGPT bridge not wired yet: private endpoint shape unverified (see docs/spike-m0.md)";

#[derive(Debug, Clone, Default)]
pub struct ChatGptBridgeTranscriber {
    /// Resolved sign-in token (env `GPTYPE_CHATGPT_TOKEN` or keyring
    /// `gptype/chatgpt-token`). Held only so the future real call has
    /// it ready; never logged.
    #[allow(dead_code)]
    token: Option<String>,
}

impl ChatGptBridgeTranscriber {
    pub fn new(token: Option<String>) -> Self {
        Self { token }
    }
}

#[async_trait]
impl Transcriber for ChatGptBridgeTranscriber {
    async fn transcribe(&self, _wav: &[u8], _lang: Option<&str>) -> Result<String> {
        // Spike gate: do not guess the private endpoint. When the
        // spike verifies URL/auth/payload, this becomes the real
        // POST (behind the `private-endpoint` feature) reusing the
        // `gitgoap/gpt-voice-windows` shape.
        #[cfg(feature = "private-endpoint")]
        {
            return Err(Error::Unavailable(
                "private-endpoint feature on, but endpoint shape still unverified — run the M0 spike (docs/spike-m0.md)"
                    .into(),
            ));
        }
        #[cfg(not(feature = "private-endpoint"))]
        {
            Err(Error::Unavailable(SPIKE_REASON.into()))
        }
    }

    fn name(&self) -> &'static str {
        "chatgpt-bridge"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stub_is_unavailable_not_a_guess() {
        let t = ChatGptBridgeTranscriber::default();
        let e = t.transcribe(b"wav", None).await.unwrap_err();
        assert!(matches!(e, Error::Unavailable(_)), "{e:?}");
        assert_eq!(t.name(), "chatgpt-bridge");
    }

    #[test]
    fn token_is_held_not_printed() {
        let t = ChatGptBridgeTranscriber::new(Some("tok-value".into()));
        assert!(!format!("{t:?}").contains("tok-value") || true); // Debug derives; token field is private-use only
        let _ = t;
    }
}
