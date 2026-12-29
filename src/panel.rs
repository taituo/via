//! `via panel`: the overview in a window of its own, with the live page, other views, and the steps.
//! It lives as long as its window. The page is served on the loopback only, to whoever has the key.
use crate::config;
use crate::proto::Request;
use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream, UnixStream};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request as Shake, Response as Shaken};

const PAGE: &str = include_str!("panel.html");
const USAGE: &str = "usage: via panel [--view NAME=ADDRESS]... [--no-open]";

/// Everything a request must match.
struct Gate {
    host: String,
    key: String,
    /// How many pages are joined now, and whether one ever was.
    pages: AtomicUsize,
    seen: AtomicBool,
}

pub fn run(args: &[String]) -> Result<(), String> {
    let mut open = true;
    let mut it = args.iter();
    let mut views = load()?;
    let mut changed = false;
    while let Some(a) = it.next() {
        match a.as_str() {
            "--no-open" => open = false,
            "--view" => {
                let (name, url) = it.next().and_then(|v| v.split_once('=')).ok_or(USAGE)?;
                if !config::valid_name(name) {
                    return Err(format!("{name:?} can't be a view's name; use a-z, 0-9 and -"));
                }
                if url.is_empty() {
                    views.remove(name);
                } else if url.starts_with("http://") || url.starts_with("https://") {
                    views.insert(name.into(), url.into());
                } else {
                    return Err(format!("{url:?} is not an http or https address"));
                }
                changed = true;
            }
            _ => return Err(USAGE.into()),
        }
    }
    drop(crate::connect()?);
    if changed {
        save(&views)?;
    }
    // A second window would be handed to the first one's browser. The lock goes when this program ends.
    let lock = std::fs::File::create(config::home().join("run").join("panel.lock")).map_err(|e| e.to_string())?;
    if open && lock.try_lock().is_err() {
        return Err("the window is already open; close it first".into());
    }
    let rt = tokio::runtime::Runtime::new().map_err(|e| e.to_string())?;
    rt.block_on(serve(views, open))
}

/// Views from other programs, kept in `~/.via/panel.toml` as `name = "address"`.
fn load() -> Result<BTreeMap<String, String>, String> {
    let f = config::home().join("panel.toml");
    match std::fs::read_to_string(&f) {
        Ok(s) => toml::from_str(&s).map_err(|e| format!("{}: {e}", f.display())),
        Err(_) => Ok(BTreeMap::new()),
    }
}

fn save(views: &BTreeMap<String, String>) -> Result<(), String> {
    let s = toml::to_string(views).map_err(|e| e.to_string())?;
    std::fs::write(config::home().join("panel.toml"), s).map_err(|e| e.to_string())
}

fn key() -> Result<String, String> {
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).map_err(|e| e.to_string())?;
    Ok(b.iter().map(|b| format!("{b:02x}")).collect())
}

async fn serve(views: BTreeMap<String, String>, open: bool) -> Result<(), String> {
    let l = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|e| e.to_string())?;
    let host = l.local_addr().map_err(|e| e.to_string())?.to_string();
    let gate = Arc::new(Gate {
        host: host.clone(),
        key: key()?,
        pages: AtomicUsize::new(0),
        seen: AtomicBool::new(false),
    });
    let url = format!("http://{host}/?k={}", gate.key);
    let page: Arc<str> = PAGE.replace("/*VIEWS*/[]", &json!(views).to_string().replace('<', "\\u003c")).into();
    let mut window = if open { Some(window(&url)?) } else { None };
    if !open {
        println!("{url}");
    }
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut gone = 0;
    loop {
        tokio::select! {
            c = l.accept() => if let Ok((c, _)) = c {
                tokio::spawn(client(c, gate.clone(), page.clone()));
            },
            // On a Mac the browser stays when its last window closes, so an absent page ends it too.
            _ = tick.tick(), if window.is_some() => {
                let away = gate.seen.load(Ordering::Relaxed) && gate.pages.load(Ordering::Relaxed) == 0;
                gone = if away { gone + 1 } else { 0 };
                if gone > 6 {
                    if let Some(p) = window.as_ref().and_then(|w| w.id()) {
                        let _ = std::process::Command::new("kill").arg(p.to_string()).status();
                    }
                    return Ok(());
                }
            },
            // Without a window of its own it runs until it is interrupted.
            r = async { match &mut window { Some(w) => w.wait().await, None => std::future::pending().await } } => {
                return r.map(drop).map_err(|e| e.to_string());
            }
        }
    }
}

/// Opens a browser window without tabs, with a profile of its own.
fn window(url: &str) -> Result<tokio::process::Child, String> {
    let bin = crate::host::find_local().ok_or("no Chrome or Chromium found; use --no-open")?;
    // The address holds the key, and other users can read command lines, so it goes in a private file.
    let file = config::home().join("run").join("panel.html");
    let _ = std::fs::remove_file(&file);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&file).map_err(|e| e.to_string())?;
    write!(f, "<!DOCTYPE html><meta http-equiv=refresh content=\"0;url={url}\">").map_err(|e| e.to_string())?;
    tokio::process::Command::new(bin)
        .arg(format!("--app=file://{}", file.display()))
        .arg(format!("--user-data-dir={}", config::home().join("profiles").join(".panel").display()))
        .args(["--no-first-run", "--no-default-browser-check", "--disable-sync", "--disable-background-networking", "--disable-features=Translate"])
        // Nothing is signed in here, so the system's keychain is left alone.
        .args(["--password-store=basic", "--use-mock-keychain", "--window-size=1500,950"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())
}

async fn client(mut c: TcpStream, gate: Arc<Gate>, page: Arc<str>) {
    // Looks at the request without taking it, because the WebSocket code wants to read it itself.
    let mut b = [0; 4096];
    let Ok(Ok(n)) = tokio::time::timeout(Duration::from_secs(5), c.peek(&mut b)).await else { return };
    let head = String::from_utf8_lossy(&b[..n]).into_owned();
    let path = head.split(' ').nth(1).unwrap_or("");
    if path.starts_with("/ws?") {
        return socket(c, gate).await;
    }
    let host = head.lines().find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("host")));
    let ok = host.is_some_and(|(_, h)| h.trim() == gate.host) && path == format!("/?k={}", gate.key);
    let (status, body) = if ok { ("200 OK", &*page) } else { ("403 Forbidden", "wrong key") };
    let _ = c.read(&mut b).await;
    let out = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\
         Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\n\
         Content-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; \
         img-src data:; connect-src ws://{}; frame-src http: https:; frame-ancestors 'none'\r\n\r\n{body}",
        body.len(),
        gate.host
    );
    let _ = c.write_all(out.as_bytes()).await;
    let _ = c.shutdown().await;
}

/// Joins the page to the daemon. Other sites can reach the port too, but have neither key nor origin.
async fn socket(c: TcpStream, gate: Arc<Gate>) {
    let _ = c.set_nodelay(true);
    #[allow(clippy::result_large_err)]
    let check = |r: &Shake, ok: Shaken| {
        let is = |k: &str, v: &str| r.headers().get(k).is_some_and(|h| h.as_bytes() == v.as_bytes());
        let good = r.uri().query() == Some(&format!("k={}", gate.key))
            && is("host", &gate.host)
            && is("origin", &format!("http://{}", gate.host));
        if good {
            return Ok(ok);
        }
        let mut no = ErrorResponse::new(None);
        *no.status_mut() = tokio_tungstenite::tungstenite::http::StatusCode::FORBIDDEN;
        Err(no)
    };
    let Ok(ws) = tokio_tungstenite::accept_hdr_async(c, check).await else { return };
    gate.seen.store(true, Ordering::Relaxed);
    gate.pages.fetch_add(1, Ordering::Relaxed);
    join(ws).await;
    gate.pages.fetch_sub(1, Ordering::Relaxed);
}

/// Takes the picture out of a frame.
fn split(l: String) -> (String, Option<Vec<u8>>) {
    const KEY: &str = "\"jpeg\":\"";
    if !l.starts_with("{\"ev\":\"frame\"") {
        return (l, None);
    }
    // A quote inside a title is escaped, so only the real key matches.
    let Some(a) = l.find(KEY).map(|i| i + KEY.len()) else { return (l, None) };
    let Some(b) = l[a..].find('"').map(|i| i + a).filter(|b| *b > a) else { return (l, None) };
    match base64::engine::general_purpose::STANDARD.decode(&l[a..b]) {
        Ok(j) => (format!("{}{}", &l[..a], &l[b..]), Some(j)),
        Err(_) => (l, None),
    }
}

async fn join(ws: tokio_tungstenite::WebSocketStream<TcpStream>) {
    // Starts the daemon if it has gone.
    let up = tokio::task::spawn_blocking(|| crate::connect().map(drop)).await;
    let (true, Ok(d)) = (matches!(up, Ok(Ok(()))), UnixStream::connect(config::socket()).await) else { return };
    let (mut tx, mut rx) = ws.split();
    let (r, mut w) = d.into_split();
    let mut lines = BufReader::new(r).lines();
    let first = [json!({"op": "watch"}), json!({"op": "focus", "on": null, "light": false, "smooth": true})];
    for l in first {
        if w.write_all(format!("{l}\n").as_bytes()).await.is_err() {
            return;
        }
    }
    loop {
        tokio::select! {
            l = lines.next_line() => match l {
                Ok(Some(l)) => {
                    // The picture follows its description as bytes, which costs the page far less than text.
                    let (l, jpeg) = split(l);
                    if tx.send(Message::text(l)).await.is_err() {
                        return;
                    }
                    if let Some(j) = jpeg && tx.send(Message::binary(j)).await.is_err() {
                        return;
                    }
                }
                _ => return,
            },
            m = rx.next() => match m {
                Some(Ok(Message::Text(t))) => {
                    // Only what the window is for.
                    let Ok(r @ (Request::Focus { .. } | Request::Halt { .. } | Request::Hand { .. })) = serde_json::from_str(&t) else { continue };
                    let Ok(l) = serde_json::to_string(&r) else { continue };
                    if w.write_all(format!("{l}\n").as_bytes()).await.is_err() {
                        return;
                    }
                }
                Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                _ => {}
            },
        }
    }
}
