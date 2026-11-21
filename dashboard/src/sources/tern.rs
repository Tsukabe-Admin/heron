//! Tern, the terminal the agents run in: which pane holds which session, what its tab is
//! called, and whether the agent in it is at work.

use std::{
    collections::HashMap,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

/// The kinds of `tern events` after which the panes are read again. Every `tern` command,
/// this program's own included, also makes a `client_connected` and a `client_left` event:
/// those are left out, or reading the panes would ask for itself for ever.
pub const EVENTS: &str = "pane_spawned,pane_closed,pane_exited,title_changed,cwd_changed";

#[derive(Clone, PartialEq, Debug)]
pub struct Pane {
    pub id: u64,
    /// The number of its tab, as the tab bar counts.
    pub tab: Option<u32>,
    pub title: String,
    pub folder: String,
    /// The OMP session shown in it, if any.
    pub session_file: Option<String>,
    /// Tern's own word on whether the agent in it is at work.
    pub working: bool,
    /// When something was last printed in it, in seconds since 1970.
    pub last_output: u64,
}

pub fn panes() -> Result<Vec<Pane>> {
    let out = Command::new("tern")
        .args(["inspect", "--json"])
        .output()
        .context("could not run `tern`; is Tern installed?")?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr).trim().to_owned()
    );
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    parse(&out.stdout, now)
}

/// `now`: seconds since 1970.
fn parse(json: &[u8], now: u64) -> Result<Vec<Pane>> {
    #[derive(Deserialize)]
    struct Inspect {
        #[serde(default)]
        panes: Vec<RawPane>,
        #[serde(default)]
        sessions: Vec<Session>,
    }
    #[derive(Deserialize)]
    struct RawPane {
        pane: u64,
        #[serde(default)]
        title: String,
        #[serde(default)]
        cwd: String,
        omp_session_file: Option<String>,
        #[serde(default)]
        working: bool,
        #[serde(default)]
        quiet_ms: u64,
    }
    #[derive(Deserialize)]
    struct Session {
        #[serde(default)]
        tabs: Vec<Tab>,
    }
    #[derive(Deserialize)]
    struct Tab {
        number: u32,
        #[serde(default)]
        blocks: Vec<Block>,
    }
    #[derive(Deserialize)]
    struct Block {
        id: u64,
    }

    let inspect: Inspect = serde_json::from_slice(json).context("unexpected `tern inspect` output")?;
    let tabs: HashMap<u64, u32> = inspect
        .sessions
        .iter()
        .flat_map(|session| &session.tabs)
        .flat_map(|tab| tab.blocks.iter().map(|block| (block.id, tab.number)))
        .collect();
    let panes = inspect.panes.into_iter().map(|pane| Pane {
        tab: tabs.get(&pane.pane).copied(),
        id: pane.pane,
        title: pane.title,
        folder: pane.cwd,
        session_file: pane.omp_session_file,
        working: pane.working,
        last_output: now.saturating_sub(pane.quiet_ms / 1000),
    });
    Ok(panes.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pane_gets_its_tab_number_and_its_session() {
        let json = br#"{"panes": [
            {"pane": 7, "title": "MCP: test", "cwd": "/home/u/p", "omp_session_file": "/s/a.jsonl", "working": true, "quiet_ms": 2500},
            {"pane": 9, "title": "fish", "cwd": "/home/u", "omp_session_file": null, "working": false, "quiet_ms": 0}],
          "sessions": [{"tabs": [{"number": 4, "blocks": [{"id": 7}]}, {"number": 5, "blocks": [{"id": 9}]}]}],
          "clients": []}"#;
        let panes = parse(json, 1000).unwrap();
        assert_eq!(panes[0].tab, Some(4));
        assert_eq!(panes[0].session_file.as_deref(), Some("/s/a.jsonl"));
        assert!(panes[0].working);
        assert_eq!(panes[0].last_output, 998);
        assert_eq!((panes[1].tab, panes[1].session_file.clone()), (Some(5), None));
    }
}
