//! A driver that is a program of its own: one JSON object per line on its standard input and output.
//! The protocol is described in docs/DRIVERS.md.
use crate::browser::Out;
use crate::cdp::lock;
use crate::proto::{AgentInfo, FileOut};
use serde::Deserialize;
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::oneshot;
use tokio::time::timeout;

/// The first line a driver prints.
#[derive(Deserialize)]
struct Hello {
    driver: String,
    #[serde(default)]
    help: String,
    /// Commands whose arguments stay out of the log.
    #[serde(default)]
    secret: Vec<String>,
}

#[derive(Deserialize)]
struct Answer {
    id: u64,
    ok: bool,
    #[serde(default)]
    text: String,
    file: Option<FileOut>,
    view: Option<View>,
}

/// What the overview shows for an agent, until the next one.
#[derive(Deserialize, Clone, Default)]
struct View {
    #[serde(default)]
    title: String,
    #[serde(default, rename = "where")]
    place: String,
    #[serde(default)]
    text: String,
}

type Waiting = Arc<Mutex<HashMap<u64, oneshot::Sender<Answer>>>>;

pub struct Program {
    pub version: String,
    pub help: String,
    secret: Vec<String>,
    stdin: tokio::sync::Mutex<ChildStdin>,
    waiting: Waiting,
    next: AtomicU64,
    dead: Arc<AtomicBool>,
    views: Mutex<BTreeMap<String, View>>,
    child: tokio::sync::Mutex<Child>,
}

impl Program {
    pub async fn start(argv: &[String], env: &BTreeMap<String, String>) -> Result<Arc<Program>, String> {
        let (bin, args) = argv.split_first().ok_or("the driver has no command")?;
        let err = std::fs::File::create(crate::config::home().join("driver.err")).map_err(|e| e.to_string())?;
        let mut child = Command::new(bin)
            .args(args)
            .envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(err)
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("{bin}: {e}"))?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err("the driver has no pipes".into());
        };
        let mut lines = BufReader::new(stdout).lines();
        let first = timeout(Duration::from_secs(10), lines.next_line())
            .await
            .map_err(|_| format!("{bin} said nothing in 10 s"))?
            .map_err(|e| e.to_string())?
            .ok_or(format!("{bin} exited at once; see ~/.via/driver.err"))?;
        let hello: Hello = serde_json::from_str(&first).map_err(|e| format!("{bin}: bad first line: {e}"))?;
        let waiting = Waiting::default();
        let dead = Arc::new(AtomicBool::new(false));
        let (w, d) = (waiting.clone(), dead.clone());
        tokio::spawn(async move {
            while let Ok(Some(l)) = lines.next_line().await {
                let Ok(a) = serde_json::from_str::<Answer>(&l) else { continue };
                if let Some(tx) = lock(&w).remove(&a.id) {
                    let _ = tx.send(a);
                }
            }
            d.store(true, Ordering::SeqCst);
            lock(&w).clear();
        });
        Ok(Arc::new(Program {
            version: hello.driver,
            help: if hello.help.is_empty() { "this driver gives no help".into() } else { hello.help },
            secret: hello.secret,
            stdin: stdin.into(),
            waiting,
            next: AtomicU64::new(1),
            dead,
            views: Mutex::default(),
            child: child.into(),
        }))
    }

    pub fn alive(&self) -> bool {
        !self.dead.load(Ordering::SeqCst)
    }

    pub fn hides(&self, verb: &str) -> bool {
        self.secret.iter().any(|s| s == verb)
    }

    pub async fn run(&self, agent: &str, args: &[String]) -> Result<Out, String> {
        const GONE: &str = "the driver stopped; see ~/.via/driver.err";
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        lock(&self.waiting).insert(id, tx);
        let line = json!({"id": id, "agent": agent, "args": args}).to_string() + "\n";
        let sent = self.stdin.lock().await.write_all(line.as_bytes()).await;
        if sent.is_err() || !self.alive() {
            lock(&self.waiting).remove(&id);
            return Err(GONE.into());
        }
        let a = match timeout(Duration::from_secs(600), rx).await {
            Ok(a) => a.map_err(|_| GONE.to_string())?,
            Err(_) => {
                lock(&self.waiting).remove(&id);
                return Err("the driver gave no answer in 10 min".into());
            }
        };
        let view = a.view.unwrap_or_else(|| {
            let old = lock(&self.views).get(agent).cloned().unwrap_or_default();
            View { title: args.first().cloned().unwrap_or_default(), text: a.text.clone(), ..old }
        });
        lock(&self.views).insert(agent.into(), view);
        if a.ok { Ok(Out { text: a.text, file: a.file }) } else { Err(a.text) }
    }

    pub fn agents(&self) -> Vec<AgentInfo> {
        let info = |(n, v): (&String, &View)| AgentInfo {
            name: n.clone(),
            url: v.place.clone(),
            title: v.title.clone(),
            tabs: 1,
            ..Default::default()
        };
        lock(&self.views).iter().map(info).collect()
    }

    pub fn outline(&self, agent: &str) -> Result<(AgentInfo, String), String> {
        let v = lock(&self.views).get(agent).cloned().ok_or("nothing yet")?;
        let text = if v.text.trim().is_empty() { "(no output)".into() } else { v.text };
        Ok((AgentInfo { name: agent.into(), url: v.place, title: v.title, ..Default::default() }, text))
    }

    pub async fn close(&self) {
        // Closing its input asks a driver to clean up and exit.
        let _ = self.stdin.lock().await.shutdown().await;
        let mut c = self.child.lock().await;
        if timeout(Duration::from_secs(3), c.wait()).await.is_err() {
            let _ = c.kill().await;
        }
    }
}

/// What a target is driven by.
#[derive(Clone)]
pub enum Driver {
    Browser(Arc<crate::browser::Browser>),
    Program(Arc<Program>),
}

macro_rules! each {
    ($self:ident, $d:ident => $e:expr) => {
        match $self {
            Driver::Browser($d) => $e,
            Driver::Program($d) => $e,
        }
    };
}

impl Driver {
    pub async fn start(name: &str, t: &crate::config::Target, fresh: &Arc<tokio::sync::Notify>) -> Result<Driver, String> {
        Ok(match &t.driver {
            Some(argv) => Driver::Program(Program::start(argv, &t.env).await?),
            None => Driver::Browser(crate::browser::Browser::connect(name, t, fresh.clone()).await?),
        })
    }
    pub fn alive(&self) -> bool {
        each!(self, d => d.alive())
    }
    pub fn version(&self) -> String {
        each!(self, d => d.version.clone())
    }
    pub fn agents(&self) -> Vec<AgentInfo> {
        each!(self, d => d.agents())
    }
    pub async fn run(&self, agent: &str, args: &[String]) -> Result<Out, String> {
        each!(self, d => d.run(agent, args).await)
    }
    /// Stops sending pictures until the next view.
    pub async fn rest(&self) {
        if let Driver::Browser(b) = self {
            b.stop_cast().await;
        }
    }
    pub async fn close(&self) {
        each!(self, d => d.close().await)
    }
    pub fn point(&self, agent: &str) -> Option<(u64, f64, f64)> {
        match self {
            Driver::Browser(b) => b.point(agent),
            Driver::Program(_) => None,
        }
    }
    /// The agent's view: what it is, and either a picture or an outline.
    pub async fn view(&self, agent: &str, light: bool) -> Result<(AgentInfo, String, String), String> {
        match self {
            Driver::Browser(b) if !light => b.picture(agent).await.map(|(i, p)| (i, p, String::new())),
            Driver::Browser(b) => {
                b.stop_cast().await;
                b.outline(agent).await.map(|(i, t)| (i, String::new(), t))
            }
            Driver::Program(p) => p.outline(agent).map(|(i, t)| (i, String::new(), t)),
        }
    }
}
