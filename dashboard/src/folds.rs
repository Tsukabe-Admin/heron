//! Which cards are folded, so that only their dash and name show. Remembered between starts in
//! `~/.config/heron/folded`, one key a line, like the mode in `~/.config/heron/look`.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use crate::{
    look,
    model::{Detail, Item},
};

/// How many folds are remembered: the newest.
const KEPT: usize = 200;

#[derive(Default)]
pub struct Folds {
    /// Oldest first.
    keys: Vec<String>,
    /// Where they are kept. `None` keeps them only while the window is open, as tests do.
    file: Option<PathBuf>,
}

impl Folds {
    /// The folds remembered in `~/.config/heron/folded`.
    pub fn load() -> Self {
        look::config_dir().map_or_else(Self::default, |folder| Self::at(folder.join("folded")))
    }

    /// The folds remembered in `file`, which need not exist yet.
    pub fn at(file: PathBuf) -> Self {
        let keys = keys_in(&fs::read_to_string(&file).unwrap_or_default());
        Self { keys, file: Some(file) }
    }

    pub fn is_folded(&self, item: &Item) -> bool {
        self.holds(&key(item))
    }

    /// Whether the card with `item_key` is folded: by that key, or by the one it shared
    /// before keys named the process, which still counts until the card is opened.
    fn holds(&self, item_key: &str) -> bool {
        let shared = shared(item_key);
        self.keys
            .iter()
            .any(|key| key == item_key || Some(key.as_str()) == shared)
    }

    /// Folds `item`'s card when it is open, opens it when it is folded, and remembers that.
    /// Another window may have changed the file since this one read it: the change is made to
    /// what the file holds now, so that the other window's folds stay.
    pub fn toggle(&mut self, item_key: &str) -> io::Result<()> {
        let folded = self.holds(item_key);
        if let Some(text) = self.file.as_ref().and_then(|file| fs::read_to_string(file).ok()) {
            self.keys = keys_in(&text);
        }
        let shared = shared(item_key);
        self.keys.retain(|key| key != item_key && Some(key.as_str()) != shared);
        if !folded {
            self.keys.push(item_key.to_owned());
        }
        let extra = self.keys.len().saturating_sub(KEPT);
        self.keys.drain(..extra);
        let Some(file) = &self.file else {
            return Ok(());
        };
        let keys = self.keys.iter().map(|key| format!("{key}\n"));
        write_whole(file, &keys.collect::<String>())
    }
}

/// Puts `text` in `file`, making its folder first. Written whole beside it, then put in its
/// place: the file is never half written. Each window writes its own, so two never write into
/// one.
pub fn write_whole(file: &Path, text: &str) -> io::Result<()> {
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    let fresh = file.with_extension(format!("{}.new", std::process::id()));
    fs::write(&fresh, text)?;
    fs::rename(&fresh, file)
}

fn keys_in(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The key every card of its kind in one place shared before keys named the process:
/// `agent:<harness>:<folder>` for `agent:<harness>:<folder>:<pid>`, `model:<runtime>` for
/// `model:<runtime>:<pid>`.
fn shared(key: &str) -> Option<&str> {
    let (shared, pid) = key.rsplit_once(':')?;
    let named = (key.starts_with("agent:") || key.starts_with("model:")) && pid.parse::<u32>().is_ok();
    named.then_some(shared)
}

/// What a card's fold is remembered by: something that stays the same for as long as the thing
/// is the same thing, across restarts of the window, and of the thing where that can be told.
/// Not the item's id, which names an agent's or a runtime's process, and not an agent's name,
/// which follows its terminal tab's title. An agent's session, or the agent Heron started,
/// outlives its process. An agent without either, and a model runtime, are known by their
/// process as well: two `claude` can work in one folder, two `python` can hold a card, and each
/// card folds alone. Their folds last as long as the program.
pub fn key(item: &Item) -> String {
    match &item.detail {
        Detail::Agent {
            worker: Some(worker), ..
        } => format!("worker:{}", worker.id),
        Detail::Agent { harness, .. } if harness == "antigravity" => item.id.clone(),
        Detail::Agent {
            session_file: Some(file),
            ..
        } => format!("session:{file}"),
        Detail::Agent {
            harness, folder, pid, ..
        } => {
            format!("agent:{harness}:{}:{pid}", folder.as_deref().unwrap_or_default())
        }
        Detail::Model { runtime, pid, .. } => format!("model:{runtime}:{pid}"),
        // `incus:<project>/<name>` and `docker:<name>` are already the same across restarts.
        Detail::Incus { .. } | Detail::Docker { .. } => item.id.clone(),
    }
}

#[cfg(test)]
mod tests {
    use crate::model::{Isolation, Kind, Source, Uses};

    use super::*;

    fn item(kind: Kind, pid: u32, detail: Detail) -> Item {
        Item {
            id: format!("process:{pid}"),
            source: Source::Process,
            kind,
            isolation: Isolation::Process,
            name: "claude in heron".to_owned(),
            running: true,
            started_by: "a terminal".to_owned(),
            owner: None,
            uses: Uses::default(),
            now: "quiet".to_owned(),
            active: false,
            since: None,
            detail,
            ending: None,
        }
    }

    /// A `claude` in a terminal: no session file of its own.
    fn agent(pid: u32) -> Item {
        let detail = Detail::Agent {
            state_file: None,
            harness: "claude".to_owned(),
            pid,
            folder: Some("/home/u/Projects/heron".to_owned()),
            pane: None,
            session_file: None,
            last_deed: None,
            helpers: Vec::new(),
            asks: Vec::new(),
            worker: None,
        };
        item(Kind::Agent, pid, detail)
    }

    /// A program nobody has a name for that holds memory on a graphics card.
    fn runtime(pid: u32) -> Item {
        let detail = Detail::Model {
            runtime: "python".to_owned(),
            pid,
            loaded: Vec::new(),
        };
        item(Kind::Model, pid, detail)
    }

    #[test]
    fn two_programs_of_a_kind_in_one_place_fold_apart() {
        assert_ne!(key(&agent(4100)), key(&agent(4200)));
        assert_ne!(key(&runtime(5197)), key(&runtime(5300)));
        // The next look sees it at work: the same card, the same key.
        let mut later = agent(4100);
        later.now = "working".to_owned();
        later.active = true;
        later.uses.cpu_percent = Some(80);
        assert_eq!(key(&later), key(&agent(4100)));

        let mut folds = Folds::default();
        folds.toggle(&key(&agent(4100))).unwrap();
        assert!(folds.is_folded(&later));
        assert!(!folds.is_folded(&agent(4200)));
        assert!(!folds.is_folded(&runtime(4100)));
    }

    #[test]
    fn a_fold_remembered_before_keys_named_the_process_holds_until_the_card_is_opened() {
        let mut folds = Folds {
            keys: vec![
                "model:python".to_owned(),
                "agent:claude:/home/u/Projects/heron".to_owned(),
            ],
            file: None,
        };
        assert!(folds.is_folded(&runtime(5197)));
        assert!(folds.is_folded(&agent(4100)));
        folds.toggle(&key(&runtime(5197))).unwrap();
        assert!(!folds.is_folded(&runtime(5197)));
        assert_eq!(folds.keys, ["agent:claude:/home/u/Projects/heron"]);
    }

    #[test]
    fn two_windows_keep_each_others_folds() {
        let folder = heron_core::test_tmp().join(format!("heron-folds-two-{}", std::process::id()));
        let file = folder.join("folded");
        let mut first = Folds::at(file.clone());
        let mut second = Folds::at(file.clone());
        first.toggle("docker:ollama").unwrap();
        second.toggle("session:/a.jsonl").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "docker:ollama\nsession:/a.jsonl\n");
        // The first window opens its card again; the second window's fold stays.
        first.toggle("docker:ollama").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "session:/a.jsonl\n");
        let beside: Vec<_> = fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(beside, ["folded"], "nothing is left beside the file");
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn folds_are_kept_in_their_file_and_read_back() {
        let folder = heron_core::test_tmp().join(format!("heron-folds-{}", std::process::id()));
        let file = folder.join("heron").join("folded");
        let mut folds = Folds::at(file.clone());
        folds.toggle("docker:ollama").unwrap();
        folds.toggle("session:/a.jsonl").unwrap();
        folds.toggle("docker:ollama").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "session:/a.jsonl\n");
        assert_eq!(Folds::at(file).keys, ["session:/a.jsonl"]);
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn antigravity_conversations_without_transcript_fold_by_id() {
        let mut first = agent(0);
        first.id = "antigravity:c1".to_owned();
        if let Detail::Agent { harness, .. } = &mut first.detail {
            *harness = "antigravity".to_owned();
        }
        let mut second = first.clone();
        second.id = "antigravity:c2".to_owned();
        assert_eq!(key(&first), "antigravity:c1");
        assert_ne!(key(&first), key(&second));

        // Fold key must stay identical once transcript.jsonl appears on disk.
        if let Detail::Agent { session_file, .. } = &mut first.detail {
            *session_file =
                Some("/home/u/.gemini/antigravity/brain/c1/.system_generated/logs/transcript.jsonl".to_owned());
        }
        assert_eq!(key(&first), "antigravity:c1");
    }
}
