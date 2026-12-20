//! Claude Code's own word on each session it runs, in whatever terminal: it writes the state
//! of each to `<its folder>/sessions/<pid>.json` (what `claude agents` lists): `status`
//! "busy" or "idle"; "waiting", with `waitingFor` ("permission prompt", "dialog open", "input
//! needed", …), while a dialog or a question is open; and `statusUpdatedAt`, in milliseconds
//! since 1970, when the status last changed. Read from its program (2.1.328 and 2.1.332);
//! anything else is not known.

use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use serde_json::Value;

use crate::{
    model::{Ask, Prompt},
    sources::open_plain,
};

/// The most of a state file that is read: a few hundred bytes of JSON, as Claude Code writes it.
/// One longer is cut short, and so not read at all.
const MOST_STATE: u64 = 64 << 10;

/// What a session of Claude Code is doing, by its own word.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    /// At work on a turn.
    Busy,
    /// Done with its turn: it waits for what it is told next.
    Idle,
    /// A dialog or a question is open in its terminal.
    Asks,
}

/// A session's state, as its file says.
#[derive(Clone, PartialEq, Debug)]
pub struct State {
    pub status: Status,
    /// What it waits for while it asks, in Claude Code's words: "permission prompt".
    pub waiting_for: Option<String>,
    /// Since when, in seconds since 1970.
    pub since: u64,
    /// The file it was read from.
    pub file: PathBuf,
}

impl State {
    /// What it asks, while it asks: a question the window only shows, since Claude Code takes
    /// its answer in its own terminal.
    pub fn ask(&self) -> Option<Ask> {
        (self.status == Status::Asks).then(|| Ask {
            id: None,
            at: self.since,
            prompt: Prompt::Confirm {
                title: asks_for(self.waiting_for.as_deref()),
                message: String::new(),
            },
        })
    }
}

/// What it waits for, in the window's words.
fn asks_for(waiting_for: Option<&str>) -> String {
    match waiting_for {
        Some("permission prompt") => "It asks for your permission".to_owned(),
        Some("input needed") => "It needs your answer".to_owned(),
        Some("dialog open") => "A dialog is open in its terminal".to_owned(),
        Some("sandbox request") => "It asks to change its sandbox".to_owned(),
        Some("goal proposal") => "It proposes a goal".to_owned(),
        Some(other) => format!("It waits: {other}"),
        None => "It waits on an answer".to_owned(),
    }
}

/// The file the Claude Code of process `pid` keeps its state in: in its `CLAUDE_CONFIG_DIR`,
/// else in `.claude` in its home. `None` where its surroundings cannot be read.
pub fn state_file(pid: u32) -> Option<PathBuf> {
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
    Some(config.or(home)?.join("sessions").join(format!("{pid}.json")))
}

/// The state in `file` of the session of process `pid`; `None` where it is missing, cut short,
/// of another process (a number is given again once its process is gone), or says what is not
/// known. The file's folder is named by that process's surroundings: a link there, or what is
/// not a plain file, is not read.
pub fn read(file: &Path, pid: u32) -> Option<State> {
    let (opened, _) = open_plain(file, false)?;
    let mut bytes = Vec::new();
    opened.take(MOST_STATE).read_to_end(&mut bytes).ok()?;
    let state: Value = serde_json::from_slice(&bytes).ok()?;
    if state["pid"].as_u64() != Some(u64::from(pid)) {
        return None;
    }
    let waiting_for = state["waitingFor"].as_str().map(str::to_owned);
    let status = match state["status"].as_str() {
        Some("waiting") => Status::Asks,
        // A dialog can be open while the turn is over.
        _ if waiting_for.is_some() => Status::Asks,
        Some("idle") => Status::Idle,
        Some("busy") => Status::Busy,
        _ => return None,
    };
    let millis = |key: &str| state[key].as_u64().filter(|at| *at > 0);
    let written = || {
        let modified = fs::metadata(file).and_then(|about| about.modified()).ok()?;
        Some(modified.duration_since(UNIX_EPOCH).ok()?.as_millis() as u64)
    };
    let since = millis("statusUpdatedAt")
        .or_else(|| millis("updatedAt"))
        .or_else(written)?;
    Some(State {
        status,
        waiting_for,
        since: since / 1000,
        file: file.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_says_working_waiting_or_asking_and_only_of_its_own_process() {
        let folder = heron_core::test_tmp().join(format!("heron-claude-state-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let file = folder.join("4242.json");
        let state = |json: &str| {
            fs::write(&file, json).unwrap();
            read(&file, 4242)
        };
        let status = |json: &str| state(json).map(|state| state.status);
        let seen = [
            status(r#"{"pid": 4242, "sessionId": "s", "status": "idle", "statusUpdatedAt": 1000}"#),
            status(r#"{"pid": 4242, "status": "busy"}"#),
            status(r#"{"pid": 4242, "status": "waiting", "waitingFor": "permission prompt"}"#),
            status(r#"{"pid": 4242, "status": "idle", "waitingFor": "dialog open"}"#),
            // Another process's, whose number this one has now; a state not known; half a file.
            status(r#"{"pid": 7, "status": "idle"}"#),
            status(r#"{"pid": 4242, "status": "shell"}"#),
            status(r#"{"pid": 42"#),
        ];
        use Status::{Asks, Busy, Idle};
        assert_eq!(seen, [Some(Idle), Some(Busy), Some(Asks), Some(Asks), None, None, None]);
        // Since when: when the status changed, else when the file was last written to.
        let idle = state(r#"{"pid": 4242, "status": "idle", "statusUpdatedAt": 1796000000000}"#).unwrap();
        assert_eq!((idle.since, idle.ask()), (1_796_000_000, None));
        let asking = state(
            r#"{"pid": 4242, "status": "waiting", "waitingFor": "permission prompt", "updatedAt": 1796000060000}"#,
        )
        .unwrap();
        let ask = asking.ask().expect("a question while it asks");
        assert_eq!((ask.id, ask.at), (None, 1_796_000_060));
        assert!(matches!(ask.prompt, Prompt::Confirm { title, .. } if title == "It asks for your permission"));
        let written = state(r#"{"pid": 4242, "status": "busy"}"#).unwrap();
        assert!(written.since > 1_796_000_000, "the file's own time: {}", written.since);
        assert_eq!(read(&folder.join("gone.json"), 4242), None);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn only_a_short_plain_state_file_is_read() {
        let folder = heron_core::test_tmp().join(format!("heron-claude-plain-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let state = r#"{"pid": 4242, "status": "busy", "statusUpdatedAt": 1796000000000}"#;
        let plain = folder.join("plain.json");
        fs::write(&plain, state).unwrap();
        assert!(read(&plain, 4242).is_some());
        // A pipe never answers: it is not waited on.
        let pipe = folder.join("pipe.json");
        crate::sources::tests::pipe_at(&pipe);
        assert_eq!(crate::sources::tests::promptly(move || read(&pipe, 4242)), None);
        // A link is not followed, even to a state that would be read.
        let link = folder.join("link.json");
        std::os::unix::fs::symlink(&plain, &link).unwrap();
        assert_eq!(read(&link, 4242), None);
        // One longer than `MOST_STATE` is cut short, and so not read.
        let long = folder.join("long.json");
        let note = "a".repeat(MOST_STATE as usize);
        fs::write(&long, format!(r#"{{"pid": 4242, "status": "busy", "note": "{note}"}}"#)).unwrap();
        assert_eq!(read(&long, 4242), None);
        fs::remove_dir_all(&folder).unwrap();
    }
}
