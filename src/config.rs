//! `~/.via`: the target list, the socket, browser profiles and the log.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Target {
    /// The Rex host that runs the browser. Without it, the browser runs on this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rex: Option<String>,
    #[serde(default = "yes")]
    pub headless: bool,
    /// A Chromium-based browser to use instead of the first one found.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser: Option<String>,
    /// A program that drives something else than a browser. See docs/DRIVERS.md.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<Vec<String>>,
    /// The browser window's width and height, as in 1280x800.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    /// More command line arguments for the browser.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// The label of the Rex session that holds a remote browser.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Seconds to wait for the browser to start, a page to load, or a text to appear.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    /// Seconds that an agent keeps still after a person has used its page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<u64>,
    /// The address of a remote desktop that shows the browser, for via watch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
    /// Environment variables for the browser or driver, such as DISPLAY.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

impl Target {
    pub fn limit(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.timeout.unwrap_or(15))
    }
    pub fn hold(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.hold.unwrap_or(10))
    }
    pub fn session(&self) -> &str {
        self.session.as_deref().unwrap_or(SESSION)
    }
}

/// The Rex session on a host that holds via's panes and tunnels, unless the target names another.
pub const SESSION: &str = "via";

fn yes() -> bool {
    true
}

impl Default for Target {
    fn default() -> Self {
        Target {
            rex: None,
            headless: true,
            browser: None,
            driver: None,
            size: None,
            args: vec![],
            session: None,
            timeout: None,
            hold: None,
            view: None,
            env: BTreeMap::new(),
        }
    }
}

pub fn home() -> PathBuf {
    if let Some(p) = std::env::var_os("VIA_HOME") {
        return p.into();
    }
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".via")
}

pub fn socket() -> PathBuf {
    std::env::var_os("VIA_SOCK").map_or_else(|| home().join("via.sock"), Into::into)
}

/// Creates `~/.via` so that only its owner can enter: whoever reaches the socket controls the browsers.
pub fn prepare() -> std::io::Result<()> {
    for d in [home(), home().join("profiles"), home().join("run")] {
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&d)?;
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

pub fn load() -> Result<BTreeMap<String, Target>, String> {
    let path = home().join("config.toml");
    let mut map: BTreeMap<String, Target> = match std::fs::read_to_string(&path) {
        Ok(s) => toml::from_str(&s).map_err(|e| format!("{}: {e}", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    if let Some(bad) = map.keys().find(|n| !valid_name(n)) {
        return Err(format!("{}: bad target name {bad:?}", path.display()));
    }
    map.entry("web".into()).or_default();
    Ok(map)
}

/// Changes the target list. Others may change or read it at the same time, so it is locked for
/// writers and replaced in one step for readers.
pub fn change(f: impl FnOnce(&mut BTreeMap<String, Target>) -> Result<(), String>) -> Result<(), String> {
    prepare().map_err(|e| e.to_string())?;
    let lock = std::fs::File::create(home().join("config.lock")).map_err(|e| e.to_string())?;
    lock.lock().map_err(|e| e.to_string())?;
    let mut map = load()?;
    f(&mut map)?;
    let text = toml::to_string(&map).map_err(|e| e.to_string())?;
    let new = home().join("config.toml.new");
    std::fs::write(&new, text).and_then(|()| std::fs::rename(&new, home().join("config.toml"))).map_err(|e| e.to_string())
}

/// Names end up in paths and remote scripts, so they stay plain.
pub fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && n.len() <= 24
        && !n.starts_with('-')
        && n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}
