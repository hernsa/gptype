//! gptype desktop: tray app + floating overlay + orchestrator.
//!
//! Threading: the OS main thread runs the winit event loop (tray, overlay,
//! hotkey polling). A tokio task owns the dictation state machine, microphone
//! capture and the selected STT provider. The browser bridge runs on tokio;
//! transcript insertion tries the extension first (DOM insert), then falls
//! back to OS text injection — never stealing focus, never elevating.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{mpsc as std_mpsc, Arc, Mutex as StdMutex};

use gptype_audio::{CpalCapture, MicCapture};
use gptype_bridge::{load_or_create_token, start_bridge, DEFAULT_PORT};
use gptype_config::{default_config_dir, default_config_path, FileSettings, HotkeyMode, InjectMode, Settings};
use gptype_core::{DictationSession, Target as CoreTarget};
use gptype_hotkey::{parse_chord, vk_for_key, PttEvent, PttListener, ToggleListener};
use gptype_protocol::{ClientMsg, ServerMsg};
use gptype_secrets::KeyringStore;
use gptype_stt::{
    build_keyless_transcriber, resolve_chatgpt_token, resolve_openai_key, Transcriber,
};
use tokio::sync::{mpsc as tokio_mpsc, oneshot};

mod overlay;
use overlay::{Overlay, OverlayState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UiState {
    Idle,
    Recording,
    Transcribing,
    Failed,
}

enum Cmd {
    Toggle,
    Start,
    Stop,
    SetProvider(gptype_stt::ProviderKind),
    External(ClientMsg),
    Quit,
}

type PendingInsert = Arc<StdMutex<Option<oneshot::Sender<bool>>>>;

fn build_provider(settings: &Settings) -> Arc<dyn Transcriber> {
    let store = KeyringStore::new();
    match settings.provider {
        gptype_config::ProviderKind::Mock => {
            build_keyless_transcriber(gptype_stt::ProviderKind::Mock)
        }
        gptype_config::ProviderKind::ChatGptBridge => {
            let token = resolve_chatgpt_token(&store).ok().flatten();
            Arc::new(gptype_stt::ChatGptBridgeTranscriber::new(token))
        }
        gptype_config::ProviderKind::OpenaiFile => {
            match resolve_openai_key(&store, &settings.openai.api_key_env) {
                Ok(Some(key)) => Arc::new(gptype_stt::OpenAiFileTranscriber::new(
                    settings.openai.base_url.clone(),
                    key,
                    settings.openai.model.clone(),
                )),
                _ => Arc::new(gptype_stt::UnavailableTranscriber::new(
                    "gpt-transcribe",
                    "no OpenAI API key resolved (set env or keyring entry openai-api-key)",
                )),
            }
        }
        gptype_config::ProviderKind::OpenaiLive => {
            match resolve_openai_key(&store, &settings.openai.api_key_env) {
                Ok(Some(key)) => Arc::new(gptype_stt::OpenAiRealtimeTranscriber::new(
                    settings.openai.base_url.clone(),
                    key,
                    settings.openai.live_model.clone(),
                )),
                _ => Arc::new(gptype_stt::UnavailableTranscriber::new(
                    "gpt-live-transcribe",
                    "no OpenAI API key resolved (set env or keyring entry openai-api-key)",
                )),
            }
        }
    }
}

fn stt_kind(kind: gptype_config::ProviderKind) -> gptype_stt::ProviderKind {
    match kind {
        gptype_config::ProviderKind::ChatGptBridge => gptype_stt::ProviderKind::ChatGptBridge,
        gptype_config::ProviderKind::OpenaiFile => gptype_stt::ProviderKind::OpenaiFile,
        gptype_config::ProviderKind::OpenaiLive => gptype_stt::ProviderKind::OpenaiLive,
        gptype_config::ProviderKind::Mock => gptype_stt::ProviderKind::Mock,
    }
}

fn config_kind(kind: gptype_stt::ProviderKind) -> gptype_config::ProviderKind {
    match kind {
        gptype_stt::ProviderKind::ChatGptBridge => gptype_config::ProviderKind::ChatGptBridge,
        gptype_stt::ProviderKind::OpenaiFile => gptype_config::ProviderKind::OpenaiFile,
        gptype_stt::ProviderKind::OpenaiLive => gptype_config::ProviderKind::OpenaiLive,
        gptype_stt::ProviderKind::Mock => gptype_config::ProviderKind::Mock,
    }
}

struct Orchestrator {
    session: DictationSession,
    capture: Box<dyn MicCapture>,
    provider: Arc<dyn Transcriber>,
    settings: Settings,
    ui_tx: std_mpsc::Sender<UiState>,
    bridge_cmds: tokio_mpsc::Sender<ServerMsg>,
    pending_insert: PendingInsert,
    insert_counter: u64,
}

impl Orchestrator {
    fn set_ui(&self, state: UiState) {
        let _ = self.ui_tx.send(state);
    }

    async fn fail(&mut self, stage: &str, message: String) {
        let msg = gptype_core::redact(&message);
        self.session.failed(stage, &msg);
        let _ = self
            .bridge_cmds
            .send(ServerMsg::SessionError {
                v: 1,
                stage: stage.to_string(),
                message: msg.clone(),
            })
            .await;
        let _ = self
            .bridge_cmds
            .send(ServerMsg::SessionState {
                v: 1,
                state: "idle".to_string(),
            })
            .await;
        self.set_ui(UiState::Failed);
        self.session.reset();
        self.set_ui(UiState::Idle);
    }

    async fn start(&mut self) {
        if self.session.is_active() {
            return;
        }
        let Some(inject_target) = gptype_inject::capture_target() else {
            self.fail("capture", "no foreground window to dictate into".into())
                .await;
            return;
        };
        let target = CoreTarget {
            hwnd: inject_target.hwnd,
            pid: inject_target.pid,
            thread_id: inject_target.thread_id,
            foreground_at_capture: true,
        };
        if !self.session.start(target) {
            return;
        }
        self.session.begin_recording();
        if let Err(e) = self.capture.start() {
            self.fail("audio", e.to_string()).await;
            return;
        }
        self.set_ui(UiState::Recording);
        let _ = self
            .bridge_cmds
            .send(ServerMsg::SessionState {
                v: 1,
                state: "recording".to_string(),
            })
            .await;
    }

    async fn stop_and_transcribe(&mut self) {
        if !self.session.is_active() {
            return;
        }
        self.session.stop();
        let buffer = match self.capture.stop() {
            Ok(b) => b,
            Err(e) => {
                self.fail("audio", e.to_string()).await;
                return;
            }
        };
        if buffer.is_empty() {
            self.fail("audio", "recording was empty (microphone silent?)".into())
                .await;
            return;
        }
        self.session.begin_transcription();
        self.set_ui(UiState::Transcribing);
        let wav = match buffer.to_wav_bytes() {
            Ok(w) => w,
            Err(e) => {
                self.fail("audio", e.to_string()).await;
                return;
            }
        };
        let lang = self.settings.lang.as_deref();
        match self.provider.transcribe(&wav, lang).await {
            Ok(raw) => {
                if !self.session.transcribed(&raw) {
                    self.fail("transcribe", "session ended during transcription".into())
                        .await;
                    return;
                }
                let text = match self.session.state() {
                    gptype_core::SessionState::Inserting { text } => text.clone(),
                    _ => raw,
                };
                self.insert(&text).await;
            }
            Err(e) => {
                self.fail("transcribe", e.to_string()).await;
            }
        }
    }

    async fn insert(&mut self, text: &str) {
        self.insert_counter += 1;
        let request_id = format!("ins-{}", self.insert_counter);
        let (tx, rx) = oneshot::channel::<bool>();
        {
            let mut slot = self.pending_insert.lock().unwrap();
            *slot = Some(tx);
        }
        let _ = self
            .bridge_cmds
            .send(ServerMsg::TranscriptFinal {
                v: 1,
                text: text.to_string(),
            })
            .await;
        let _ = self
            .bridge_cmds
            .send(ServerMsg::InsertRequest {
                v: 1,
                request_id: request_id.clone(),
                text: text.to_string(),
            })
            .await;
        let ext_ok = matches!(
            tokio::time::timeout(std::time::Duration::from_millis(800), rx).await,
            Ok(Ok(true))
        );
        if ext_ok {
            self.session.inserted(gptype_core::InjectOutcome::Extension);
            self.finish_insert().await;
            return;
        }

        let Some(inject_target) = gptype_inject::capture_target() else {
            let _ = gptype_inject::set_clipboard_only(text);
            self.session
                .inserted(gptype_core::InjectOutcome::ClipboardOnly);
            self.finish_insert().await;
            return;
        };
        // Focus guard: if the foreground changed since capture, never type
        // into the wrong window — clipboard only.
        if self.session.needs_focus_guard()
            && gptype_inject::check_foreground(&inject_target).is_err()
        {
            let _ = gptype_inject::set_clipboard_only(text);
            self.session
                .inserted(gptype_core::InjectOutcome::ClipboardOnly);
            self.finish_insert().await;
            return;
        }
        let outcome = match self.settings.inject {
            InjectMode::ClipboardOnly => {
                let _ = gptype_inject::set_clipboard_only(text);
                gptype_core::InjectOutcome::ClipboardOnly
            }
            // AutoTyping types via SendInput (paste fallback inside inject_auto
            // when synthetic typing is blocked). ClipboardPaste mode goes
            // through the same path today; the dedicated paste backend is
            // used automatically when SendInput fails.
            InjectMode::AutoTyping | InjectMode::ClipboardPaste => {
                match gptype_inject::inject_auto(&inject_target, text) {
                    Ok(gptype_inject::InjectOutcome::Typed) => {
                        gptype_core::InjectOutcome::Typed
                    }
                    Ok(gptype_inject::InjectOutcome::Pasted) => {
                        gptype_core::InjectOutcome::Pasted
                    }
                    Ok(gptype_inject::InjectOutcome::ClipboardOnly) => {
                        gptype_core::InjectOutcome::ClipboardOnly
                    }
                    Err(_) => {
                        let _ = gptype_inject::set_clipboard_only(text);
                        gptype_core::InjectOutcome::ClipboardOnly
                    }
                }
            }
        };
        self.session.inserted(outcome);
        self.finish_insert().await;
    }

    async fn finish_insert(&mut self) {
        let _ = self
            .bridge_cmds
            .send(ServerMsg::SessionState {
                v: 1,
                state: "idle".to_string(),
            })
            .await;
        self.session.reset();
        self.set_ui(UiState::Idle);
    }

    async fn toggle(&mut self) {
        if self.session.is_active() {
            self.stop_and_transcribe().await;
        } else {
            self.start().await;
        }
    }

    async fn handle_external(&mut self, msg: ClientMsg) {
        match msg {
            ClientMsg::Hello { .. } => {
                let _ = self
                    .bridge_cmds
                    .send(ServerMsg::SessionState {
                        v: 1,
                        state: if self.session.is_active() {
                            "recording".to_string()
                        } else {
                            "idle".to_string()
                        },
                    })
                    .await;
            }
            ClientMsg::SessionStart { .. } => self.start().await,
            ClientMsg::SessionStop { .. } => self.stop_and_transcribe().await,
            ClientMsg::EditorFocused { .. } | ClientMsg::InsertResult { .. } => {}
        }
    }
}

async fn run_orchestrator(
    mut cmds: tokio_mpsc::Receiver<Cmd>,
    settings: Settings,
    ui_tx: std_mpsc::Sender<UiState>,
    bridge_cmds: tokio_mpsc::Sender<ServerMsg>,
    pending_insert: PendingInsert,
) {
    let provider = build_provider(&settings);
    let mut orch = Orchestrator {
        session: DictationSession::new(),
        capture: Box::new(CpalCapture::new()),
        provider,
        settings,
        ui_tx,
        bridge_cmds,
        pending_insert,
        insert_counter: 0,
    };
    while let Some(cmd) = cmds.recv().await {
        match cmd {
            Cmd::Toggle => orch.toggle().await,
            Cmd::Start => orch.start().await,
            Cmd::Stop => orch.stop_and_transcribe().await,
            Cmd::SetProvider(kind) => {
                let mut s = orch.settings.clone();
                s.provider = config_kind(kind);
                orch.provider = build_provider(&s);
                orch.settings = s;
            }
            Cmd::External(msg) => orch.handle_external(msg).await,
            Cmd::Quit => break,
        }
    }
}

fn single_instance() -> Option<windows::Win32::Foundation::HANDLE> {
    use windows::Win32::System::Threading::CreateMutexW;
    let name: Vec<u16> = "Local\\gptype"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let handle = unsafe {
        CreateMutexW(
            None,
            true,
            windows::core::PCWSTR(name.as_ptr()),
        )
    }
    .ok()?;
    let err = unsafe { windows::Win32::Foundation::GetLastError() };
    if err.0 == 183 {
        // ERROR_ALREADY_EXISTS — another copy is running.
        return None;
    }
    Some(handle)
}

fn autostart_set(exe: &std::path::Path) -> bool {
    let target = format!("\"{}\"", exe.display());
    let status = std::process::Command::new("reg.exe")
        .args([
            "add",
            "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run",
            "/v",
            "gptype",
            "/t",
            "REG_SZ",
            "/d",
            &target,
            "/f",
        ])
        .status();
    matches!(status, Ok(s) if s.success())
}

fn autostart_remove() -> bool {
    let status = std::process::Command::new("reg.exe")
        .args([
            "delete",
            "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run",
            "/v",
            "gptype",
            "/f",
        ])
        .status();
    matches!(status, Ok(s) if s.success())
}

fn autostart_enabled() -> bool {
    let out = std::process::Command::new("reg.exe")
        .args([
            "query",
            "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Run",
            "/v",
            "gptype",
        ])
        .output();
    matches!(out, Ok(o) if o.status.success())
}

fn tray_icon_rgba(state: UiState) -> Vec<u8> {
    // Monochrome 3-bar glyph (no color states): brightness/height carry state.
    let (gray, heights): (u8, [u8; 3]) = match state {
        UiState::Idle => (150, [6, 10, 6]),
        UiState::Recording => (245, [10, 18, 12]),
        UiState::Transcribing => (190, [8, 12, 8]),
        UiState::Failed => (100, [5, 7, 5]),
    };
    let mut rgba = vec![0u8; 32 * 32 * 4];
    for (i, &bh) in heights.iter().enumerate() {
        let x0 = 9 + i * 5;
        let y0 = 16 - (bh as usize) / 2;
        for y in y0..y0 + bh as usize {
            for x in x0..x0 + 3 {
                let idx = ((y * 32 + x) * 4) as usize;
                rgba[idx] = gray;
                rgba[idx + 1] = gray;
                rgba[idx + 2] = gray;
                rgba[idx + 3] = 255;
            }
        }
    }
    rgba
}

struct App {
    overlay: Option<Overlay>,
    tray: Option<tray_icon::TrayIcon>,
    _menu: Option<muda::Menu>,
    provider_items: HashMap<String, muda::CheckMenuItem>,
    autostart_item: Option<muda::CheckMenuItem>,
    toggle: Option<ToggleListener>,
    ptt: Option<PttListener>,
    cmds: Option<tokio_mpsc::Sender<Cmd>>,
    ui_rx: Option<std_mpsc::Receiver<UiState>>,
    bridge_token: String,
    settings: Settings,
    config_path: PathBuf,
    ui_state: UiState,
    tick: u64,
    quit: bool,
}

impl App {
    fn send(&self, cmd: Cmd) {
        if let Some(tx) = &self.cmds {
            let _ = tx.try_send(cmd);
        }
    }

    fn overlay_state(&self) -> OverlayState {
        match self.ui_state {
            UiState::Idle => OverlayState::Hidden,
            UiState::Recording => OverlayState::Recording,
            UiState::Transcribing => OverlayState::Transcribing,
            UiState::Failed => OverlayState::Failed,
        }
    }

    fn apply_ui_state(&mut self, state: UiState) {
        self.ui_state = state;
        self.tick = self.tick.wrapping_add(1);
        let ostate = self.overlay_state();
        let tick = self.tick;
        if let Some(overlay) = &mut self.overlay {
            overlay.set_state(ostate, tick);
        }
        if let Some(tray) = &self.tray {
            let label = match state {
                UiState::Idle => "gptype — idle (Ctrl+Alt+D to dictate)",
                UiState::Recording => "gptype — recording…",
                UiState::Transcribing => "gptype — transcribing…",
                UiState::Failed => "gptype — last dictation failed (see log)",
            };
            let _ = tray.set_tooltip(Some(label));
            if let Ok(icon) = tray_icon::Icon::from_rgba(tray_icon_rgba(state), 32, 32) {
                let _ = tray.set_icon(Some(icon));
            }
        }
        // Failed pill clears after ~40 poll ticks (see poll_sources).
    }

    fn poll_sources(&mut self) {
        let mut changed = false;
        let mut pending_states = Vec::new();
        if let Some(rx) = &self.ui_rx {
            while let Ok(state) = rx.try_recv() {
                pending_states.push(state);
            }
        }
        for state in pending_states {
            self.apply_ui_state(state);
            changed = true;
        }
        let toggle_hit = self.toggle.as_ref().map(|t| t.poll()).unwrap_or(false);
        if toggle_hit {
            self.send(Cmd::Toggle);
        }
        let ptt_event = self.ptt.as_ref().and_then(|p| p.try_recv());
        match ptt_event {
            Some(PttEvent::Down) => self.send(Cmd::Start),
            Some(PttEvent::Up) => self.send(Cmd::Stop),
            None => {}
        }
        // Tray menu events.
        while let Ok(event) = muda::MenuEvent::receiver().try_recv() {
            let id = event.id.0.as_str();
            match id {
                "provider:chatgpt-bridge" => self.set_provider(gptype_stt::ProviderKind::ChatGptBridge),
                "provider:openai-file" => self.set_provider(gptype_stt::ProviderKind::OpenaiFile),
                "provider:openai-live" => self.set_provider(gptype_stt::ProviderKind::OpenaiLive),
                "provider:mock" => self.set_provider(gptype_stt::ProviderKind::Mock),
                "autostart" => self.toggle_autostart(),
                "open-config" => self.open_config(),
                "copy-token" => {
                    let _ = gptype_inject::set_clipboard_only(&self.bridge_token);
                }
                "toggle" => self.send(Cmd::Toggle),
                "quit" => {
                    self.quit = true;
                    self.send(Cmd::Quit);
                }
                _ => {}
            }
        }
        // Tray icon clicks toggle dictation (left-click).
        while let Ok(_event) = tray_icon::TrayIconEvent::receiver().try_recv() {
            self.send(Cmd::Toggle);
        }
        if changed || matches!(self.ui_state, UiState::Recording | UiState::Transcribing) {
            self.tick = self.tick.wrapping_add(1);
            let ostate = self.overlay_state();
            let tick = self.tick;
            if let Some(overlay) = &mut self.overlay {
                overlay.set_state(ostate, tick);
            }
        }
        if self.ui_state == UiState::Failed {
            // clear failed pill after ~2s of ticks
            if self.tick % 40 == 0 {
                self.ui_state = UiState::Idle;
                if let Some(overlay) = &mut self.overlay {
                    overlay.set_state(OverlayState::Hidden, self.tick);
                }
            }
        }
    }

    fn set_provider(&mut self, kind: gptype_stt::ProviderKind) {
        self.settings.provider = config_kind(kind);
        for (id, item) in &self.provider_items {
            let selected = id == provider_menu_id(kind);
            item.set_checked(selected);
        }
        let fs = FileSettings::new(self.settings.clone());
        let _ = fs.save(&self.config_path);
        if let Some(disclaimer) = self.provider_items.get("provider:chatgpt-bridge") {
            let _ = disclaimer;
        }
        self.send(Cmd::SetProvider(kind));
    }

    fn toggle_autostart(&mut self) {
        let on = !autostart_enabled();
        let ok = if on {
            match std::env::current_exe() {
                Ok(exe) => autostart_set(&exe),
                Err(_) => false,
            }
        } else {
            autostart_remove()
        };
        self.settings.autostart = on && ok;
        if let Some(item) = &self.autostart_item {
            item.set_checked(self.settings.autostart);
        }
        let fs = FileSettings::new(self.settings.clone());
        let _ = fs.save(&self.config_path);
    }

    fn open_config(&self) {
        if !self.config_path.exists() {
            let fs = FileSettings::new(self.settings.clone());
            let _ = fs.save(&self.config_path);
        }
        let _ = std::process::Command::new("notepad.exe")
            .arg(&self.config_path)
            .spawn();
    }
}

fn provider_menu_id(kind: gptype_stt::ProviderKind) -> &'static str {
    match kind {
        gptype_stt::ProviderKind::ChatGptBridge => "provider:chatgpt-bridge",
        gptype_stt::ProviderKind::OpenaiFile => "provider:openai-file",
        gptype_stt::ProviderKind::OpenaiLive => "provider:openai-live",
        gptype_stt::ProviderKind::Mock => "provider:mock",
    }
}

impl winit::application::ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        if self.overlay.is_none() {
            self.overlay = Overlay::new(event_loop);
        }
        if self.tray.is_none() {
            match build_tray(self) {
                Ok((tray, menu, items, autostart_item)) => {
                    self.tray = Some(tray);
                    self._menu = Some(menu);
                    self.provider_items = items;
                    self.autostart_item = autostart_item;
                }
                Err(e) => {
                    eprintln!("gptype: tray init failed: {e}");
                }
            }
        }
        event_loop.set_control_flow(winit::event_loop::ControlFlow::Poll);
    }

    fn about_to_wait(&mut self, event_loop: &winit::event_loop::ActiveEventLoop) {
        self.poll_sources();
        if self.quit {
            let _ = self.tray.take();
            event_loop.exit();
        }
    }

    fn window_event(
        &mut self,
        _event_loop: &winit::event_loop::ActiveEventLoop,
        _window_id: winit::window::WindowId,
        _event: winit::event::WindowEvent,
    ) {
        // Overlay is display-only; it never takes focus or handles input.
    }
}

fn build_tray(
    app: &App,
) -> Result<
    (
        tray_icon::TrayIcon,
        muda::Menu,
        HashMap<String, muda::CheckMenuItem>,
        Option<muda::CheckMenuItem>,
    ),
    Box<dyn std::error::Error>,
> {
    use muda::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
    let menu = Menu::new();
    let provider_menu = Submenu::new("Transcription provider", true);
    let mut items = HashMap::new();
    let defs: [(gptype_stt::ProviderKind, &str, &str); 4] = [
        (
            gptype_stt::ProviderKind::ChatGptBridge,
            "provider:chatgpt-bridge",
            "ChatGPT bridge (unofficial, spike-gated)",
        ),
        (
            gptype_stt::ProviderKind::OpenaiFile,
            "provider:openai-file",
            "OpenAI file (gpt-transcribe)",
        ),
        (
            gptype_stt::ProviderKind::OpenaiLive,
            "provider:openai-live",
            "OpenAI Realtime (gpt-live-transcribe)",
        ),
        (gptype_stt::ProviderKind::Mock, "provider:mock", "Mock (test)"),
    ];
    for (kind, id, label) in defs {
        let checked = stt_kind(app.settings.provider) == kind;
        let item = CheckMenuItem::with_id(muda::MenuId::new(id), label, true, checked, None);
        provider_menu.append(&item)?;
        items.insert(id.to_string(), item);
    }
    menu.append(&provider_menu)?;

    let disclaimer = MenuItem::new(
        "ChatGPT bridge calls an unofficial endpoint; may break or risk the account",
        false,
        None,
    );
    menu.append(&disclaimer)?;

    let autostart_item = CheckMenuItem::with_id(
        muda::MenuId::new("autostart"),
        "Start with Windows",
        true,
        autostart_enabled(),
        None,
    );
    menu.append(&autostart_item)?;
    menu.append(&PredefinedMenuItem::separator())?;
    let open_config = MenuItem::with_id(muda::MenuId::new("open-config"), "Open config", true, None);
    menu.append(&open_config)?;
    let copy_token =
        MenuItem::with_id(muda::MenuId::new("copy-token"), "Copy bridge token", true, None);
    menu.append(&copy_token)?;
    let toggle_item =
        MenuItem::with_id(muda::MenuId::new("toggle"), "Toggle dictation", true, None);
    menu.append(&toggle_item)?;
    menu.append(&PredefinedMenuItem::separator())?;
    let quit = MenuItem::with_id(muda::MenuId::new("quit"), "Quit gptype", true, None);
    menu.append(&quit)?;

    let icon = tray_icon::Icon::from_rgba(tray_icon_rgba(UiState::Idle), 32, 32)?;
    let tray = tray_icon::TrayIconBuilder::new()
        .with_tooltip("gptype — idle (Ctrl+Alt+D to dictate)")
        .with_icon(icon)
        .with_menu(Box::new(menu.clone()))
        .build()?;
    Ok((tray, menu, items, Some(autostart_item)))
}

fn main() {
    let Some(_mutex) = single_instance() else {
        // Another instance owns the tray/hotkeys; exiting keeps one icon.
        return;
    };

    let config_path = default_config_path();
    let settings = match FileSettings::load(&config_path) {
        Ok(fs) => fs.settings,
        Err(_) => Settings::default(),
    };
    if !config_path.exists() {
        if let Some(parent) = config_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = FileSettings::new(settings.clone()).save(&config_path);
    }
    let config_dir = default_config_dir();
    let _ = std::fs::create_dir_all(&config_dir);
    let bridge_token = load_or_create_token(&config_dir.join("bridge-token"))
        .unwrap_or_else(|_| "unavailable".to_string());

    // Hotkeys.
    let toggle = parse_chord(&settings.hotkey)
        .ok()
        .and_then(|chord| ToggleListener::register(&chord).ok());
    let ptt = if settings.hotkey_mode == HotkeyMode::PushToTalk {
        let key = settings
            .ptt_key
            .clone()
            .unwrap_or_else(|| "M".to_string());
        vk_for_key(&key).and_then(|vk| PttListener::start(vk).ok())
    } else {
        None
    };

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    let (cmds_tx, cmds_rx) = tokio_mpsc::channel::<Cmd>(64);
    let (ui_tx, ui_rx) = std_mpsc::channel::<UiState>();
    let (events_tx, events_rx) = tokio_mpsc::channel::<ClientMsg>(64);
    let (bridge_cmds_tx, bridge_cmds_rx) = tokio_mpsc::channel::<ServerMsg>(64);
    let pending_insert: PendingInsert = Arc::new(StdMutex::new(None));

    // Bridge event pump: InsertResult completes the pending insert waiter;
    // everything else becomes an orchestrator command.
    {
        let pending = pending_insert.clone();
        let cmds_for_ext = cmds_tx.clone();
        runtime.spawn(async move {
            let mut events_rx = events_rx;
            loop {
                tokio::select! {
                    Some(msg) = events_rx.recv() => {
                        match msg {
                            ClientMsg::InsertResult { ok, .. } => {
                                let mut slot = pending.lock().unwrap();
                                if let Some(sender) = slot.take() {
                                    let _ = sender.send(ok);
                                }
                            }
                            other => {
                                let _ = cmds_for_ext.send(Cmd::External(other)).await;
                            }
                        }
                    }
                    _ = cmds_for_ext.closed() => break,
                }
            }
        });
    }

    let settings_for_orch = settings.clone();
    let bridge_token_for_spawn = bridge_token.clone();
    runtime.spawn(async move {
        let _handle = match start_bridge(
            DEFAULT_PORT,
            bridge_token_for_spawn,
            events_tx,
            bridge_cmds_rx,
        )
        .await
        {
            Ok(h) => {
                Some(h)
            }
            Err(e) => {
                eprintln!("gptype: bridge failed to start: {e}");
                None
            }
        };
        run_orchestrator(
            cmds_rx,
            settings_for_orch,
            ui_tx,
            bridge_cmds_tx,
            pending_insert,
        )
        .await;
    });

    let mut app = App {
        overlay: None,
        tray: None,
        _menu: None,
        provider_items: HashMap::new(),
        autostart_item: None,
        toggle,
        ptt,
        cmds: Some(cmds_tx),
        ui_rx: Some(ui_rx),
        bridge_token: bridge_token.clone(),
        settings,
        config_path,
        ui_state: UiState::Idle,
        tick: 0,
        quit: false,
    };

    let event_loop = winit::event_loop::EventLoop::new().expect("event loop");
    let _ = event_loop.run_app(&mut app);
}
