//! Tern, the terminal the agents run in: which pane holds which session, what its tab is
//! called, whether the agent in it is at work; and typing a reply into an agent's pane.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::Deserialize;
use serde_json::Value;

use crate::sources::{feed, omp};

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
    let out = feed::output_within("tern", &["inspect", "--json"], Duration::from_secs(5))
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

/// An agent in a Tern pane, as far as typing to it goes.
#[derive(Clone, PartialEq, Debug)]
pub struct Agent {
    pub pane: u64,
    /// `omp`, `claude`, `codex`, `opencode`.
    pub harness: String,
    pub pid: u32,
    /// Its OMP session, if Tern names one.
    pub session_file: Option<String>,
}

/// Whether an agent in Tern shows a question or a dialog right now: Enter typed into one would
/// answer it (an approval's highlighted answer is usually "Yes"), so Heron types only when it
/// can tell that none is open.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Typing {
    /// None is open: what is typed goes into its own field for a message.
    Free,
    Asks,
    /// Heron cannot tell, for this program or right now.
    Unknown,
}

impl Typing {
    /// Why nothing is typed, in the window's words; `None` when it can be.
    pub fn why_not(self) -> Option<&'static str> {
        match self {
            Typing::Free => None,
            Typing::Asks => Some("It asks you something in Tern: answer it there first."),
            Typing::Unknown => Some("Heron cannot tell whether it is in the middle of a question here."),
        }
    }
}

/// What came of a reply typed into an agent's pane.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Told {
    /// Pasted, and sent with Enter.
    Sent,
    /// Pasted, but Enter was not pressed, and why, in the window's words: the user presses it in
    /// Tern.
    Pasted(String),
}

impl Told {
    /// What the window says of it.
    pub fn words(&self) -> &str {
        match self {
            Told::Sent => "Typed into Tern.",
            Told::Pasted(why) => why,
        }
    }
}

/// Whether `agent` shows a question right now, read afresh: OMP's from the end of its session,
/// Claude Code's from the state it writes of each running session. Codex and opencode are not
/// known yet: their state is kept by a server of theirs, not seen at work so far.
pub fn typing(agent: &Agent) -> Typing {
    match agent.harness.as_str() {
        "omp" => match &agent.session_file {
            Some(file) if Path::new(file).is_file() => match omp::open_question(file) {
                Some(_) => Typing::Asks,
                None => Typing::Free,
            },
            _ => Typing::Unknown,
        },
        "claude" => match claude_folder(agent.pid) {
            Some(folder) => claude_typing(&folder.join("sessions").join(format!("{}.json", agent.pid)), agent.pid),
            None => Typing::Unknown,
        },
        _ => Typing::Unknown,
    }
}

/// Claude Code writes the state of each session it runs to `<its folder>/sessions/<pid>.json`
/// (what `claude agents` lists): `status` "busy" or "idle"; "waiting", with `waitingFor` ("dialog
/// open", "permission prompt", "input needed", …), while a dialog or a question is open. Read
/// from its program (2.1.328); anything else is not known.
pub fn claude_typing(file: &Path, pid: u32) -> Typing {
    let Ok(state) = fs::read(file)
        .map_err(drop)
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).map_err(drop))
    else {
        return Typing::Unknown;
    };
    if state["pid"].as_u64() != Some(u64::from(pid)) {
        return Typing::Unknown;
    }
    let waits = !state["waitingFor"].is_null();
    match state["status"].as_str() {
        Some("waiting") => Typing::Asks,
        _ if waits => Typing::Asks,
        Some("idle" | "busy") => Typing::Free,
        _ => Typing::Unknown,
    }
}

/// Where the Claude Code of process `pid` keeps its things: its `CLAUDE_CONFIG_DIR`, else
/// `.claude` in its home.
fn claude_folder(pid: u32) -> Option<PathBuf> {
    let environment = fs::read(format!("/proc/{pid}/environ")).ok()?;
    let words = environment
        .split(|byte| *byte == 0)
        .filter_map(|word| std::str::from_utf8(word).ok());
    let (mut config, mut home) = (None, None);
    for word in words {
        if let Some(folder) = word
            .strip_prefix("CLAUDE_CONFIG_DIR=")
            .filter(|folder| !folder.is_empty())
        {
            config = Some(PathBuf::from(folder));
        } else if let Some(folder) = word.strip_prefix("HOME=") {
            home = Some(Path::new(folder).join(".claude"));
        }
    }
    config.or(home)
}

/// Types `text` into the pane of `agent` as if the user typed it there, only when Heron can
/// tell, right now, that it shows no question; and presses Enter if it still shows none once the
/// text is in.
pub fn tell(agent: &Agent, text: &str) -> Result<Told> {
    tell_with(|| Command::new("tern"), || typing(agent), agent.pane, text)
}

/// `tell`, with `tern` as the program that does it and `typing` as how Heron reads, each time
/// it is asked, whether a question shows.
fn tell_with(tern: impl Fn() -> Command, mut typing: impl FnMut() -> Typing, pane: u64, text: &str) -> Result<Told> {
    if let Some(why) = typing().why_not() {
        bail!(why);
    }
    let pane = pane.to_string();
    let send = |words: &[&str]| -> Result<(), String> {
        let out = tern()
            .arg("send")
            .args(words)
            .output()
            .map_err(|error| format!("{error}"))?;
        match out.status.success() {
            true => Ok(()),
            false => Err(String::from_utf8_lossy(&out.stderr).trim().to_owned()),
        }
    };
    // Pasted, so that the lines of a reply are not sent one by one; after `--`, so that a reply
    // that starts with a dash is not taken for one of Tern's own words.
    send(&[pane.as_str(), "paste", "--json", "--", text]).map_err(|why| anyhow!("Tern could not type it: {why}"))?;
    // A question that showed up meanwhile would take Enter as its answer, usually "Yes".
    const NOT_SENT: &str = "Pasted into its pane in Tern but not sent:";
    let why = match typing() {
        Typing::Free => match send(&[pane.as_str(), "keys", "Enter", "--json"]) {
            Ok(()) => return Ok(Told::Sent),
            Err(why) => format!("Tern could not press Enter ({why}). Press Enter there to send it."),
        },
        Typing::Asks => "it asks you something there now. Answer that in Tern first, then press Enter there to \
                         send it."
            .to_owned(),
        Typing::Unknown => "Heron can no longer tell whether it asks you something there. Look in Tern, answer \
                            what it asks if it does, then press Enter there to send it."
            .to_owned(),
    };
    Ok(Told::Pasted(format!("{NOT_SENT} {why}")))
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

    #[test]
    fn claude_code_is_typed_to_only_while_it_shows_no_dialog() {
        let folder = std::env::temp_dir().join(format!("heron-claude-state-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let state = |json: &str| {
            let file = folder.join("4242.json");
            fs::write(&file, json).unwrap();
            claude_typing(&file, 4242)
        };
        let seen = [
            state(r#"{"pid": 4242, "sessionId": "s", "status": "idle", "statusUpdatedAt": 1}"#),
            state(r#"{"pid": 4242, "status": "busy"}"#),
            state(r#"{"pid": 4242, "status": "waiting", "waitingFor": "permission prompt"}"#),
            state(r#"{"pid": 4242, "status": "idle", "waitingFor": "dialog open"}"#),
            // Another process's, whose number this one has now; a state not known; half a file.
            state(r#"{"pid": 7, "status": "idle"}"#),
            state(r#"{"pid": 4242, "status": "shell"}"#),
            state(r#"{"pid": 42"#),
        ];
        assert_eq!(claude_typing(&folder.join("gone.json"), 4242), Typing::Unknown);
        fs::remove_dir_all(&folder).unwrap();
        use Typing::{Asks, Free, Unknown};
        assert_eq!(seen, [Free, Free, Asks, Asks, Unknown, Unknown, Unknown]);
    }

    /// An OMP agent is typed to only when its session can be read, and shows no question.
    #[test]
    fn omp_is_typed_to_only_while_it_asks_nothing() {
        let file = std::env::temp_dir().join(format!("heron-omp-session-{}.jsonl", std::process::id()));
        let agent = |session_file: Option<&Path>| Agent {
            pane: 7,
            harness: "omp".to_owned(),
            pid: 1,
            session_file: session_file.map(|file| file.to_string_lossy().into_owned()),
        };
        let asks = r#"{"type":"message","message":{"role":"assistant","timestamp":1000,"content":[{"type":"toolCall","id":"c1","name":"ask","arguments":{"questions":[{"question":"Red or blue?","options":["red","blue"]}]}}]}}"#;
        fs::write(&file, format!("{asks}\n")).unwrap();
        let asking = typing(&agent(Some(&file)));
        let answered = r#"{"type":"message","message":{"role":"toolResult","toolCallId":"c1","content":[]}}"#;
        fs::write(&file, format!("{asks}\n{answered}\n")).unwrap();
        let answered = typing(&agent(Some(&file)));
        fs::remove_file(&file).unwrap();
        assert_eq!(
            [asking, answered, typing(&agent(Some(&file))), typing(&agent(None))],
            [Typing::Asks, Typing::Free, Typing::Unknown, Typing::Unknown]
        );
        let codex = Agent {
            harness: "codex".to_owned(),
            ..agent(None)
        };
        assert_eq!(typing(&codex), Typing::Unknown);
    }

    /// How Heron reads whether a question shows: once for each of `seen`, in turn.
    fn reads(seen: &[Typing]) -> impl FnMut() -> Typing + '_ {
        let mut seen = seen.iter();
        move || *seen.next().expect("it was read once more than it should be")
    }

    /// What Tern is asked to do: a paste, then Enter once it is seen again that no question
    /// shows; nothing at all while a question shows; and no Enter when one showed up while the
    /// text was pasted.
    #[test]
    fn a_reply_is_pasted_and_sent_only_when_no_question_shows() {
        use Typing::{Asks, Free, Unknown};
        let log = std::env::temp_dir().join(format!("heron-tern-send-{}.log", std::process::id()));
        let tern = || {
            let mut command = Command::new("sh");
            command
                .args([
                    "-c",
                    r#"printf '%s|' "$@" >> "$0"; echo >> "$0"; [ "$3" != keys ] || [ ! -e "$0.no-keys" ] || { echo 'no such pane' >&2; exit 1; }"#,
                ])
                .arg(&log);
            command
        };
        let asked = || {
            let asked = fs::read_to_string(&log).unwrap_or_default();
            let _ = fs::remove_file(&log);
            asked
        };
        let refused = tell_with(tern, reads(&[Asks]), 7, "use blue").unwrap_err();
        assert_eq!(
            refused.to_string(),
            "It asks you something in Tern: answer it there first."
        );
        assert!(tell_with(tern, reads(&[Unknown]), 7, "use blue").is_err());
        assert!(!log.exists(), "Tern was asked to type while it could not be told");

        assert_eq!(
            tell_with(tern, reads(&[Free, Free]), 7, "--use\nblue").unwrap(),
            Told::Sent
        );
        assert_eq!(
            asked(),
            "send|7|paste|--json|--|--use\nblue|\nsend|7|keys|Enter|--json|\n"
        );

        // A question showed up while it was pasted: the text stays, and the user presses Enter.
        let told = tell_with(tern, reads(&[Free, Asks]), 7, "use blue").unwrap();
        assert_eq!(asked(), "send|7|paste|--json|--|use blue|\n");
        assert_eq!(
            told.words(),
            "Pasted into its pane in Tern but not sent: it asks you something there now. Answer that in Tern \
             first, then press Enter there to send it."
        );
        let told = tell_with(tern, reads(&[Free, Unknown]), 7, "use blue").unwrap();
        assert_eq!(asked(), "send|7|paste|--json|--|use blue|\n");
        assert!(matches!(&told, Told::Pasted(why) if why.contains("Heron can no longer tell")));

        // Pasted, but Tern could not press Enter: not pasted a second time by trying again.
        let no_keys = log.with_extension("log.no-keys");
        fs::write(&no_keys, "").unwrap();
        let told = tell_with(tern, reads(&[Free, Free]), 7, "use blue");
        fs::remove_file(&no_keys).unwrap();
        assert_eq!(asked(), "send|7|paste|--json|--|use blue|\nsend|7|keys|Enter|--json|\n");
        assert_eq!(
            told.unwrap().words(),
            "Pasted into its pane in Tern but not sent: Tern could not press Enter (no such pane). Press Enter \
             there to send it."
        );
    }
}
