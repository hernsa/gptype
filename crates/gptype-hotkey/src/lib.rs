//! Global toggle hotkey + push-to-talk hook (Task 7).
//!
//! - [`parse_chord`] is pure and UI-free: `"Ctrl+Alt+D"` → modifiers +
//!   key code, so the desktop/tests never touch Win32 to validate config.
//! - Toggle mode uses `global-hotkey` (`RegisterHotKey` underneath).
//! - Push-to-talk needs key-release, which `RegisterHotKey` cannot see,
//!   so [`PttListener`] runs a tiny `WH_KEYBOARD_LL` hook thread that
//!   only posts `Down`/`Up` events to a channel (callback stays fast;
//!   the OS drops slow LL hooks).

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chord {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub meta: bool,
    /// Uppercase letter/digit, or `F1`..`F12`.
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParseError {
    Empty,
    DuplicateModifier(String),
    UnknownToken(String),
    MissingKey,
    MultipleKeys(String),
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "empty chord"),
            Self::DuplicateModifier(m) => write!(f, "duplicate modifier: {m}"),
            Self::UnknownToken(t) => write!(f, "unknown token: {t}"),
            Self::MissingKey => write!(f, "chord has no key"),
            Self::MultipleKeys(k) => write!(f, "multiple keys, second: {k}"),
        }
    }
}
impl std::error::Error for ParseError {}

pub fn parse_chord(s: &str) -> Result<Chord, ParseError> {
    let s = s.trim();
    if s.is_empty() {
        return Err(ParseError::Empty);
    }
    let mut c = Chord {
        ctrl: false,
        alt: false,
        shift: false,
        meta: false,
        key: String::new(),
    };
    for raw in s.split('+') {
        let t = raw.trim();
        if t.is_empty() {
            return Err(ParseError::UnknownToken("+".into()));
        }
        match t.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => {
                if c.ctrl {
                    return Err(ParseError::DuplicateModifier(t.into()));
                }
                c.ctrl = true;
            }
            "alt" => {
                if c.alt {
                    return Err(ParseError::DuplicateModifier(t.into()));
                }
                c.alt = true;
            }
            "shift" => {
                if c.shift {
                    return Err(ParseError::DuplicateModifier(t.into()));
                }
                c.shift = true;
            }
            "win" | "meta" | "super" => {
                if c.meta {
                    return Err(ParseError::DuplicateModifier(t.into()));
                }
                c.meta = true;
            }
            _ => {
                let up = t.to_ascii_uppercase();
                let valid = (up.len() == 1
                    && up
                        .chars()
                        .next()
                        .is_some_and(|ch| ch.is_ascii_alphanumeric()))
                    || (up.starts_with('F')
                        && up[1..].parse::<u32>().is_ok_and(|n| (1..=12).contains(&n)));
                if !valid {
                    return Err(ParseError::UnknownToken(t.into()));
                }
                if !c.key.is_empty() {
                    return Err(ParseError::MultipleKeys(t.into()));
                }
                c.key = up;
            }
        }
    }
    if c.key.is_empty() {
        return Err(ParseError::MissingKey);
    }
    Ok(c)
}

/// VK code for a parsed key name (for the PTT hook) or a bare key name
/// like `"F9"` / `"CapsLock"` style single keys.
pub fn vk_for_key(key: &str) -> Option<u16> {
    let up = key.trim().to_ascii_uppercase();
    if up.len() == 1 {
        let b = up.as_bytes()[0];
        if b.is_ascii_alphanumeric() {
            return Some(b as u16);
        }
        return None;
    }
    if let Some(rest) = up.strip_prefix('F') {
        if let Ok(n) = rest.parse::<u16>() {
            if (1..=12).contains(&n) {
                return Some(0x70 + n - 1);
            }
        }
    }
    match up.as_str() {
        "SPACE" => Some(0x20),
        "CAPSLOCK" => Some(0x14),
        "INSERT" => Some(0x2D),
        "HOME" => Some(0x24),
        "END" => Some(0x23),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PttEvent {
    Down,
    Up,
}

#[cfg(windows)]
pub struct ToggleListener {
    manager: global_hotkey::GlobalHotKeyManager,
    hotkey: global_hotkey::hotkey::HotKey,
    id: u32,
}

#[cfg(windows)]
impl ToggleListener {
    pub fn register(chord: &Chord) -> Result<Self, String> {
        use global_hotkey::hotkey::{Code, HotKey, Modifiers};
        let mut mods = Modifiers::empty();
        if chord.ctrl {
            mods |= Modifiers::CONTROL;
        }
        if chord.alt {
            mods |= Modifiers::ALT;
        }
        if chord.shift {
            mods |= Modifiers::SHIFT;
        }
        if chord.meta {
            mods |= Modifiers::META;
        }
        let code = match chord.key.as_str() {
            "F1" => Code::F1,
            "F2" => Code::F2,
            "F3" => Code::F3,
            "F4" => Code::F4,
            "F5" => Code::F5,
            "F6" => Code::F6,
            "F7" => Code::F7,
            "F8" => Code::F8,
            "F9" => Code::F9,
            "F10" => Code::F10,
            "F11" => Code::F11,
            "F12" => Code::F12,
            k if k.len() == 1 && k.as_bytes()[0].is_ascii_digit() => match k.as_bytes()[0] {
                b'0' => Code::Digit0,
                b'1' => Code::Digit1,
                b'2' => Code::Digit2,
                b'3' => Code::Digit3,
                b'4' => Code::Digit4,
                b'5' => Code::Digit5,
                b'6' => Code::Digit6,
                b'7' => Code::Digit7,
                b'8' => Code::Digit8,
                _ => Code::Digit9,
            },
            k if k.len() == 1 => match k.as_bytes()[0] {
                b'A' => Code::KeyA,
                b'B' => Code::KeyB,
                b'C' => Code::KeyC,
                b'D' => Code::KeyD,
                b'E' => Code::KeyE,
                b'F' => Code::KeyF,
                b'G' => Code::KeyG,
                b'H' => Code::KeyH,
                b'I' => Code::KeyI,
                b'J' => Code::KeyJ,
                b'K' => Code::KeyK,
                b'L' => Code::KeyL,
                b'M' => Code::KeyM,
                b'N' => Code::KeyN,
                b'O' => Code::KeyO,
                b'P' => Code::KeyP,
                b'Q' => Code::KeyQ,
                b'R' => Code::KeyR,
                b'S' => Code::KeyS,
                b'T' => Code::KeyT,
                b'U' => Code::KeyU,
                b'V' => Code::KeyV,
                b'W' => Code::KeyW,
                b'X' => Code::KeyX,
                b'Y' => Code::KeyY,
                _ => Code::KeyZ,
            },
            _ => return Err(format!("unsupported key: {}", chord.key)),
        };
        let hotkey = HotKey::new(Some(mods), code);
        let manager = global_hotkey::GlobalHotKeyManager::new().map_err(|e| e.to_string())?;
        manager
            .register(hotkey)
            .map_err(|e| format!("register hotkey (already taken?): {e}"))?;
        let id = hotkey.id();
        Ok(Self {
            manager,
            hotkey,
            id,
        })
    }

    /// Drain pending toggle presses. Call from the main loop.
    pub fn poll(&self) -> bool {
        use global_hotkey::GlobalHotKeyEvent;
        let mut pressed = false;
        while let Ok(ev) = GlobalHotKeyEvent::receiver().try_recv() {
            if ev.id == self.id && ev.state == global_hotkey::HotKeyState::Pressed {
                pressed = true;
            }
        }
        pressed
    }
}

#[cfg(windows)]
impl Drop for ToggleListener {
    fn drop(&mut self) {
        let _ = self.manager.unregister(self.hotkey);
    }
}

/// A push-to-talk trigger: one key plus the exact set of modifiers that
/// must be held with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PttChord {
    pub vk: u16,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

fn is_fkey(key: &str) -> bool {
    key.strip_prefix('F')
        .is_some_and(|n| n.parse::<u16>().is_ok())
}

/// Resolve the two config fields into one trigger. `ptt_key` (a bare key)
/// wins when set; otherwise `ptt_chord` is used. A trigger that would eat
/// ordinary typing (a bare letter, digit or Space, or Shift+letter) is
/// rejected, because the hook swallows the key while it is held.
pub fn ptt_chord(ptt_key: Option<&str>, chord: &str) -> Result<PttChord, String> {
    if let Some(k) = ptt_key.map(str::trim).filter(|k| !k.is_empty()) {
        let up = k.to_ascii_uppercase();
        let typing =
            up == "SPACE" || (up.len() == 1 && up.chars().all(|c| c.is_ascii_alphanumeric()));
        if typing {
            return Err(format!(
                "ptt_key \"{k}\" is a typing key; use F8, CapsLock or Insert, or set ptt_chord"
            ));
        }
        let vk = vk_for_key(k).ok_or_else(|| format!("unknown ptt_key \"{k}\""))?;
        return Ok(PttChord {
            vk,
            ctrl: false,
            alt: false,
            shift: false,
            win: false,
        });
    }
    let c = parse_chord(chord).map_err(|e| format!("ptt_chord \"{chord}\": {e}"))?;
    if !(c.ctrl || c.alt || c.meta || is_fkey(&c.key)) {
        return Err(format!(
            "ptt_chord \"{chord}\" needs Ctrl, Alt or Win (or an F-key); it would swallow normal typing"
        ));
    }
    let vk = vk_for_key(&c.key).ok_or_else(|| format!("unknown key in ptt_chord \"{chord}\""))?;
    Ok(PttChord {
        vk,
        ctrl: c.ctrl,
        alt: c.alt,
        shift: c.shift,
        win: c.meta,
    })
}

#[cfg(windows)]
/// Push-to-talk: LL keyboard hook thread posting Down/Up for one chord.
/// The trigger key is swallowed while held (so it never types or
/// auto-repeats into the focused app). Dropping the listener posts
/// `WM_QUIT` to the hook thread, so shutdown never waits for a key press.
pub struct PttListener {
    rx: std::sync::mpsc::Receiver<PttEvent>,
    thread_id: u32,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(windows)]
impl PttListener {
    pub fn start(chord: PttChord) -> Result<Self, String> {
        use std::sync::mpsc;
        let (tx, rx) = mpsc::channel();
        let (tid_tx, tid_rx) = mpsc::channel::<Result<u32, String>>();
        let handle = std::thread::spawn(move || ptt_thread(chord, tx, tid_tx));
        let thread_id = tid_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .map_err(|_| "keyboard hook thread did not start".to_string())??;
        Ok(Self {
            rx,
            thread_id,
            handle: Some(handle),
        })
    }

    pub fn try_recv(&self) -> Option<PttEvent> {
        self.rx.try_recv().ok()
    }
}

#[cfg(windows)]
impl Drop for PttListener {
    fn drop(&mut self) {
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(windows)]
fn ptt_thread(
    chord: PttChord,
    tx: std::sync::mpsc::Sender<PttEvent>,
    ready: std::sync::mpsc::Sender<Result<u32, String>>,
) {
    use std::cell::{Cell, RefCell};
    use windows::Win32::Foundation::{HMODULE, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VIRTUAL_KEY, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetMessageW, PeekMessageW, SetWindowsHookExW,
        TranslateMessage, UnhookWindowsHookEx, KBDLLHOOKSTRUCT, MSG, PM_NOREMOVE, WH_KEYBOARD_LL,
        WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_USER,
    };

    thread_local! {
        static CFG: Cell<Option<PttChord>> = const { Cell::new(None) };
        static ACTIVE: Cell<bool> = const { Cell::new(false) };
        static TX: RefCell<Option<std::sync::mpsc::Sender<PttEvent>>> = const { RefCell::new(None) };
    }

    fn held(vk: VIRTUAL_KEY) -> bool {
        (unsafe { GetAsyncKeyState(vk.0 as i32) } as u16) & 0x8000 != 0
    }

    fn mods_match(c: &PttChord) -> bool {
        c.ctrl == held(VK_CONTROL)
            && c.alt == held(VK_MENU)
            && c.shift == held(VK_SHIFT)
            && c.win == (held(VK_LWIN) || held(VK_RWIN))
    }

    fn post(ev: PttEvent) {
        TX.with(|t| {
            if let Some(s) = t.borrow().as_ref() {
                let _ = s.send(ev);
            }
        });
    }

    unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code >= 0 {
            let info = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
            let injected = info.flags.0 & 0x10 != 0; // LLKHF_INJECTED: our own SendInput
            if let (false, Some(cfg)) = (injected, CFG.with(|c| c.get())) {
                if info.vkCode as u16 == cfg.vk {
                    let m = wparam.0 as u32;
                    let down = m == WM_KEYDOWN || m == WM_SYSKEYDOWN;
                    let up = m == WM_KEYUP || m == WM_SYSKEYUP;
                    let active = ACTIVE.with(|a| a.get());
                    if down {
                        if active {
                            return LRESULT(1); // auto-repeat while held
                        }
                        if mods_match(&cfg) {
                            ACTIVE.with(|a| a.set(true));
                            post(PttEvent::Down);
                            return LRESULT(1);
                        }
                    } else if up && active {
                        ACTIVE.with(|a| a.set(false));
                        post(PttEvent::Up);
                        return LRESULT(1);
                    }
                }
            }
        }
        unsafe { CallNextHookEx(None, code, wparam, lparam) }
    }

    CFG.with(|c| c.set(Some(chord)));
    TX.with(|t| *t.borrow_mut() = Some(tx));

    unsafe {
        let hmod: HMODULE = GetModuleHandleW(None).unwrap_or_default();
        let hook = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), Some(hmod.into()), 0) {
            Ok(h) => h,
            Err(e) => {
                let _ = ready.send(Err(format!("could not install keyboard hook: {e}")));
                return;
            }
        };
        // Force creation of this thread's message queue so PostThreadMessage
        // (WM_QUIT from Drop) cannot be lost, then report our thread id.
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, WM_USER, WM_USER, PM_NOREMOVE);
        let _ = ready.send(Ok(GetCurrentThreadId()));
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = UnhookWindowsHookEx(hook);
    }
}

#[cfg(not(windows))]
pub struct ToggleListener;
#[cfg(not(windows))]
pub struct PttListener;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_chord() {
        let c = parse_chord("Ctrl+Alt+D").unwrap();
        assert!(c.ctrl && c.alt && !c.shift && c.key == "D");
    }

    #[test]
    fn parses_f_key_and_shift() {
        let c = parse_chord("shift+f9").unwrap();
        assert!(c.shift && c.key == "F9");
    }

    #[test]
    fn rejects_empty_and_duplicates() {
        assert_eq!(parse_chord(" "), Err(ParseError::Empty));
        assert!(matches!(
            parse_chord("Ctrl+Ctrl+A"),
            Err(ParseError::DuplicateModifier(_))
        ));
    }

    #[test]
    fn rejects_unknown_and_missing_key() {
        assert!(matches!(
            parse_chord("Ctrl+Bogus"),
            Err(ParseError::UnknownToken(_))
        ));
        assert_eq!(parse_chord("Ctrl+Alt"), Err(ParseError::MissingKey));
        assert!(matches!(
            parse_chord("Ctrl+A+B"),
            Err(ParseError::MultipleKeys(_))
        ));
    }

    #[test]
    fn ptt_defaults_to_chord_not_bare_letter() {
        let c = ptt_chord(None, "Ctrl+Alt+M").unwrap();
        assert!(c.ctrl && c.alt && !c.shift && !c.win && c.vk == 0x4D);
    }

    #[test]
    fn ptt_key_wins_and_bare_typing_keys_are_rejected() {
        let c = ptt_chord(Some("F8"), "Ctrl+Alt+M").unwrap();
        assert_eq!(c.vk, 0x77);
        assert!(!c.ctrl && !c.alt);
        assert_eq!(ptt_chord(Some("CapsLock"), "x").unwrap().vk, 0x14);
        assert!(ptt_chord(Some("M"), "Ctrl+Alt+M").is_err());
        assert!(ptt_chord(Some("Space"), "Ctrl+Alt+M").is_err());
        assert!(ptt_chord(None, "M").is_err());
        assert!(ptt_chord(None, "Shift+M").is_err());
        assert!(ptt_chord(None, "F9").is_ok());
        assert!(ptt_chord(None, "Bogus").is_err());
    }

    #[test]
    fn vk_mapping() {
        assert_eq!(vk_for_key("A"), Some(0x41));
        assert_eq!(vk_for_key("F9"), Some(0x78));
        assert_eq!(vk_for_key("CapsLock"), Some(0x14));
        assert_eq!(vk_for_key("Bogus"), None);
    }
}
