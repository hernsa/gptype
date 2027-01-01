//! Floating dictation pill. Created with WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW
//! and shown with SW_SHOWNOACTIVATE so it never takes focus or appears in the
//! taskbar/Alt-Tab. Pure winit + softbuffer + windows crate calls.

use std::num::NonZeroU32;

use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::window::{Window, WindowAttributes};

pub const WIDTH: u32 = 176;
pub const HEIGHT: u32 = 44;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OverlayState {
    Hidden,
    Recording,
    Transcribing,
    Failed,
}

pub struct Overlay {
    window: std::sync::Arc<Window>,
    surface: softbuffer::Surface<std::sync::Arc<Window>, std::sync::Arc<Window>>,
    state: OverlayState,
    visible: bool,
}

fn hwnd_of(window: &Window) -> isize {
    use raw_window_handle::HasWindowHandle;
    match window.window_handle() {
        Ok(handle) => {
            if let raw_window_handle::RawWindowHandle::Win32(h) = handle.as_raw() {
                h.hwnd.get() as isize
            } else {
                0
            }
        }
        Err(_) => 0,
    }
}

fn noactivate_styles(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE,
        HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, WS_EX_NOACTIVATE,
        WS_EX_TOOLWINDOW,
    };
    let h = HWND(hwnd as *mut core::ffi::c_void);
    unsafe {
        let cur = GetWindowLongPtrW(h, GWL_EXSTYLE);
        let _ = SetWindowLongPtrW(
            h,
            GWL_EXSTYLE,
            cur | WS_EX_NOACTIVATE.0 as isize | WS_EX_TOOLWINDOW.0 as isize,
        );
        let _ = SetWindowPos(
            h,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

fn show_noactivate(hwnd: isize) {
    show(hwnd, true);
}

fn hide_window(hwnd: isize) {
    show(hwnd, false);
}

fn show(hwnd: isize, on: bool) {
    if hwnd == 0 {
        return;
    }
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_HIDE, SW_SHOWNOACTIVATE};
    let h = HWND(hwnd as *mut core::ffi::c_void);
    unsafe {
        let _ = ShowWindow(h, if on { SW_SHOWNOACTIVATE } else { SW_HIDE });
    }
}

impl Overlay {
    pub fn new(event_loop: &winit::event_loop::ActiveEventLoop) -> Option<Self> {
        let attrs = WindowAttributes::default()
            .with_title("gptype")
            .with_inner_size(PhysicalSize::new(WIDTH, HEIGHT))
            .with_position(PhysicalPosition::new(80, 80))
            .with_visible(false)
            .with_decorations(false)
            .with_resizable(false)
            .with_transparent(true);
        let window = event_loop.create_window(attrs).ok()?;
        let window = std::sync::Arc::new(window);
        noactivate_styles(hwnd_of(&window));
        let context = softbuffer::Context::new(window.clone()).ok()?;
        let mut surface = softbuffer::Surface::new(&context, window.clone()).ok()?;
        let _ = surface.resize(
            NonZeroU32::new(WIDTH).unwrap(),
            NonZeroU32::new(HEIGHT).unwrap(),
        );
        Some(Self {
            window,
            surface,
            state: OverlayState::Hidden,
            visible: false,
        })
    }

    pub fn set_state(&mut self, state: OverlayState, tick: u64) {
        let hwnd = hwnd_of(&self.window);
        if state != OverlayState::Hidden && !self.visible {
            // Appear right at the cursor (offset down-right, clamped on-screen).
            let mut pt = windows::Win32::Foundation::POINT::default();
            let got_cursor = unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt).is_ok()
            };
            if let Some(monitor) = self.window.current_monitor() {
                let pos = monitor.position();
                let size = monitor.size();
                let (x, y) = if got_cursor {
                    let cx = (pt.x + 18).clamp(pos.x, pos.x + size.width as i32 - WIDTH as i32);
                    let cy = (pt.y + 22).clamp(pos.y, pos.y + size.height as i32 - HEIGHT as i32);
                    (cx, cy)
                } else {
                    (
                        (size.width as i32 - WIDTH as i32 - 24).max(0),
                        (size.height as i32 - HEIGHT as i32 - 32).max(0),
                    )
                };
                self.window.set_outer_position(PhysicalPosition::new(x, y));
            }
            show_noactivate(hwnd);
            self.visible = true;
        } else if state == OverlayState::Hidden && self.visible {
            hide_window(hwnd);
            self.visible = false;
        }
        self.state = state;
        if self.visible {
            self.draw(tick);
        }
    }

    #[allow(dead_code)]
    pub fn state(&self) -> OverlayState {
        self.state
    }

    fn draw(&mut self, tick: u64) {
        let Ok(mut buf) = self.surface.buffer_mut() else {
            return;
        };
        let w = WIDTH as usize;
        let h = HEIGHT as usize;
        let bg: u32 = 0xFF101114;
        let edge: u32 = 0xFF2A2D33;
        let hi: u32 = 0xFFF5F7FA;
        let mid: u32 = 0xFFB9BEC7;
        buf.iter_mut().for_each(|p| *p = bg);
        // 1px inner border.
        for x in 0..w {
            buf[x] = edge;
            buf[(h - 1) * w + x] = edge;
        }
        for y in 0..h {
            buf[y * w] = edge;
            buf[y * w + w - 1] = edge;
        }
        match self.state {
            OverlayState::Recording => {
                for i in 0..5u64 {
                    let phase = ((tick + i * 3) % 12) as f32 / 12.0;
                    let level = (phase * std::f32::consts::TAU).sin().abs();
                    let bh = 3 + (level * 18.0) as usize;
                    let x0 = 34 + (i as usize) * 16;
                    let color = if level > 0.85 { hi } else { mid };
                    for y in 0..bh {
                        let yy = (h - 11).saturating_sub(y);
                        for x in x0..x0 + 6 {
                            if x < w && yy < h {
                                buf[yy * w + x] = color;
                            }
                        }
                    }
                }
            }
            OverlayState::Transcribing => {
                let active = (tick / 4) % 3;
                let x_start = (w - 38) / 2;
                let y0 = (h - 6) / 2;
                for i in 0..3u64 {
                    let color = if i == active { hi } else { 0xFF4A4F58 };
                    let x0 = x_start + (i as usize) * 16;
                    for y in y0..y0 + 6 {
                        for x in x0..x0 + 6 {
                            buf[y * w + x] = color;
                        }
                    }
                }
            }
            OverlayState::Failed => {
                for y in h / 2 - 2..h / 2 + 2 {
                    for x in 24..w - 24 {
                        buf[y * w + x] = 0xFF6B7280;
                    }
                }
            }
            OverlayState::Hidden => {}
        }
        let _ = buf.present();
    }
}
