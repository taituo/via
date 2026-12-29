//! Drives a real browser against a small local site. Skipped when there is no Chrome.
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

const HOME: &str = r#"<title>Koti</title><h1>Kauppa</h1>
<a href="/two">Toinen sivu</a> <a href="/two" target="_blank">Uusi ikkuna</a>
<form action="/hello"><label>Nimi <input name="q"></label><label>Salasana <input type="password" name="p"></label>
<select name="s" aria-label="Koko"><option>Pieni<option>Suuri</select><button>Lähetä</button></form>
<button id="b" onclick="this.textContent='Painettu'">Paina</button>
<button onclick="alert('moi')">Varoita</button>
<div style="position:relative"><button>Alla</button><div style="position:absolute;inset:0;background:#fff">peitto</div></div>
<button style="display:none">Piilossa</button>
<p><b style="margin-right:9px">Yksi</b><i>kaksi</i><i>kolme</i></p><br><input aria-label="Siirto" onfocus="k.style.marginLeft='0'" onblur="k.style.marginLeft='300px'"><button id="k" onclick="this.textContent='Osui'">Karkaa</button><button>Kaksi samaa</button><button>Kaksi samaa</button><my-x></my-x><script>customElements.define('my-x',class extends HTMLElement{constructor(){super();
this.attachShadow({mode:'open'}).innerHTML='<button onclick="this.textContent=\'Varjo ok\'">Varjo</button>'}})
setTimeout(()=>document.body.append('myöhässä'),900)</script>"#;

fn site() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for c in l.incoming() {
            let Ok(mut c) = c else { continue };
            std::thread::spawn(move || {
                let mut b = [0; 4096];
                let n = c.read(&mut b).unwrap_or(0);
                let req = String::from_utf8_lossy(&b[..n]).into_owned();
                let path = req.split(' ').nth(1).unwrap_or("/").to_string();
                let body = match path.split('?').next().unwrap() {
                    "/" => HOME.to_string(),
                    "/list" => {
                        let item = |n: usize| format!("<li><span>{} €</span><h3><a href='/i/{n}'>Polkupyörä numero {n}</a></h3><i>5 min</i><b>Espoo</b><button>Tallenna</button></li>", 100 + n);
                        let items: String = (0..6).map(item).collect();
                        format!("<title>Lista</title><nav><ul>{items}</ul></nav><h2>Ilmoitukset</h2><ul>{items}</ul>")
                    }
                    "/two" => "<title>Kaksi</title><h1>Kaksi</h1>".into(),
                    _ => format!("<title>Hei</title><p>{path}</p>"),
                };
                let _ = write!(
                    c,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    port
}

struct Via(PathBuf);

impl Via {
    fn run(&self, agent: &str, args: &[&str]) -> (i32, String) {
        let o = Command::new(env!("CARGO_BIN_EXE_via"))
            .args(args)
            .env("VIA_HOME", &self.0)
            .env("VIA_AGENT", agent)
            .env("VIA_SESSION", format!("codex:{agent}"))
            .env_remove("VIA_SOCK")
            .output()
            .unwrap();
        let s = [o.stdout, o.stderr].concat();
        (o.status.code().unwrap(), String::from_utf8(s).unwrap().trim_end().to_string())
    }
    fn ok(&self, agent: &str, args: &[&str]) -> String {
        let (c, s) = self.run(agent, args);
        assert_eq!(c, 0, "{args:?}: {s}");
        s
    }
    fn err(&self, agent: &str, args: &[&str]) -> String {
        let (c, s) = self.run(agent, args);
        assert_ne!(c, 0, "{args:?}: {s}");
        s
    }
    fn find(&self, agent: &str, what: &str) -> String {
        let s = self.ok(agent, &["web", "snap"]);
        let l = s.lines().find(|l| l.contains(what)).unwrap_or_else(|| panic!("no {what} in {s}"));
        l.split(' ').next().unwrap().to_string()
    }
}

impl Drop for Via {
    fn drop(&mut self) {
        self.run("test", &["stop"]);
    }
}

#[test]
fn drives_a_browser() {
    // Short, because a socket path may hold only about 100 bytes.
    let home = PathBuf::from(format!("/tmp/via-test-{}", std::process::id()));
    let v = Via(home.clone());
    let url = format!("http://127.0.0.1:{}/", site());
    let (c, s) = v.run("a", &["web", "open", &url]);
    if s.contains("no Chrome or Chromium found") {
        eprintln!("skipped: {s}");
        return;
    }
    assert_eq!((c, s), (0, format!("ok t1 \"Koti\" {url}")));

    let snap = v.ok("a", &["web", "snap"]);
    for part in ["heading \"Kauppa\"", "link \"Toinen sivu\"", "input \"Nimi\"", "password \"Salasana\"", "= \"Pieni\"", "\"Varjo\""] {
        assert!(snap.contains(part), "{part} in {snap}");
    }
    assert!(!snap.contains("Piilossa"));

    // Words that only the page's styles set apart stay apart, and snap can search.
    assert!(v.ok("a", &["web", "text"]).contains("Yksi kaksikolme"));
    let found = v.ok("a", &["web", "snap", "toinen"]);
    assert!(found.lines().count() == 2 && found.contains("Toinen sivu"), "{found}");
    assert!(v.ok("a", &["web", "help"]).contains("click REF"));

    // Lists come out as rows, with the price and the age told apart.
    v.ok("a", &["web", "open", &format!("{url}list")]);
    let rows = v.ok("a", &["web", "rows"]);
    assert!(rows.starts_with("# Ilmoitukset\n- Polkupyörä numero 0 · 100 € · 5 min · Espoo <"), "{rows}");
    assert_eq!(rows.lines().count(), 7, "{rows}");
    v.ok("a", &["web", "back"]);

    // A whole name works like a ref, but only when it means one element.
    assert!(v.err("a", &["web", "click", "Kaksi samaa"]).contains("2 elements are named"));
    assert!(v.err("a", &["web", "click", "Paina kaikki"]).contains("run via web snap"));
    v.ok("a", &["web", "type", "nimi", "Aino"]);
    assert!(v.ok("a", &["web", "snap", "nimi"]).contains("= \"Aino\""));
    v.ok("a", &["web", "type", "Nimi", ""]);

    // This button jumps aside when the mouse goes down, because the field loses its focus.
    v.ok("a", &["web", "type", "Siirto", "x"]);
    v.ok("a", &["web", "click", "Karkaa"]);
    assert!(v.ok("a", &["web", "snap", "osui"]).contains("Osui"));

    // Clicks reach the page's own scripts, also inside a shadow root.
    v.ok("a", &["web", "click", &v.find("a", "\"Paina\"")]);
    v.find("a", "\"Painettu\"");
    v.ok("a", &["web", "click", &v.find("a", "\"Varjo\"")]);
    v.find("a", "\"Varjo ok\"");
    assert!(v.err("a", &["web", "click", &v.find("a", "\"Alla\"")]).contains("covered by"));
    assert!(v.ok("a", &["web", "click", &v.find("a", "\"Varoita\"")]).contains("accepted alert: moi"));

    // A second agent has tabs of its own.
    assert!(v.err("b", &["web", "snap"]).contains("no open page"));
    v.ok("b", &["web", "open", &format!("{url}two")]);
    assert!(v.ok("a", &["web", "tabs"]).contains("Koti"));

    // Typed text stays out of the log and passwords out of snap.
    v.ok("a", &["web", "type", &v.find("a", "input \"Nimi\""), "väärä"]);
    v.ok("a", &["web", "type", &v.find("a", "input \"Nimi\""), "ä b--new"]);
    v.ok("a", &["web", "type", &v.find("a", "password"), "salaisuus99"]);
    assert!(!v.ok("a", &["web", "snap"]).contains("salaisuus99"));
    let size = v.find("a", "select");
    assert!(v.err("a", &["web", "type", &size, "Jätti"]).contains("Pieni | Suuri"));
    v.ok("a", &["web", "type", &size, "Suuri"]);
    let sent = v.ok("a", &["web", "type", &v.find("a", "password"), "salaisuus99", "--enter"]);
    assert!(sent.starts_with("ok nav \"Hei\""), "{sent}");
    assert!(sent.contains("q=%C3%A4+b--new&p=salaisuus99&s=Suuri"), "{sent}");
    let log = std::fs::read_to_string(home.join("log.jsonl")).unwrap();
    assert!(!log.contains("salaisuus99"), "{log}");

    // Old refs don't act on a new page.
    assert!(v.err("a", &["web", "click", "e2"]).contains("run via web snap"));
    assert!(v.ok("a", &["web", "back"]).contains("Koti"));
    v.ok("a", &["web", "wait", "myöhässä"]);
    let r = v.ok("a", &["web", "click", &v.find("a", "Uusi ikkuna")]);
    assert!(r.starts_with("ok new tab t2 \"Kaksi\""), "{r}");
    assert!(v.ok("a", &["web", "close"]).contains("now t1"));

    assert_eq!(v.ok("a", &["web", "eval", "document.title + 1"]), "Koti1");
    assert!(v.err("a", &["web", "eval", "throw new Error('x')"]).contains("Error: x"));
    let png = home.join("a.png");
    v.ok("a", &["web", "shot", png.to_str().unwrap(), "--full"]);
    assert!(std::fs::read(&png).unwrap().starts_with(b"\x89PNG"));

    assert!(v.err("a", &["web", "open", "file:///etc/passwd"]).contains("only http"));
    assert!(v.err("a", &["nope", "snap"]).contains("targets: web"));

    // The browser comes back after it is closed.
    v.ok("a", &["web", "quit"]);
    assert!(v.ok("a", &["web", "open", &url]).contains("Koti"));

    // The log leads to a transcript, but only to one that the store has.
    let store = home.join("store");
    std::fs::create_dir_all(store.join("sessions")).unwrap();
    let id = "s_c8c22191d147a653"; // Wadachi's session_id("codex", "a")
    std::fs::write(store.join(format!("sessions/{id}.jsonl")), "").unwrap();
    let r = v.ok("a", &["trace", store.to_str().unwrap()]);
    assert!(r.contains("1 session"), "{r}");
    let notes = std::fs::read_to_string(store.join(format!("annotations/via/{id}.jsonl"))).unwrap();
    assert!(notes.starts_with(r#"{"at":""#) && notes.contains(r#""layer":"via""#), "{notes}");
    assert!(!notes.contains("salaisuus99"));
}

#[test]
fn adds_targets_at_the_same_time() {
    let v = Via(PathBuf::from(format!("/tmp/via-add-{}", std::process::id())));
    std::thread::scope(|s| {
        for i in 0..12 {
            let v = &v;
            s.spawn(move || v.ok("a", &["add", &format!("t{i}"), "--rex", "host.example"]));
        }
    });
    assert_eq!(v.ok("a", &["targets"]).lines().count(), 13);
}

/// Any program can be a target. This one keeps a transaction open between commands.
#[test]
fn runs_a_driver_and_serves_mcp() {
    let home = PathBuf::from(format!("/tmp/via-drv-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    let v = Via(home.clone());
    let (script, db) = (concat!(env!("CARGO_MANIFEST_DIR"), "/drivers/sqlite.py"), home.join("x.db"));
    v.ok("a", &["add", "db", "--driver", "python3", script, db.to_str().unwrap()]);
    assert!(v.ok("a", &["db", "help"]).contains("sql QUERY"));
    v.ok("a", &["db", "sql", "create table t(n)"]);
    v.ok("a", &["db", "begin"]);
    assert_eq!(v.ok("a", &["db", "sql", "insert into t values (7)"]), "ok 1 rows changed");
    assert_eq!(v.ok("b", &["db", "sql", "select count(*) c from t"]), "c\n0");
    v.ok("a", &["db", "commit"]);
    assert_eq!(v.ok("b", &["db", "sql", "select * from t"]), "n\n7");
    assert!(v.err("a", &["db", "sql", "nope"]).contains("syntax error"));

    // It starts again after it is closed.
    v.ok("a", &["db", "quit"]);
    assert_eq!(v.ok("a", &["db", "tables"]), "t(n)");

    let mut c = Command::new(env!("CARGO_BIN_EXE_via"))
        .arg("mcp")
        .env("VIA_HOME", &home)
        .env_remove("VIA_SOCK")
        .env_remove("VIA_AGENT")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let ask = [
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","clientInfo":{"name":"tester"}}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"via","arguments":{"target":"db","args":["sql","select n from t"]}}}"#,
        r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"via","arguments":{"target":"db","args":["bad"]}}}"#,
    ];
    c.stdin.take().unwrap().write_all((ask.join("\n") + "\n").as_bytes()).unwrap();
    let out = String::from_utf8(c.wait_with_output().unwrap().stdout).unwrap();
    let l: Vec<_> = out.lines().collect();
    assert_eq!(l.len(), 4, "{out}");
    assert!(l[1].contains("Targets: db, web"), "{out}");
    assert!(l[2].contains(r#""isError":false"#) && l[2].contains(r#""text":"n\n7""#), "{out}");
    assert!(l[3].contains(r#""isError":true"#), "{out}");
    assert!(v.ok("a", &["log"]).contains("tester"));
}

/// A script runs as one unit: its steps are tied to it, and it can be stopped.
#[test]
fn runs_and_stops_scripts() {
    let home = PathBuf::from(format!("/tmp/via-run-{}", std::process::id()));
    let addon = home.join("addons/demo");
    std::fs::create_dir_all(&addon).unwrap();
    let v = Via(home.clone());
    let (script, db) = (concat!(env!("CARGO_MANIFEST_DIR"), "/drivers/sqlite.py"), home.join("x.db"));
    v.ok("a", &["add", "db", "--driver", "python3", script, db.to_str().unwrap()]);
    std::fs::write(addon.join("two.sh"), "set -e\nvia db sql \"select '$1'\"\nvia db tables\n").unwrap();
    std::fs::write(addon.join("bad.sh"), "via db tables\nexit 3\n").unwrap();
    std::fs::write(addon.join("slow.sh"), "via db tables\nsleep 30\nvia db tables\n").unwrap();
    assert!(v.ok("a", &["run", "demo/two", "salaisuus"]).contains("salaisuus"));
    v.err("a", &["run", "demo/bad"]);
    v.err("a", &["run", "../x"]);
    let log = v.ok("a", &["log"]);
    assert!(log.contains("demo/two ‹1 args›  ✓ 2 steps"), "{log}");
    assert!(log.contains("exit 3 after 1 steps"), "{log}");

    let start = Instant::now();
    let halt = std::thread::spawn({
        let sock = home.join("via.sock");
        move || {
            std::thread::sleep(Duration::from_millis(1500));
            let mut s = std::os::unix::net::UnixStream::connect(sock).unwrap();
            // Entries are numbered in order: 1-3 the first run, 4-5 the second, 6 this one.
            s.write_all(b"{\"op\":\"halt\",\"run\":6}\n").unwrap();
            let mut out = String::new();
            std::io::Read::read_to_string(&mut s, &mut out).unwrap();
            out
        }
    });
    v.err("a", &["run", "demo/slow"]);
    assert!(halt.join().unwrap().contains("ok"));
    assert!(start.elapsed() < Duration::from_secs(10));
    assert!(v.ok("a", &["log"]).contains("stopped after 1 steps"));
}

/// The window's page is only for those who have its key, and passes on what a person does.
#[test]
fn serves_the_window() {
    let home = PathBuf::from(format!("/tmp/via-win-{}", std::process::id()));
    let v = Via(home.clone());
    let url = format!("http://127.0.0.1:{}/", site());
    if v.run("a", &["web", "open", &url]).1.contains("no Chrome or Chromium found") {
        return;
    }
    assert!(v.err("a", &["panel", "--view", "x=file:///etc/passwd"]).contains("not an http"));
    struct Ends(std::process::Child);
    impl Drop for Ends {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let p = Command::new(env!("CARGO_BIN_EXE_via"))
        .args(["panel", "--no-open", "--view", "extra=http://127.0.0.1:9/"])
        .env("VIA_HOME", &home)
        .env_remove("VIA_SOCK")
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut p = Ends(p);
    let mut at = String::new();
    std::io::BufRead::read_line(&mut std::io::BufReader::new(p.0.stdout.take().unwrap()), &mut at).unwrap();
    let at = at.trim().to_string();
    let (host, key) = at.strip_prefix("http://").unwrap().split_once("/?k=").unwrap();
    let get = |path: &str, head: &str| {
        let mut c = std::net::TcpStream::connect(host).unwrap();
        write!(c, "GET {path} HTTP/1.1\r\n{head}\r\n").unwrap();
        c.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut b = [0; 200];
        let n = c.read(&mut b).unwrap_or(0);
        String::from_utf8_lossy(&b[..n]).lines().next().unwrap_or("").to_string()
    };
    let up = |origin: &str| format!("Host: {host}\r\nOrigin: {origin}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n");
    let own = format!("http://{host}");
    assert!(get(&format!("/?k={key}"), &format!("Host: {host}\r\n")).contains("200"));
    assert!(get("/?k=x", &format!("Host: {host}\r\n")).contains("403"));
    assert!(get(&format!("/?k={key}"), "Host: evil.example\r\n").contains("403"));
    assert!(get(&format!("/ws?k={key}"), &up(&own)).contains("101"));
    assert!(get(&format!("/ws?k={key}"), &up("http://evil.example")).contains("403"));
    assert!(get("/ws?k=x", &up(&own)).contains("403"));

    // One agent uses the window to take over the page of another.
    v.ok("w", &["web", "open", &at]);
    let picked = (0..30).any(|_| {
        std::thread::sleep(Duration::from_millis(100));
        v.run("w", &["web", "click", "web / a"]).0 == 0
    });
    assert!(picked);
    v.ok("w", &["web", "wait", "Koti"]);
    v.ok("w", &["web", "wait", "600"]);
    v.ok("w", &["web", "click", "Take over"]);
    let spot = v.ok("a", &["web", "eval", "let r=b.getBoundingClientRect();[(r.x+r.width/2)/innerWidth,(r.y+r.height/2)/innerHeight]"]);
    let js = format!("let [x,y]={spot},r=img.getBoundingClientRect();img.dispatchEvent(new MouseEvent('click',{{bubbles:true,clientX:r.x+x*r.width,clientY:r.y+y*r.height}}));1");
    v.ok("w", &["web", "eval", &js]);
    v.ok("a", &["web", "wait", "Painettu"]);
    assert!(v.ok("a", &["log"]).contains("click on a's page"));
    // The window shows where the agent itself clicks.
    v.ok("a", &["web", "click", "Painettu"]);
    v.ok("w", &["web", "wait", "400"]);
    assert_eq!(v.ok("w", &["web", "eval", "document.querySelector('.cursor b').textContent"]), "a");
}
