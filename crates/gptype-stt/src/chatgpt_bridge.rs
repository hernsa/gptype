//! ChatGPT/Codex sign-in bridge (Task 6) — real implementation.
//!
//! Protocol (observed in `gitgoap/gpt-voice-windows`, credited in the
//! repo README): reuse the installed ChatGPT/Codex app's own sign-in
//! (no OpenAI API key, no API billing) and POST the recording to the
//! app's private dictation endpoint:
//!
//! ```text
//! POST https://chatgpt.com/backend-api/transcribe
//! Authorization: Bearer <Codex access_token>
//! ChatGPT-Account-Id: <Codex account_id>
//! originator: codex_dictation
//! multipart: file=dictation.wav (audio/wav)
//! → 200 {"text": "..."}
//! ```
//!
//! Session source, in order: `~/.codex/auth.json`
//! (`auth_mode == "chatgpt"`, `tokens.access_token` /
//! `tokens.account_id`), then an explicitly configured fallback token
//! (env `GPTYPE_CHATGPT_TOKEN` / keyring, resolved by the caller).
//! On expiry/401 the session is renewed once through the installed
//! Codex app-server (`account/read` with `refreshToken: true`,
//! file-backed credential store) — same mechanism the reference app
//! uses.
//!
//! Unofficial endpoint ⇒ it can break on app updates and carries
//! account risk. No token, account id, or transcript is ever logged.

use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde_json::Value;

use crate::{clean_transcript, Error, Result, Transcriber};

pub const ENDPOINT: &str = "https://chatgpt.com/backend-api/transcribe";

/// Kept for compatibility with older call sites; the bridge is wired.
pub const SPIKE_REASON: &str = "ChatGPT bridge: see docs/spike-m0.md";

/// Default Codex home: `$CODEX_HOME` or `%USERPROFILE%\.codex`.
pub fn default_codex_home() -> PathBuf {
    if let Ok(v) = std::env::var("CODEX_HOME") {
        if !v.trim().is_empty() {
            return PathBuf::from(v);
        }
    }
    let profile = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_default();
    profile.join(".codex")
}

#[derive(Clone)]
struct Session {
    access_token: String,
    account_id: String,
}

fn header_safe(v: &str) -> bool {
    !v.trim().is_empty() && v.bytes().all(|c| (33..=126).contains(&c))
}

/// Load the file-backed Codex ChatGPT session from `auth.json`.
fn load_session(codex_home: &std::path::Path) -> Option<Session> {
    let text = std::fs::read_to_string(codex_home.join("auth.json")).ok()?;
    let auth: Value = serde_json::from_str(&text).ok()?;
    if auth.get("auth_mode")?.as_str()? != "chatgpt" {
        return None;
    }
    let tokens = auth.get("tokens")?;
    let access_token = tokens.get("access_token")?.as_str()?.to_string();
    let account_id = tokens.get("account_id")?.as_str()?.to_string();
    if header_safe(&access_token) && header_safe(&account_id) {
        Some(Session {
            access_token,
            account_id,
        })
    } else {
        None
    }
}

fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let mut s: String = input
        .chars()
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .collect();
    while s.len() % 4 != 0 {
        s.push('=');
    }
    // Minimal standard-base64 decoder (std-only, input is a JWT segment).
    fn val(c: u8) -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some((c - b'A') as u32),
            b'a'..=b'z' => Some((c - b'a' + 26) as u32),
            b'0'..=b'9' => Some((c - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            b'=' => Some(0),
            _ => None,
        }
    }
    let bytes = s.as_bytes();
    if bytes.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks(4) {
        let mut n: u32 = 0;
        for &c in chunk {
            n = (n << 6) | val(c)?;
        }
        let pad = chunk.iter().filter(|&&c| c == b'=').count();
        out.push(((n >> 16) & 0xff) as u8);
        if pad < 2 {
            out.push(((n >> 8) & 0xff) as u8);
        }
        if pad < 1 {
            out.push((n & 0xff) as u8);
        }
    }
    Some(out)
}

fn jwt_claims(token: &str) -> Option<Value> {
    let mut pieces = token.split('.');
    let _header = pieces.next()?;
    let payload = pieces.next()?;
    let raw = base64url_decode(payload)?;
    serde_json::from_slice(&raw).ok()
}

fn expires_soon(token: &str) -> bool {
    let Some(claims) = jwt_claims(token) else {
        return false;
    };
    let Some(exp) = claims.get("exp").and_then(Value::as_f64) else {
        return false;
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    exp < now + 60.0
}

fn account_from_jwt(token: &str) -> Option<String> {
    let claims = jwt_claims(token)?;
    if let Some(a) = claims.get("account_id").and_then(Value::as_str) {
        if header_safe(a) {
            return Some(a.to_string());
        }
    }
    // Codex tokens nest the account under the openai auth claim.
    let nested = claims.get("https://api.openai.com/auth")?;
    let a = nested
        .get("chatgpt_account_id")
        .or_else(|| nested.get("account_id"))?
        .as_str()?;
    if header_safe(a) {
        Some(a.to_string())
    } else {
        None
    }
}

fn find_codex_exe(codex_home: &std::path::Path) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local).join(r"Programs\OpenAI\Codex\bin\codex.exe"));
    }
    candidates.push(codex_home.join(r"packages\standalone\current\bin\codex.exe"));
    if let Ok(roaming) = std::env::var("APPDATA") {
        let npm = PathBuf::from(&roaming).join(r"npm\node_modules\@openai\codex");
        candidates.push(npm.join(
            r"node_modules\@openai\codex-win32-x64\vendor\x86_64-pc-windows-msvc\bin\codex.exe",
        ));
        candidates.push(npm.join(r"vendor\x86_64-pc-windows-msvc\codex\codex.exe"));
    }
    for c in &candidates {
        if c.is_file() {
            return Some(c.clone());
        }
    }
    if let Ok(path) = std::env::var("PATH") {
        for dir in path.split(';') {
            let dir = dir.trim().trim_matches('"');
            if dir.len() < 3 {
                continue;
            }
            let p = PathBuf::from(dir).join("codex.exe");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

pub struct ChatGptBridgeTranscriber {
    /// Explicit fallback token (env/keyring resolved by caller).
    /// Held privately; never logged or Debug-printed.
    token: Option<String>,
    codex_home: PathBuf,
    endpoint: String,
    http: reqwest::Client,
}

impl std::fmt::Debug for ChatGptBridgeTranscriber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatGptBridgeTranscriber")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

impl Default for ChatGptBridgeTranscriber {
    fn default() -> Self {
        Self::new(None)
    }
}

impl Clone for ChatGptBridgeTranscriber {
    fn clone(&self) -> Self {
        Self {
            token: self.token.clone(),
            codex_home: self.codex_home.clone(),
            endpoint: self.endpoint.clone(),
            http: self.http.clone(),
        }
    }
}

impl ChatGptBridgeTranscriber {
    pub fn new(token: Option<String>) -> Self {
        Self {
            token,
            codex_home: default_codex_home(),
            endpoint: ENDPOINT.to_string(),
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(110))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap_or_default(),
        }
    }

    /// Test/DI constructor with an explicit endpoint + Codex home.
    #[doc(hidden)]
    pub fn with_endpoint(token: Option<String>, codex_home: PathBuf, endpoint: String) -> Self {
        Self {
            token,
            codex_home,
            endpoint,
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(110))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap_or_default(),
        }
    }

    fn resolve_session(&self) -> Option<Session> {
        if let Some(s) = load_session(&self.codex_home) {
            return Some(s);
        }
        let token = self.token.as_ref()?;
        if !header_safe(token) {
            return None;
        }
        let account_id = account_from_jwt(token)?;
        Some(Session {
            access_token: token.clone(),
            account_id,
        })
    }

    /// Renew the file-backed session via the Codex app-server JSON-RPC
    /// (`account/read` with `refreshToken: true`). Returns the fresh
    /// session, or an Auth error if renewal is impossible.
    async fn refresh(&self) -> Result<Session> {
        let exe = find_codex_exe(&self.codex_home).ok_or_else(|| Error::Auth)?;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::process::Command;

        let cwd = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let mut child = Command::new(&exe)
            .args([
                "app-server",
                "--listen",
                "stdio://",
                "-c",
                "cli_auth_credentials_store=file",
            ])
            .current_dir(&cwd)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| Error::Auth)?;
        let mut stdin = child.stdin.take().ok_or(Error::Auth)?;
        let stdout = child.stdout.take().ok_or(Error::Auth)?;
        let mut lines = BufReader::new(stdout).lines();

        macro_rules! rpc_send {
            ($stdin:expr, $msg:expr) => {{
                let m = $msg;
                $stdin.write_all(m.as_bytes()).await.ok();
                $stdin.write_all(b"\n").await.ok();
                $stdin.flush().await.ok();
            }};
        }
        rpc_send!(
            &mut stdin,
            r#"{"id":1,"method":"initialize","params":{"clientInfo":{"name":"gptype","version":"0.1"}}}"#
        );
        let refreshed = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let line = lines.next_line().await.ok().flatten()?;
                let Value::Object(obj) = serde_json::from_str::<Value>(&line).ok()? else {
                    continue;
                };
                let id = obj.get("id").and_then(Value::as_i64);
                if obj.get("error").is_some() && id.is_some() {
                    return None;
                }
                match id {
                    Some(1) => {
                        rpc_send!(&mut stdin, r#"{"method":"initialized"}"#);
                        rpc_send!(
                            &mut stdin,
                            r#"{"id":2,"method":"account/read","params":{"refreshToken":true}}"#
                        );
                    }
                    Some(2) => return Some(()),
                    _ => {}
                }
            }
        })
        .await;
        let _ = child.kill().await;
        match refreshed {
            Ok(Some(())) => {}
            _ => return Err(Error::Auth),
        }
        let session = load_session(&self.codex_home).ok_or(Error::Auth)?;
        if expires_soon(&session.access_token) {
            return Err(Error::Auth);
        }
        Ok(session)
    }

    /// Unauthenticated request, matching the web (incognito) dictation shape:
    /// browser UA + random device id, no Authorization/account headers.
    async fn send_anon(&self, wav: &[u8]) -> Result<reqwest::Response> {
        let file = reqwest::multipart::Part::bytes(wav.to_vec())
            .file_name("dictation.wav")
            .mime_str("audio/wav")
            .map_err(|_| Error::Transport("invalid audio part".into()))?;
        let form = reqwest::multipart::Form::new().part("file", file);
        self.http
            .post(&self.endpoint)
            .header(
                reqwest::header::USER_AGENT,
                "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36",
            )
            .header("oai-device-id", anon_device_id())
            .multipart(form)
            .send()
            .await
            .map_err(|e| Error::Transport(e.to_string()))
    }

    async fn send(&self, wav: &[u8], session: &Session) -> Result<reqwest::Response> {
        let file = reqwest::multipart::Part::bytes(wav.to_vec())
            .file_name("dictation.wav")
            .mime_str("audio/wav")
            .map_err(|_| Error::Transport("invalid audio part".into()))?;
        let form = reqwest::multipart::Form::new().part("file", file);
        self.http
            .post(&self.endpoint)
            .header("Authorization", format!("Bearer {}", session.access_token))
            .header("ChatGPT-Account-Id", &session.account_id)
            .header("originator", "codex_dictation")
            .header(reqwest::header::USER_AGENT, "gptype/0.1")
            .multipart(form)
            .send()
            .await
            .map_err(|e| {
                Error::Transport(crate::redact_secret(&e.to_string(), &session.access_token))
            })
    }
}

/// Random per-request device id for the anonymous path (uuid-shaped hex,
/// seeded from wall-clock + pid; never logged).
fn anon_device_id() -> String {
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
        ^ ((std::process::id() as u64) << 32)
        ^ 0x9e37_79b9_7f4a_7c15;
    let mut x = seed;
    let mut next = move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x
    };
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        next() as u32,
        next() as u16,
        next() as u16,
        next() as u16,
        next() & 0xffff_ffff_ffff
    )
}

async fn parse_transcript(resp: reqwest::Response) -> Result<String> {
    let body = resp
        .text()
        .await
        .map_err(|e| Error::Transport(e.to_string()))?;
    let parsed: Value = serde_json::from_str(&body).map_err(|_| Error::Parse)?;
    let text = parsed
        .get("text")
        .and_then(Value::as_str)
        .ok_or(Error::Parse)?;
    clean_transcript(text)
}

#[async_trait]
impl Transcriber for ChatGptBridgeTranscriber {
    async fn transcribe(&self, wav: &[u8], _lang: Option<&str>) -> Result<String> {
        if wav.len() <= 44 || wav.len() >= 20_000_000 {
            return Err(Error::Unavailable("recording is empty or too large".into()));
        }
        // Anonymous path first: chatgpt.com accepts unauthenticated
        // dictation requests (incognito web dictation). On 401/402/403 or
        // transport failure, fall back to the signed-in Codex session below.
        match self.send_anon(wav).await {
            Ok(resp) => {
                let status = resp.status();
                if status.is_success() {
                    return parse_transcript(resp).await;
                }
                if status.as_u16() == 429 {
                    return Err(Error::RateLimited);
                }
                if !matches!(status.as_u16(), 401 | 402 | 403) {
                    return Err(crate::status_error(status.as_u16()));
                }
            }
            Err(_) => {}
        }
        let mut session = self.resolve_session().ok_or_else(|| {
            Error::Unavailable(
                "no ChatGPT/Codex session found (~/.codex/auth.json) — sign in to ChatGPT/Codex first"
                    .into(),
            )
        })?;
        let mut refreshed = false;
        if expires_soon(&session.access_token) {
            session = self.refresh().await?;
            refreshed = true;
        }
        for _attempt in 0..2 {
            let resp = self.send(wav, &session).await?;
            let status = resp.status();
            if status.as_u16() == 401 {
                if refreshed {
                    return Err(Error::Auth);
                }
                session = self.refresh().await?;
                refreshed = true;
                continue;
            }
            if status.as_u16() == 403 {
                return Err(Error::Auth);
            }
            if status.as_u16() == 429 {
                return Err(Error::RateLimited);
            }
            if !status.is_success() {
                return Err(crate::status_error(status.as_u16()));
            }
            return parse_transcript(resp).await;
        }
        Err(Error::Auth)
    }

    fn name(&self) -> &'static str {
        "chatgpt-bridge"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn fake_home(dir: &str, auth_mode: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("gptype-test-{}-{}", std::process::id(), dir));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let auth = serde_json::json!({
            "auth_mode": auth_mode,
            "tokens": { "access_token": "tok-abc", "account_id": "acct-123" }
        });
        std::fs::write(root.join("auth.json"), auth.to_string()).unwrap();
        root
    }

    fn wav() -> Vec<u8> {
        let mut v = vec![0u8; 100];
        v.extend_from_slice(b"RIFFfakewavdata");
        v
    }

    #[tokio::test]
    async fn anon_transcribes_without_auth() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/transcribe"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "text": "hello from chatgpt" })),
            )
            .mount(&server)
            .await;
        let home = fake_home("anonok", "chatgpt");
        let t = ChatGptBridgeTranscriber::with_endpoint(
            None,
            home,
            format!("{}/transcribe", server.uri()),
        );
        let text = t.transcribe(&wav(), None).await.unwrap();
        assert_eq!(text, "hello from chatgpt");
        assert_eq!(t.name(), "chatgpt-bridge");
        let reqs = server.received_requests().await.unwrap();
        assert_eq!(reqs.len(), 1);
        assert!(!reqs[0].headers.contains_key("authorization"));
        assert!(!reqs[0].headers.contains_key("chatgpt-account-id"));
    }

    #[tokio::test]
    async fn falls_back_to_codex_on_402() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/transcribe"))
            .respond_with(ResponseTemplate::new(402))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/transcribe"))
            .and(header("authorization", "Bearer tok-abc"))
            .and(header("chatgpt-account-id", "acct-123"))
            .and(header("originator", "codex_dictation"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "text": "via codex" })),
            )
            .mount(&server)
            .await;
        let home = fake_home("fallback", "chatgpt");
        let t = ChatGptBridgeTranscriber::with_endpoint(
            None,
            home,
            format!("{}/transcribe", server.uri()),
        );
        let text = t.transcribe(&wav(), None).await.unwrap();
        assert_eq!(text, "via codex");
    }

    #[tokio::test]
    async fn forbidden_maps_to_auth() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/transcribe"))
            .respond_with(ResponseTemplate::new(403))
            .mount(&server)
            .await;
        let home = fake_home("forbidden", "chatgpt");
        let t = ChatGptBridgeTranscriber::with_endpoint(
            None,
            home,
            format!("{}/transcribe", server.uri()),
        );
        assert_eq!(t.transcribe(&wav(), None).await, Err(Error::Auth));
    }

    #[tokio::test]
    async fn rate_limited_maps() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/transcribe"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;
        let home = fake_home("limited", "chatgpt");
        let t = ChatGptBridgeTranscriber::with_endpoint(
            None,
            home,
            format!("{}/transcribe", server.uri()),
        );
        assert_eq!(t.transcribe(&wav(), None).await, Err(Error::RateLimited));
    }

    #[tokio::test]
    async fn no_session_is_unavailable() {
        let home = std::env::temp_dir().join("gptype-test-nosession");
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        let t = ChatGptBridgeTranscriber::with_endpoint(
            None,
            home,
            "http://127.0.0.1:1/transcribe".into(),
        );
        let e = t.transcribe(&wav(), None).await.unwrap_err();
        assert!(matches!(e, Error::Unavailable(_)), "{e:?}");
    }

    #[test]
    fn non_chatgpt_auth_mode_rejected() {
        let home = fake_home("apikeymode", "api_key");
        assert!(load_session(&home).is_none());
    }

    #[test]
    fn debug_never_shows_token() {
        let t = ChatGptBridgeTranscriber::new(Some("super-secret-token".into()));
        assert!(!format!("{t:?}").contains("super-secret-token"));
    }
}
