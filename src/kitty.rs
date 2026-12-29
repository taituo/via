//! Real pictures in terminals with the Kitty graphics protocol, such as Rex, Ghostty and Kitty.
use base64::Engine;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder, RgbImage};
use ratatui::crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use ratatui::layout::Rect;
use rustix::event::{PollFd, PollFlags, poll};
use std::io::Write;
use std::time::{Duration, Instant};

/// Any number will do, as long as it stays the same: a new picture then replaces the old one.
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

/// The bytes that put a picture on these cells, in place of the one before. A light one has fewer
/// pixels and colors.
pub fn show(img: &RgbImage, at: Rect, cell: (u32, u32), light: bool) -> String {
    // Cells may be measured in points, of which a sharp screen has two pixels each.
    let most = if light { (at.width as u32 * cell.0).min(640) } else { at.width as u32 * cell.0 * 2 };
    let mut small;
    let img = if img.width() > most {
        small = image::imageops::thumbnail(img, most, (img.height() * most / img.width()).max(1));
        if light {
            small.iter_mut().for_each(|v| *v = *v & 0xf0 | *v >> 4);
        }
        &small
    } else {
        img
    };
    let mut png = vec![];
    let made = PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::Up).write_image(
        img,
        img.width(),
        img.height(),
        ExtendedColorType::Rgb8,
    );
    if made.is_err() {
        return String::new();
    }
    let data = base64::engine::general_purpose::STANDARD.encode(png);
    // Shown in one step, and the cursor goes back to where it was.
    let mut s = format!("\x1b[?2026h\x1b7\x1b[{};{}H", at.y + 1, at.x + 1);
    let mut head = format!("a=T,f=100,i={ID},p=1,c={},r={},C=1,q=2,", at.width, at.height);
    let mut rest = data.as_str();
    while !rest.is_empty() {
        let (now, later) = rest.split_at(rest.len().min(4096));
        s += &format!("\x1b_G{head}m={};{now}\x1b\\", u8::from(!later.is_empty()));
        head.clear();
        rest = later;
    }
    s + "\x1b8\x1b[?2026l"
}

pub fn clear() -> String {
    format!("\x1b_Ga=d,d=I,i={ID},q=2\x1b\\")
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
        let s = show(&img, Rect::new(2, 3, 40, 15), (8, 16), false);
        assert!(show(&img, Rect::new(2, 3, 20, 7), (8, 16), true).len() < s.len());
        let parts: Vec<_> = s.split("\x1b_G").skip(1).collect();
        assert!(parts.len() > 1 && s.contains("\x1b[4;3H") && parts[0].contains("c=40,r=15"));
        assert!(parts.iter().rev().skip(1).all(|p| p.contains("m=1;")) && parts[parts.len() - 1].contains("m=0;"));
    }
}
