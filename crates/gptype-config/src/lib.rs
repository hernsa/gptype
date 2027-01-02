//! TOML configuration (Task 2).
//!
//! Settings live in `%APPDATA%\gptype\config.toml` (or the path the
//! desktop app hands us). Parsing is exact: unknown keys are an error,
//! so a typo'd key fails loudly instead of silently doing nothing.

use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("config io: {0}")]
    Io(#[from] std::io::Error),
    #[error("config parse: {0}")]
    Parse(String),
    #[error("config serialize: {0}")]
    Serialize(String),
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProviderKind {
    /// ChatGPT/Codex sign-in private-endpoint bridge (spike-gated, Task 6).
    ChatGptBridge,
    /// Official OpenAI file transcription (`gpt-transcribe`).
    OpenaiFile,
    /// Official OpenAI Realtime transcription (`gpt-live-transcribe`, Task 12).
    OpenaiLive,
    /// Deterministic fake for tests/demos.
    Mock,
}

impl Default for ProviderKind {
    /// The ChatGPT bridge is the default: no account or API key needed.
    fn default() -> Self {
        Self::ChatGptBridge
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[derive(Default)]
pub enum HotkeyMode {
    #[default]
    Toggle,
    PushToTalk,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[derive(Default)]
pub enum InjectMode {
    /// Extension DOM insert → SendInput Unicode → clipboard paste → clipboard-only.
    #[default]
    AutoTyping,
    /// Clipboard paste only (safest on elevated/odd targets).
    ClipboardPaste,
    /// Clipboard only; never synthesizes input (user pastes manually).
    ClipboardOnly,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct OpenAi {
    pub base_url: String,
    pub api_key_env: String,
    pub model: String,
    pub live_model: String,
}

impl Default for OpenAi {
    fn default() -> Self {
        Self {
            base_url: "https://api.openai.com/v1".into(),
            api_key_env: "OPENAI_API_KEY".into(),
            model: "gpt-transcribe".into(),
            live_model: "gpt-live-transcribe".into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Settings {
    pub provider: ProviderKind,
    pub hotkey: String,
    pub hotkey_mode: HotkeyMode,
    /// Push-to-talk key name (handy-keys), e.g. "F8" / "CapsLock".
    pub ptt_key: Option<String>,
    /// Chord alternative for push-to-talk when a key alone is awkward.
    pub ptt_chord: String,
    /// BCP-47 language hint; `None` = let the provider auto-detect.
    pub lang: Option<String>,
    pub inject: InjectMode,
    pub autostart: bool,
    pub log_level: String,
    pub openai: OpenAi,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            provider: ProviderKind::default(),
            hotkey: "Ctrl+Alt+D".into(),
            hotkey_mode: HotkeyMode::default(),
            ptt_key: None,
            ptt_chord: "Ctrl+Alt+M".into(),
            lang: None,
            inject: InjectMode::default(),
            autostart: false,
            log_level: "info".into(),
            openai: OpenAi::default(),
        }
    }
}

/// On-disk shape: a `[settings]` + `[openai]` wrapper.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileSettings {
    #[serde(default)]
    pub settings: Settings,
}

impl FileSettings {
    pub fn new(settings: Settings) -> Self {
        Self { settings }
    }

    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).map_err(|e| Error::Parse(e.to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(Error::Io(e)),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let text = toml::to_string_pretty(self).map_err(|e| Error::Serialize(e.to_string()))?;
        std::fs::write(path, text)?;
        Ok(())
    }

    pub fn to_toml_string(&self) -> Result<String> {
        toml::to_string_pretty(self).map_err(|e| Error::Serialize(e.to_string()))
    }
}

impl Default for FileSettings {
    fn default() -> Self {
        Self::new(Settings::default())
    }
}

/// Default config path: `%APPDATA%\gptype\config.toml`.
pub fn default_config_path() -> std::path::PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("gptype").join("config.toml")
}

pub fn default_config_dir() -> std::path::PathBuf {
    default_config_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(std::env::temp_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_plan() {
        let s = Settings::default();
        assert_eq!(s.provider, ProviderKind::ChatGptBridge);
        assert_eq!(s.hotkey, "Ctrl+Alt+D");
        assert_eq!(s.hotkey_mode, HotkeyMode::Toggle);
        assert_eq!(s.ptt_key, None);
        assert_eq!(s.inject, InjectMode::AutoTyping);
        assert!(!s.autostart);
        assert_eq!(s.openai.base_url, "https://api.openai.com/v1");
        assert_eq!(s.openai.model, "gpt-transcribe");
        assert_eq!(s.openai.live_model, "gpt-live-transcribe");
    }

    #[test]
    fn toml_round_trip_is_exact() {
        let s = Settings {
            provider: ProviderKind::OpenaiFile, // non-default, so the round trip proves something
            hotkey: "F8".into(),
            lang: Some("en".into()),
            autostart: true,
            openai: OpenAi {
                base_url: "https://example.test/v1".into(),
                ..OpenAi::default()
            },
            ..Settings::default()
        };
        let f = FileSettings::new(s.clone());
        let text = f.to_toml_string().unwrap();
        let back: FileSettings = toml::from_str(&text).unwrap();
        assert_eq!(back.settings, s);
    }

    #[test]
    fn unknown_key_is_error() {
        let bad = "[settings]\nhotkey = \"F8\"\nbogus_key = 1\n";
        assert!(toml::from_str::<FileSettings>(bad).is_err());
    }

    #[test]
    fn missing_file_loads_defaults() {
        let p = std::env::temp_dir().join("gptype-nope.toml");
        let _ = std::fs::remove_file(&p);
        let f = FileSettings::load(&p).unwrap();
        assert_eq!(f.settings, Settings::default());
    }

    #[test]
    fn save_then_load_round_trip() {
        let dir = std::env::temp_dir().join(format!("gptype-cfg-{}", std::process::id()));
        let path = dir.join("sub").join("config.toml");
        let s = Settings {
            hotkey: "Ctrl+Alt+T".into(),
            ..Settings::default()
        };
        FileSettings::new(s.clone()).save(&path).unwrap();
        let back = FileSettings::load(&path).unwrap();
        assert_eq!(back.settings, s);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
