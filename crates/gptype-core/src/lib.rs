//! Dictation state machine (Task 3). Platform-free, IO-free.
//!
//! One session at a time:
//! `Idle → Armed → Recording → Stopping → Transcribing → Inserting → Done`
//! with `Failed` / `Cancelled` reachable from the active states.
//!
//! Invariants:
//! - The target captured at `start` is the only insert target; if the
//!   foreground window changes mid-flight the desktop layer checks
//!   `needs_focus_guard()` and copies to clipboard instead of stealing
//!   focus.
//! - Failure messages are redacted and truncated before they can reach
//!   a log line.
//! - `cancel()` drops the transcript immediately.

#[derive(Debug, Clone, PartialEq)]
pub enum SessionState {
    Idle,
    Armed,
    Recording,
    Stopping,
    Transcribing { text: String },
    Inserting { text: String },
    Done,
    Failed { stage: String, message: String },
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjectOutcome {
    Typed,
    Pasted,
    ClipboardOnly,
    Extension,
}

/// The window captured when the hotkey fired. Opaque to core; the
/// desktop/inject layers interpret the fields.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Target {
    pub hwnd: isize,
    pub pid: u32,
    pub thread_id: u32,
    pub foreground_at_capture: bool,
}

#[derive(Debug, Clone)]
pub struct DictationSession {
    state: SessionState,
    target: Option<Target>,
    last_outcome: Option<InjectOutcome>,
}

impl Default for DictationSession {
    fn default() -> Self {
        Self::new()
    }
}

impl DictationSession {
    pub fn new() -> Self {
        Self {
            state: SessionState::Idle,
            target: None,
            last_outcome: None,
        }
    }

    pub fn state(&self) -> &SessionState {
        &self.state
    }

    pub fn target(&self) -> Option<&Target> {
        self.target.as_ref()
    }

    pub fn last_outcome(&self) -> Option<InjectOutcome> {
        self.last_outcome
    }

    pub fn is_active(&self) -> bool {
        matches!(
            self.state,
            SessionState::Armed
                | SessionState::Recording
                | SessionState::Stopping
                | SessionState::Transcribing { .. }
                | SessionState::Inserting { .. }
        )
    }

    /// Begin a session from Idle (or restart from a terminal state).
    pub fn start(&mut self, target: Target) -> bool {
        if self.is_active() {
            return false;
        }
        self.target = Some(target);
        self.last_outcome = None;
        self.state = SessionState::Armed;
        true
    }

    pub fn begin_recording(&mut self) -> bool {
        if self.state == SessionState::Armed {
            self.state = SessionState::Recording;
            true
        } else {
            false
        }
    }

    /// User released push-to-talk / toggled off: stop capturing audio.
    pub fn stop(&mut self) -> bool {
        if self.state == SessionState::Recording {
            self.state = SessionState::Stopping;
            true
        } else {
            false
        }
    }

    /// Audio is captured; waiting on the provider. `text` here is the
    /// (not yet known) transcript slot — kept so partials can land.
    pub fn begin_transcription(&mut self) -> bool {
        if self.state == SessionState::Stopping {
            self.state = SessionState::Transcribing {
                text: String::new(),
            };
            true
        } else {
            false
        }
    }

    /// Provider returned a transcript: normalize trailing space, move
    /// to Inserting.
    pub fn transcribed(&mut self, raw: &str) -> bool {
        if !matches!(self.state, SessionState::Transcribing { .. }) {
            return false;
        }
        let text = with_trailing_space(raw);
        self.state = SessionState::Inserting { text };
        true
    }

    pub fn inserted(&mut self, outcome: InjectOutcome) -> bool {
        if matches!(self.state, SessionState::Inserting { .. }) {
            self.last_outcome = Some(outcome);
            self.state = SessionState::Done;
            true
        } else {
            false
        }
    }

    pub fn failed(&mut self, stage: &str, message: &str) -> bool {
        if !self.is_active() {
            return false;
        }
        self.state = SessionState::Failed {
            stage: stage.to_string(),
            message: redact(message),
        };
        true
    }

    pub fn cancel(&mut self) -> bool {
        if !self.is_active() {
            return false;
        }
        self.target = None;
        self.state = SessionState::Cancelled;
        true
    }

    /// True only while inserting: the desktop must re-check the
    /// foreground window before any synthetic input.
    pub fn needs_focus_guard(&self) -> bool {
        matches!(self.state, SessionState::Inserting { .. })
    }

    /// Reset to Idle from any terminal state (Done/Failed/Cancelled/Idle).
    pub fn reset(&mut self) {
        if !self.is_active() {
            self.state = SessionState::Idle;
            self.target = None;
        }
    }
}

/// Append one space unless the text already ends with whitespace or a
/// closing quote/apostrophe (dictation reads better with the gap, and
/// double spaces in chats look like a bug).
pub fn with_trailing_space(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    match text.chars().last() {
        Some(c) if c.is_whitespace() || c == '"' || c == '\'' || c == ')' || c == ']' => {
            text.to_string()
        }
        _ => format!("{text} "),
    }
}

/// Redact anything log-shaped: long messages truncate, URL-ish blobs
/// (which can carry tokens) collapse entirely.
pub fn redact(message: &str) -> String {
    let m = message.trim();
    if m.contains("http://") || m.contains("https://") || m.contains("?token=") {
        return "redacted".to_string();
    }
    if m.chars().count() > 200 {
        let cut: String = m.chars().take(200).collect();
        format!("{cut}…")
    } else {
        m.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> Target {
        Target {
            hwnd: 42,
            pid: 7,
            thread_id: 9,
            foreground_at_capture: true,
        }
    }

    fn to_recording(s: &mut DictationSession) {
        assert!(s.start(target()));
        assert!(s.begin_recording());
    }

    #[test]
    fn happy_path_idle_to_done() {
        let mut s = DictationSession::new();
        assert_eq!(s.state(), &SessionState::Idle);
        to_recording(&mut s);
        assert_eq!(s.state(), &SessionState::Recording);
        assert!(s.stop());
        assert!(s.begin_transcription());
        assert!(s.transcribed("hello world"));
        assert_eq!(
            s.state(),
            &SessionState::Inserting {
                text: "hello world ".into()
            }
        );
        assert!(s.needs_focus_guard());
        assert!(s.inserted(InjectOutcome::Typed));
        assert_eq!(s.state(), &SessionState::Done);
        assert_eq!(s.last_outcome(), Some(InjectOutcome::Typed));
        assert!(!s.needs_focus_guard());
    }

    #[test]
    fn start_while_active_is_rejected() {
        let mut s = DictationSession::new();
        to_recording(&mut s);
        assert!(!s.start(target()));
        assert_eq!(s.state(), &SessionState::Recording);
    }

    #[test]
    fn stop_only_from_recording() {
        let mut s = DictationSession::new();
        assert!(!s.stop());
        assert!(s.start(target()));
        assert!(!s.stop()); // Armed, not Recording
    }

    #[test]
    fn transcribed_only_from_transcribing() {
        let mut s = DictationSession::new();
        to_recording(&mut s);
        assert!(!s.transcribed("nope"));
    }

    #[test]
    fn trailing_space_rules() {
        assert_eq!(with_trailing_space("hello"), "hello ");
        assert_eq!(with_trailing_space("hello "), "hello ");
        assert_eq!(with_trailing_space("hello\n"), "hello\n");
        assert_eq!(with_trailing_space("say \"hi\""), "say \"hi\"");
        assert_eq!(with_trailing_space(""), "");
    }

    #[test]
    fn cancel_clears_target_and_text() {
        let mut s = DictationSession::new();
        to_recording(&mut s);
        assert!(s.stop());
        assert!(s.begin_transcription());
        assert!(s.cancel());
        assert_eq!(s.state(), &SessionState::Cancelled);
        assert!(s.target().is_none());
    }

    #[test]
    fn failed_redacts_and_truncates() {
        let mut s = DictationSession::new();
        to_recording(&mut s);
        let long = "x".repeat(500);
        assert!(s.failed("transcribe", &long));
        match s.state() {
            SessionState::Failed { message, .. } => {
                assert!(
                    message.chars().count() <= 201,
                    "len {}",
                    message.chars().count()
                )
            }
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn failed_redacts_urls() {
        let mut s = DictationSession::new();
        to_recording(&mut s);
        assert!(s.failed(
            "bridge",
            "POST https://api.example.test/v1?token=abc failed"
        ));
        match s.state() {
            SessionState::Failed { message, .. } => assert_eq!(message, "redacted"),
            other => panic!("expected Failed, got {other:?}"),
        }
    }

    #[test]
    fn failed_from_idle_is_noop() {
        let mut s = DictationSession::new();
        assert!(!s.failed("x", "y"));
        assert_eq!(s.state(), &SessionState::Idle);
    }

    #[test]
    fn reset_only_from_terminal() {
        let mut s = DictationSession::new();
        to_recording(&mut s);
        s.reset();
        assert_eq!(s.state(), &SessionState::Recording);
        assert!(s.cancel());
        s.reset();
        assert_eq!(s.state(), &SessionState::Idle);
    }

    #[test]
    fn restart_after_done() {
        let mut s = DictationSession::new();
        to_recording(&mut s);
        assert!(s.stop());
        assert!(s.begin_transcription());
        assert!(s.transcribed("hi"));
        assert!(s.inserted(InjectOutcome::Pasted));
        assert!(s.start(target()));
        assert_eq!(s.state(), &SessionState::Armed);
    }
}
