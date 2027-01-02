//! Official OpenAI file transcription (Task 5).
//!
//! `POST {base_url}/audio/transcriptions` as multipart with
//! `file` (bounded WAV), `model` (`gpt-transcribe`), optional
//! `language`, `temperature=0`. Response JSON carries `text`.
//! The API key travels only in the Authorization header and is
//! redacted from every error path.

use async_trait::async_trait;
use reqwest::multipart::{Form, Part};

use crate::{clean_transcript, status_error, Error, Result, Transcriber, TranscriptionResponse};

#[derive(Clone)]
pub struct OpenAiFileTranscriber {
    client: reqwest::Client,
    base_url: String,
    api_key: String,
    model: String,
}

impl OpenAiFileTranscriber {
    pub fn new(
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            client: reqwest::Client::new(),
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
            model: model.into(),
        }
    }

    pub fn with_client(
        client: reqwest::Client,
        base_url: impl Into<String>,
        api_key: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            client,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            api_key: api_key.into(),
            model: model.into(),
        }
    }
}

#[async_trait]
impl Transcriber for OpenAiFileTranscriber {
    async fn transcribe(&self, wav: &[u8], lang: Option<&str>) -> Result<String> {
        let file = Part::bytes(wav.to_vec())
            .file_name("audio.wav")
            .mime_str("audio/wav")
            .map_err(|e| Error::Transport(e.to_string()))?;
        let mut form = Form::new()
            .part("file", file)
            .text("model", self.model.clone())
            .text("temperature", "0");
        if let Some(l) = lang.filter(|s| !s.is_empty()) {
            form = form.text("language", l.to_string());
        }
        let url = format!("{}/audio/transcriptions", self.base_url);
        let resp = self
            .client
            .post(&url)
            .bearer_auth(&self.api_key)
            .multipart(form)
            .send()
            .await
            .map_err(|e| Error::Transport(redact_key(&e.to_string(), &self.api_key)))?;
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(status_error(status));
        }
        let parsed: TranscriptionResponse = resp
            .json()
            .await
            .map_err(|e| Error::Transport(redact_key(&e.to_string(), &self.api_key)))?;
        clean_transcript(&parsed.text)
    }

    fn name(&self) -> &'static str {
        "openai-file"
    }
}

fn redact_key(s: &str, key: &str) -> String {
    if key.is_empty() {
        s.to_string()
    } else {
        s.replace(key, "redacted")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn wav() -> Vec<u8> {
        b"RIFFxxxxWAVEfmt fake".to_vec()
    }

    #[tokio::test]
    async fn ok_200_parses_text() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/audio/transcriptions"))
            .and(header("authorization", "Bearer test-key"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"text": "  padded words "})),
            )
            .mount(&server)
            .await;
        let t = OpenAiFileTranscriber::new(server.uri(), "test-key", "gpt-transcribe");
        let out = t.transcribe(&wav(), Some("en")).await.unwrap();
        assert_eq!(out, "padded words");
        assert_eq!(t.name(), "openai-file");
    }

    #[tokio::test]
    async fn auth_error_maps() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/audio/transcriptions"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&server)
            .await;
        let t = OpenAiFileTranscriber::new(server.uri(), "bad-key", "gpt-transcribe");
        assert_eq!(t.transcribe(&wav(), None).await, Err(Error::Auth));
    }

    #[tokio::test]
    async fn rate_limit_maps() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/audio/transcriptions"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;
        let t = OpenAiFileTranscriber::new(server.uri(), "k", "gpt-transcribe");
        assert_eq!(t.transcribe(&wav(), None).await, Err(Error::RateLimited));
    }

    #[tokio::test]
    async fn server_error_maps() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/audio/transcriptions"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        let t = OpenAiFileTranscriber::new(server.uri(), "k", "gpt-transcribe");
        assert_eq!(t.transcribe(&wav(), None).await, Err(Error::Server(503)));
    }

    #[tokio::test]
    async fn transport_error_never_leaks_key() {
        // Unroutable loopback port: connection refused.
        let t = OpenAiFileTranscriber::new(
            "http://127.0.0.1:1/v1",
            "super-secret-key",
            "gpt-transcribe",
        );
        let e = t.transcribe(&wav(), None).await.unwrap_err();
        assert!(!e.to_string().contains("super-secret-key"), "{e}");
        assert!(matches!(e, Error::Transport(_)));
    }

    #[tokio::test]
    #[ignore = "needs a real OpenAI key + official base_url in env"]
    async fn real_api_smoke() {
        let key = std::env::var("GPTYPE_TEST_OPENAI_KEY").expect("GPTYPE_TEST_OPENAI_KEY");
        let base = std::env::var("GPTYPE_TEST_OPENAI_BASE")
            .unwrap_or_else(|_| "https://api.openai.com/v1".into());
        let t = OpenAiFileTranscriber::new(base, key, "gpt-transcribe");
        // 0.5s of silence as WAV bytes via a hand-built minimal header.
        let wav = minimal_silent_wav();
        let out = t.transcribe(&wav, None).await.unwrap();
        assert!(!out.is_empty());
    }

    fn minimal_silent_wav() -> Vec<u8> {
        let n = 16_000 * 2; // 0.5s i16
        let mut v = Vec::new();
        v.extend_from_slice(b"RIFF");
        v.extend_from_slice(&((36 + n * 2) as u32).to_le_bytes());
        v.extend_from_slice(b"WAVEfmt ");
        v.extend_from_slice(&16u32.to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&1u16.to_le_bytes());
        v.extend_from_slice(&16_000u32.to_le_bytes());
        v.extend_from_slice(&32_000u32.to_le_bytes());
        v.extend_from_slice(&2u16.to_le_bytes());
        v.extend_from_slice(&16u16.to_le_bytes());
        v.extend_from_slice(b"data");
        v.extend_from_slice(&((n * 2) as u32).to_le_bytes());
        v.resize(v.len() + n * 2, 0);
        v
    }
}
