//! The long-lived part: keeps browsers connected, runs commands and tells watchers what happens.
use crate::browser::Out;
use crate::cdp::lock;
use crate::config::{self, Target};
use crate::program::Driver;
use crate::proto::*;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{Notify, broadcast};

const HISTORY: usize = 500;

#[derive(Default)]
struct Slot {
    browser: tokio::sync::Mutex<Option<Driver>>,
    /// What the overview shows: readable while a connection is being made.
    shown: Mutex<(String, Option<Driver>)>,
}

struct Daemon {
    slots: Mutex<HashMap<String, Arc<Slot>>>,
    history: Mutex<VecDeque<Entry>>,
    next: AtomicU64,
    events: broadcast::Sender<Arc<str>>,
    latest: Mutex<Option<(String, String)>>,
    focus: Mutex<Option<(String, String)>>,
    light: AtomicBool,
    /// Wakes the picture loop when something happened or a watcher arrived.
    fresh: Arc<Notify>,
    last_picture: Mutex<String>,
    stop: Notify,
    /// Runs in progress, with what stops them.
    runs: Mutex<HashMap<u64, Arc<Notify>>>,
}

pub async fn serve() -> Result<(), String> {
    config::prepare().map_err(|e| e.to_string())?;
    let lock_file = std::fs::File::create(config::home().join("daemon.lock")).map_err(|e| e.to_string())?;
    if lock_file.try_lock().is_err() {
        return Err("a daemon is already running".into());
    }
    let path = config::socket();
    if UnixStream::connect(&path).await.is_ok() {
        return Err(format!("something already answers at {}", path.display()));
    }
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let d = Arc::new(Daemon {
        slots: Mutex::default(),
        history: Mutex::default(),
        next: AtomicU64::new(1),
        events: broadcast::channel(256).0,
        latest: Mutex::default(),
        focus: Mutex::default(),
        light: AtomicBool::new(false),
        fresh: Arc::default(),
        last_picture: Mutex::default(),
        stop: Notify::new(),
        runs: Mutex::default(),
    });
    tokio::spawn(d.clone().pictures());
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|e| e.to_string())?;
    loop {
        tokio::select! {
            c = listener.accept() => if let Ok((c, _)) = c {
                tokio::spawn(d.clone().client(c));
            },
            () = d.stop.notified() => break,
            _ = term.recv() => break,
        }
    }
    let _ = std::fs::remove_file(&path);
    Ok(())
}

impl Daemon {
    async fn client(self: Arc<Self>, c: UnixStream) {
        let (r, mut w) = c.into_split();
        let mut lines = BufReader::new(r).lines();
        let Ok(Some(line)) = lines.next_line().await else { return };
        let resp = match serde_json::from_str::<Request>(&line) {
            Ok(Request::Run { agent, target, args, session, run }) => {
                self.run(agent, target, args, session, run).await
            }
            Ok(Request::Begin { agent, name, args }) => return self.whole(agent, name, args, lines, w).await,
            Ok(Request::Watch) => return self.watch(lines, w).await,
            Ok(Request::Stop) => {
                let slots: Vec<_> = lock(&self.slots).values().cloned().collect();
                for s in slots {
                    let b = lock(&s.shown).1.take();
                    if let Some(b) = b {
                        b.close().await;
                    }
                }
                Response { out: "ok".into(), ..Default::default() }
            }
            Ok(Request::Halt { run }) => match self.halt(run) {
                true => Response { out: "ok".into(), ..Default::default() },
                false => fail(1, "no such run in progress"),
            },
            Ok(Request::Focus { .. } | Request::End { .. } | Request::Hand { .. }) => fail(2, "this needs a connection of its own"),
            Err(e) => fail(2, &format!("bad request: {e}")),
        };
        let stop = matches!(serde_json::from_str(&line), Ok(Request::Stop));
        let mut s = serde_json::to_string(&resp).unwrap_or_default();
        s.push('\n');
        let _ = w.write_all(s.as_bytes()).await;
        if stop {
            self.stop.notify_one();
        }
    }

    /// Does what a person does in the window. Clicks and keys such as Enter are logged, typed text is not.
    async fn hand(&self, (target, agent): (String, String), hand: Hand) {
        let slot = lock(&self.slots).get(&target).cloned();
        let Some(Driver::Browser(b)) = slot.and_then(|s| lock(&s.shown).1.clone()) else { return };
        let start = Instant::now();
        let r = b.hand(&agent, &hand).await;
        let cmd = match &hand {
            Hand::Click { .. } => format!("click on {agent}'s page"),
            Hand::Key { key } if key == "Enter" => format!("key Enter on {agent}'s page"),
            _ if r.is_err() => "input".into(),
            _ => return,
        };
        let e = Entry {
            id: self.next.fetch_add(1, Ordering::Relaxed),
            at: chrono::Utc::now().timestamp_millis(),
            agent: "you".into(),
            target,
            cmd: clean(&cmd, 160),
            status: if r.is_ok() { Status::Ok } else { Status::Err },
            result: r.err().map(|m| clean(&hide_queries(&m), 160)).unwrap_or_default(),
            ms: start.elapsed().as_millis() as u64,
            session: None,
            run: None,
        };
        self.record(&e);
        self.keep(&e);
    }

    fn halt(&self, run: u64) -> bool {
        lock(&self.runs).remove(&run).inspect(|n| n.notify_one()).is_some()
    }

    /// Follows a run from start to end.
    async fn whole(
        self: Arc<Self>,
        agent: String,
        name: String,
        args: usize,
        mut lines: tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
        mut w: tokio::net::unix::OwnedWriteHalf,
    ) {
        let mut e = Entry {
            id: self.next.fetch_add(1, Ordering::Relaxed),
            at: chrono::Utc::now().timestamp_millis(),
            agent: clean(&agent, 24),
            target: RUN.into(),
            // Arguments can be private, so only their number is kept.
            cmd: clean(&name, 60) + &if args > 0 { format!(" ‹{args} args›") } else { String::new() },
            status: Status::Run,
            result: String::new(),
            ms: 0,
            session: None,
            run: None,
        };
        let halt = Arc::new(Notify::new());
        lock(&self.runs).insert(e.id, halt.clone());
        self.record(&e);
        let start = Instant::now();
        let _ = w.write_all(format!("{}\n", e.id).as_bytes()).await;
        let mut halted = false;
        let code = loop {
            tokio::select! {
                () = halt.notified(), if !halted => {
                    halted = true;
                    let _ = w.write_all(b"halt\n").await;
                }
                l = lines.next_line() => break match l.ok().flatten().map(|l| serde_json::from_str(&l)) {
                    Some(Ok(Request::End { code })) => Some(code),
                    _ => None,
                },
            }
        };
        lock(&self.runs).remove(&e.id);
        let steps = lock(&self.history).iter().filter(|x| x.run == Some(e.id)).count();
        e.ms = start.elapsed().as_millis() as u64;
        (e.status, e.result) = match code {
            _ if halted => (Status::Err, format!("stopped after {steps} steps")),
            Some(0) => (Status::Ok, format!("{steps} steps")),
            Some(c) => (Status::Err, format!("exit {c} after {steps} steps")),
            None => (Status::Err, format!("cut off after {steps} steps")),
        };
        self.record(&e);
        self.keep(&e);
    }

    async fn watch(
        self: Arc<Self>,
        mut lines: tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
        mut w: tokio::net::unix::OwnedWriteHalf,
    ) {
        // In a task of its own, one after another, so that a slow page doesn't hold up the pictures.
        let (hands, mut todo) = tokio::sync::mpsc::unbounded_channel();
        let d = self.clone();
        tokio::spawn(async move {
            while let Some((on, hand)) = todo.recv().await {
                d.hand(on, hand).await;
            }
        });
        let mut rx = self.events.subscribe();
        let mut smooth = Smooth(false);
        // For a watcher that isn't smooth: when the last picture went out, and the one that waits.
        let (mut sent, mut held) = (Instant::now(), None::<String>);
        let mut first: Vec<Event> = lock(&self.history).iter().cloned().map(Event::Entry).collect();
        first.push(Event::Targets { list: self.targets() });
        for e in first {
            if w.write_all(line(&e).as_bytes()).await.is_err() {
                return;
            }
        }
        lock(&self.last_picture).clear();
        self.fresh.notify_one();
        loop {
            tokio::select! {
                l = lines.next_line() => match l {
                    Ok(Some(l)) => match serde_json::from_str(&l) {
                        Ok(Request::Focus { on, light, smooth: s }) => {
                            smooth.set(s);
                            self.light.store(light, Ordering::Relaxed);
                            *lock(&self.focus) = on;
                            lock(&self.last_picture).clear();
                            self.fresh.notify_one();
                        }
                        Ok(Request::Halt { run }) => drop(self.halt(run)),
                        Ok(Request::Hand { on, hand }) => drop(hands.send((on, hand))),
                        _ => {}
                    },
                    _ => return,
                },
                _ = tokio::time::sleep_until((sent + THIN).into()), if held.is_some() => {
                    let e = held.take().unwrap_or_default();
                    sent = Instant::now();
                    if w.write_all(e.as_bytes()).await.is_err() { return }
                },
                e = rx.recv() => match e {
                    Ok(e) if !smooth.0 && e.starts_with("{\"ev\":\"frame\"") && sent.elapsed() < THIN => held = Some(e.to_string()),
                    Ok(e) => {
                        if e.starts_with("{\"ev\":\"frame\"") {
                            (sent, held) = (Instant::now(), None);
                        }
                        if w.write_all(e.as_bytes()).await.is_err() {
                            return;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {}
                    Err(_) => return,
                },
            }
        }
    }

    fn send(&self, e: &Event) {
        let _ = self.events.send(line(e).into());
    }

    fn targets(&self) -> Vec<TargetInfo> {
        let conf = config::load().unwrap_or_default();
        let slots = lock(&self.slots);
        conf.into_iter()
            .map(|(name, t)| {
                let (mut state, b) = slots.get(&name).map(|s| lock(&s.shown).clone()).unwrap_or_default();
                if b.as_ref().is_some_and(|b| !b.alive()) {
                    state = "lost".into();
                }
                TargetInfo {
                    place: t.rex.unwrap_or(if t.driver.is_some() { "driver" } else { "local" }.into()),
                    state: if state.is_empty() { "off".into() } else { state },
                    browser: b.as_ref().map(Driver::version).unwrap_or_default(),
                    agents: b.filter(|b| b.alive()).map(|b| b.agents()).unwrap_or_default(),
                    name,
                }
            })
            .collect()
    }

    async fn driver(&self, name: &str, t: &Target) -> Result<Driver, String> {
        let slot = lock(&self.slots).entry(name.into()).or_default().clone();
        let mut b = slot.browser.lock().await;
        if let Some(b) = b.as_ref().filter(|b| b.alive()) {
            return Ok(b.clone());
        }
        *b = None;
        *lock(&slot.shown) = ("starting".into(), None);
        self.send(&Event::Targets { list: self.targets() });
        let r = Driver::start(name, t, &self.fresh).await;
        *lock(&slot.shown) = match &r {
            Ok(b) => ("up".into(), Some(b.clone())),
            Err(_) => ("off".into(), None),
        };
        *b = r.as_ref().ok().cloned();
        r
    }

    async fn run(
        &self,
        agent: String,
        target: String,
        args: Vec<String>,
        session: Option<String>,
        run: Option<u64>,
    ) -> Response {
        if run.is_some_and(|r| !lock(&self.runs).contains_key(&r)) {
            return fail(1, "this run was stopped");
        }
        let conf: BTreeMap<String, Target> = match config::load() {
            Ok(c) => c,
            Err(e) => return fail(2, &e),
        };
        let Some(t) = conf.get(&target) else {
            let known = conf.keys().cloned().collect::<Vec<_>>().join(", ");
            return fail(2, &format!("no target {target:?}; targets: {known}"));
        };
        if args.is_empty() {
            return fail(2, "missing command");
        }
        if args.first().is_some_and(|a| a == "help") && t.driver.is_none() {
            return Response { out: crate::browser::VERBS.into(), ..Default::default() };
        }
        let mut e = Entry {
            id: self.next.fetch_add(1, Ordering::Relaxed),
            at: chrono::Utc::now().timestamp_millis(),
            agent: clean(&agent, 24),
            target: target.clone(),
            // A driver says which of its commands take secrets only once it runs.
            cmd: if t.driver.is_some() { clean(args.first().map_or("", String::as_str), 40) } else { describe(&args) },
            status: Status::Run,
            result: String::new(),
            ms: 0,
            session: session.map(|s| clean(&s, 120)),
            run,
        };
        self.record(&e);
        let start = Instant::now();
        let r = match self.driver(&target, t).await {
            Ok(Driver::Program(p)) if args[0] == "help" => Ok(p.help.clone().into()),
            Ok(Driver::Program(p)) if args[0] == "quit" => {
                p.close().await;
                Ok("ok".to_string().into())
            }
            Ok(d) => {
                if let Driver::Program(p) = &d {
                    let hide = p.hides(&args[0]);
                    e.cmd = if hide { format!("{} ‹hidden›", e.cmd) } else { clean(&args.join(" "), 160) };
                    self.record(&e);
                }
                d.run(&e.agent, &args).await
            }
            Err(m) => Err(m),
        };
        e.ms = start.elapsed().as_millis() as u64;
        (e.status, e.result) = summary(&args, &r);
        *lock(&self.latest) = Some((target, e.agent.clone()));
        self.record(&e);
        self.keep(&e);
        self.send(&Event::Targets { list: self.targets() });
        self.fresh.notify_one();
        match r {
            Ok(o) => Response { code: 0, out: o.text, file: o.file },
            Err(m) => fail(1, &m),
        }
    }

    fn record(&self, e: &Entry) {
        let mut h = lock(&self.history);
        match h.iter_mut().rev().find(|x| x.id == e.id) {
            Some(x) => *x = e.clone(),
            None => h.push_back(e.clone()),
        }
        if h.len() > HISTORY {
            h.pop_front();
        }
        drop(h);
        self.send(&Event::Entry(e.clone()));
    }

    fn keep(&self, e: &Entry) {
        let f = std::fs::OpenOptions::new().append(true).create(true).mode(0o600).open(config::home().join("log.jsonl"));
        if let (Ok(mut f), Ok(s)) = (f, serde_json::to_string(e)) {
            let _ = writeln!(f, "{s}");
        }
    }

    /// Sends pictures of the page in focus, but only while someone watches and only when it changed.
    async fn pictures(self: Arc<Self>) {
        let mut held: (Option<(String, String)>, Instant) = (None, Instant::now());
        loop {
            let _ = tokio::time::timeout(Duration::from_millis(900), self.fresh.notified()).await;
            if self.events.receiver_count() == 0 {
                // Nobody watches, so no browser has to send pictures.
                let up: Vec<_> = lock(&self.slots).values().filter_map(|s| lock(&s.shown).1.clone()).collect();
                for d in up {
                    d.rest().await;
                }
                continue;
            }
            let picked = lock(&self.focus).clone();
            let mut on = picked.clone().or_else(|| lock(&self.latest).clone());
            // With several agents at work, a person needs a moment with each.
            let calm = picked.is_none() && crate::browser::SMOOTH.load(Ordering::Relaxed) > 0;
            if calm && held.0.is_some() && held.0 != on && held.1.elapsed() < DWELL {
                on = held.0.clone();
            } else if held.0 != on {
                held = (on.clone(), Instant::now());
            }
            let Some((target, agent)) = on else { continue };
            let slot = lock(&self.slots).get(&target).cloned();
            let Some(b) = slot.and_then(|s| lock(&s.shown).1.clone()).filter(|b| b.alive()) else { continue };
            let light = self.light.load(Ordering::Relaxed);
            let Ok((i, jpeg, outline)) = b.view(&agent, light).await else {
                held.0 = None;
                continue;
            };
            let point = b.point(&agent);
            {
                let key = format!("{target}/{agent}/{}/{}/{point:?}/{jpeg}{outline}", i.tab, i.url);
                let mut last = lock(&self.last_picture);
                if *last == key {
                    continue;
                }
                *last = key;
            }
            let (tab, url, title) = (i.tab, short_url(&i.url), i.title);
            self.send(&Event::Frame(Frame { target, agent, tab, url, title, jpeg, outline, point }));
            if crate::browser::SMOOTH.load(Ordering::Relaxed) == 0 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

/// How long the window stays with an agent before it follows another.
const DWELL: Duration = Duration::from_secs(3);

/// The least time between two pictures for a watcher that isn't smooth.
const THIN: Duration = Duration::from_millis(250);

/// Counts a smooth watcher for as long as it is connected.
struct Smooth(bool);

impl Smooth {
    fn set(&mut self, on: bool) {
        if on != self.0 {
            self.0 = on;
            let n = &crate::browser::SMOOTH;
            if on { n.fetch_add(1, Ordering::Relaxed) } else { n.fetch_sub(1, Ordering::Relaxed) };
        }
    }
}

impl Drop for Smooth {
    fn drop(&mut self) {
        self.set(false);
    }
}

fn line(e: &Event) -> String {
    let mut s = serde_json::to_string(e).unwrap_or_default();
    s.push('\n');
    s
}

fn fail(code: i32, m: &str) -> Response {
    Response { code, out: format!("error: {m}"), file: None }
}

/// One line without control characters, at most `n` characters long.
fn clean(s: &str, n: usize) -> String {
    let s: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    if s.chars().count() > n { s.chars().take(n - 1).chain(['…']).collect() } else { s }
}

/// Queries and fragments often hold tokens, so the log leaves them out.
pub fn short_url(u: &str) -> String {
    let cut = u.find(['?', '#']).map_or(u, |i| &u[..i]);
    let (scheme, rest) = cut.split_once("://").unwrap_or(("", cut));
    let host_end = rest.find('/').unwrap_or(rest.len());
    let rest = rest[..host_end].rfind('@').map_or(rest, |i| &rest[i + 1..]);
    if scheme.is_empty() { rest.into() } else { format!("{scheme}://{rest}") }
}

fn hide_queries(s: &str) -> String {
    s.split(' ').map(|w| if w.contains("://") { short_url(w) } else { w.into() }).collect::<Vec<_>>().join(" ")
}

/// The command as the log shows it. Typed text may be a password, so only its length is kept.
fn describe(args: &[String]) -> String {
    let s = match args.first().map(String::as_str) {
        Some("type") => {
            let n = args.get(2).map_or(0, |t| t.chars().count());
            let enter = if args.get(3).is_some_and(|a| a == "--enter") { " --enter" } else { "" };
            format!("type {} ‹{n} chars›{enter}", args.get(1).map_or("", String::as_str))
        }
        Some("open") => args.iter().map(|a| short_url(a)).collect::<Vec<_>>().join(" "),
        _ => args.join(" "),
    };
    clean(&s, 160)
}

fn summary(args: &[String], r: &Result<Out, String>) -> (Status, String) {
    let verb = args.first().map_or("", String::as_str);
    match r {
        Err(m) => {
            let typed = args.get(2).filter(|t| verb == "type" && !t.is_empty());
            let m = typed.map_or(m.clone(), |t| m.replace(t.as_str(), "‹…›"));
            (Status::Err, clean(&hide_queries(&m), 160))
        }
        Ok(o) => {
            let s = match verb {
                "snap" => format!("{} elements", o.text.lines().filter(|l| l.starts_with('e')).count()),
                "text" => format!("{} chars", o.text.chars().count()),
                "rows" => format!("{} rows", o.text.matches(if args.iter().any(|a| a == "--json") { "\"title\":" } else { "\n- " }).count()),
                "tabs" => format!("{} tabs", o.text.lines().count()),
                _ => {
                    let first = o.text.split('\n').collect::<Vec<_>>().join(" · ");
                    hide_queries(first.strip_prefix("ok").unwrap_or(&first).trim_start())
                }
            };
            (Status::Ok, clean(&s, 160))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn log_hides_secrets() {
        assert_eq!(describe(&v(&["type", "e1", "hunter2", "--enter"])), "type e1 ‹7 chars› --enter");
        assert_eq!(describe(&v(&["open", "https://me:pw@x.fi/a?token=1#b"])), "open https://x.fi/a");
        let (_, m) = summary(&v(&["type", "e1", "hunter2"]), &Err("no option \"hunter2\"".into()));
        assert_eq!(m, "no option \"‹…›\"");
        let ok = Ok(Out::from("ok nav \"Hi\" https://x.fi/?code=9".to_string()));
        assert_eq!(summary(&v(&["click", "e1"]), &ok).1, "nav \"Hi\" https://x.fi/");
        assert_eq!(clean("a\x1b[31mb\nc", 20), "a [31mb c");
    }
}
