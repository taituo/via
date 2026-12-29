//! The overview: a live picture of the page an agent works on, the agents, and what they did.
//! Colors and panel style follow TUIFANA's kaamos theme.
use crate::proto::*;
use base64::Engine;
use image::RgbImage;
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{self, Event as Term, KeyCode, KeyEventKind, KeyModifiers, MouseEventKind};
use ratatui::crossterm::execute;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const fn rgb(v: u32) -> Color {
    Color::Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}
pub const NIGHT: Color = rgb(0x070b14);
pub const ICE: Color = rgb(0x0d1424);
pub const RIDGE: Color = rgb(0x1c2740);
pub const FOG: Color = rgb(0x8793ae);
pub const SNOW: Color = rgb(0xdce6f5);
pub const EMBER: Color = rgb(0xff8a5b);
pub const OK: Color = rgb(0x4ade9c);
pub const WARN: Color = rgb(0xffc857);
pub const CRIT: Color = rgb(0xff5470);
const SERIES: [Color; 6] =
    [rgb(0x4de1c1), rgb(0x8c9eff), rgb(0xffc857), rgb(0xff6f91), rgb(0x5bc0ff), rgb(0xb8e986)];
pub const BLOCKS: [&str; 8] = ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"];
const LEFT: [&str; 8] = ["▏", "▎", "▍", "▌", "▋", "▊", "▉", "█"];

#[derive(Default)]
pub struct State {
    entries: VecDeque<Entry>,
    targets: Vec<TargetInfo>,
    frame: Option<(Frame, RgbImage)>,
    /// Shows the page as text, which is easier on a slow connection.
    light: bool,
    /// Agents in the order first seen, which fixes their colors.
    seen: Vec<String>,
    focus: Option<(String, String)>,
    /// How many rows the activity list is scrolled back from the newest.
    back: usize,
    now: i64,
    /// The size of a cell in pixels, in a terminal that can show real pictures.
    cell: Option<(u32, u32)>,
    /// Where the last draw left room for the picture.
    spot: std::cell::Cell<Option<Rect>>,
    /// Gives the page the whole pane.
    big: bool,
    /// Counts pictures, so that only new ones are sent to the terminal.
    count: u64,
    /// When the latest picture came, and whether another one came just before it.
    came: Option<Instant>,
    moving: bool,
}

enum Msg {
    Term(Term),
    Daemon(Event),
    Gone,
}

pub fn clock(ms: i64, f: &str) -> String {
    use chrono::{Local, TimeZone};
    Local.timestamp_millis_opt(ms).single().map(|t| t.format(f).to_string()).unwrap_or_default()
}

pub fn run(light: bool) -> Result<(), String> {
    let mut sock = crate::connect()?;
    crate::send(&mut sock, &Request::Watch)?;
    crate::send(&mut sock, &Request::Focus { on: None, light, smooth: false })?;
    let (tx, rx) = mpsc::channel();
    let (r, t) = (BufReader::new(sock.try_clone().map_err(|e| e.to_string())?), tx.clone());
    std::thread::spawn(move || {
        for l in r.lines() {
            let Ok(l) = l else { break };
            if let Ok(e) = serde_json::from_str(&l)
                && t.send(Msg::Daemon(e)).is_err()
            {
                return;
            }
        }
        let _ = t.send(Msg::Gone);
    });
    let cell = crate::kitty::ask();
    let mut term = ratatui::try_init().map_err(|e| e.to_string())?;
    let _ = execute!(std::io::stdout(), event::EnableMouseCapture);
    std::thread::spawn(move || {
        while let Ok(e) = event::read() {
            if tx.send(Msg::Term(e)).is_err() {
                return;
            }
        }
    });
    let mut st = State { light, cell, ..Default::default() };
    let mut shown = None;
    let mut canvas = crate::kitty::Canvas::default();
    let r = loop {
        st.now = chrono::Utc::now().timestamp_millis();
        if let Err(e) = term.draw(|f| draw(f.buffer_mut(), &st)) {
            break Err(e.to_string());
        }
        // A moving page gets light pictures, and a sharp one as soon as it rests.
        if st.moving && st.came.is_some_and(|t| t.elapsed() > Duration::from_millis(500)) {
            st.moving = false;
        }
        let want = st.spot.take().map(|r| (st.count, r, st.moving));
        if want != shown {
            let out = match (&want, &st.frame) {
                (Some((_, r, light)), Some((_, img))) => canvas.show(img, *r, st.cell.unwrap_or((8, 16)), *light),
                _ => canvas.clear(),
            };
            let _ = std::io::stdout().write_all(out.as_bytes()).and_then(|()| std::io::stdout().flush());
            shown = want;
        }
        // Wakes up on its own to move the clock and the spinners.
        let busy = st.entries.iter().rev().take(20).any(|e| e.status == Status::Run);
        let first = match rx.recv_timeout(Duration::from_millis(if busy { 100 } else if st.moving { 250 } else { 1000 })) {
            Ok(m) => m,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => break Ok(()),
        };
        let mut end = None;
        for m in std::iter::once(first).chain(rx.try_iter()) {
            match m {
                Msg::Daemon(e) => st.event(e),
                Msg::Gone => end = Some(Err("the daemon stopped".to_string())),
                Msg::Term(t) => {
                    let stop = matches!(&t, Term::Key(k) if k.code == KeyCode::Char('x') && k.kind == KeyEventKind::Press);
                    if let Some(r) = st.run().filter(|r| stop && r.status == Status::Run) {
                        let _ = crate::send(&mut sock, &Request::Halt { run: r.id });
                    }
                    let old = (st.focus.clone(), st.light);
                    if matches!(t, Term::Resize(..)) {
                        shown = None;
                        canvas.forget(); // the terminal was cleared
                    }
                    if st.input(&t) {
                        end = Some(Ok(()));
                    }
                    if (&st.focus, st.light) != (&old.0, old.1) {
                        let _ = crate::send(&mut sock, &Request::Focus { on: st.focus.clone(), light: st.light, smooth: false });
                    }
                }
            }
        }
        if let Some(r) = end {
            break r;
        }
    };
    if st.cell.is_some() {
        let _ = std::io::stdout().write_all(canvas.clear().as_bytes());
    }
    let _ = execute!(std::io::stdout(), event::DisableMouseCapture);
    ratatui::restore();
    r
}

impl State {
    pub fn event(&mut self, e: Event) {
        match e {
            Event::Entry(e) => {
                self.color(&e.agent);
                if let Some(x) = self.entries.iter_mut().rev().find(|x| x.id == e.id) {
                    *x = e;
                } else {
                    self.entries.push_back(e);
                    if self.back > 0 {
                        self.back += 1; // keeps the rows being read in place
                    }
                    if self.entries.len() > 500 {
                        self.entries.pop_front();
                    }
                }
            }
            Event::Targets { list } => self.targets = list,
            Event::Frame(mut f) => {
                self.count += 1;
                self.moving = self.came.is_some_and(|t| t.elapsed() < Duration::from_millis(400));
                self.came = Some(Instant::now());
                if !f.outline.is_empty() {
                    self.frame = Some((f, RgbImage::default()));
                    return;
                }
                let raw = base64::engine::general_purpose::STANDARD.decode(std::mem::take(&mut f.jpeg));
                if let Some(i) = raw.ok().and_then(|r| image::load_from_memory(&r).ok()) {
                    self.frame = Some((f, i.into_rgb8()));
                }
            }
        }
    }

    fn color(&mut self, agent: &str) {
        if !self.seen.iter().any(|a| a == agent) {
            self.seen.push(agent.into());
        }
    }

    /// The run to show: one in progress, or one that ended a moment ago.
    fn run(&self) -> Option<&Entry> {
        let fresh = |e: &&Entry| e.status == Status::Run || self.now - e.at - (e.ms as i64) < 8000;
        self.entries.iter().rev().filter(|e| e.target == RUN).find(fresh)
    }

    fn agent_color(&self, agent: &str) -> Color {
        SERIES[self.seen.iter().position(|a| a == agent).unwrap_or(0) % SERIES.len()]
    }

    /// Returns true to quit.
    fn input(&mut self, t: &Term) -> bool {
        let max = self.entries.len().saturating_sub(1);
        match t {
            Term::Key(k) if k.kind != KeyEventKind::Release => match k.code {
                KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => return true,
                KeyCode::Char('q') => return true,
                KeyCode::Char('k') | KeyCode::Up => self.back = (self.back + 1).min(max),
                KeyCode::Char('j') | KeyCode::Down => self.back = self.back.saturating_sub(1),
                KeyCode::PageUp => self.back = (self.back + 10).min(max),
                KeyCode::PageDown => self.back = self.back.saturating_sub(10),
                KeyCode::Char('G') | KeyCode::End => self.back = 0,
                KeyCode::Char('f') | KeyCode::Esc => self.focus = None,
                KeyCode::Char('z') => self.big = !self.big,
                KeyCode::Char('v') => self.light = !self.light,
                KeyCode::Tab => self.step(true),
                KeyCode::BackTab => self.step(false),
                _ => {}
            },
            Term::Mouse(m) => match m.kind {
                MouseEventKind::ScrollUp => self.back = (self.back + 3).min(max),
                MouseEventKind::ScrollDown => self.back = self.back.saturating_sub(3),
                _ => {}
            },
            _ => {}
        }
        false
    }

    fn step(&mut self, forward: bool) {
        let all: Vec<_> =
            self.targets.iter().flat_map(|t| t.agents.iter().map(|a| (t.name.clone(), a.name.clone()))).collect();
        if all.is_empty() {
            return;
        }
        let shown = self.focus.clone().or(self.frame.as_ref().map(|(f, _)| (f.target.clone(), f.agent.clone())));
        let i = shown.and_then(|s| all.iter().position(|x| *x == s));
        let n = all.len();
        let i = match (i, forward) {
            (Some(i), true) => (i + 1) % n,
            (Some(i), false) => (i + n - 1) % n,
            (None, _) => 0,
        };
        self.focus = Some(all[i].clone());
    }
}

pub fn fg(c: Color) -> Style {
    Style::new().fg(c)
}

pub fn bold(c: Color) -> Style {
    fg(c).add_modifier(Modifier::BOLD)
}

/// Writes `s` at `x`, cut with `…` to `w` columns. Returns the column after it.
pub fn put(b: &mut Buffer, x: u16, y: u16, w: u16, s: &str, st: Style) -> u16 {
    if w == 0 || !b.area.contains((x, y).into()) {
        return x;
    }
    let w = w.min(b.area.right() - x) as usize;
    if s.width() <= w {
        return b.set_stringn(x, y, s, w, st).0;
    }
    let (mut cut, mut used) = (String::new(), 0);
    for c in s.chars() {
        let cw = c.width().unwrap_or(0);
        if used + cw + 1 > w {
            break;
        }
        used += cw;
        cut.push(c);
    }
    cut.push('…');
    b.set_stringn(x, y, cut, w, st).0
}

pub fn put_right(b: &mut Buffer, right: u16, y: u16, s: &str, st: Style) -> u16 {
    let x = right.saturating_sub(s.width() as u16);
    put(b, x, y, s.width() as u16, s, st);
    x
}

/// Draws a panel's background and title line, and returns the space inside.
pub fn panel(b: &mut Buffer, a: Rect, title: &str, note: &str, lit: bool) -> Rect {
    if a.width < 6 || a.height < 2 {
        return Rect::default();
    }
    b.set_style(a, Style::new().bg(ICE));
    if lit {
        for y in a.top()..a.bottom() {
            put(b, a.x, y, 1, "▌", fg(EMBER));
        }
    }
    let r = put_right(b, a.right() - 1, a.y, note, fg(FOG));
    put(b, a.x + 2, a.y, r.saturating_sub(a.x + 3), title, bold(SNOW));
    Rect { x: a.x + 2, y: a.y + 1, width: a.width - 3, height: a.height - 1 }
}

pub fn draw(b: &mut Buffer, s: &State) {
    let all = b.area;
    b.set_style(all, Style::new().bg(NIGHT).fg(SNOW));
    if all.width < 30 || all.height < 8 {
        put(b, 0, 0, all.width, "via needs a bigger pane", fg(FOG));
        return;
    }
    let [head, _, body, foot] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(4),
        Constraint::Length(1),
    ])
    .areas(all);
    header(b, head, s);
    let body = match s.run().filter(|_| body.height >= 18) {
        Some(r) => {
            let used = whole(b, body, s, r) + 1;
            Rect { y: body.y + used, height: body.height - used, ..body }
        }
        None => body,
    };
    let keys = if s.run().is_some_and(|r| r.status == Status::Run) {
        " x stop the run  tab agent  f follow  v picture/text  j/k scroll  q quit"
    } else {
        " tab agent  f follow  v picture/text  z zoom  j/k scroll  q quit"
    };
    put(b, foot.x, foot.y, foot.width, keys, fg(FOG));

    let wide = body.width >= 100;
    let rows = body.height;
    if s.big {
        page(b, body, s);
    } else if rows < 18 {
        activity(b, body, s);
    } else if wide {
        let log = (rows * 3 / 10).clamp(7, 16);
        let [top, _, low] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(1), Constraint::Length(log)]).areas(body);
        let side = (top.width * 36 / 100).clamp(40, 64);
        let [left, _, right] =
            Layout::horizontal([Constraint::Min(1), Constraint::Length(1), Constraint::Length(side)]).areas(top);
        page(b, left, s);
        let chart = (right.height / 2).clamp(7, 14).min(right.height);
        let [up, _, down] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(1), Constraint::Length(chart)]).areas(right);
        agents(b, up, s);
        latency(b, down, s);
        activity(b, low, s);
    } else {
        // As tall as the picture needs, so that the lists get the rest.
        let need = match &s.frame {
            Some((f, i)) if f.outline.is_empty() && i.width() > 0 => {
                ((body.width as u32 - 3) * i.height()).div_ceil(i.width() * 2) as u16 + 2
            }
            _ => u16::MAX,
        };
        let count: usize = s.targets.iter().map(|t| 1 + t.agents.len()).sum();
        let [top, _, mid, _, low] = Layout::vertical([
            Constraint::Length(need.min(rows / 2)),
            Constraint::Length(1),
            Constraint::Length((count as u16 + 1).clamp(3, (rows / 4).max(3))),
            Constraint::Length(1),
            Constraint::Min(1),
        ])
        .areas(body);
        page(b, top, s);
        agents(b, mid, s);
        activity(b, low, s);
    }
}

fn header(b: &mut Buffer, a: Rect, s: &State) {
    let x = put(b, a.x + 1, a.y, 4, "VIA", bold(EMBER));
    let up = s.targets.iter().filter(|t| t.state == "up").count();
    let agents: usize = s.targets.iter().map(|t| t.agents.len()).sum();
    let r = put_right(b, a.right() - 1, a.y, &clock(s.now, "%H:%M:%S"), fg(FOG));
    let count = |n: usize, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
    let info = format!("{}  {}  ", count(up, "target"), count(agents, "agent"));
    let r = put_right(b, r, a.y, &info, fg(FOG));
    let r = put_right(b, r, a.y, if up > 0 { "● " } else { "○ " }, fg(if up > 0 { OK } else { FOG }));
    if let Some((f, _)) = &s.frame {
        let x = put(b, x, a.y, 3, " / ", fg(FOG));
        put(b, x, a.y, r.saturating_sub(x + 2), &f.target, bold(SNOW));
    }
}

fn page(b: &mut Buffer, a: Rect, s: &State) {
    let Some((f, img)) = &s.frame else {
        let i = panel(b, a, "Page", "", true);
        let y = i.y + i.height / 2;
        for (n, t) in ["No page open yet", "via web open example.com"].iter().enumerate() {
            let x = i.x + i.width.saturating_sub(t.width() as u16) / 2;
            put(b, x, y + n as u16, i.width, t, if n == 0 { fg(FOG) } else { fg(EMBER) });
        }
        return;
    };
    let mode = if s.focus.is_some() { "◆ pinned" } else { "● live" };
    let i = panel(b, a, if f.title.is_empty() { "Untitled" } else { &f.title }, mode, true);
    if i.height < 3 {
        return;
    }
    let x = put(b, i.x, i.y, i.width / 3, &f.agent, bold(s.agent_color(&f.agent)));
    let x = put(b, x + 1, i.y, 5, &f.tab, fg(FOG));
    let session = s.entries.iter().rev().find(|e| e.agent == f.agent).and_then(|e| e.session.as_deref());
    let mut r = i.right();
    if let Some(id) = session.and_then(crate::trace::wadachi_id).filter(|_| i.width >= 60) {
        r = put_right(b, r, i.y, &format!("轍 {id}"), fg(FOG));
    }
    put(b, x + 1, i.y, r.saturating_sub(x + 2), &f.url, fg(FOG));

    if !f.outline.is_empty() {
        let y0 = i.y + 1;
        // A driver's output is plain text; a page's outline has a ref in front of every line.
        let plain = f.tab.is_empty();
        let room = i.height as usize - 1;
        let skip = if plain { f.outline.lines().count().saturating_sub(room) } else { 0 };
        for (n, l) in f.outline.lines().skip(skip).take(room).enumerate() {
            let y = y0 + n as u16;
            if plain {
                let l: String = l.replace('\t', "    ").chars().filter(|c| !c.is_control()).collect();
                put(b, i.x, y, i.width, &l, fg(SNOW));
                continue;
            }
            let mut p = l.splitn(3, ' ');
            let x = put(b, i.x, y, 5, p.next().unwrap_or(""), fg(EMBER));
            let role = p.next().unwrap_or("");
            put(b, x.max(i.x + 5), y, 9, role, fg(FOG));
            let name = if role == "heading" { bold(SNOW) } else { fg(SNOW) };
            put(b, i.x + 15, y, i.width.saturating_sub(15), p.next().unwrap_or(""), name);
        }
        return;
    }
    if let Some((cw, ch)) = s.cell {
        // As large as fits, in whole cells, with the page's own proportions.
        let (w, h) = (i.width as f32 * cw as f32, (i.height - 1) as f32 * ch as f32);
        let k = (w / img.width() as f32).min(h / img.height() as f32);
        let cols = ((img.width() as f32 * k / cw as f32).round() as u16).clamp(1, i.width);
        let lines = ((img.height() as f32 * k / ch as f32).round() as u16).clamp(1, i.height - 1);
        s.spot.set(Some(Rect { x: i.x + (i.width - cols) / 2, y: i.y + 1, width: cols, height: lines }));
        return;
    }
    // Each cell shows two pixels, one above the other.
    let (w, h) = (i.width as u32, (i.height - 1) as u32 * 2);
    let k = (w as f32 / img.width() as f32).min(h as f32 / img.height() as f32);
    let (pw, ph) = ((img.width() as f32 * k) as u32, (img.height() as f32 * k) as u32 & !1);
    if pw == 0 || ph == 0 {
        return;
    }
    let small = image::imageops::thumbnail(img, pw, ph);
    let x0 = i.x + ((w - pw) / 2) as u16;
    let px = |x, y| {
        let p = small.get_pixel(x, y).0;
        Color::Rgb(p[0], p[1], p[2])
    };
    for y in 0..ph / 2 {
        for x in 0..pw {
            if let Some(c) = b.cell_mut((x0 + x as u16, i.y + 1 + y as u16)) {
                c.set_symbol("▀").set_fg(px(x, y * 2)).set_bg(px(x, y * 2 + 1));
            }
        }
    }
}

fn spinner(now: i64) -> &'static str {
    ["◐", "◓", "◑", "◒"][(now / 120).rem_euclid(4) as usize]
}

fn agents(b: &mut Buffer, a: Rect, s: &State) {
    let i = panel(b, a, "Targets & Agents", "○ now", false);
    let mut y = i.y;
    let shown = s.frame.as_ref().map(|(f, _)| (&f.target, &f.agent));
    for t in &s.targets {
        if y >= i.bottom() {
            return;
        }
        let (dot, c) = match t.state.as_str() {
            "up" => ("●", OK),
            "starting" => (spinner(s.now), WARN),
            "lost" => ("✖", CRIT),
            _ => ("○", FOG),
        };
        let x = put(b, i.x, y, 2, dot, fg(c));
        let x = put(b, x + 1, y, 24, &t.name, bold(SNOW));
        let what = if t.browser.is_empty() { &t.state } else { &t.browser };
        let what = what.split('.').next().unwrap_or("");
        let r = put_right(b, i.right(), y, what, fg(FOG));
        put(b, x + 1, y, r.saturating_sub(x + 2), &t.place, fg(FOG));
        y += 1;
        for g in &t.agents {
            if y >= i.bottom() {
                return;
            }
            let last = s.entries.iter().rev().find(|e| e.agent == g.name && e.target == t.name);
            let (m, c) = match last.map(|e| e.status) {
                Some(Status::Run) => (spinner(s.now), EMBER),
                Some(Status::Err) => ("✖", CRIT),
                _ => ("•", s.agent_color(&g.name)),
            };
            let here = shown == Some((&t.name, &g.name));
            if here {
                b.set_style(Rect { x: i.x, y, width: i.width, height: 1 }, Style::new().bg(RIDGE));
            }
            let x = put(b, i.x + 2, y, 1, m, fg(c));
            let x = put(b, x + 1, y, 14, &g.name, bold(s.agent_color(&g.name)));
            let spark: Vec<_> =
                s.entries.iter().rev().filter(|e| e.agent == g.name && e.target == t.name).take(10).collect();
            let sx = i.right().saturating_sub(10);
            for (n, e) in spark.iter().enumerate() {
                let c = if e.status == Status::Err { CRIT } else { s.agent_color(&g.name) };
                let l = (scale(e.ms) * 7.0) as usize;
                put(b, sx + 9 - n as u16, y, 1, BLOCKS[l.min(7)], fg(c));
            }
            let tabs = if g.tabs > 1 { format!("{}/{} ", g.tab, g.tabs) } else { String::new() };
            let site = g.url.split("://").last().unwrap_or("").split(['/', '?', '#']).next().unwrap_or("");
            put(b, x + 1, y, sx.saturating_sub(x + 2), &format!("{tabs}{site}"), fg(FOG));
            y += 1;
        }
    }
}

/// 10 ms to 10 s on a logarithmic scale, as 0 to 1.
fn scale(ms: u64) -> f32 {
    (((ms.max(10) as f32).log10() - 1.0) / 3.0).clamp(0.0, 1.0)
}

fn time(ms: u64) -> String {
    if ms < 1000 { format!("{ms} ms") } else { format!("{:.1} s", ms as f32 / 1000.0) }
}

fn latency(b: &mut Buffer, a: Rect, s: &State) {
    let i = panel(b, a, "Command Latency", "log ms", false);
    let done: Vec<&Entry> = s.entries.iter().filter(|e| e.status != Status::Run && e.target != RUN).collect();
    if i.height < 5 {
        return;
    }
    let mut sorted: Vec<u64> = done.iter().map(|e| e.ms).collect();
    sorted.sort_unstable();
    let at = |p: usize| sorted.get(sorted.len().saturating_sub(1) * p / 100).map_or("–".into(), |m| time(*m));
    let errors = done.iter().filter(|e| e.status == Status::Err).count();
    let tiles = [
        ("commands", done.len().to_string(), SNOW),
        ("errors", errors.to_string(), if errors > 0 { CRIT } else { OK }),
        ("median", at(50), SNOW),
        ("p95", at(95), SNOW),
    ];
    let tw = i.width / 4;
    for (n, (k, v, c)) in tiles.iter().enumerate() {
        let x = i.x + n as u16 * tw;
        put(b, x, i.y, tw - 1, v, bold(*c));
        put(b, x, i.y + 1, tw - 1, k, fg(FOG));
    }
    let (top, h) = (i.y + 2, i.height - 2);
    let axis = i.x + 6;
    let w = i.right().saturating_sub(axis + 1);
    for r in 0..h {
        put(b, axis, top + r, 1, "│", fg(RIDGE));
    }
    for (ms, l) in [(10_000, "10 s"), (1000, "1 s"), (100, "100 ms"), (10, "10 ms")] {
        let y = top + ((1.0 - scale(ms)) * (h - 1) as f32).round() as u16;
        put_right(b, axis, y, l, fg(FOG));
        put(b, axis, y, 1, "┤", fg(RIDGE));
        for x in (0..w).step_by(2) {
            put(b, axis + 1 + x, y, 1, "·", fg(RIDGE));
        }
    }
    for (n, e) in done.iter().rev().take(w as usize).enumerate() {
        let x = i.right() - 1 - n as u16;
        let c = if e.status == Status::Err { CRIT } else { s.agent_color(&e.agent) };
        let units = ((scale(e.ms) * h as f32 * 8.0) as u16).max(1);
        for r in 0..units.div_ceil(8) {
            let u = (units - r * 8).min(8) as usize;
            put(b, x, top + h - 1 - r, 1, BLOCKS[u - 1], fg(c));
        }
    }
}

/// A script's run and its latest steps. Later steps are not known before the script takes them.
fn whole(b: &mut Buffer, a: Rect, s: &State, r: &Entry) -> u16 {
    let steps: Vec<_> = s.entries.iter().filter(|e| e.run == Some(r.id)).collect();
    let show = steps.len().clamp(1, 5);
    let a = Rect { height: show as u16 + 1, ..a };
    let on = r.status == Status::Run;
    let ms = if on { (s.now - r.at).max(0) as u64 } else { r.ms };
    let state = if on { format!("{} step {}", spinner(s.now), steps.len()) } else { r.result.clone() };
    let i = panel(b, a, &r.cmd, &format!("{}  {state}  {}", r.agent, time(ms)), true);
    for (n, e) in steps.iter().skip(steps.len() - show.min(steps.len())).enumerate() {
        let y = i.y + n as u16;
        let (m, c) = mark(e.status, s.now);
        put(b, i.x, y, 1, m, fg(c));
        let ms = if e.status == Status::Run { (s.now - e.at).max(0) as u64 } else { e.ms };
        let r = put_right(b, i.right(), y, &time(ms), fg(FOG));
        let w = r.saturating_sub(i.x + 4) / 2;
        put(b, i.x + 2, y, w, &e.cmd, fg(SNOW));
        put(b, i.x + 3 + w, y, w, &e.result, fg(if e.status == Status::Err { CRIT } else { FOG }));
    }
    a.height
}

fn mark(st: Status, now: i64) -> (&'static str, Color) {
    match st {
        Status::Run => (spinner(now), EMBER),
        Status::Ok => ("✓", OK),
        Status::Err => ("✖", CRIT),
    }
}

fn activity(b: &mut Buffer, a: Rect, s: &State) {
    let note = if s.back > 0 { format!("{} newer ↓", s.back) } else { "○ now".into() };
    let i = panel(b, a, "Activity", &note, false);
    let bar = if i.width >= 90 { 10 } else { 0 };
    let end = s.entries.len().saturating_sub(s.back);
    let rows = &mut s.entries.iter().take(end).rev().take(i.height as usize);
    for (n, e) in rows.enumerate() {
        let y = i.y + n as u16;
        let x = put(b, i.x, y, 8, &clock(e.at, "%H:%M:%S"), fg(FOG));
        put(b, x + 2, y, 12, &e.agent, bold(s.agent_color(&e.agent)));
        let mut x = x + 15;
        if i.width >= 70 {
            put(b, x, y, 8, &e.target, fg(FOG));
            x += 9;
        }
        let mut r = i.right();
        let ms = if e.status == Status::Run { (s.now - e.at).max(0) as u64 } else { e.ms };
        if bar > 0 {
            let units = (scale(ms) * bar as f32 * 8.0) as usize;
            let c = if e.status == Status::Err { CRIT } else { s.agent_color(&e.agent) };
            for k in 0..bar as usize {
                let u = units.saturating_sub(k * 8).min(8);
                let (t, c) = if u == 0 { ("░", RIDGE) } else { (LEFT[u - 1], c) };
                put(b, r - bar + k as u16, y, 1, t, fg(c));
            }
            r -= bar + 1;
        }
        put_right(b, r, y, &time(ms), fg(FOG));
        r = r.saturating_sub(8);
        let cw = r.saturating_sub(x) * 2 / 5;
        let cmd = if e.run.is_some() { format!("└ {}", e.cmd) } else { e.cmd.clone() };
        put(b, x, y, cw, &cmd, if e.target == RUN { bold(SNOW) } else { fg(SNOW) });
        let x = x + cw + 1;
        let (m, c) = mark(e.status, s.now);
        let x = put(b, x, y, 1, m, fg(c));
        put(b, x + 1, y, r.saturating_sub(x + 2), &e.result, fg(if e.status == Status::Err { CRIT } else { FOG }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every size must draw without a panic, with and without content.
    #[test]
    fn draws_at_any_size() {
        let mut s = State::default();
        for full in [false, true] {
            if full {
                for id in 0..40 {
                    s.event(Event::Entry(Entry {
                        id,
                        at: 0,
                        agent: format!("agentti-{}", id % 3),
                        target: if id == 30 { RUN } else { "web" }.into(),
                        cmd: "open https://esimerkki.fi/päälle/日本語".into(),
                        status: [Status::Run, Status::Ok, Status::Err][id as usize % 3],
                        result: "x".repeat(200),
                        ms: id * id * 20,
                        session: Some("codex:x".into()),
                        run: (id > 30).then_some(30),
                    }));
                }
                let a = AgentInfo { name: "agentti-1".into(), tabs: 2, tab: "t2".into(), ..Default::default() };
                s.targets = vec![TargetInfo { name: "web".into(), state: "up".into(), agents: vec![a], ..Default::default() }];
                let f = Frame {
                    target: "web".into(),
                    agent: "agentti-1".into(),
                    tab: "t2".into(),
                    url: "https://esimerkki.fi".into(),
                    title: "日本語".repeat(40),
                    jpeg: String::new(),
                    outline: String::new(),
                    point: None,
                };
                s.frame = Some((f, RgbImage::new(1280, 800)));
            }
            for w in (1..220).step_by(31) {
                for h in (1..70).step_by(5) {
                    draw(&mut Buffer::empty(Rect::new(0, 0, w, h)), &s);
                }
            }
        }
    }
}
