//! Which cards are folded, so that only their dash and name show. Remembered between starts in
//! `~/.config/heron/folded`, one key a line, like the mode in `~/.config/heron/look`.

use std::{fs, io, path::PathBuf};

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
        let text = fs::read_to_string(&file).unwrap_or_default();
        let keys = text
            .lines()
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        Self { keys, file: Some(file) }
    }

    pub fn is_folded(&self, item: &Item) -> bool {
        self.keys.contains(&key(item))
    }

    /// Folds `item`'s card when it is open, opens it when it is folded, and remembers that.
    pub fn toggle(&mut self, item_key: &str) -> io::Result<()> {
        match self.keys.iter().position(|key| key == item_key) {
            Some(at) => drop(self.keys.remove(at)),
            None => self.keys.push(item_key.to_owned()),
        }
        let extra = self.keys.len().saturating_sub(KEPT);
        self.keys.drain(..extra);
        let Some(file) = &self.file else {
            return Ok(());
        };
        if let Some(folder) = file.parent() {
            fs::create_dir_all(folder)?;
        }
        fs::write(file, self.keys.iter().map(|key| format!("{key}\n")).collect::<String>())
    }
}

/// What a card's fold is remembered by: something that stays the same for as long as the thing
/// is the same thing, across restarts of the window and of the thing. Not the item's id, since
/// an agent's or a runtime's names its process (a new number each start), and not an agent's
/// name, which follows its terminal tab's title.
pub fn key(item: &Item) -> String {
    match &item.detail {
        Detail::Agent {
            worker: Some(worker), ..
        } => format!("worker:{}", worker.id),
        Detail::Agent {
            session_file: Some(file),
            ..
        } => format!("session:{file}"),
        Detail::Agent { harness, folder, .. } => {
            format!("agent:{harness}:{}", folder.as_deref().unwrap_or_default())
        }
        Detail::Model { runtime, .. } => format!("model:{runtime}"),
        // `incus:<project>/<name>` and `docker:<name>` are already the same across restarts.
        Detail::Incus { .. } | Detail::Docker { .. } => item.id.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_are_kept_in_their_file_and_read_back() {
        let folder = std::env::temp_dir().join(format!("heron-folds-{}", std::process::id()));
        let file = folder.join("heron").join("folded");
        let mut folds = Folds::at(file.clone());
        folds.toggle("docker:ollama").unwrap();
        folds.toggle("session:/a.jsonl").unwrap();
        folds.toggle("docker:ollama").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "session:/a.jsonl\n");
        assert_eq!(Folds::at(file).keys, ["session:/a.jsonl"]);
        fs::remove_dir_all(folder).unwrap();
    }
}
