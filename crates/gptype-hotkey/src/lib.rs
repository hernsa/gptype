//! Global toggle hotkey + push-to-talk hook (Task 7).
//!
//! - [`parse_chord`] is pure and UI-free: `"Ctrl+Alt+D"` → modifiers +
//!   key code, so the desktop/tests never touch Win32 to validate config.
//! - Toggle mode uses `global-hotkey` (`RegisterHotKey` underneath).
//! - Push-to-talk needs key-release, which `RegisterHotKey` cannot see,
//!   so [`PttListener`] runs a tiny `WH_KEYBOARD_LL` hook thread that
//!   only posts `Down`/`Up` events to a channel (callback stays fast;
//!   the OS drops slow LL hooks).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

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

/// Push-to-talk: LL keyboard hook thread posting Down/Up for one VK.
/// Auto-repeat downs are filtered by the desktop's state machine
/// (start is rejected while active); ups always post.
#[cfg(windows)]
pub struct PttListener {
    stop: Arc<AtomicBool>,
    rx: std::sync::mpsc::Receiver<PttEvent>,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(windows)]
impl PttListener {
    pub fn start(vk: u16) -> Result<Self, String> {
        use std::sync::mpsc;
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let handle = std::thread::spawn(move || {
            ptt_thread(vk, tx, stop2);
        });
        Ok(Self {
            stop,
            rx,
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
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(windows)]
fn ptt_thread(vk: u16, tx: std::sync::mpsc::Sender<PttEvent>, stop: Arc<AtomicBool>) {
    use windows::core::PCSTR;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetMessageW, SetWindowsHookExW, TranslateMessage,
        UnhookWindowsHookEx, KBDLLHOOKSTRUCT, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN,
        WM_SYSKEYUP,
    };

    // Global (not thread-local) because the hook proc signature is a fn ptr.
    #[allow(non_snake_case)]
    unsafe extern "system" fn hook_proc(
        code: i32,
        wparam: windows::Win32::Foundation::WPARAM,
        lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        unsafe {
            if code >= 0 {
                let info = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
                if info.vkCode as u16 == PTT_VK.with(|v| v.get()) {
                    let _ = PTT_TX.with(|t| {
                        t.borrow().as_ref().map(|s| {
                            let down = wparam.0 == WM_KEYDOWN as usize
                                || wparam.0 == WM_SYSKEYDOWN as usize;
                            let up =
                                wparam.0 == WM_KEYUP as usize || wparam.0 == WM_SYSKEYUP as usize;
                            if down {
                                let _ = s.send(PttEvent::Down);
                            }
                            if up {
                                let _ = s.send(PttEvent::Up);
                            }
                        })
                    });
                }
            }
            CallNextHookEx(None, code, wparam, lparam)
        }
    }

    thread_local! {
        static PTT_VK: std::cell::Cell<u16> = const { std::cell::Cell::new(0) };
        static PTT_TX: std::cell::RefCell<Option<std::sync::mpsc::Sender<PttEvent>>> =
            const { std::cell::RefCell::new(None) };
    }
    PTT_VK.with(|v| v.set(vk));
    PTT_TX.with(|t| *t.borrow_mut() = Some(tx));

    unsafe {
        let hmod: HMODULE = GetModuleHandleW(None).unwrap_or_default();
        let hook = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), Some(hmod.into()), 0) {
            Ok(h) => h,
            Err(_) => return,
        };
        let mut msg = windows::Win32::UI::WindowsAndMessaging::MSG::default();
        while !stop.load(Ordering::SeqCst) {
            // Peek-style pump with a short timeout via PeekMessage would
            // burn CPU; GetMessage blocks and Drop joins after the user
            // presses the PTT key once more — acceptable for a hook
            // thread, and documented on PttListener::drop callers.
            let r = GetMessageW(&mut msg, None, 0, 0);
            if r.0 <= 0 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if stop.load(Ordering::SeqCst) {
                break;
            }
        }
        let _ = UnhookWindowsHookEx(hook);
        let _ = PCSTR::null();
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
    fn vk_mapping() {
        assert_eq!(vk_for_key("A"), Some(0x41));
        assert_eq!(vk_for_key("F9"), Some(0x78));
        assert_eq!(vk_for_key("CapsLock"), Some(0x14));
        assert_eq!(vk_for_key("Bogus"), None);
    }
}
