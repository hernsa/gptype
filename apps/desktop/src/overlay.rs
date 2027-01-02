//! Click-through, never-focused dictation pill at the bottom of the active
//! monitor, drawn with per-pixel alpha.
use std::sync::Arc;
use windows::Win32::Foundation::{COLORREF, HWND, POINT, SIZE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;
use winit::window::{Window, WindowAttributes};

use crate::paint::{render, View};

pub struct Overlay {
    window: Arc<Window>,
    font: Option<fontdue::Font>,
    visible: bool,
    origin: (i32, i32),
    scale: f32,
}

impl Overlay {
    pub fn new(event_loop: &winit::event_loop::ActiveEventLoop) -> Option<Self> {
        let attrs = WindowAttributes::default()
            .with_title("gptype")
            .with_decorations(false)
            .with_visible(false);
        let window = Arc::new(event_loop.create_window(attrs).ok()?);
        let font = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf")
            .ok()
            .and_then(|b| fontdue::Font::from_bytes(b, Default::default()).ok());
        let me = Self {
            window,
            font,
            visible: false,
            origin: (0, 0),
            scale: 1.0,
        };
        let h = me.hwnd()?;
        unsafe {
            let add = WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT;
            let cur = GetWindowLongPtrW(h, GWL_EXSTYLE);
            SetWindowLongPtrW(h, GWL_EXSTYLE, cur | add.0 as isize);
        }
        Some(me)
    }

    fn hwnd(&self) -> Option<HWND> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        match self.window.window_handle().ok()?.as_raw() {
            RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut core::ffi::c_void)),
            _ => None,
        }
    }

    /// Bottom-center of the work area on the active window's monitor.
    fn place(&mut self) {
        unsafe {
            let mon = MonitorFromWindow(GetForegroundWindow(), MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            let _ = GetMonitorInfoW(mon, &mut info);
            let (mut dx, mut dy) = (96u32, 96u32);
            let _ = GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            self.scale = dx as f32 / 96.0;
            let r = info.rcWork;
            let w = (crate::paint::W * self.scale) as i32;
            let h = ((crate::paint::H + 24.0) * self.scale) as i32;
            self.origin = (r.left + (r.right - r.left - w) / 2, r.bottom - h);
        }
    }

    pub fn hide(&mut self) {
        if let Some(h) = self.hwnd() {
            unsafe {
                let _ = ShowWindow(h, SW_HIDE);
            }
        }
        self.visible = false;
    }

    pub fn show(&mut self, view: View) {
        if !self.visible {
            self.place();
        }
        let Some(h) = self.hwnd() else { return };
        let Some(pix) = render(view, self.font.as_ref(), self.scale) else {
            return;
        };
        let (w, ht) = (pix.width() as i32, pix.height() as i32);
        unsafe {
            let screen = GetDC(None);
            let dc = CreateCompatibleDC(Some(screen));
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -ht,
                    biPlanes: 1,
                    biBitCount: 32,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            if let Ok(bmp) = CreateDIBSection(Some(dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                let dst = std::slice::from_raw_parts_mut(bits as *mut u8, pix.data().len());
                // tiny-skia is premultiplied RGBA; Windows wants BGRA.
                for (i, s) in pix.data().chunks(4).enumerate() {
                    dst[i * 4..i * 4 + 4].copy_from_slice(&[s[2], s[1], s[0], s[3]]);
                }
                let old = SelectObject(dc, bmp.into());
                let pos = POINT {
                    x: self.origin.0,
                    y: self.origin.1,
                };
                let size = SIZE { cx: w, cy: ht };
                let src = POINT::default();
                let blend = BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                };
                let _ = UpdateLayeredWindow(
                    h,
                    Some(screen),
                    Some(&pos as *const POINT),
                    Some(&size as *const SIZE),
                    Some(dc),
                    Some(&src as *const POINT),
                    COLORREF(0),
                    Some(&blend as *const BLENDFUNCTION),
                    ULW_ALPHA,
                );
                SelectObject(dc, old);
                let _ = DeleteObject(bmp.into());
            }
            let _ = DeleteDC(dc);
            ReleaseDC(None, screen);
            if !self.visible {
                let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
                let _ = SetWindowPos(
                    h,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
                self.visible = true;
            }
        }
    }
}
