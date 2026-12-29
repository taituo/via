//! Finds, starts and reaches a browser, on this machine or on a Rex host.
use crate::cdp::Stream;
use crate::config::{self, Target};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::{Child, Command};
use tokio::time::sleep;

pub struct Link {
    pub io: Box<dyn Stream>,
    pub path: String,
    /// Keeps the tunnel to a remote browser open.
    pub tunnel: Option<Child>,
}

const FLAGS: &[&str] = &[
    "--remote-debugging-port=0",
    "--no-first-run",
    "--no-default-browser-check",
    "--disable-background-networking",
    "--disable-sync",
    // Without a desktop, asking for the system's keyring stalls the first page for 25 s, and on a
    // Mac it can open a password prompt. Cookies are protected by the profile folder's mode instead.
    "--password-store=basic",
    "--use-mock-keychain",
];

/// Programs to look for in PATH when the target names no browser.
const NAMES: [&str; 4] = ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser"];

/// The browser's arguments, apart from its profile.
fn flags(t: &Target) -> Vec<String> {
    let size = t.size.as_deref().unwrap_or("1280x800").replace('x', ",");
    let mut f: Vec<String> = FLAGS.iter().map(|f| f.to_string()).collect();
    f.push(format!("--window-size={size}"));
    if t.headless {
        f.push("--headless=new".into());
    }
    f.extend(t.args.iter().cloned());
    f
}

pub async fn connect(name: &str, t: &Target) -> Result<Link, String> {
    match &t.rex {
        Some(host) => rex(name, t, host).await,
        None => local(name, t).await,
    }
}

fn parse_port_file(s: &str) -> Option<(u16, String)> {
    let mut l = s.lines();
    let port = l.next()?.trim().parse().ok()?;
    let path = l.next()?.trim();
    path.starts_with("/devtools/").then(|| (port, path.to_string()))
}

async fn dial(port_file: &str) -> Option<Link> {
    let (port, path) = parse_port_file(port_file)?;
    let io = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.ok()?;
    let _ = io.set_nodelay(true);
    Some(Link { io: Box::new(io), path, tunnel: None })
}

async fn local(name: &str, t: &Target) -> Result<Link, String> {
    let dir = config::home().join("profiles").join(name);
    let read = || std::fs::read_to_string(dir.join("DevToolsActivePort")).unwrap_or_default();
    // The browser outlives the daemon, so it may already be running.
    let old = read();
    if let Some(l) = dial(&old).await {
        return Ok(l);
    }
    let bin = match &t.browser {
        Some(b) => PathBuf::from(b),
        None => find_local().ok_or("no Chrome or Chromium found; set browser in ~/.via/config.toml")?,
    };
    let mut cmd = Command::new(&bin);
    cmd.args(flags(t)).arg(format!("--user-data-dir={}", dir.display())).envs(&t.env);
    cmd.arg("about:blank").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    cmd.process_group(0);
    let mut child = cmd.spawn().map_err(|e| format!("{}: {e}", bin.display()))?;
    for _ in 0..t.limit().as_millis() / 100 {
        sleep(Duration::from_millis(100)).await;
        // The file of an earlier run stays until the new browser replaces it.
        let now = read();
        if now != old
            && let Some(l) = dial(&now).await
        {
            return Ok(l);
        }
        if let Ok(Some(s)) = child.try_wait() {
            return Err(format!("the browser exited at once ({s}); is profile {name} open elsewhere?"));
        }
    }
    let _ = child.kill().await;
    Err(format!("the browser didn't open its debugging port in {} s", t.limit().as_secs()))
}

/// Opens an address in the person's own browser, where they are signed in.
pub fn window(url: &str) -> Result<(), String> {
    let open = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let o = std::process::Command::new(open).arg(url).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    match o {
        Ok(s) if s.success() => Ok(()),
        _ => Err(format!("could not open a browser; go to {url}")),
    }
}

fn find_local() -> Option<PathBuf> {
    let apps = [
        // A Mac takes a running copy of an app for the app itself. A person's Chrome then doesn't open
        // from the Dock while via runs another copy of it, so browsers made for automation come first.
        "/Applications/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
    ];
    if let Some(p) = apps.iter().map(Path::new).find(|p| p.exists()) {
        return Some(p.into());
    }
    let path = std::env::var_os("PATH")?;
    NAMES
        .iter()
        .find_map(|b| std::env::split_paths(&path).map(|d| d.join(b)).find(|p| p.is_file()))
}

async fn rex(name: &str, t: &Target, host: &str) -> Result<Link, String> {
    let session = remote_session(host, t.session()).await?;
    // The browser listens on the host's loopback only. The path holds a random ID that must match,
    // so neither an old file nor another program that has since taken the port passes for the browser.
    let common = format!(
        r#"umask 077; d="$HOME/.via/profiles/{name}"; f="$d/DevToolsActivePort"; mkdir -p "$d"
up() {{ [ -s "$f" ] && curl -s -m 2 "http://127.0.0.1:$(head -n1 "$f")/json/version" | grep -qF "$(sed -n 2p "$f")"; }}
show() {{ echo "VIA-UP $(head -n1 "$f") $(sed -n 2p "$f")"; }}
"#
    );
    let probe = format!(
        r#"{common}command -v curl >/dev/null || {{ echo VIA-NOCURL; exit; }}
if up; then show; exit; fi
for b in {bins}; do p=$(command -v "$b") && {{ echo "VIA-BIN $p"; exit; }}; done; echo VIA-NONE"#,
        bins = match &t.browser {
            Some(b) => quote(b),
            None => NAMES.join(" "),
        }
    );
    let mut out = remote_sh(host, &session, &probe).await?;
    if let Some(bin) = field(&out, "VIA-BIN ") {
        let run = format!(
            r#"umask 077; exec {env} {bin} {flags} --user-data-dir="$HOME/.via/profiles/{name}" about:blank"#,
            bin = quote(&bin),
            env = t.env.iter().fold("env".to_string(), |s, (k, v)| s + " " + &quote(&format!("{k}={v}"))),
            flags = flags(t).iter().map(|f| quote(f)).collect::<Vec<_>>().join(" "),
        );
        let label = format!("chrome-{name}");
        let args = ["run", "-s", &session, "--label", &label, "--focus=false", "--json", "--", "sh", "-c", &run];
        rex_cmd(host, &args).await?;
        let wait = format!("{common}for i in $(seq {}); do up && {{ show; exit; }}; sleep 0.2; done; echo VIA-SLOW", t.limit().as_secs() * 5);
        out = remote_sh(host, &session, &wait).await?;
    }
    let Some(up) = field(&out, "VIA-UP ") else {
        return Err(if out.contains("VIA-NONE") {
            format!("no Chrome or Chromium on {host}")
        } else if out.contains("VIA-NOCURL") {
            format!("{host} needs curl")
        } else if out.contains("VIA-SLOW") {
            format!("the browser on {host} didn't start in {} s; see its Rex session {:?}", t.limit().as_secs(), t.session())
        } else {
            format!("unexpected answer from {host}: {}", out.trim())
        });
    };
    let (port, path) = parse_port_file(&up.replacen(' ', "\n", 1)).ok_or("bad port from the host")?;

    // A Unix socket at this end, so that no other user of this machine reaches the browser.
    // Rex replaces a socket that a killed tunnel left behind.
    let sock = config::home().join("run").join(format!("{name}.sock"));
    // Tunnels that were killed leave their blocks behind in via's own session.
    let _ = rex_cmd(host, &["forward", "close", "--orphaned", "-s", &session]).await;
    let tunnel = Command::new("rex")
        .args(["-S", host, "forward", "new", "--session", &session, "-L"])
        .arg(format!("{}:127.0.0.1:{port}", sock.display()))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("rex: {e}"))?;
    for _ in 0..100 {
        sleep(Duration::from_millis(100)).await;
        if let Ok(io) = tokio::net::UnixStream::connect(&sock).await {
            return Ok(Link { io: Box::new(io), path, tunnel: Some(tunnel) });
        }
    }
    Err(format!("the tunnel to {host} didn't open"))
}

fn field(out: &str, key: &str) -> Option<String> {
    out.lines().find_map(|l| l.trim().strip_prefix(key)).map(|s| s.trim().to_string())
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

async fn rex_out(host: &str, args: &[&str]) -> Result<std::process::Output, String> {
    let run = Command::new("rex")
        .args(["-S", host, "--timeout", "25s"])
        .args(args)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    tokio::time::timeout(Duration::from_secs(40), run)
        .await
        .map_err(|_| format!("{host} didn't answer in 40 s"))?
        .map_err(|e| format!("rex: {e}"))
}

async fn rex_cmd(host: &str, args: &[&str]) -> Result<String, String> {
    let o = rex_out(host, args).await?;
    if !o.status.success() {
        let e = String::from_utf8_lossy(&o.stderr);
        return Err(format!("rex on {host}: {}", e.trim().trim_start_matches("Error: ")));
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

async fn remote_session(host: &str, label: &str) -> Result<String, String> {
    let list: Value = serde_json::from_str(&rex_cmd(host, &["ls", "--json"]).await?).map_err(|e| e.to_string())?;
    let rows = list.as_array().or_else(|| list["sessions"].as_array());
    let found = rows.into_iter().flatten().find(|s| s["label"] == label);
    if let Some(id) = found.and_then(|s| s["session_id"].as_str()) {
        return Ok(id.into());
    }
    let made = rex_cmd(host, &["new", label, "--json"]).await?;
    let made: Value = serde_json::from_str(&made).map_err(|e| e.to_string())?;
    made["session_id"].as_str().map(Into::into).ok_or("rex made no session".into())
}

/// Makes the folder for the shared socket on the host, private to its owner, and returns via's session there.
pub async fn prepare_share(host: &str) -> Result<String, String> {
    let session = remote_session(host, config::SESSION).await?;
    let out = remote_sh(host, &session, r#"umask 077; mkdir -p "$HOME/.via" && chmod 700 "$HOME/.via" && echo VIA-OK"#).await?;
    if out.contains("VIA-OK") { Ok(session) } else { Err(format!("{host}: {}", out.trim())) }
}

/// Runs a script in a pane of its own, reads what it printed, and closes the pane.
async fn remote_sh(host: &str, session: &str, script: &str) -> Result<String, String> {
    let args = ["run", "-s", session, "--label", "via-setup", "--keep-open", "--focus=false", "--json", "--wait", "--"];
    let made = rex_out(host, &[&args[..], &["sh", "-c", script]].concat()).await?;
    let block = serde_json::Deserializer::from_slice(&made.stdout)
        .into_iter::<Value>()
        .find_map(|v| v.ok()?["block_ids"][0].as_str().map(str::to_string))
        .ok_or_else(|| format!("rex on {host}: {}", String::from_utf8_lossy(&made.stderr).trim()))?;
    let out = rex_cmd(host, &["capture", "-s", session, "-b", &block, "--trim", "--unwrap"]).await;
    let _ = rex_cmd(host, &["block", "close", "-s", session, &block]).await;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn port_file() {
        assert_eq!(parse_port_file("4242\n/devtools/browser/x"), Some((4242, "/devtools/browser/x".into())));
        assert_eq!(parse_port_file("4242\n"), None);
        assert_eq!(field("junk\n VIA-BIN /usr/bin/x \n", "VIA-BIN "), Some("/usr/bin/x".into()));
        assert_eq!(quote("a'b"), r"'a'\''b'");
    }
}
