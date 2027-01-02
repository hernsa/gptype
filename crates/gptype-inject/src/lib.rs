//! Text injection (Task 8): Unicode `SendInput` first, guarded
//! clipboard paste second, clipboard-only last.
//!
//! Invariants carried from the design:
//! - Never steal focus: callers re-check [`check_foreground`] before
//!   injecting; a changed foreground means clipboard-only.
//! - Never run elevated: elevated targets are clipboard-only (UIPI
//!   blocks synthetic input from a medium-integrity helper anyway).
//! - Clipboard paste snapshots the previous text and restores it
//!   ~1.2 s later, but only if nobody else touched the clipboard in
//!   between (sequence-number guard).

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InjectionTarget {
    pub hwnd: isize,
    pub pid: u32,
    pub thread_id: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjectOutcome {
    Typed,
    Pasted,
    ClipboardOnly,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no foreground window")]
    NoForeground,
    #[error("foreground changed; refusing to type into the wrong window")]
    ForegroundChanged,
    #[error("send-input failed")]
    SendInput,
    #[error("clipboard unavailable")]
    Clipboard,
}

pub type Result<T> = std::result::Result<T, Error>;

/// Split text into UTF-16 code units for `KEYEVENTF_UNICODE`,
/// surrogate pairs kept intact by `encode_utf16`.
pub fn utf16_units(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

/// Key events for typing `units` as Unicode: for every unit, a key-down
/// immediately followed by its own key-up (`true` = up). Each up carries the
/// SAME code as its down. Sending all downs first and all ups afterwards made
/// repeated letters look like one held key, so "hello" came out "helo".
pub fn unicode_key_events(units: &[u16]) -> Vec<(u16, bool)> {
    units
        .iter()
        .flat_map(|&u| [(u, false), (u, true)])
        .collect()
}

#[cfg(windows)]
mod win {
    use super::*;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HGLOBAL, HWND};
    use windows::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ACCESS_MASK, TOKEN_ELEVATION,
    };
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
        OpenClipboard, SetClipboardData,
    };
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Threading::{
        OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
        KEYEVENTF_UNICODE, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

    const CF_UNICODETEXT: u32 = 13;

    pub fn capture_target() -> Option<InjectionTarget> {
        unsafe {
            let hwnd: HWND = GetForegroundWindow();
            if hwnd.0.is_null() {
                return None;
            }
            let mut pid: u32 = 0;
            let tid = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            Some(InjectionTarget {
                hwnd: hwnd.0 as isize,
                pid,
                thread_id: tid,
            })
        }
    }

    pub fn foreground_hwnd() -> Option<isize> {
        unsafe {
            let h = GetForegroundWindow();
            if h.0.is_null() {
                None
            } else {
                Some(h.0 as isize)
            }
        }
    }

    pub fn check_foreground(target: &InjectionTarget) -> Result<()> {
        match foreground_hwnd() {
            Some(h) if h == target.hwnd => Ok(()),
            _ => Err(Error::ForegroundChanged),
        }
    }

    pub fn is_elevated(pid: u32) -> bool {
        unsafe {
            let Ok(proc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return false;
            };
            let mut token = HANDLE::default();
            let ok = OpenProcessToken(proc, TOKEN_ACCESS_MASK(0x0008), &mut token).is_ok();
            let _ = CloseHandle(proc);
            if !ok {
                return false;
            }
            let mut elev = TOKEN_ELEVATION::default();
            let size = std::mem::size_of::<TOKEN_ELEVATION>() as u32;
            let r = GetTokenInformation(
                token,
                TokenElevation,
                Some(&mut elev as *mut _ as *mut core::ffi::c_void),
                size,
                std::ptr::null_mut(),
            );
            let _ = CloseHandle(token);
            r.is_ok() && elev.TokenIsElevated != 0
        }
    }

    pub fn is_browser(pid: u32) -> bool {
        use windows::Win32::System::Threading::{QueryFullProcessImageNameW, PROCESS_NAME_WIN32};
        unsafe {
            let Ok(proc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                return false;
            };
            let mut buf = [0u16; 520];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(
                proc,
                PROCESS_NAME_WIN32,
                windows::core::PWSTR(buf.as_mut_ptr()),
                &mut len,
            )
            .is_ok();
            let _ = CloseHandle(proc);
            let path = String::from_utf16_lossy(&buf[..len as usize]).to_ascii_lowercase();
            ok && [
                "chrome.exe",
                "msedge.exe",
                "brave.exe",
                "vivaldi.exe",
                "opera.exe",
            ]
            .iter()
            .any(|b| path.ends_with(&format!("\\{b}")))
        }
    }

    fn kb_input(vk: u16, scan: u16, flags: u32) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(vk),
                    wScan: scan,
                    dwFlags: windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    /// Release Ctrl/Alt/Shift/Win if physically held, so a paste's
    /// Ctrl+V isn't corrupted by a still-held modifier (e.g. the
    /// Ctrl+Alt+D hotkey chord itself).
    pub fn release_held_modifiers() {
        unsafe {
            for vk in [VK_CONTROL.0, VK_MENU.0, VK_SHIFT.0, VK_LWIN.0, VK_RWIN.0] {
                if GetAsyncKeyState(vk as i32) as u16 & 0x8000 != 0 {
                    let input = kb_input(vk, 0, KEYEVENTF_KEYUP.0);
                    let _ = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
                }
            }
        }
    }

    pub fn send_unicode(text: &str) -> Result<()> {
        let units = utf16_units(text);
        // 64 units per call = 128 input events, well under SendInput limits.
        for chunk in units.chunks(64) {
            let inputs: Vec<INPUT> = unicode_key_events(chunk)
                .into_iter()
                .map(|(scan, up)| {
                    let flags = KEYEVENTF_UNICODE.0 | if up { KEYEVENTF_KEYUP.0 } else { 0 };
                    kb_input(0, scan, flags)
                })
                .collect();
            let sent = unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
            if sent as usize != inputs.len() {
                return Err(Error::SendInput);
            }
        }
        Ok(())
    }

    fn send_paste_chord() {
        unsafe {
            let inputs = [
                kb_input(VK_CONTROL.0, 0, 0),
                kb_input(0x56, 0, 0), // 'V'
                kb_input(0x56, 0, KEYEVENTF_KEYUP.0),
                kb_input(VK_CONTROL.0, 0, KEYEVENTF_KEYUP.0),
            ];
            let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
    }

    fn read_clipboard_text() -> Option<String> {
        unsafe {
            if OpenClipboard(Some(HWND::default())).is_err() {
                // Some(HWND) from a background thread: ownerless open.
                return None;
            }
            let result = (|| {
                let data = HGLOBAL(GetClipboardData(CF_UNICODETEXT).ok()?.0);
                let ptr = GlobalLock(data);
                if ptr.is_null() {
                    return None;
                }
                let mut units: Vec<u16> = Vec::new();
                let mut i = 0usize;
                loop {
                    let u = *(ptr.add(i) as *const u16);
                    if u == 0 {
                        break;
                    }
                    units.push(u);
                    i += 1;
                }
                let _ = GlobalUnlock(data);
                Some(String::from_utf16_lossy(&units))
            })();
            let _ = CloseClipboard();
            result
        }
    }

    fn write_clipboard_text(text: &str) -> Result<()> {
        unsafe {
            if OpenClipboard(Some(HWND::default())).is_err() {
                return Err(Error::Clipboard);
            }
            let r = (|| {
                if EmptyClipboard().is_err() {
                    return Err(Error::Clipboard);
                }
                let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                let bytes = wide.len() * 2;
                let handle = GlobalAlloc(GMEM_MOVEABLE, bytes).map_err(|_| Error::Clipboard)?;
                let ptr = GlobalLock(handle);
                if ptr.is_null() {
                    return Err(Error::Clipboard);
                }
                std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, ptr as *mut u8, bytes);
                let _ = GlobalUnlock(handle);
                SetClipboardData(CF_UNICODETEXT, Some(HANDLE(handle.0)))
                    .map_err(|_| Error::Clipboard)?;
                Ok(())
            })();
            let _ = CloseClipboard();
            r
        }
    }

    pub fn set_clipboard_only(text: &str) -> Result<()> {
        write_clipboard_text(text)
    }

    /// Paste via clipboard, then restore the previous clipboard text
    /// after a short delay — only if the sequence number proves
    /// nobody else replaced it meanwhile.
    pub fn paste_with_restore(text: &str) -> Result<()> {
        let snapshot = read_clipboard_text();
        write_clipboard_text(text)?;
        let seq_after = unsafe { GetClipboardSequenceNumber() };
        release_held_modifiers();
        send_paste_chord();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(1200));
            let now = unsafe { GetClipboardSequenceNumber() };
            if now == seq_after {
                match &snapshot {
                    Some(old) => {
                        let _ = write_clipboard_text(old);
                    }
                    None => unsafe {
                        if OpenClipboard(Some(HWND::default())).is_ok() {
                            let _ = EmptyClipboard();
                            let _ = CloseClipboard();
                        }
                    },
                }
            }
        });
        Ok(())
    }
}

#[cfg(windows)]
pub use win::{capture_target, check_foreground, is_browser, is_elevated, set_clipboard_only};

/// Full pipeline. `target` was captured at hotkey time; foreground is
/// re-checked here so we never type into whatever happens to be
/// focused when the transcript lands.
#[cfg(windows)]
pub fn inject_auto(target: &InjectionTarget, text: &str) -> Result<InjectOutcome> {
    check_foreground(target)?;
    if is_elevated(target.pid) {
        set_clipboard_only(text)?;
        return Ok(InjectOutcome::ClipboardOnly);
    }
    win::release_held_modifiers();
    // Settle delay: first keystrokes can be eaten while the target
    // window is still activating (seen live: "hello" truncated).
    std::thread::sleep(std::time::Duration::from_millis(60));
    if win::send_unicode(text).is_ok() {
        return Ok(InjectOutcome::Typed);
    }
    win::paste_with_restore(text)?;
    Ok(InjectOutcome::Pasted)
}

#[cfg(not(windows))]
pub fn inject_auto(_t: &InjectionTarget, _text: &str) -> Result<InjectOutcome> {
    Ok(InjectOutcome::ClipboardOnly)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_letters_each_get_their_own_down_and_up() {
        let ev = unicode_key_events(&utf16_units("ll"));
        let l = b'l' as u16;
        assert_eq!(ev, vec![(l, false), (l, true), (l, false), (l, true)]);
    }

    #[test]
    fn every_up_follows_its_own_down() {
        let units = utf16_units("hello pill 😀");
        let ev = unicode_key_events(&units);
        assert_eq!(ev.len(), units.len() * 2);
        for pair in ev.chunks(2) {
            assert!(!pair[0].1 && pair[1].1);
            assert_eq!(pair[0].0, pair[1].0);
        }
    }

    #[test]
    fn utf16_ascii_and_emoji() {
        assert_eq!(utf16_units("ab"), vec![b'a' as u16, b'b' as u16]);
        // 😀 U+1F600 → surrogate pair D83D DE00
        assert_eq!(utf16_units("😀"), vec![0xD83D, 0xDE00]);
    }
}
