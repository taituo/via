//! `via show`: takes a page apart and draws its lists as a panel, without showing the browser.
use crate::config;
use crate::proto::*;
use crate::ui::{EMBER, FOG, ICE, NIGHT, OK, RIDGE, SNOW, WARN, bold, clock, fg, panel, put, put_right};
use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{self, Event as Term, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::style::Style;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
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
    /// Its place on the page.
    #[serde(skip)]
    nth: usize,
    /// It was not there the last time this panel was open.
    #[serde(skip)]
    new: bool,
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
    /// The line on a row's page after which the preview starts.
    after: Option<String>,
}

enum Job {
    Load,
    Read(String),
}

/// An answer carries the number of its job, so that one nobody waits for any more is dropped.
enum Msg {
    Term(Term),
    Rows(u64, Result<Vec<Section>, String>),
    Text(u64, String, Result<String, String>),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Sort {
    /// What is new first, then the page's own order.
    New,
    Cheap,
    Dear,
    Recent,
    Name,
}

impl Sort {
    fn label(self) -> &'static str {
        match self {
            Sort::New => "new first",
            Sort::Cheap => "cheapest",
            Sort::Dear => "dearest",
            Sort::Recent => "latest",
            Sort::Name => "name",
        }
    }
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
    sort: Sort,
    preview: bool,
    /// Whether the preview had room when the panel was last drawn.
    beside: bool,
    /// The pages behind the rows, as far as they have been read.
    texts: HashMap<String, Result<String, String>>,
    /// A row to open as soon as its page has been read.
    want: Option<String>,
    reload: bool,
    /// Every address this panel has shown, and those from before it was opened.
    seen: HashSet<String>,
    before: Option<HashSet<String>>,
    after: Option<String>,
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
        Panel { title: None, url: what.clone(), target: None, every: None, after: None }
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
        sort: Sort::New,
        preview: true,
        beside: false,
        texts: HashMap::new(),
        want: None,
        reload: false,
        seen: HashSet::new(),
        before: None,
        after: p.after,
    };
    let memory = memory(&url);
    if let Some(old) = std::fs::read_to_string(&memory).ok().and_then(|s| serde_json::from_str::<HashSet<String>>(&s).ok()) {
        st.seen = old.clone();
        st.before = Some(old);
    }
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
    let mut job = 0;
    let mut start = |st: &mut State, what: Job| {
        job += 1;
        let id = job;
        st.busy = true;
        st.error.clear();
        let (tx, agent, target, url) = (tx.clone(), agent.clone(), st.target.clone(), url.clone());
        std::thread::spawn(move || {
            let _ = tx.send(match what {
                Job::Load => {
                    let r = via(&agent, &target, &["open", &url]).and_then(|_| via(&agent, &target, &["rows", "--json"]));
                    Msg::Rows(id, r.and_then(|s| serde_json::from_str(&s).map_err(|e| e.to_string())))
                }
                Job::Read(u) => {
                    // A tab of its own keeps the list where it was.
                    let r = via(&agent, &target, &["open", &u, "--new"]).and_then(|_| {
                        let t = via(&agent, &target, &["text", "--main"]);
                        let _ = via(&agent, &target, &["close"]);
                        t
                    });
                    Msg::Text(id, u, r)
                }
            });
        });
        id
    };
    let mut now = start(&mut st, Job::Load);
    let mut used = vec![st.target.clone()];
    let mut last = Instant::now();
    let mut moved = Instant::now();
    let end = loop {
        if let Err(e) = term.draw(|f| draw(f.buffer_mut(), &mut st)) {
            break Err(e.to_string());
        }
        let next = if st.busy || moved.elapsed() < REST { 120 } else { 1000 };
        let m = rx.recv_timeout(Duration::from_millis(next));
        match m {
            Ok(Msg::Term(t)) => {
                moved = Instant::now();
                match st.input(&t) {
                    Do::Quit => break Ok(()),
                    Do::Load => {
                        if !used.contains(&st.target) {
                            used.push(st.target.clone());
                        }
                        last = Instant::now();
                        now = start(&mut st, Job::Load);
                    }
                    Do::Open(u) => {
                        let bin = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
                        let r = Command::new(bin).arg(u).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
                        if let Err(e) = r {
                            st.error = format!("{bin}: {e}");
                        }
                    }
                    Do::Nothing => {}
                }
            }
            Ok(Msg::Rows(id, r)) if id == now => {
                st.busy = false;
                match r {
                    Ok(s) => {
                        st.fill(s);
                        if let Err(e) = remember(&memory, &st.seen) {
                            st.error = format!("{}: {e}", memory.display());
                        }
                    }
                    Err(e) => st.error = e,
                }
            }
            Ok(Msg::Text(id, u, r)) => {
                if id == now {
                    st.busy = false;
                }
                if st.texts.len() >= 200 {
                    st.texts.clear();
                }
                st.texts.insert(u, r);
            }
            Ok(Msg::Rows(..)) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => break Ok(()),
        }
        st.open_wanted();
        if st.busy {
            continue;
        }
        let due = st.every.is_some_and(|n| last.elapsed().as_secs() >= n) && st.page.is_none();
        if let Some(u) = st.want.clone() {
            now = start(&mut st, Job::Read(u));
        } else if due || std::mem::take(&mut st.reload) {
            last = Instant::now();
            now = start(&mut st, Job::Load);
        } else if moved.elapsed() >= REST
            && let Some(u) = st.unread()
        {
            now = start(&mut st, Job::Read(u));
        }
    };
    ratatui::restore();
    for t in used {
        // One close for the list, and one for an article that was still loading.
        while via(&agent, &t, &["close"]).is_ok_and(|s| s != "ok no tabs left") {}
    }
    end
}

/// How long a row is chosen before its page is read, so that moving past rows loads nothing.
const REST: Duration = Duration::from_millis(400);

/// Where a panel keeps the addresses it has shown.
fn memory(url: &str) -> PathBuf {
    // FNV-1a, because the name has to stay the same from one version of via to the next.
    let h = url.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    config::home().join("seen").join(format!("{h:016x}.json"))
}

fn remember(f: &std::path::Path, seen: &HashSet<String>) -> Result<(), String> {
    let dir = f.parent().ok_or("no folder")?;
    let new = f.with_extension(format!("{}.new", std::process::id()));
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    std::fs::write(&new, serde_json::to_string(seen).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    std::fs::rename(&new, f).map_err(|e| e.to_string())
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

/// Roughly how many minutes ago "56 min", "1 t", "12:05", "eilen" or "24.12." was.
fn age(s: &str, now: chrono::NaiveDateTime) -> Option<i64> {
    use chrono::{Datelike, Timelike};
    let s = s.to_lowercase();
    let n: Vec<i64> = s.split(|c: char| !c.is_ascii_digit()).filter_map(|p| p.parse().ok()).collect();
    let today = i64::from(now.hour() * 60 + now.minute());
    let days = if s.starts_with("eilen") || s.starts_with("yesterday") { 1 } else { 0 };
    if days == 1 || s.starts_with("tänään") || s.starts_with("today") {
        return Some(days * 1440 + if let [h, m, ..] = n[..] { today - h * 60 - m } else { 0 });
    }
    let unit: String = s.chars().filter(|c| c.is_alphabetic()).collect();
    if unit.is_empty() {
        if s.matches('.').count() == 2 {
            let (d, m) = (*n.first()?, *n.get(1)?);
            let year = n.get(2).map_or(now.year(), |y| if *y < 100 { 2000 + *y as i32 } else { *y as i32 });
            let on = |y| chrono::NaiveDate::from_ymd_opt(y, m as u32, d as u32);
            // Without a year, a date still to come is last year's.
            let day = on(year).filter(|d| n.len() > 2 || *d <= now.date()).or_else(|| on(year - 1))?;
            return Some((now.date() - day).num_days() * 1440);
        }
        let [h, m] = n[..] else { return None };
        return Some((today - h * 60 - m).rem_euclid(1440));
    }
    let unit = unit.trim_end_matches("ago");
    let each = match unit {
        "s" | "second" | "seconds" => 0,
        "m" | "min" | "minute" | "minutes" => 1,
        "t" | "h" | "hour" | "hours" => 60,
        "d" | "pv" | "day" | "days" => 1440,
        "vk" | "week" | "weeks" => 7 * 1440,
        "kk" | "month" | "months" => 30 * 1440,
        "year" | "years" => 365 * 1440,
        _ => return None,
    };
    Some(n.first()? * each)
}

enum Do {
    Nothing,
    Quit,
    Load,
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
        let before = self.before.as_ref();
        for (n, r) in self.sections.iter_mut().flat_map(|s| &mut s.rows).enumerate() {
            (r.nth, r.new) = (n, before.is_some_and(|b| !b.contains(&r.url)));
            self.seen.insert(r.url.clone());
        }
        // The first time a panel is open, only what a refresh brings is new.
        if self.before.is_none() && !self.seen.is_empty() {
            self.before = Some(self.seen.clone());
        }
        self.order();
        self.at = old.and_then(|u| self.rows().iter().position(|r| r.url == u)).unwrap_or(0);
        self.loaded = chrono::Utc::now().timestamp_millis();
    }

    fn order(&mut self) {
        let (sort, now) = (self.sort, chrono::Local::now().naive_local());
        for s in &mut self.sections {
            s.rows.sort_by(|a, b| {
                // What has no price or time comes last, whichever way the rest goes.
                let price = |r: &Row, down: f64| amount(&r.price).map_or(f64::INFINITY, |p| p * down);
                match sort {
                    Sort::New => b.new.cmp(&a.new),
                    Sort::Cheap => price(a, 1.0).total_cmp(&price(b, 1.0)),
                    Sort::Dear => price(a, -1.0).total_cmp(&price(b, -1.0)),
                    Sort::Recent => age(&a.time, now).unwrap_or(i64::MAX).cmp(&age(&b.time, now).unwrap_or(i64::MAX)),
                    Sort::Name => a.title.to_lowercase().cmp(&b.title.to_lowercase()),
                }
                .then(a.nth.cmp(&b.nth))
            });
        }
    }

    /// The orders that make sense for these rows.
    fn sorts(&self) -> Vec<Sort> {
        let rows = || self.sections.iter().flat_map(|s| &s.rows);
        let mut v = vec![Sort::New];
        if rows().any(|r| amount(&r.price).is_some()) {
            v.extend([Sort::Cheap, Sort::Dear]);
        }
        if rows().any(|r| !r.time.is_empty()) {
            v.push(Sort::Recent);
        }
        v.push(Sort::Name);
        v
    }

    /// The chosen row's address, if its preview shows and its page has not been read.
    fn unread(&self) -> Option<String> {
        let u = &self.rows().get(self.at)?.url;
        (self.preview && self.beside && self.page.is_none() && !self.texts.contains_key(u)).then(|| u.clone())
    }

    fn open_wanted(&mut self) {
        let Some(r) = self.want.as_ref().and_then(|u| self.texts.get(u)).cloned() else { return };
        let u = self.want.take().unwrap_or_default();
        match r {
            Ok(t) => {
                let title = self.rows().iter().find(|r| r.url == u).map_or(u, |r| r.title.clone());
                self.page = Some((title, t, 0));
            }
            Err(e) => {
                self.texts.remove(&u);
                self.error = e;
            }
        }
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
            KeyCode::Char('r') => self.reload = true,
            KeyCode::Char('p') => self.preview = !self.preview,
            KeyCode::Char('s') => {
                let v = self.sorts();
                self.sort = v[v.iter().position(|s| *s == self.sort).map_or(0, |i| (i + 1) % v.len())];
                self.order();
                self.at = 0;
            }
            KeyCode::Char('t') if self.targets.len() > 1 => {
                let i = self.targets.iter().position(|t| *t == self.target).unwrap_or(0);
                self.target = self.targets[(i + 1) % self.targets.len()].clone();
                return Do::Load;
            }
            KeyCode::Enter | KeyCode::Right => self.want = url,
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
    let x = put(b, x, 0, r.saturating_sub(x + 1), &s.title, bold(SNOW));
    let fresh = s.sections.iter().flat_map(|s| &s.rows).filter(|r| r.new).count();
    if fresh > 0 {
        put(b, x + 2, 0, r.saturating_sub(x + 3), &format!("● {fresh} new"), bold(EMBER));
    }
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
        put(b, 1, foot, a.width - 1, &format!("s sort: {}  enter read  o browser  p preview  / filter  t target  r refresh  q quit", s.sort.label()), fg(FOG));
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
    // The preview goes beside the list in a wide pane and below it in a tall one.
    let (mut list, mut side) = (body, Rect::default());
    if body.width >= 100 {
        list.width = body.width * 3 / 5;
        side = Rect { x: body.x + list.width + 1, width: body.width - list.width - 1, ..body };
    } else if body.height >= 20 {
        list.height = body.height * 3 / 5;
        side = Rect { y: body.y + list.height + 1, height: body.height - list.height - 1, ..body };
    }
    s.beside = side.height > 0;
    if s.preview && s.beside {
        peek(b, side, s);
        lists(b, list, s, market);
    } else {
        lists(b, body, s, market);
    }
}

/// The chosen row in full, with the start of the page behind it.
fn peek(b: &mut Buffer, a: Rect, s: &State) {
    let rows = s.rows();
    let Some(r) = rows.get(s.at) else { return };
    let i = panel(b, a, "Preview", "", false);
    let w = (i.width as usize).min(88);
    let facts: Vec<&str> = [r.price.as_str(), &r.time].into_iter().chain(r.more.iter().map(String::as_str)).filter(|f| !f.is_empty()).collect();
    let mut lines: Vec<(String, Style)> = wrap(&r.title, w).into_iter().map(|l| (l, bold(SNOW))).collect();
    lines.extend(wrap(&facts.join(" · "), w).into_iter().map(|l| (l, fg(OK))));
    lines.push((String::new(), fg(FOG)));
    match s.texts.get(&r.url) {
        // What stands before the title on the page is seldom about the row, and the title is already there.
        Some(Ok(t)) => {
            let line = |want: &str, within| t.lines().take(within).position(|l| clean(l).trim() == want).map(|n| n + 1);
            let at = s.after.as_ref().and_then(|a| line(a, usize::MAX)).or_else(|| line(&r.title, 30)).unwrap_or(0);
            let rest: Vec<&str> = t.lines().skip(at).filter(|l| !l.trim().is_empty()).collect();
            lines.extend(wrap(&rest.join("\n"), w).into_iter().map(|l| (l, fg(SNOW))));
        }
        Some(Err(e)) => lines.extend(wrap(e, w).into_iter().map(|l| (l, fg(WARN)))),
        None => lines.push(("Reading the page…".into(), fg(FOG))),
    }
    for ((l, st), y) in lines.iter().zip(i.y..i.bottom()) {
        put(b, i.x, y, i.width, l, *st);
    }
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
                if r.new {
                    put(b, a.x + 1, y, 1, "●", bold(EMBER));
                }
                let mut x = a.x + 3;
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
    fn sorts_and_marks_what_is_new() {
        let row = |t: &str, p: &str, w: &str| Row { title: t.into(), url: format!("https://x.fi/{t}"), price: p.into(), time: w.into(), ..Row::default() };
        let page = || vec![Section { name: String::new(), rows: vec![row("b", "300 €", "2 t"), row("c", "", ""), row("a", "1 200 €", "5 min")] }];
        let mut s = State {
            title: String::new(), target: "web".into(), targets: vec![], sections: vec![], at: 0, top: 0, page: None,
            filter: String::new(), typing: false, busy: false, error: String::new(), loaded: 0, every: None,
            sort: Sort::New, preview: true, beside: true, texts: HashMap::new(), want: None, reload: false,
            seen: HashSet::new(), before: None, after: None,
        };
        let names = |s: &State| s.rows().iter().map(|r| r.title.clone()).collect::<String>();
        s.fill(page());
        assert_eq!(names(&s), "bca");
        assert!(s.rows().iter().all(|r| !r.new));
        let mut more = page();
        more[0].rows.push(row("d", "50 €", "1 min"));
        s.fill(more);
        assert_eq!(names(&s), "dbca");
        let key = |c| Term::Key(KeyCode::Char(c).into());
        for want in ["dbac", "abdc", "dabc", "abcd", "dbca"] {
            s.input(&key('s'));
            assert_eq!(names(&s), want, "{:?}", s.sort);
        }
        assert_eq!(s.unread().as_deref(), Some("https://x.fi/d"));
        s.input(&Term::Key(KeyCode::Enter.into()));
        s.texts.insert("https://x.fi/d".into(), Ok("teksti".into()));
        s.open_wanted();
        assert_eq!(s.page, Some(("d".into(), "teksti".into(), 0)));
        let now = chrono::NaiveDate::from_ymd_opt(2026, 1, 2).and_then(|d| d.and_hms_opt(12, 0, 0)).unwrap();
        for (t, m) in [("56 min", 56), ("1 t", 60), ("2 hours ago", 120), ("11:30", 30), ("eilen", 1440), ("31.12.", 2880), ("24.12.2025", 9 * 1440)] {
            assert_eq!(age(t, now), Some(m), "{t}");
        }
    }

    #[test]
    fn draws_any_size() {
        let row = |p: &str| Row { title: "Pitkä otsikko ".repeat(9), url: "https://x.fi/".into(), price: p.into(), time: "12:05".into(), more: vec!["Espoo".into()], nth: 0, new: p.is_empty() };
        for price in ["", "20 €"] {
            let mut s = State {
                title: "tori / x".into(), target: "web".into(), targets: vec!["web".into()], at: 7, top: 0, page: None,
                sections: vec![Section { name: "Lista".into(), rows: (0..30).map(|_| row(price)).collect() }],
                filter: String::new(), typing: false, busy: false, error: String::new(), loaded: 1, every: None,
                sort: Sort::New, preview: true, beside: false, texts: HashMap::new(), want: None, reload: false,
                seen: HashSet::new(), before: None, after: None,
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
