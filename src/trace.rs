//! Links the log to the agents' own transcripts, by way of Wadachi (github.com/taituo/wadachi).
//! The transcript already holds each via command and its answer, so only the link is stored.
use crate::config;
use crate::proto::Entry;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// The session of the agent that runs this command, as `harness:id`, from what its harness sets.
pub fn session() -> Option<String> {
    let var = |n| std::env::var(n).ok().filter(|v: &String| !v.is_empty());
    var("VIA_SESSION")
        .filter(|s| s.contains(':'))
        .or_else(|| var("CODEX_THREAD_ID").map(|s| format!("codex:{s}")))
        .or_else(|| var("CLAUDE_CODE_SESSION_ID").map(|s| format!("claude-code:{s}")))
}

/// The session's ID in a Wadachi store (SPEC.md section 7).
pub fn wadachi_id(session: &str) -> Option<String> {
    let (harness, id) = session.split_once(':')?;
    let h = Sha256::digest(format!("{harness}\n{id}"));
    Some(h.iter().take(8).fold("s_".into(), |s, b| format!("{s}{b:02x}")))
}

/// Writes the log as the annotation layer `via`, rebuilt whole each time, for the sessions the
/// store already has: Wadachi rejects annotations without a session.
pub fn export(store: Option<&str>) -> Result<String, String> {
    let store = match (store, std::env::var_os("WADACHI_STORE")) {
        (Some(s), _) => PathBuf::from(s),
        (None, Some(s)) => s.into(),
        (None, None) => PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".wadachi/store"),
    };
    let log = std::fs::read_to_string(config::home().join("log.jsonl")).unwrap_or_default();
    let mut by: BTreeMap<String, String> = BTreeMap::new();
    for e in log.lines().filter_map(|l| serde_json::from_str::<Entry>(l).ok()) {
        let Some(id) = e.session.as_deref().and_then(wadachi_id) else { continue };
        let v = json!({"agent": e.agent, "target": e.target, "cmd": e.cmd, "status": e.status, "result": e.result, "ms": e.ms});
        let by_rule = json!({"kind": "rule", "ref": concat!("via/", env!("CARGO_PKG_VERSION"))});
        let mut a = json!({"on": id, "layer": "via", "origin": "observed", "by": by_rule, "v": v});
        if let Some(t) = chrono::DateTime::from_timestamp_millis(e.at) {
            // Wadachi's form drops trailing zeros.
            let t = t.format("%Y-%m-%dT%H:%M:%S%.3f").to_string();
            a["at"] = json!(format!("{}Z", t.trim_end_matches('0').trim_end_matches('.')));
        }
        // serde_json sorts keys, which with these plain values is the canonical form Wadachi asks for.
        by.entry(id).or_default().push_str(&format!("{a}\n"));
    }
    let has = |id: &str| ["jsonl", "jsonl.zst"].iter().any(|x| store.join(format!("sessions/{id}.{x}")).exists());
    let (found, missing): (Vec<_>, Vec<_>) = by.into_iter().partition(|(id, _)| has(id));
    let dir = store.join("annotations/via");
    for (id, lines) in &found {
        std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(dir.join(format!("{id}.jsonl")), lines))
            .map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let s = |n: usize| if n == 1 { "" } else { "s" };
    let mut out = format!("ok linked {} session{} in {}", found.len(), s(found.len()), store.display());
    if !missing.is_empty() {
        out += &format!("\n{} session{} not in the store yet: run wadachi dump, then this again", missing.len(), s(missing.len()));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn same_id_as_wadachi() {
        let id = super::wadachi_id("codex:a").unwrap();
        assert_eq!(id, "s_c8c22191d147a653");
    }
}
