//! Real pictures in terminals with the Kitty graphics protocol, such as Rex, Ghostty and Kitty.
use base64::Engine;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder, RgbImage};
use ratatui::crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use ratatui::layout::Rect;
use rustix::event::{PollFd, PollFlags, poll};
use std::io::Write;
use std::time::{Duration, Instant};

/// The first tile's number, and the others follow. Any will do, as long as they stay the same: a new
/// picture then replaces the old one.
const ID: u32 = 7651;

/// Asks the terminal whether it shows pictures, and returns the size of its cells in pixels.
pub fn ask() -> Option<(u32, u32)> {
    // Every terminal answers the last question, so nobody waits for the first two in vain.
    enable_raw_mode().ok()?;
    let mut out = std::io::stdout();
    let sent = out.write_all(b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[16t\x1b[c").and_then(|()| out.flush());
    let mut got = vec![];
    let end = Instant::now() + Duration::from_millis(1500);
    let tty = rustix::stdio::stdin();
    while sent.is_ok() && !complete(&got) {
        let left = end.saturating_duration_since(Instant::now()).as_millis() as i32;
        if left == 0 || poll(&mut [PollFd::new(&tty, PollFlags::IN)], left).unwrap_or(0) == 0 {
            break;
        }
        let mut b = [0; 256];
        match rustix::io::read(tty, &mut b) {
            Ok(n) if n > 0 => got.extend_from_slice(&b[..n]),
            _ => break,
        }
    }
    let _ = disable_raw_mode();
    read(&String::from_utf8_lossy(&got))
}

/// The answer to the last question looks like `ESC [ ? 62 ; 22 c`.
fn complete(b: &[u8]) -> bool {
    let s = String::from_utf8_lossy(b);
    s.rfind("\x1b[?").is_some_and(|i| s[i..].contains('c'))
}

fn read(s: &str) -> Option<(u32, u32)> {
    if !s.contains("_Gi=31;OK") {
        return None;
    }
    let size = s.split("\x1b[6;").nth(1).and_then(|r| r.split('t').next()).and_then(|r| r.split_once(';'));
    let size = size.and_then(|(h, w)| Some((w.parse().ok()?, h.parse().ok()?)));
    Some(size.filter(|(w, h)| *w > 0 && *h > 0).unwrap_or((8, 16)))
}

/// The size of a tile in cells.
const TILE: (u16, u16) = (8, 4);

/// The picture on the screen. It is cut into tiles, and only those that changed are sent.
#[derive(Default)]
pub struct Canvas {
    at: Rect,
    /// What the terminal has.
    sent: RgbImage,
    /// Tiles that have fewer pixels and colors than the page, because it was moving.
    rough: Vec<bool>,
}

impl Canvas {
    /// The bytes that bring the screen up to date. While the page moves, large changes go out rough.
    pub fn show(&mut self, img: &RgbImage, at: Rect, cell: (u32, u32), moving: bool) -> String {
        let (nx, ny) = (at.width.div_ceil(TILE.0), at.height.div_ceil(TILE.1));
        let mut s = String::new();
        if self.at != at || self.sent.dimensions() != img.dimensions() {
            s = self.clear();
            self.at = at;
            self.rough = vec![false; nx as usize * ny as usize];
        }
        let fresh = self.sent.is_empty();
        let mut todo = vec![];
        for n in 0..self.rough.len() {
            let (cx, cy) = (n as u16 % nx * TILE.0, n as u16 / nx * TILE.1);
            let r = Rect { x: cx, y: cy, width: TILE.0.min(at.width - cx), height: TILE.1.min(at.height - cy) };
            // The part of the page under these cells.
            let px = |c: u16| c as u32 * img.width() / at.width as u32;
            let py = |c: u16| c as u32 * img.height() / at.height as u32;
            let p = (px(r.x), py(r.y), px(r.right()) - px(r.x), py(r.bottom()) - py(r.y));
            if p.2 == 0 || p.3 == 0 {
                continue;
            }
            if fresh || differs(&self.sent, img, p) || (self.rough[n] && !moving) {
                todo.push((n, r, p));
            }
        }
        let rough = moving && todo.len() * 3 > self.rough.len();
        for (n, r, p) in todo {
            let mut t = image::imageops::crop_imm(img, p.0, p.1, p.2, p.3).to_image();
            // Cells may be measured in points, of which a sharp screen has two pixels each.
            let most = r.width as u32 * cell.0 * if rough { 1 } else { 2 };
            let most = if rough { most.min(p.2 / 2) } else { most }.max(1);
            if p.2 > most {
                t = image::imageops::thumbnail(&t, most, (p.3 * most / p.2).max(1));
            }
            if rough {
                t.iter_mut().for_each(|v| *v = *v & 0xf0 | *v >> 4);
            }
            self.rough[n] = rough;
            s += &tile(&t, ID + n as u32, Rect { x: at.x + r.x, y: at.y + r.y, ..r });
        }
        if s.is_empty() {
            return s;
        }
        self.sent = img.clone();
        // Shown in one step, and the cursor goes back to where it was.
        format!("\x1b[?2026h\x1b7{s}\x1b8\x1b[?2026l")
    }

    /// Takes the picture away.
    pub fn clear(&mut self) -> String {
        let s = (0..self.rough.len()).map(|n| format!("\x1b_Ga=d,d=I,i={},q=2\x1b\\", ID + n as u32)).collect();
        *self = Canvas::default();
        s
    }

    /// Forgets what was sent, after the terminal was cleared.
    pub fn forget(&mut self) {
        self.sent = RgbImage::default();
    }
}

/// Whether a part of the page changed by more than the noise of its compression.
fn differs(a: &RgbImage, b: &RgbImage, (x, y, w, h): (u32, u32, u32, u32)) -> bool {
    let row = |i: &RgbImage, y: u32| {
        let from = (y * i.width() + x) as usize * 3;
        from..from + w as usize * 3
    };
    (y..y + h).any(|y| {
        let (p, q) = (&a.as_raw()[row(a, y)], &b.as_raw()[row(b, y)]);
        p != q && p.iter().zip(q).any(|(p, q)| p.abs_diff(*q) > 20)
    })
}

fn tile(img: &RgbImage, id: u32, at: Rect) -> String {
    let mut png = vec![];
    let made = PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::Adaptive).write_image(
        img,
        img.width(),
        img.height(),
        ExtendedColorType::Rgb8,
    );
    if made.is_err() {
        return String::new();
    }
    let data = base64::engine::general_purpose::STANDARD.encode(png);
    let mut s = format!("\x1b[{};{}H", at.y + 1, at.x + 1);
    let mut head = format!("a=T,f=100,i={id},p=1,c={},r={},C=1,q=2,", at.width, at.height);
    let mut rest = data.as_str();
    while !rest.is_empty() {
        let (now, later) = rest.split_at(rest.len().min(4096));
        s += &format!("\x1b_G{head}m={};{now}\x1b\\", u8::from(!later.is_empty()));
        head.clear();
        rest = later;
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_answers_and_cuts_pictures() {
        assert_eq!(read("\x1b_Gi=31;OK\x1b\\\x1b[6;16;8t\x1b[?62;22c"), Some((8, 16)));
        assert_eq!(read("\x1b_Gi=31;OK\x1b\\\x1b[?62c"), Some((8, 16)));
        assert_eq!(read("\x1b[6;16;8t\x1b[?62;22c"), None);
        assert!(complete(b"\x1b[6;16;8t\x1b[?62;22c") && !complete(b"\x1b[6;16;8t"));
        let img = RgbImage::from_fn(400, 300, |x, y| image::Rgb([x as u8, y as u8, (x * y) as u8]));
        let (mut c, at, cell) = (Canvas::default(), Rect::new(2, 3, 40, 15), (8, 16));
        let count = |s: &str| s.matches("a=T").count();
        let first = c.show(&img, at, cell, false);
        assert!(count(&first) == 20 && first.contains("\x1b[4;3H") && first.contains("c=8,r=4"));
        // Nothing new, then a small change, then a rough picture of a large one that gets sharp.
        assert_eq!(c.show(&img, at, cell, true), "");
        let mut two = img.clone();
        two.put_pixel(399, 299, image::Rgb([255, 0, 0]));
        assert_eq!(count(&c.show(&two, at, cell, true)), 1);
        let other = RgbImage::from_pixel(400, 300, image::Rgb([9, 200, 9]));
        assert!(count(&c.show(&other, at, cell, true)) == 20 && c.rough.iter().all(|r| *r));
        assert_eq!(count(&c.show(&other, at, cell, false)), 20);
        assert_eq!(c.show(&other, at, cell, false), "");
        // Any size works, also one with less than a pixel for each cell.
        for (w, h) in [(1, 1), (7, 3), (200, 60)] {
            c.show(&img, Rect::new(0, 0, w, h), cell, false);
            c.show(&RgbImage::new(5, 5), Rect::new(0, 0, w, h), cell, false);
        }
    }
}
