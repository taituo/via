//! One running browser: each agent's tabs and the commands that act on them.
use crate::cdp::{Cdp, lock};
use crate::config::Target;
use crate::host;
use crate::proto::{AgentInfo, FileOut};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, mpsc};
use tokio::time::sleep;

const PAGE_JS: &str = include_str!("page.js");

pub const VERBS: &str = "\
open URL [--new]        load a page, in a new tab with --new
snap [TEXT] [--all]     list headings, links and fields with refs such as e12,
                        or only those that contain TEXT
rows [--json]           print the page's lists: news, products, results
text [--main]           print the page's text, or only its main part
click REF               click an element
type REF TEXT [--enter] replace a field's text, or choose an option in a list
                        REF is a ref, or the element's whole name in quotes
key KEY                 press Enter, Tab, Escape, ArrowDown, PageDown...
wait TEXT | MS          wait until the page shows TEXT, or for MS milliseconds
eval JS                 run JavaScript in the page and print the result
shot [FILE] [--full]    save a PNG screenshot
back | reload           go back in history, or load the page again
tabs | tab t2 | close   list tabs, switch to one, close this one
quit                    close the browser";

pub struct Browser {
    cdp: Arc<Cdp>,
    pub version: String,
    name: String,
    /// How long to wait for a page or a text.
    limit: Duration,
    agents: Mutex<HashMap<String, Agent>>,
    /// Tabs on which an agent acts right now. Input at other times comes from a person.
    acting: Mutex<HashSet<String>>,
    /// When a person last used an agent's page, until the agent has looked at it again.
    hands: Mutex<HashMap<String, Instant>>,
    hold: Duration,
    /// Tabs that were open from the start and have been given out.
    claimed: Mutex<HashSet<String>>,
    /// Held while a tab is made, so that no other agent takes it for an unused one.
    making: tokio::sync::Mutex<()>,
    /// Tabs that are on their way to another page, which the browser has yet to show.
    leaving: Mutex<HashSet<String>>,
    /// Lets each agent run one command at a time.
    turns: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// The tab that sends pictures of itself, and its latest one.
    cast: Mutex<Option<Cast>>,
    /// Tells the daemon that there is a new picture.
    fresh: Arc<Notify>,
    _tunnel: Option<tokio::process::Child>,
}

struct Cast {
    session: String,
    jpeg: String,
    at: Instant,
    /// Pictures in the current second, and when it began.
    burst: (u32, Instant),
}

/// How long the browser waits for the answer to a picture, which sets its pace. It has about three on
/// the way at a time. What an agent does shows at once, and a page that keeps moving slows down.
const QUICK: Duration = Duration::from_millis(40);
const STEADY: Duration = Duration::from_millis(500);

#[derive(Default)]
struct Agent {
    tabs: Vec<Tab>,
    current: usize,
    made: usize,
    /// Things that happened on their own, such as a dialog. Shown with the next answer.
    notes: Vec<String>,
}

#[derive(Clone)]
struct Tab {
    name: String,
    target: String,
    session: String,
    url: String,
    title: String,
}

pub struct Out {
    pub text: String,
    pub file: Option<FileOut>,
}

impl From<String> for Out {
    fn from(text: String) -> Self {
        Out { text, file: None }
    }
}

/// Tells when somebody uses the page. Only that it happened leaves the page, not what was typed.
const HANDS_JS: &str = "for (const k of ['mousedown', 'wheel', 'keydown', 'touchstart'])
  addEventListener(k, e => { if (e.isTrusted) viaHand(''); }, { capture: true, passive: true });";

type Res<T> = Result<T, String>;

impl Browser {
    pub async fn connect(name: &str, t: &Target, fresh: Arc<Notify>) -> Res<Arc<Browser>> {
        let link = host::connect(name, t).await?;
        let (cdp, events) = Cdp::connect(link.io, &link.path).await?;
        let v = cdp.call("", "Browser.getVersion", json!({})).await?;
        cdp.call("", "Browser.setDownloadBehavior", json!({"behavior": "deny"})).await?;
        cdp.call("", "Target.setDiscoverTargets", json!({"discover": true})).await?;
        let version = v["product"].as_str().unwrap_or("?").replace("HeadlessChrome", "Chrome").replace('/', " ");
        let b = Arc::new(Browser {
            cdp,
            version,
            name: name.into(),
            limit: t.limit(),
            agents: Mutex::default(),
            acting: Mutex::default(),
            hands: Mutex::default(),
            hold: t.hold(),
            claimed: Mutex::default(),
            making: Default::default(),
            leaving: Mutex::default(),
            turns: Mutex::default(),
            cast: Mutex::default(),
            fresh,
            _tunnel: link.tunnel,
        });
        tokio::spawn(listen(Arc::downgrade(&b), events));
        Ok(b)
    }

    pub fn alive(&self) -> bool {
        self.cdp.alive()
    }

    pub fn agents(&self) -> Vec<AgentInfo> {
        let mut v: Vec<_> = lock(&self.agents)
            .iter()
            .filter_map(|(name, a)| {
                let t = a.tabs.get(a.current)?;
                Some(AgentInfo {
                    name: name.clone(),
                    tab: t.name.clone(),
                    tabs: a.tabs.len(),
                    url: t.url.clone(),
                    title: t.title.clone(),
                })
            })
            .collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    fn tab(&self, agent: &str) -> Res<Tab> {
        let g = lock(&self.agents);
        let a = g.get(agent).ok_or("no open page: start with open URL")?;
        a.tabs.get(a.current).cloned().ok_or("no open page: start with open URL".into())
    }

    async fn new_tab(&self, agent: &str) -> Res<Tab> {
        let _making = self.making.lock().await;
        // A new browser has an empty window, which would otherwise stay in a person's way.
        let v = self.cdp.call("", "Target.getTargets", json!({})).await?;
        for i in v["targetInfos"].as_array().into_iter().flatten() {
            let empty = matches!(i["url"].as_str(), Some("about:blank" | "chrome://newtab/" | "chrome://new-tab-page/"));
            if let (true, Some("page"), None, Some(id)) = (empty, i["type"].as_str(), i["openerId"].as_str(), i["targetId"].as_str()) {
                let taken = lock(&self.agents).values().any(|a| a.tabs.iter().any(|t| t.target == id));
                if !taken && lock(&self.claimed).insert(id.into()) {
                    return self.adopt(agent, id).await;
                }
            }
        }
        // A window of its own, because the browser draws no pictures of a tab that another one hides.
        let p = json!({"url": "about:blank", "newWindow": true, "background": true});
        let v = self.cdp.call("", "Target.createTarget", p).await?;
        let id = v["targetId"].as_str().ok_or("the browser made no tab")?;
        self.adopt(agent, id).await
    }

    /// Takes control of a tab and makes it the agent's current one.
    async fn adopt(&self, agent: &str, target: &str) -> Res<Tab> {
        let v = self.cdp.call("", "Target.attachToTarget", json!({"targetId": target, "flatten": true})).await?;
        let session = v["sessionId"].as_str().ok_or("the browser refused the tab")?.to_string();
        self.cdp.call(&session, "Page.enable", json!({})).await?;
        self.cdp.call(&session, "Runtime.enable", json!({})).await?;
        let p = json!({"name": "viaHand", "executionContextName": "via"});
        self.cdp.call(&session, "Runtime.addBinding", p).await?;
        let p = json!({"source": HANDS_JS, "worldName": "via", "runImmediately": true});
        self.cdp.call(&session, "Page.addScriptToEvaluateOnNewDocument", p).await?;
        // Background tabs otherwise ignore clicks and stop their timers.
        self.cdp.call(&session, "Emulation.setFocusEmulationEnabled", json!({"enabled": true})).await?;
        let mut g = lock(&self.agents);
        let a = g.entry(agent.into()).or_default();
        a.made += 1;
        let t = Tab {
            name: format!("t{}", a.made),
            target: target.into(),
            session,
            url: String::new(),
            title: String::new(),
        };
        a.tabs.push(t.clone());
        a.current = a.tabs.len() - 1;
        Ok(t)
    }

    /// Runs JavaScript in the page's own world, or in ours when `world` is set.
    async fn js(&self, t: &Tab, expr: String, world: bool) -> Res<Value> {
        let mut p = json!({"expression": expr, "returnByValue": true, "awaitPromise": true, "userGesture": true});
        if world {
            let f = self.cdp.call(&t.session, "Page.getFrameTree", json!({})).await?;
            let frame = &f["frameTree"]["frame"]["id"];
            // The browser returns the same world for the same name until the page changes.
            let w = json!({"frameId": frame, "worldName": "via"});
            let w = self.cdp.call(&t.session, "Page.createIsolatedWorld", w).await?;
            p["contextId"] = w["executionContextId"].clone();
        }
        let r = self.cdp.call(&t.session, "Runtime.evaluate", p).await?;
        if let Some(e) = r.get("exceptionDetails") {
            let x = &e["exception"];
            let m = x["value"].as_str().or(x["description"].as_str()).or(e["text"].as_str()).unwrap_or("error");
            return Err(m.lines().next().unwrap_or("error").to_string());
        }
        let r = &r["result"];
        Ok(match r.get("value") {
            Some(v) => v.clone(),
            None => r["description"].clone(),
        })
    }

    async fn page(&self, t: &Tab, call: &str) -> Res<Value> {
        self.js(t, format!("{PAGE_JS};globalThis.via.{call}"), true).await
    }

    /// Waits until the page has loaded, for at most `max`. Returns whether it did.
    async fn settle(&self, t: &Tab, max: Duration) -> bool {
        let end = Instant::now() + max;
        while Instant::now() < end && self.cdp.alive() {
            // Until the new page arrives, the old one still answers, and says that it is complete.
            // Asking fails while the page is being replaced.
            if !lock(&self.leaving).contains(&t.target)
                && let Ok(v) = self.js(t, "document.readyState".into(), false).await
                && v == "complete"
            {
                return true;
            }
            sleep(Duration::from_millis(60)).await;
        }
        false
    }

    /// Reads the tab's address and title and remembers them for the overview.
    async fn refresh(&self, agent: &str, t: &Tab) -> (String, String) {
        let v = self.js(t, "[location.href, document.title]".into(), false).await.unwrap_or_default();
        let (url, title) = (v[0].as_str().unwrap_or("").to_string(), v[1].as_str().unwrap_or("").to_string());
        if let Some(a) = lock(&self.agents).get_mut(agent)
            && let Some(x) = a.tabs.iter_mut().find(|x| x.target == t.target)
        {
            (x.url, x.title) = (url.clone(), title.clone());
        }
        (url, title)
    }

    pub async fn run(&self, agent: &str, args: &[String]) -> Res<Out> {
        let turn = lock(&self.turns).entry(agent.into()).or_default().clone();
        let _turn = turn.lock().await;
        let mut r = match self.yield_to_person(agent, args.first().map_or("", String::as_str)).await {
            Ok(()) => self.verb(agent, args).await,
            Err(e) => Err(e),
        };
        if let Err(e) = &mut r
            && (e.starts_with("no element ") || e.starts_with("no field "))
        {
            e.push_str(&format!("; run via {} snap", self.name));
        }
        let notes = lock(&self.agents).get_mut(agent).map(|a| std::mem::take(&mut a.notes)).unwrap_or_default();
        if !notes.is_empty() {
            let text = match &mut r {
                Ok(o) => &mut o.text,
                Err(e) => e,
            };
            text.push('\n');
            text.push_str(&notes.join("\n"));
        }
        r
    }

    /// A person who uses the page has it until they stop. What the agent planned may no longer fit
    /// then, so it has to look first.
    async fn yield_to_person(&self, agent: &str, verb: &str) -> Res<()> {
        let last = || lock(&self.hands).get(agent).map(|t| t.elapsed());
        let Some(ago) = last() else { return Ok(()) };
        if matches!(verb, "snap" | "rows" | "text" | "shot" | "wait" | "tabs") {
            if ago >= self.hold && !matches!(verb, "wait" | "tabs") {
                lock(&self.hands).remove(agent);
            }
            return Ok(());
        }
        let end = Instant::now() + Duration::from_secs(60);
        while last().is_some_and(|t| t < self.hold) {
            if Instant::now() > end {
                return Err(format!("a person is using this page, so nothing was done; {} is theirs until they stop, so try again later", self.name));
            }
            sleep(Duration::from_millis(200)).await;
        }
        Err(format!("a person used this page, so nothing was done; look at it with via {} snap, then go on", self.name))
    }

    async fn verb(&self, agent: &str, args: &[String]) -> Res<Out> {
        // Text to type may start with dashes, so only known flags count, and only in their place.
        let flag = |f: &str| args.iter().skip(1).any(|a| a == f);
        let arg = |i: usize, what: &str| args.get(i).map(String::as_str).ok_or(format!("missing {what}"));
        match args.first().map_or("", String::as_str) {
            "open" => {
                let url = args.iter().skip(1).find(|a| *a != "--new").ok_or("missing URL")?;
                let url = full_url(url)?;
                let t = match self.tab(agent) {
                    Ok(t) if !flag("--new") => t,
                    _ => self.new_tab(agent).await?,
                };
                let r = self.cdp.call(&t.session, "Page.navigate", json!({"url": url})).await;
                let r = r.map_err(|e| format!("{e}: {url}; it should look like https://example.com/page"))?;
                if let Some(e) = r["errorText"].as_str().filter(|e| !e.is_empty()) {
                    return Err(format!("{e} at {url}"));
                }
                let done = self.settle(&t, self.limit).await;
                let (url, title) = self.refresh(agent, &t).await;
                let slow = if done { "" } else { " (still loading)" };
                Ok(format!("ok {} {title:?} {url}{slow}", t.name).into())
            }
            "snap" => {
                let t = self.tab(agent)?;
                let find: Vec<_> = args.iter().skip(1).filter(|a| *a != "--all").cloned().collect();
                let find = find.join(" ");
                let list = self.page(&t, &format!("snap({}, {})", flag("--all"), json!(find))).await?;
                let (url, title) = self.refresh(agent, &t).await;
                let none = if find.is_empty() { "nothing to click or fill; try text" } else { "no match; try text" };
                let list = list.as_str().filter(|s| !s.is_empty()).unwrap_or(none);
                Ok(format!("{} {title:?} {url}\n{list}", t.name).into())
            }
            "text" => {
                let v = self.page(&self.tab(agent)?, if flag("--main") { "text(true)" } else { "text()" }).await?;
                Ok(v.as_str().unwrap_or("").to_string().into())
            }
            "rows" => {
                let t = self.tab(agent)?;
                // Lists often fill in after the page has loaded, so it waits until they hold still.
                let (mut last, mut same, end) = (Value::Null, 0, Instant::now() + self.limit.min(Duration::from_secs(8)));
                while same < 2 && Instant::now() < end {
                    let now = self.page(&t, "rows()").await?;
                    let some = now.as_array().is_some_and(|a| !a.is_empty());
                    same = if some && now == last { same + 1 } else { 0 };
                    last = now;
                    sleep(Duration::from_millis(200)).await;
                }
                if flag("--json") {
                    return Ok(last.to_string().into());
                }
                let list: Vec<crate::show::Section> = serde_json::from_value(last).map_err(|e| e.to_string())?;
                let mut s = String::new();
                for l in &list {
                    s += &format!("# {}\n", l.name);
                    for r in &l.rows {
                        let f = [&r.title, &r.price, &r.time].into_iter().chain(&r.more).filter(|f| !f.is_empty());
                        s += &format!("- {} <{}>\n", f.cloned().collect::<Vec<_>>().join(" · "), r.url);
                    }
                }
                Ok(if s.is_empty() { "no lists; try text".to_string() } else { s.trim_end().into() }.into())
            }
            "click" => {
                let r = arg(1, "REF")?;
                let t = self.tab(agent)?;
                let mut p = self.page(&t, &format!("point({})", json!(r))).await?;
                self.act(agent, &t, async {
                    for _ in 0..3 {
                        self.press_mouse(&t, &p).await?;
                        // An error here means that the click took the page away.
                        let landed = self.page(&t, "landed()").await;
                        if landed.map_or(true, |l| l != false) {
                            return Ok(());
                        }
                        sleep(Duration::from_millis(150)).await;
                        p = self.page(&t, &format!("point({})", json!(r))).await?;
                    }
                    Err(format!("{r} keeps moving, so the click missed it"))
                })
                .await
            }
            "type" => {
                let (r, text) = (arg(1, "REF")?, arg(2, "TEXT")?);
                let enter = args.get(3).is_some_and(|a| a == "--enter");
                if args.len() > 3 + usize::from(enter) {
                    return Err("put the text in quotes".into());
                }
                let t = self.tab(agent)?;
                let how = self.page(&t, &format!("fill({}, {})", json!(r), json!(text))).await?;
                self.act(agent, &t, async {
                    if how == "type" {
                        if text.is_empty() {
                            self.press(&t, "Backspace").await?;
                        } else {
                            self.cdp.call(&t.session, "Input.insertText", json!({"text": text})).await?;
                        }
                    }
                    if enter { self.press(&t, "Enter").await } else { Ok(()) }
                })
                .await
            }
            "key" => {
                let k = arg(1, "KEY")?;
                let t = self.tab(agent)?;
                self.act(agent, &t, self.press(&t, k)).await
            }
            "back" | "reload" => {
                let t = self.tab(agent)?;
                self.act(agent, &t, async {
                    if args[0] == "reload" {
                        return self.cdp.call(&t.session, "Page.reload", json!({})).await.map(drop);
                    }
                    let h = self.cdp.call(&t.session, "Page.getNavigationHistory", json!({})).await?;
                    let i = h["currentIndex"].as_u64().unwrap_or(0) as usize;
                    let prev = i.checked_sub(1).map(|i| &h["entries"][i]).filter(|e| e["url"] != "about:blank");
                    let id = &prev.ok_or("nothing to go back to")?["id"];
                    self.cdp.call(&t.session, "Page.navigateToHistoryEntry", json!({"entryId": id})).await.map(drop)
                })
                .await
            }
            "wait" => {
                let what = args.get(1..).unwrap_or_default().join(" ");
                if what.is_empty() {
                    return Err("missing TEXT or MS".into());
                }
                if let Ok(ms) = what.parse::<u64>() {
                    sleep(Duration::from_millis(ms.min(60_000))).await;
                    return Ok("ok".to_string().into());
                }
                let t = self.tab(agent)?;
                let end = Instant::now() + self.limit;
                while Instant::now() < end {
                    if self.page(&t, &format!("has({})", json!(what))).await.is_ok_and(|v| v == true) {
                        self.refresh(agent, &t).await;
                        return Ok("ok".to_string().into());
                    }
                    if !self.alive() {
                        return Err("lost the browser".into());
                    }
                    sleep(Duration::from_millis(150)).await;
                }
                let (url, title) = self.refresh(agent, &t).await;
                Err(format!("no {what:?} in {} s on {title:?} {url}", self.limit.as_secs()))
            }
            "eval" => {
                let code = args.get(1..).unwrap_or_default().join(" ");
                if code.is_empty() {
                    return Err("missing JS".into());
                }
                let t = self.tab(agent)?;
                let v = self.js(&t, code, false).await?;
                self.refresh(agent, &t).await;
                Ok(match v {
                    Value::String(s) => s,
                    v => v.to_string(),
                }
                .into())
            }
            "shot" => {
                let t = self.tab(agent)?;
                let full = flag("--full");
                let path = args.iter().skip(1).find(|a| *a != "--full");
                let path = path.cloned().unwrap_or_else(|| format!("via-{agent}-{}.png", t.name));
                let p = json!({"format": "png", "captureBeyondViewport": full});
                let mut p = p;
                if full {
                    let m = self.cdp.call(&t.session, "Page.getLayoutMetrics", json!({})).await?;
                    let s = &m["cssContentSize"];
                    p["clip"] = json!({"x": 0, "y": 0, "width": s["width"], "height": s["height"], "scale": 1});
                }
                let r = self.cdp.call(&t.session, "Page.captureScreenshot", p).await?;
                let data = r["data"].as_str().ok_or("no picture")?.to_string();
                Ok(Out { text: format!("ok {path}"), file: Some(FileOut { path, data }) })
            }
            "tabs" => {
                let g = lock(&self.agents);
                let Some(a) = g.get(agent) else { return Ok("no tabs".to_string().into()) };
                let row = |(i, t): (usize, &Tab)| {
                    format!("{}{} {:?} {}", if i == a.current { "*" } else { " " }, t.name, t.title, t.url)
                };
                Ok(a.tabs.iter().enumerate().map(row).collect::<Vec<_>>().join("\n").into())
            }
            "tab" => {
                let n = arg(1, "TAB")?;
                let n = format!("t{}", n.trim_start_matches('t'));
                let t = {
                    let mut g = lock(&self.agents);
                    let a = g.get_mut(agent).ok_or("no tabs")?;
                    a.current = a.tabs.iter().position(|t| t.name == n).ok_or(format!("no tab {n}"))?;
                    a.tabs[a.current].clone()
                };
                // It may share a window with a tab that it opened or that opened it.
                self.cdp.call("", "Target.activateTarget", json!({"targetId": t.target})).await?;
                let (url, title) = self.refresh(agent, &t).await;
                Ok(format!("ok {n} {title:?} {url}").into())
            }
            "close" => {
                let t = self.tab(agent)?;
                self.cdp.call("", "Target.closeTarget", json!({"targetId": t.target})).await?;
                self.forget(&t.target);
                Ok(match self.tab(agent) {
                    Ok(t) => format!("ok now {} {:?} {}", t.name, t.title, t.url),
                    Err(_) => "ok no tabs left".into(),
                }
                .into())
            }
            "quit" => {
                self.close().await;
                Ok("ok".to_string().into())
            }
            "" => Err("missing command".into()),
            v => Err(format!("unknown command {v:?}; run via {} help", self.name)),
        }
    }

    /// Does something that may change the page, waits for it to load, and says where the agent now is.
    async fn act(&self, agent: &str, t: &Tab, what: impl Future<Output = Res<()>>) -> Res<Out> {
        let before = self.js(t, "location.href".into(), false).await.unwrap_or_default();
        lock(&self.acting).insert(t.session.clone());
        let done = what.await;
        sleep(Duration::from_millis(120)).await;
        lock(&self.acting).remove(&t.session);
        done?;
        let now = self.tab(agent).unwrap_or_else(|_| t.clone());
        let done = self.settle(&now, Duration::from_secs(8)).await;
        let (url, title) = self.refresh(agent, &now).await;
        let slow = if done { "" } else { " (still loading)" };
        Ok(if now.target != t.target {
            format!("ok new tab {} {title:?} {url}{slow}", now.name)
        } else if before != url.as_str() {
            format!("ok nav {title:?} {url}{slow}")
        } else {
            format!("ok{slow}")
        }
        .into())
    }

    async fn press_mouse(&self, t: &Tab, at: &Value) -> Res<()> {
        for (kind, button, buttons) in [("mouseMoved", "none", 0), ("mousePressed", "left", 1), ("mouseReleased", "left", 0)] {
            let m = json!({"type": kind, "x": at[0], "y": at[1], "button": button, "buttons": buttons, "clickCount": 1});
            self.cdp.call(&t.session, "Input.dispatchMouseEvent", m).await?;
        }
        Ok(())
    }

    async fn press(&self, t: &Tab, key: &str) -> Res<()> {
        let (key, code, vk, text) = key_info(key).ok_or(format!("unknown key {key:?}"))?;
        let mut m = json!({"type": "keyDown", "key": key, "code": code, "windowsVirtualKeyCode": vk});
        if !text.is_empty() {
            m["text"] = json!(text);
        }
        self.cdp.call(&t.session, "Input.dispatchKeyEvent", m).await?;
        let m = json!({"type": "keyUp", "key": key, "code": code, "windowsVirtualKeyCode": vk});
        self.cdp.call(&t.session, "Input.dispatchKeyEvent", m).await.map(drop)
    }

    fn forget(&self, target: &str) {
        lock(&self.leaving).remove(target);
        for a in lock(&self.agents).values_mut() {
            if let Some(i) = a.tabs.iter().position(|t| t.target == target) {
                a.tabs.remove(i);
                if a.current >= i {
                    a.current = a.current.saturating_sub(1);
                }
            }
        }
    }

    pub async fn close(&self) {
        let _ = self.cdp.call("", "Browser.close", json!({})).await;
        // The browser answers before it has closed. A new one can't use the profile until then.
        for _ in 0..100 {
            if !self.alive() {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
        sleep(Duration::from_millis(300)).await;
    }

    /// What snap shows of the agent's current tab, for the overview's light view.
    pub async fn outline(&self, agent: &str) -> Res<(AgentInfo, String)> {
        let t = self.tab(agent)?;
        let v = self.page(&t, "snap(false, '')").await?;
        let text = v.as_str().filter(|s| !s.is_empty()).unwrap_or("(nothing to click or fill)").to_string();
        Ok((AgentInfo { name: agent.into(), tab: t.name, tabs: 0, url: t.url, title: t.title }, text))
    }

    /// Returns how long to wait before the next one, or nothing when this tab is no longer watched.
    fn keep_frame(&self, session: &str, jpeg: &str) -> Option<Duration> {
        let mut g = lock(&self.cast);
        let c = g.as_mut().filter(|c| c.session == session)?;
        (c.jpeg, c.at) = (jpeg.into(), Instant::now());
        if c.burst.1.elapsed() > Duration::from_secs(1) {
            // A busy second is followed by one that starts slowly.
            c.burst = (if c.burst.0 >= 6 && c.burst.1.elapsed() < Duration::from_secs(2) { 6 } else { 0 }, Instant::now());
        }
        c.burst.0 += 1;
        Some(if c.burst.0 > 6 { STEADY } else { QUICK })
    }

    pub async fn stop_cast(&self) {
        let old = lock(&self.cast).take();
        if let Some(c) = old {
            let _ = self.cdp.call(&c.session, "Page.stopScreencast", json!({})).await;
        }
    }

    /// A picture of the agent's current tab, for the overview.
    pub async fn picture(&self, agent: &str) -> Res<(AgentInfo, String)> {
        let t = self.tab(agent)?;
        // The browser sends a picture when the page changes. A page that holds still costs nothing, but
        // a picture that is old is checked now and then, in case a change went unnoticed.
        let sent = lock(&self.cast)
            .as_ref()
            .filter(|c| c.session == t.session)
            .map(|c| (c.at.elapsed() < Duration::from_secs(5)).then(|| c.jpeg.clone()));
        let data = match sent {
            Some(Some(jpeg)) => jpeg,
            known => {
                if known.is_none() {
                    self.stop_cast().await;
                    *lock(&self.cast) = Some(Cast { session: t.session.clone(), jpeg: String::new(), at: Instant::now(), burst: (0, Instant::now()) });
                    let p = json!({"format": "jpeg", "quality": 75, "maxWidth": 1600, "maxHeight": 1600});
                    self.cdp.call(&t.session, "Page.startScreencast", p).await?;
                }
                let p = json!({"format": "jpeg", "quality": 75, "optimizeForSpeed": true});
                let r = self.cdp.call(&t.session, "Page.captureScreenshot", p).await?;
                let data = r["data"].as_str().ok_or("no picture")?.to_string();
                self.keep_frame(&t.session, &data);
                data
            }
        };
        Ok((AgentInfo { name: agent.into(), tab: t.name, tabs: 0, url: t.url, title: t.title }, data))
    }
}

/// Follows events the browser sends on its own: dialogs, and tabs that pages open or close.
async fn listen(b: std::sync::Weak<Browser>, mut events: mpsc::UnboundedReceiver<Value>) {
    while let Some(e) = events.recv().await {
        let Some(b) = b.upgrade() else { return };
        let p = e["params"].clone();
        match e["method"].as_str().unwrap_or("") {
            "Page.screencastFrame" => {
                let session = e["sessionId"].as_str().unwrap_or("").to_string();
                if let Some(wait) = b.keep_frame(&session, p["data"].as_str().unwrap_or("")) {
                    b.fresh.notify_one();
                    // The browser waits for this answer before the next picture, which sets the pace.
                    tokio::spawn(async move {
                        sleep(wait).await;
                        let p = json!({"sessionId": p["sessionId"]});
                        b.cdp.call(&session, "Page.screencastFrameAck", p).await
                    });
                }
            }
            "Runtime.bindingCalled" if p["name"] == "viaHand" => {
                let session = e["sessionId"].as_str().unwrap_or("");
                if !lock(&b.acting).contains(session) {
                    let who = lock(&b.agents).iter().find(|(_, a)| a.tabs.iter().any(|t| t.session == session)).map(|(n, _)| n.clone());
                    if let Some(who) = who {
                        lock(&b.hands).insert(who, Instant::now());
                    }
                }
            }
            // An open dialog stops the page, so none may stay open.
            "Page.javascriptDialogOpening" => {
                let session = e["sessionId"].as_str().unwrap_or("").to_string();
                let kind = p["type"].as_str().unwrap_or("").to_string();
                let accept = kind == "alert" || kind == "beforeunload";
                if let Some(a) =
                    lock(&b.agents).values_mut().find(|a| a.tabs.iter().any(|t| t.session == session))
                {
                    let did = if accept { "accepted" } else { "dismissed" };
                    a.notes.push(format!("{did} {kind}: {}", p["message"].as_str().unwrap_or("")));
                }
                tokio::spawn(async move {
                    b.cdp.call(&session, "Page.handleJavaScriptDialog", json!({"accept": accept})).await
                });
            }
            "Target.targetCreated" => {
                let i = &p["targetInfo"];
                let (Some(opener), Some(id), Some("page")) =
                    (i["openerId"].as_str(), i["targetId"].as_str(), i["type"].as_str())
                else {
                    continue;
                };
                let owner = lock(&b.agents)
                    .iter()
                    .find(|(_, a)| a.tabs.iter().any(|t| t.target == opener))
                    .map(|(n, _)| n.clone());
                if let Some(owner) = owner {
                    let id = id.to_string();
                    tokio::spawn(async move { b.adopt(&owner, &id).await.map(drop) });
                }
            }
            // A tab's main frame has the same ID as the tab.
            "Page.frameStartedLoading" => {
                let id = p["frameId"].as_str().unwrap_or("");
                if lock(&b.agents).values().any(|a| a.tabs.iter().any(|t| t.target == id)) {
                    lock(&b.leaving).insert(id.into());
                }
            }
            "Page.frameNavigated" => drop(lock(&b.leaving).remove(p["frame"]["id"].as_str().unwrap_or(""))),
            "Page.frameStoppedLoading" => drop(lock(&b.leaving).remove(p["frameId"].as_str().unwrap_or(""))),
            "Target.targetDestroyed" => b.forget(p["targetId"].as_str().unwrap_or("")),
            _ => {}
        }
    }
}

/// Completes an address and refuses schemes such as `file:` and `chrome:`, which reach past the web.
fn full_url(u: &str) -> Res<String> {
    let low = u.to_ascii_lowercase();
    if low.starts_with("http://") || low.starts_with("https://") || low == "about:blank" {
        return Ok(u.into());
    }
    let host = low.split(['/', '?', '#']).next().unwrap_or("");
    let (name, port) = host.split_once(':').map_or((host, None), |(n, p)| (n, Some(p)));
    if name.is_empty() || port.is_some_and(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit())) {
        return Err(format!("only http and https pages can be opened, not {u:?}"));
    }
    let scheme = if name == "localhost" || name.starts_with("127.") { "http" } else { "https" };
    Ok(format!("{scheme}://{u}"))
}

fn key_info(k: &str) -> Option<(&'static str, &'static str, u32, &'static str)> {
    Some(match k.to_ascii_lowercase().as_str() {
        "enter" | "return" => ("Enter", "Enter", 13, "\r"),
        "tab" => ("Tab", "Tab", 9, ""),
        "escape" | "esc" => ("Escape", "Escape", 27, ""),
        "backspace" => ("Backspace", "Backspace", 8, ""),
        "delete" => ("Delete", "Delete", 46, ""),
        "space" => (" ", "Space", 32, " "),
        "arrowleft" | "left" => ("ArrowLeft", "ArrowLeft", 37, ""),
        "arrowup" | "up" => ("ArrowUp", "ArrowUp", 38, ""),
        "arrowright" | "right" => ("ArrowRight", "ArrowRight", 39, ""),
        "arrowdown" | "down" => ("ArrowDown", "ArrowDown", 40, ""),
        "pageup" => ("PageUp", "PageUp", 33, ""),
        "pagedown" => ("PageDown", "PageDown", 34, ""),
        "home" => ("Home", "Home", 36, ""),
        "end" => ("End", "End", 35, ""),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert_eq!(full_url("example.com/a").unwrap(), "https://example.com/a");
        assert_eq!(full_url("localhost:3000").unwrap(), "http://localhost:3000");
        assert_eq!(full_url("HTTP://x.fi").unwrap(), "HTTP://x.fi");
        for bad in ["file:///etc/passwd", "chrome://settings", "javascript:alert(1)", "data:text/html,x", ""] {
            assert!(full_url(bad).is_err(), "{bad}");
        }
    }
}
