//! `via run`: runs a script from an add-on as one unit that can be watched and stopped.
use crate::config;
use crate::proto::*;
use std::io::{BufRead, BufReader};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::Command;

pub fn run(args: &[String]) -> Result<i32, String> {
    let (name, rest) = args.split_first().ok_or("usage: via run ADDON/SCRIPT [ARGUMENT...]")?;
    let (addon, script) = name.split_once('/').unwrap_or((name, "run"));
    if !config::valid_name(addon) || !config::valid_name(script) {
        return Err(format!("{name:?} is not an add-on's script, such as tori/search"));
    }
    let dir = config::home().join("addons").join(addon);
    let file = dir.join(format!("{script}.sh"));
    if !file.is_file() {
        return Err(format!("no script {}", file.display()));
    }
    let agent = crate::agent();
    let mut s = crate::connect()?;
    crate::send(&mut s, &Request::Begin { agent: agent.clone(), name: format!("{addon}/{script}"), args: rest.len() })?;
    let mut lines = BufReader::new(s.try_clone().map_err(|e| e.to_string())?).lines();
    let id = lines.next().and_then(Result::ok).ok_or("the daemon gave no answer")?;
    let id: u64 = id.parse().map_err(|_| format!("the daemon is older than this command; run via stop ({id})"))?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // The script finds this very via first in its PATH.
    let path = std::env::var_os("PATH").unwrap_or_default();
    let dirs = exe.parent().map(Into::into).into_iter().chain(std::env::split_paths(&path));
    let mut child = Command::new("sh")
        .arg(&file)
        .args(rest)
        .env("VIA_RUN", id.to_string())
        .env("VIA_AGENT", &agent)
        .env("PATH", std::env::join_paths(dirs).map_err(|e| e.to_string())?)
        .process_group(0)
        .spawn()
        .map_err(|e| format!("{}: {e}", file.display()))?;
    let group = format!("-{}", child.id());
    // The daemon says a word when someone stops the run in the overview, or when it goes away.
    std::thread::spawn(move || {
        let _ = lines.next();
        let _ = Command::new("kill").args(["-TERM", "--", &group]).status();
    });
    let st = child.wait().map_err(|e| e.to_string())?;
    let code = st.code().unwrap_or_else(|| 128 + st.signal().unwrap_or(0));
    let _ = crate::send(&mut s, &Request::End { code });
    Ok(code)
}
