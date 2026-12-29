//! `via show`: takes a page apart and draws its lists as a panel, without showing the browser.
use crate::config;
use crate::proto::*;
use crate::ui::{EMBER, FOG, ICE, NIGHT, OK, RIDGE, SNOW, WARN, bold, clock, fg, panel, put, put_right};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{self, Event as Term, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::Style;
use serde::Deserialize;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Section {
    pub name: String,
    pub rows: Vec<Row>,
}

/// One item of a list, as page.js found it. The page decides what is in it, so it is cleaned before use.
#[derive(Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub price: String,
    #[serde(default)]
    pub time: String,
    #[serde(default)]
    pub more: Vec<String>,
}

/// `panel.toml` in an add-on's folder.
#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
struct Panel {
    title: Option<String>,
    /// The address, where `{q}` stands for the words after the panel's name.
    url: String,
    target: Option<String>,
    /// Seconds between refreshes.
    every: Option<u64>,
}

enum Job {
    Load,
    Read(String),
}

enum Msg {
    Term(Term),
    Rows(String, Result<Vec<Section>, String>),
    Text(String, Result<String, String>),
}

struct State {
    title: String,
    target: String,
    targets: Vec<String>,
    sections: Vec<Section>,
    at: usize,
    top: usize,
    /// An open article: its title, its text, and how far it is scrolled.
    page: Option<(String, String, usize)>,
    filter: String,
    typing: bool,
    busy: bool,
    error: String,
    loaded: i64,
    every: Option<u64>,
}

pub fn run(args: &[String]) -> Result<(), String> {
    const USAGE: &str = "usage: via show URL|PANEL [WORDS] [--on TARGET] [--every SECONDS]";
    let (mut words, mut on, mut every) = (vec![], None, None);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--on" => on = Some(it.next().ok_or(USAGE)?.clone()),
            "--every" => {
                let n = it.next().and_then(|n| n.parse().ok()).filter(|n| *n >= 10);
                every = Some(n.ok_or("--every needs at least 10 seconds")?);
            }
            _ => words.push(a.clone()),
        }
    }
    let (what, rest) = words.split_first().ok_or(USAGE)?;
    let p = if config::valid_name(what) {
        let f = config::home().join("addons").join(what).join("panel.toml");
        let s = std::fs::read_to_string(&f).map_err(|e| format!("{}: {e}", f.display()))?;
        toml::from_str(&s).map_err(|e| format!("{}: {e}", f.display()))?
    } else {
        Panel { title: None, url: what.clone(), target: None, every: None }
    };
    let q = rest.join(" ");
    if p.url.contains("{q}") == q.is_empty() {
        return Err(if q.is_empty() { format!("{what} needs words to search for") } else { format!("{what} takes no words") });
    }
    let url = p.url.replace("{q}", &encode(&q));
    let targets: Vec<String> = config::load()?.into_iter().filter(|(_, t)| t.driver.is_none()).map(|(n, _)| n).collect();
    let target = on.or(p.target).unwrap_or("web".into());
    if !targets.contains(&target) {
        return Err(format!("{target:?} is not a browser target; there are {}", targets.join(", ")));
    }
    let name = p.title.unwrap_or_else(|| short(&url));
    let mut st = State {
        title: if q.is_empty() { name } else { format!("{name} / {q}") },
        target,
        targets,
        sections: vec![],
        at: 0,
        top: 0,
        page: None,
        filter: String::new(),
        typing: false,
        busy: false,
        error: String::new(),
        loaded: 0,
        every: every.or(p.every),
    };
    drop(crate::connect()?);

    let (tx, rx) = mpsc::channel();
    let mut term = ratatui::try_init().map_err(|e| e.to_string())?;
    let t = tx.clone();
    std::thread::spawn(move || {
        while let Ok(e) = event::read() {
            if t.send(Msg::Term(e)).is_err() {
                return;
            }
        }
    });
    // A name of its own, so that two panels don't share a tab.
    let agent = format!("show-{}", std::process::id());
    let start = |st: &mut State, job: Job| {
        st.busy = true;
        st.error.clear();
        let (tx, agent, target, url) = (tx.clone(), agent.clone(), st.target.clone(), url.clone());
        std::thread::spawn(move || {
            let _ = tx.send(match job {
                Job::Load => {
                    let r = via(&agent, &target, &["open", &url]).and_then(|_| via(&agent, &target, &["rows", "--json"]));
                    Msg::Rows(target, r.and_then(|s| serde_json::from_str(&s).map_err(|e| e.to_string())))
                }
                Job::Read(u) => {
                    // A tab of its own keeps the list where it was.
                    let r = via(&agent, &target, &["open", &u, "--new"]).and_then(|_| {
                        let t = via(&agent, &target, &["text", "--main"]);
                        let _ = via(&agent, &target, &["close"]);
                        t
                    });
                    Msg::Text(u, r)
                }
            });
        });
    };
    start(&mut st, Job::Load);
    let mut used = vec![st.target.clone()];
    let mut last = Instant::now();
    let end = loop {
        if let Err(e) = term.draw(|f| draw(f.buffer_mut(), &mut st)) {
            break Err(e.to_string());
        }
        let m = rx.recv_timeout(Duration::from_millis(if st.busy { 120 } else { 1000 }));
        match m {
            Ok(Msg::Term(t)) => match st.input(&t) {
                Do::Quit => break Ok(()),
                Do::Load => {
                    if !used.contains(&st.target) {
                        used.push(st.target.clone());
                    }
                    last = Instant::now();
                    start(&mut st, Job::Load);
                }
                Do::Read(u) => start(&mut st, Job::Read(u)),
                Do::Open(u) => {
                    let bin = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
                    let r = Command::new(bin).arg(u).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
                    if let Err(e) = r {
                        st.error = format!("{bin}: {e}");
                    }
                }
                Do::Nothing => {}
            },
            // An answer from a target that is no longer the chosen one is dropped.
            Ok(Msg::Rows(t, r)) if t == st.target => {
                st.busy = false;
                match r {
                    Ok(s) => st.fill(s),
                    Err(e) => st.error = e,
                }
            }
            Ok(Msg::Rows(..)) => {}
            Ok(Msg::Text(u, r)) => {
                st.busy = false;
                match r {
                    Ok(t) => {
                        let title = st.rows().iter().find(|r| r.url == u).map_or(u, |r| r.title.clone());
                        st.page = Some((title, t, 0));
                    }
                    Err(e) => st.error = e,
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => break Ok(()),
        }
        if st.every.is_some_and(|n| last.elapsed().as_secs() >= n) && !st.busy && st.page.is_none() {
            last = Instant::now();
            start(&mut st, Job::Load);
        }
    };
    ratatui::restore();
    for t in used {
        // One close for the list, and one for an article that was still loading.
        while via(&agent, &t, &["close"]).is_ok_and(|s| s != "ok no tabs left") {}
    }
    end
}

/// Runs one command and returns its answer without the prefix that errors carry.
fn via(agent: &str, target: &str, args: &[&str]) -> Result<String, String> {
    let args = args.iter().map(|a| a.to_string()).collect();
    let req = Request::Run { agent: agent.into(), target: target.into(), args, session: None, run: None };
    let r = crate::ask(crate::connect()?, &req)?;
    if r.code == 0 { Ok(r.out) } else { Err(r.out.trim_start_matches("error: ").into()) }
}

fn encode(s: &str) -> String {
    let keep = |b: u8| b.is_ascii_alphanumeric() || b"-_.~".contains(&b);
    s.bytes().map(|b| if keep(b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn short(u: &str) -> String {
    let u = u.split_once("://").map_or(u, |(_, r)| r);
    u.split(['?', '#']).next().unwrap_or(u).trim_end_matches('/').trim_start_matches("www.").into()
}

fn clean(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// The number in a price such as "1 250,50 €".
fn amount(s: &str) -> Option<f64> {
    let s: String = s.chars().filter(|c| c.is_ascii_digit() || *c == ',' || *c == '.').collect();
    // The last mark splits off the cents only when one or two digits follow it.
    let cut = s.rfind([',', '.']).filter(|i| (1..=2).contains(&(s.len() - i - 1)));
    let (whole, cents) = cut.map_or((s.as_str(), "0"), |i| (&s[..i], &s[i + 1..]));
    let whole: String = whole.chars().filter(char::is_ascii_digit).collect();
    if whole.is_empty() {
        return None;
    }
    format!("{whole}.{cents}").parse().ok()
}

enum Do {
    Nothing,
    Quit,
    Load,
    Read(String),
    Open(String),
}

impl State {
    fn fill(&mut self, s: Vec<Section>) {
        let old = self.rows().get(self.at).map(|r| r.url.clone());
        self.sections = s;
        for s in &mut self.sections {
            s.name = clean(&s.name);
            for r in &mut s.rows {
                for f in [&mut r.title, &mut r.price, &mut r.time].into_iter().chain(&mut r.more) {
                    *f = clean(f);
                }
            }
        }
        self.at = old.and_then(|u| self.rows().iter().position(|r| r.url == u)).unwrap_or(0);
        self.loaded = chrono::Utc::now().timestamp_millis();
    }

    fn hit(&self, r: &Row) -> bool {
        let f = self.filter.to_lowercase();
        f.is_empty() || r.title.to_lowercase().contains(&f) || r.more.iter().any(|m| m.to_lowercase().contains(&f))
    }

    fn rows(&self) -> Vec<&Row> {
        self.sections.iter().flat_map(|s| &s.rows).filter(|r| self.hit(r)).collect()
    }

    fn input(&mut self, t: &Term) -> Do {
        let Term::Key(k) = t else { return Do::Nothing };
        if k.kind == KeyEventKind::Release {
            return Do::Nothing;
        }
        if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
            return Do::Quit;
        }
        if self.typing {
            match k.code {
                KeyCode::Enter => self.typing = false,
                KeyCode::Esc => (self.typing, self.filter) = (false, String::new()),
                KeyCode::Backspace => drop(self.filter.pop()),
                KeyCode::Char(c) => self.filter.push(c),
                _ => {}
            }
            self.at = 0;
            return Do::Nothing;
        }
        let step: isize = match k.code {
            KeyCode::Char('j') | KeyCode::Down => 1,
            KeyCode::Char('k') | KeyCode::Up => -1,
            KeyCode::PageDown | KeyCode::Char(' ') => 15,
            KeyCode::PageUp => -15,
            KeyCode::Char('g') | KeyCode::Home => isize::MIN / 2,
            KeyCode::Char('G') | KeyCode::End => isize::MAX / 2,
            _ => 0,
        };
        if let Some((_, _, at)) = &mut self.page {
            match k.code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Backspace | KeyCode::Left => self.page = None,
                _ => *at = at.saturating_add_signed(step),
            }
            return Do::Nothing;
        }
        self.at = self.at.saturating_add_signed(step).min(self.rows().len().saturating_sub(1));
        let url = self.rows().get(self.at).map(|r| r.url.clone());
        match k.code {
            KeyCode::Char('q') => return Do::Quit,
            KeyCode::Esc => self.filter.clear(),
            KeyCode::Char('/') => self.typing = true,
            KeyCode::Char('r') if !self.busy => return Do::Load,
            KeyCode::Char('t') if self.targets.len() > 1 => {
                let i = self.targets.iter().position(|t| *t == self.target).unwrap_or(0);
                self.target = self.targets[(i + 1) % self.targets.len()].clone();
                return Do::Load;
            }
            KeyCode::Enter | KeyCode::Right if !self.busy => return url.map_or(Do::Nothing, Do::Read),
            KeyCode::Char('o') => return url.map_or(Do::Nothing, Do::Open),
            _ => {}
        }
        Do::Nothing
    }
}

fn draw(b: &mut Buffer, s: &mut State) {
    let a = b.area;
    b.set_style(a, Style::new().bg(NIGHT).fg(SNOW));
    if a.width < 30 || a.height < 6 {
        put(b, 0, 0, a.width, "via needs a bigger pane", fg(FOG));
        return;
    }
    let x = put(b, 1, 0, 4, "VIA", bold(EMBER));
    let x = put(b, x, 0, 3, " / ", fg(FOG));
    let now = chrono::Utc::now().timestamp_millis();
    let state = match (s.busy, s.loaded) {
        (true, _) => format!("{} loading on {} ", ["◐", "◓", "◑", "◒"][(now / 120).rem_euclid(4) as usize], s.target),
        (_, 0) => format!("○ {} ", s.target),
        (_, t) => format!("● {} {} ", s.target, clock(t, "%H:%M")),
    };
    let r = put_right(b, a.width, 0, &state, fg(if s.busy { WARN } else { OK }));
    put(b, x, 0, r.saturating_sub(x + 1), &s.title, bold(SNOW));
    let body = Rect { y: 2, height: a.height - 3, ..a };
    let foot = a.height - 1;
    if let Some((title, text, at)) = &mut s.page {
        article(b, body, title, text, at);
        put(b, 1, foot, a.width - 1, "j/k scroll  esc back", fg(FOG));
        return;
    }
    if !s.error.is_empty() {
        put(b, 1, foot, a.width - 1, &format!("✖ {}", clean(&s.error)), fg(crate::ui::CRIT));
    } else if s.typing || !s.filter.is_empty() {
        put(b, 1, foot, a.width - 1, &format!("/{}{}", s.filter, if s.typing { "▏" } else { "   esc clear" }), fg(EMBER));
    } else {
        put(b, 1, foot, a.width - 1, "enter read  o browser  / filter  t target  r refresh  q quit", fg(FOG));
    }
    if s.sections.is_empty() {
        let m = if s.busy { "Taking the page apart…" } else { "No lists on this page. Try: via TARGET text" };
        put(b, 1, 2, a.width - 2, m, fg(FOG));
        return;
    }
    let prices: Vec<f64> = s.rows().iter().filter_map(|r| amount(&r.price)).collect();
    // A page where most rows have a price gets the market template, others the news template.
    let market = prices.len() * 2 > s.rows().len();
    let used = if market && body.height > 14 { market_top(b, body, prices) } else { 0 };
    let body = Rect { y: body.y + used, height: body.height - used, ..body };
    lists(b, body, s, market);
}

/// How many, how much, and how the prices spread.
fn market_top(b: &mut Buffer, a: Rect, mut p: Vec<f64>) -> u16 {
    p.sort_by(f64::total_cmp);
    let i = panel(b, Rect { height: 5, ..a }, "Prices", "", false);
    let pick = |q: usize| p[(p.len() - 1) * q / 100];
    let mut x = i.x;
    for (n, l) in [(p.len() as f64, "priced"), (p[0], "lowest"), (pick(50), "median"), (p[p.len() - 1], "highest")] {
        put(b, x, i.y, 10, &format!("{n:.0}"), bold(SNOW));
        put(b, x, i.y + 1, 10, l, fg(FOG));
        x += 11;
    }
    // Up to the 95th percentile, because one odd price would flatten the rest.
    let (low, high) = (p[0], pick(95).max(p[0] + 1.0));
    let w = i.right().saturating_sub(x + 1).min(60) as usize;
    if w >= 12 {
        let mut bins = vec![0usize; w];
        for v in p.iter().filter(|v| **v <= high) {
            bins[(((v - low) / (high - low)) * (w - 1) as f64) as usize] += 1;
        }
        let max = *bins.iter().max().unwrap_or(&1);
        for (n, c) in bins.iter().enumerate().filter(|(_, c)| **c > 0) {
            let h = (c * 24).div_ceil(max.max(1));
            for r in 0..3 {
                let part = h.saturating_sub(r * 8).min(8);
                if part > 0 {
                    put(b, x + n as u16, i.y + 2 - r as u16, 1, crate::ui::BLOCKS[part - 1], fg(EMBER));
                }
            }
        }
        put(b, x, i.y + 3, 12, &format!("{low:.0}"), fg(FOG));
        put_right(b, x + w as u16, i.y + 3, &format!("{high:.0}"), fg(FOG));
    }
    6
}

fn lists(b: &mut Buffer, a: Rect, s: &mut State, market: bool) {
    enum Line<'a> {
        Head(&'a str, usize),
        Item(usize, &'a Row),
        Gap,
    }
    let mut lines = vec![];
    let (mut n, mut chosen) = (0, 0);
    for sec in &s.sections {
        let rows: Vec<_> = sec.rows.iter().filter(|r| s.hit(r)).collect();
        if rows.is_empty() {
            continue;
        }
        if !lines.is_empty() {
            lines.push(Line::Gap);
        }
        lines.push(Line::Head(&sec.name, rows.len()));
        for r in rows {
            if n == s.at {
                chosen = lines.len();
            }
            lines.push(Line::Item(n, r));
            n += 1;
        }
    }
    let h = a.height as usize;
    let first = if s.at == 0 { 0 } else { chosen };
    s.top = s.top.min(first).max((chosen + 1).saturating_sub(h)).min(lines.len().saturating_sub(h));
    let time = s.sections.iter().flat_map(|s| &s.rows).map(|r| r.time.chars().count()).max().unwrap_or(0).min(10) as u16;
    let price = s.sections.iter().flat_map(|s| &s.rows).map(|r| r.price.chars().count()).max().unwrap_or(0).min(12) as u16;
    for (l, y) in lines.iter().skip(s.top).zip(a.y..a.bottom()) {
        let all = Rect { y, height: 1, ..a };
        match l {
            Line::Gap => {}
            Line::Head(name, n) => {
                b.set_style(all, Style::new().bg(ICE));
                let r = put_right(b, a.right() - 1, y, &n.to_string(), fg(FOG));
                put(b, a.x + 2, y, r.saturating_sub(a.x + 3), name, bold(SNOW));
            }
            Line::Item(n, r) => {
                let on = *n == s.at;
                b.set_style(all, Style::new().bg(if on { RIDGE } else { ICE }));
                put(b, a.x, y, 1, if on { "▌" } else { " " }, fg(EMBER));
                let mut x = a.x + 2;
                if market {
                    put_right(b, x + price, y, &r.price, bold(OK));
                    x += price + 2;
                } else if time > 0 {
                    put_right(b, x + time, y, &r.time, fg(FOG));
                    x += time + 2;
                }
                let mut more = r.more.clone();
                if market && !r.time.is_empty() {
                    more.push(r.time.clone());
                }
                let more = more.join(" · ");
                // The details get what the title leaves, up to a third in a wide pane.
                let room = if a.width >= 90 { a.width / 3 } else { 0 };
                let end = if room > 0 {
                    put(b, a.right() - room - 1, y, room, &more, fg(FOG));
                    a.right() - room - 2
                } else {
                    a.right() - 1
                };
                put(b, x, y, end.saturating_sub(x), &r.title, if on { bold(SNOW) } else { fg(SNOW) });
            }
        }
    }
}

fn article(b: &mut Buffer, a: Rect, title: &str, text: &str, at: &mut usize) {
    let i = panel(b, a, title, "", true);
    let w = (i.width as usize).min(88);
    let lines = wrap(text, w);
    *at = (*at).min(lines.len().saturating_sub(i.height as usize - 1));
    for (l, y) in lines.iter().skip(*at).zip(i.y + 1..i.bottom()) {
        put(b, i.x, y, i.width, l, fg(SNOW));
    }
}

fn wrap(text: &str, w: usize) -> Vec<String> {
    use unicode_width::UnicodeWidthStr;
    let mut out = vec![];
    for l in text.lines() {
        let mut now = String::new();
        for word in clean(l).split_whitespace() {
            if !now.is_empty() && now.width() + 1 + word.width() > w {
                out.push(std::mem::take(&mut now));
            }
            if !now.is_empty() {
                now.push(' ');
            }
            now += word;
        }
        out.push(now);
    }
    out.dedup_by(|a, b| a.is_empty() && b.is_empty());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_prices_and_encodes_words() {
        assert_eq!(amount("1 250,50 €"), Some(1250.5));
        assert_eq!(amount("$1,299"), Some(1299.0));
        assert_eq!(amount("799 €"), Some(799.0));
        assert_eq!(amount("Annetaan"), None);
        assert_eq!(encode("lasten sänky"), "lasten%20s%C3%A4nky");
        assert_eq!(wrap("yksi kaksi kolme", 10), ["yksi kaksi", "kolme"]);
    }

    #[test]
    fn draws_any_size() {
        let row = |p: &str| Row { title: "Pitkä otsikko ".repeat(9), url: "https://x.fi/".into(), price: p.into(), time: "12:05".into(), more: vec!["Espoo".into()] };
        for price in ["", "20 €"] {
            let mut s = State {
                title: "tori / x".into(), target: "web".into(), targets: vec!["web".into()], at: 7, top: 0, page: None,
                sections: vec![Section { name: "Lista".into(), rows: (0..30).map(|_| row(price)).collect() }],
                filter: String::new(), typing: false, busy: false, error: String::new(), loaded: 1, every: None,
            };
            for w in (1..200).step_by(23) {
                for h in 1..40 {
                    draw(&mut Buffer::empty(Rect::new(0, 0, w, h)), &mut s);
                }
            }
            s.page = Some(("t".into(), "sana ".repeat(500), 9999));
            draw(&mut Buffer::empty(Rect::new(0, 0, 80, 24)), &mut s);
        }
    }
}
