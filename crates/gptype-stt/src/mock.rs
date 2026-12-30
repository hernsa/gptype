//! Deterministic fake transcriber for tests and the settings demo.

use async_trait::async_trait;

use crate::{clean_transcript, Result, Transcriber};

#[derive(Debug, Clone)]
pub struct MockTranscriber {
    text: String,
}

impl MockTranscriber {
    pub fn new(text: impl Into<String>) -> Self {
        Self { text: text.into() }
    }

    pub fn from_env() -> Self {
        let text = std::env::var("GPTYPE_MOCK_TEXT")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "hello from the mock transcriber".to_string());
        Self::new(text)
    }
}

impl Default for MockTranscriber {
    fn default() -> Self {
        Self::from_env()
    }
}

#[async_trait]
impl Transcriber for MockTranscriber {
    async fn transcribe(&self, _wav: &[u8], _lang: Option<&str>) -> Result<String> {
        clean_transcript(&self.text)
    }

    fn name(&self) -> &'static str {
        "mock"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn returns_configured_text() {
        let m = MockTranscriber::new("  dictated words ");
        assert_eq!(m.transcribe(b"wav", None).await.unwrap(), "dictated words");
        assert_eq!(m.name(), "mock");
    }

    #[tokio::test]
    async fn empty_mock_is_error_not_empty_insert() {
        let m = MockTranscriber::new("   ");
        assert!(m.transcribe(b"wav", None).await.is_err());
    }
}
