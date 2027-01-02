//! Pure drawing for the dictation pill (no Win32, so it can be previewed).
use tiny_skia::*;

pub const W: f32 = 232.0;
pub const H: f32 = 48.0;
pub const BARS: usize = 18;

pub enum View<'a> {
    Recording { levels: &'a [f32; BARS], secs: u64 },
    Transcribing { frame: u32 },
    Failed(&'a str),
}

fn pill(p: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, c: Color, t: Transform) {
    let r = w.min(h) / 2.0;
    let k = r * 0.5523;
    let mut b = PathBuilder::new();
    b.move_to(x + r, y);
    b.line_to(x + w - r, y);
    b.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    b.line_to(x + w, y + h - r);
    b.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    b.line_to(x + r, y + h);
    b.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    b.line_to(x, y + r);
    b.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    b.close();
    let mut paint = Paint::default();
    paint.set_color(c);
    paint.anti_alias = true;
    if let Some(path) = b.finish() {
        p.fill_path(&path, &paint, FillRule::Winding, t, None);
    }
}

fn text(p: &mut Pixmap, font: &fontdue::Font, s: &str, x: f32, scale: f32) {
    let size = 13.0 * scale;
    let (mut pen, base) = (x * scale, H / 2.0 * scale + size * 0.35);
    let (pw, ph) = (p.width() as i32, p.height() as i32);
    for ch in s.chars() {
        let (m, cov) = font.rasterize(ch, size);
        let left = pen.round() as i32 + m.xmin;
        let top = base.round() as i32 - m.height as i32 - m.ymin;
        for (i, &a) in cov.iter().enumerate() {
            let (px, py) = (left + (i % m.width) as i32, top + (i / m.width) as i32);
            if px < 0 || py < 0 || px >= pw || py >= ph {
                continue;
            }
            let d = &mut p.data_mut()[((py * pw + px) * 4) as usize..][..4];
            for v in d.iter_mut() {
                *v = (a as u32 + *v as u32 * (255 - a as u32) / 255).min(255) as u8;
            }
        }
        pen += m.advance_width;
    }
}

pub fn render(view: View, font: Option<&fontdue::Font>, scale: f32) -> Option<Pixmap> {
    let mut p = Pixmap::new((W * scale) as u32, (H * scale) as u32)?;
    let t = Transform::from_scale(scale, scale);
    let rgb = |r, g, b| Color::from_rgba8(r, g, b, 255);
    pill(&mut p, 0.0, 0.0, W, H, rgb(62, 64, 72), t);
    pill(&mut p, 1.0, 1.0, W - 2.0, H - 2.0, rgb(22, 23, 27), t);
    let label = match view {
        View::Recording { levels, secs } => {
            pill(&mut p, 18.0, 20.0, 8.0, 8.0, rgb(255, 90, 95), t);
            for (i, l) in levels.iter().enumerate() {
                let h = 3.0 + l.clamp(0.0, 1.0) * 23.0;
                let x = 38.0 + i as f32 * 7.5;
                pill(&mut p, x, (H - h) / 2.0, 3.5, h, rgb(236, 238, 242), t);
            }
            (format!("{}:{:02}", secs / 60, secs % 60), 186.0)
        }
        View::Transcribing { frame } => {
            for i in 0..3 {
                let on = (frame / 8) % 3 == i;
                let c = if on {
                    rgb(236, 238, 242)
                } else {
                    rgb(90, 93, 102)
                };
                pill(&mut p, 48.0 + i as f32 * 11.0, 21.0, 6.0, 6.0, c, t);
            }
            ("Transcribing".to_string(), 92.0)
        }
        View::Failed(msg) => {
            pill(&mut p, 18.0, 20.0, 8.0, 8.0, rgb(255, 180, 70), t);
            (msg.to_string(), 36.0)
        }
    };
    if let Some(f) = font {
        text(&mut p, f, &label.0, label.1, scale);
    }
    Some(p)
}
