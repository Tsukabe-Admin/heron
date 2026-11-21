//! One shape for everything the window shows: an agent, a program that runs a language
//! model, a container, a virtual machine. Whatever a thing is, it says how far it is kept
//! apart from the rest of the PC, who started it, what it uses and what it is doing now.

use heron_core::incus::Usage;
use serde::Serialize;

/// How far a thing is kept apart from the rest of the PC. The wall is grouped by this.
#[derive(Serialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum Isolation {
    /// A plain program: it sees the files and the network that its user sees.
    Process,
    /// Its own file system and process list, on this PC's kernel.
    Container,
    /// A whole computer in software, with its own kernel.
    Vm,
}

#[derive(Serialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// An AI that acts: a session of OMP or of another harness.
    Agent,
    /// A program that keeps language models loaded and answers with them.
    Model,
    /// A container or a virtual machine.
    Machine,
}

/// Where the facts about an item come from.
#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    Process,
    Incus,
    Docker,
}

#[derive(Serialize, Clone, PartialEq, Debug)]
pub struct Item {
    /// The same for as long as the thing lives: `incus:ai-sandbox/debian-13-ab12cd`,
    /// `docker:ollama`, `process:5197`.
    pub id: String,
    pub source: Source,
    pub kind: Kind,
    pub isolation: Isolation,
    pub name: String,
    pub running: bool,
    /// In words: "Tern, tab 3", "systemd service ollama", "docker compose, project local-ai".
    pub started_by: String,
    /// The `id` of the agent that started it, when that is known.
    pub owner: Option<String>,
    pub uses: Uses,
    /// What it is doing now, in one line.
    pub now: String,
    /// Something in it is at work at this moment.
    pub active: bool,
    /// When it last did something, in seconds since 1970.
    pub since: Option<u64>,
    pub detail: Detail,
}

/// Rounded to what a person can see, so that a change too small to notice does not redraw
/// the window.
#[derive(Serialize, Clone, Copy, PartialEq, Default, Debug)]
pub struct Uses {
    /// Of one processor core: 250 means two and a half cores.
    pub cpu_percent: Option<u32>,
    pub memory_mib: Option<u64>,
    pub gpu_mib: Option<u64>,
    /// Whether it can reach a network at all.
    pub network: Option<bool>,
}

#[derive(Serialize, Clone, PartialEq, Debug)]
#[serde(tag = "what", rename_all = "kebab-case")]
pub enum Detail {
    Agent {
        /// `omp`, `claude`, `codex`, `opencode`.
        harness: String,
        pid: u32,
        folder: Option<String>,
        /// The Tern pane it runs in.
        pane: Option<u64>,
        session_file: Option<String>,
        /// The last command it ran or file it changed: "bash cargo test".
        last_deed: Option<String>,
        /// Programs it started that are still running, as command lines.
        helpers: Vec<String>,
    },
    Model {
        /// `ollama`, `lm-studio`, or the program's own name.
        runtime: String,
        pid: u32,
        loaded: Vec<Loaded>,
    },
    Incus {
        project: String,
        /// The template it was made from; `None` when it was not made by the sandbox server.
        template: Option<String>,
        task: Option<String>,
        /// Seconds since 1970 at which the timer deletes it.
        expires_at: Option<u64>,
        snapshots: Vec<String>,
    },
    Docker {
        container_id: String,
        image: String,
        ports: String,
    },
}

/// A language model that a runtime holds in memory.
#[derive(Serialize, Clone, PartialEq, Debug)]
pub struct Loaded {
    pub name: String,
    pub memory_mib: u64,
    pub gpu_mib: u64,
    pub context: u64,
    /// Seconds since 1970 at which the runtime drops it, unless it is used again.
    pub unloads_at: Option<u64>,
}

/// One place the window reads from, and whether it answered.
#[derive(Serialize, Clone, PartialEq, Debug)]
pub struct SourceState {
    pub name: &'static str,
    /// `None`: it answered. Otherwise why its part of the wall is empty.
    pub missing: Option<String>,
}

/// Everything the watcher sees at one moment.
#[derive(Serialize, Clone, PartialEq, Default, Debug)]
pub struct Sight {
    pub items: Vec<Item>,
    pub sources: Vec<SourceState>,
    /// How much of the sandboxes' shared budget is in use.
    pub budget: Usage,
}

/// A name without the icon characters that terminals put in titles: they belong to icon
/// fonts (Unicode's private use areas) and show as empty boxes anywhere else.
pub fn plain(title: &str) -> String {
    let private =
        |c: char| matches!(c, '\u{e000}'..='\u{f8ff}' | '\u{f0000}'..='\u{ffffd}' | '\u{100000}'..='\u{10fffd}');
    title
        .chars()
        .filter(|c| !private(*c))
        .collect::<String>()
        .trim()
        .to_owned()
}

/// `value` rounded to two digits that count, so 1234 becomes 1200 and 87 stays 87.
pub fn two_digits(value: u64) -> u64 {
    let mut step = 1;
    while value / step >= 100 {
        step *= 10;
    }
    (value + step / 2) / step * step
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_are_dropped_from_a_title_and_the_words_are_kept() {
        assert_eq!(plain("\u{f0e84} RAG: Security check"), "RAG: Security check");
        assert_eq!(plain("~/chat - fish"), "~/chat - fish");
        assert_eq!(plain("\u{e7b0}"), "");
    }

    #[test]
    fn numbers_keep_two_digits_that_count() {
        assert_eq!(two_digits(0), 0);
        assert_eq!(two_digits(87), 87);
        assert_eq!(two_digits(1234), 1200);
        assert_eq!(two_digits(1296), 1300);
        assert_eq!(two_digits(11264), 11000);
    }
}
