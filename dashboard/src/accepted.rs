//! Which models the user accepted in the PC's memory, so that the window stops warning of them.
//! Remembered between starts in `~/.config/heron/accepted`, a line a model, like the folds in
//! `~/.config/heron/folded`: the runtime, the model's name and how much of it was in the PC's
//! memory then, in percent, with a tab between them.
//!
//! A model is known by its runtime and its name, not by the runtime's process, which is
//! another after every restart: what is accepted stays accepted when Heron, the runtime or the
//! PC starts again, and while the model is not loaded at all. Everything that warns of a
//! spilled model asks here first (`Accepted::spill`): the plate on the runtime's card, the one
//! in its view, the desktop's notification and the count in `now.json`.

use std::{fs, io, path::PathBuf};

use crate::{folds, look, model::Loaded};

/// How many points more of a model than were accepted may lie in the PC's memory before the
/// window warns again. What a runtime puts on the card differs a little from load to load: on
/// 2026-11-28 Ollama said 93% and 85% of bge-m3 for the same full cards.
pub const WORSE_BY: u32 = 10;

/// How a model that spilled into the PC's memory stands with the user.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Spill {
    /// Nobody accepted it: the window warns.
    Warns { percent: u32 },
    /// The user accepted this much of it there, or about as much: a plain fact.
    Accepted { percent: u32 },
    /// More of it is there than the user accepted, by more than `WORSE_BY`: the window warns
    /// again.
    Worse { percent: u32, accepted: u32 },
}

impl Spill {
    /// Whether the window warns of it: in yellow, in the count of warnings and to the desktop.
    pub fn warns(self) -> bool {
        !matches!(self, Self::Accepted { .. })
    }

    /// How much of the model lies in the PC's memory, in percent.
    pub fn percent(self) -> u32 {
        match self {
            Self::Warns { percent } | Self::Accepted { percent } | Self::Worse { percent, .. } => percent,
        }
    }

    /// In a view: "48% of it is in the PC's memory: it runs slower", "93% of it is in the PC's
    /// memory, which you accepted", "90% of it is in the PC's memory, more than the 20% you
    /// accepted: it runs slower".
    pub fn words(self) -> String {
        let there = match self.percent() {
            100.. => "All of it is in the PC's memory".to_owned(),
            percent => format!("{percent}% of it is in the PC's memory"),
        };
        match self {
            Self::Warns { .. } => format!("{there}: it runs slower"),
            Self::Accepted { .. } => format!("{there}, which you accepted"),
            Self::Worse { accepted, .. } => format!("{there}, more than the {accepted}% you accepted: it runs slower"),
        }
    }

    /// On a card, where there is little room: "93% in RAM: slower", or "93% in RAM" once it is
    /// accepted.
    pub fn brief(self) -> String {
        let there = match self.percent() {
            100.. => "all in RAM".to_owned(),
            percent => format!("{percent}% in RAM"),
        };
        match self.warns() {
            true => format!("{there}: slower"),
            false => there,
        }
    }
}

/// One model the user accepted in the PC's memory.
#[derive(Clone, PartialEq, Eq, Debug)]
struct Entry {
    /// As `Detail::Model` names it: `ollama`, `llama.cpp`, `llama-swap`.
    runtime: String,
    model: String,
    /// How much of it was in the PC's memory when it was accepted.
    percent: u32,
}

#[derive(Default)]
pub struct Accepted {
    entries: Vec<Entry>,
    /// Where they are kept. `None` keeps them only while the window is open, as tests do.
    file: Option<PathBuf>,
}

impl Accepted {
    /// What is remembered in `~/.config/heron/accepted`.
    pub fn load() -> Self {
        look::config_dir().map_or_else(Self::default, |folder| Self::at(folder.join("accepted")))
    }

    /// What is remembered in `file`, which need not exist yet.
    pub fn at(file: PathBuf) -> Self {
        let entries = entries_in(&fs::read_to_string(&file).unwrap_or_default());
        Self {
            entries,
            file: Some(file),
        }
    }

    /// How `model`, which `runtime` holds, stands with the user; `None` while all of it is on a
    /// graphics card, or nobody tells where it is.
    pub fn spill(&self, runtime: &str, model: &Loaded) -> Option<Spill> {
        let percent = model.spilled()?;
        let accepted = self
            .entries
            .iter()
            .find(|entry| entry.runtime == runtime && entry.model == model.name)
            .map(|entry| entry.percent);
        Some(match accepted {
            None => Spill::Warns { percent },
            Some(accepted) if percent > accepted.saturating_add(WORSE_BY) => Spill::Worse { percent, accepted },
            Some(_) => Spill::Accepted { percent },
        })
    }

    /// Accepts `percent` of `model` on `runtime` in the PC's memory, and remembers that.
    pub fn accept(&mut self, runtime: &str, model: &str, percent: u32) -> io::Result<()> {
        // A name that would not come back from its line as it went in is not written down.
        if [runtime, model].iter().any(|word| word.contains(['\t', '\n', '\r'])) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "its name cannot be written in one line",
            ));
        }
        self.change(runtime, model, Some(percent))
    }

    /// Takes the acceptance of `model` on `runtime` back: the window warns of it again.
    pub fn warn_again(&mut self, runtime: &str, model: &str) -> io::Result<()> {
        self.change(runtime, model, None)
    }

    /// Another window may have changed the file since this one read it: the change is made to
    /// what the file holds now, so that what the other window accepted stays.
    fn change(&mut self, runtime: &str, model: &str, percent: Option<u32>) -> io::Result<()> {
        if let Some(text) = self.file.as_ref().and_then(|file| fs::read_to_string(file).ok()) {
            self.entries = entries_in(&text);
        }
        self.entries
            .retain(|entry| entry.runtime != runtime || entry.model != model);
        self.entries.extend(percent.map(|percent| Entry {
            runtime: runtime.to_owned(),
            model: model.to_owned(),
            percent,
        }));
        let Some(file) = &self.file else {
            return Ok(());
        };
        let lines = self
            .entries
            .iter()
            .map(|entry| format!("{}\t{}\t{}\n", entry.runtime, entry.model, entry.percent));
        folds::write_whole(file, &lines.collect::<String>())
    }
}

/// The lines of the file that are whole: "ollama", a tab, "bge-m3", a tab, "93".
fn entries_in(text: &str) -> Vec<Entry> {
    text.lines()
        .filter_map(|line| {
            let mut words = line.split('\t');
            let (runtime, model, percent) = (words.next()?, words.next()?, words.next()?);
            (words.next().is_none() && !runtime.is_empty() && !model.is_empty()).then_some(())?;
            Some(Entry {
                runtime: runtime.to_owned(),
                model: model.to_owned(),
                percent: percent.parse().ok()?,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(name: &str, in_ram_percent: u32) -> Loaded {
        Loaded {
            name: name.to_owned(),
            in_ram_percent: Some(in_ram_percent),
            ..Loaded::default()
        }
    }

    #[test]
    fn one_model_on_one_runtime_is_accepted_and_every_other_still_warns() {
        let mut accepted = Accepted::default();
        let bge = model("bge-m3", 93);
        assert_eq!(accepted.spill("ollama", &bge), Some(Spill::Warns { percent: 93 }));
        accepted.accept("ollama", "bge-m3", 93).unwrap();
        assert_eq!(accepted.spill("ollama", &bge), Some(Spill::Accepted { percent: 93 }));
        // Another model on the same runtime, and the same name on another runtime.
        assert_eq!(
            accepted.spill("ollama", &model("phi4:14b", 48)),
            Some(Spill::Warns { percent: 48 })
        );
        assert_eq!(accepted.spill("llama-swap", &bge), Some(Spill::Warns { percent: 93 }));
        // All of it on the card: nothing to say, accepted or not.
        assert_eq!(accepted.spill("ollama", &model("bge-m3", 0)), None);
        accepted.warn_again("ollama", "bge-m3").unwrap();
        assert_eq!(accepted.spill("ollama", &bge), Some(Spill::Warns { percent: 93 }));
    }

    #[test]
    fn a_model_that_got_clearly_worse_than_accepted_warns_again() {
        let mut accepted = Accepted::default();
        accepted.accept("ollama", "phi4:14b", 20).unwrap();
        // Better, the same, and a little more, as it differs from load to load.
        for percent in [5, 20, 30] {
            let spill = accepted.spill("ollama", &model("phi4:14b", percent)).unwrap();
            assert_eq!(spill, Spill::Accepted { percent });
            assert!(!spill.warns());
        }
        let worse = accepted.spill("ollama", &model("phi4:14b", 31)).unwrap();
        assert_eq!(
            worse,
            Spill::Worse {
                percent: 31,
                accepted: 20
            }
        );
        assert!(worse.warns());
        // Accepted nearly whole in the PC's memory, there is no worse to come.
        accepted.accept("ollama", "bge-m3", 93).unwrap();
        assert!(!accepted.spill("ollama", &model("bge-m3", 100)).unwrap().warns());
        // Accepting it as it is now is the new measure.
        accepted.accept("ollama", "phi4:14b", 90).unwrap();
        assert!(!accepted.spill("ollama", &model("phi4:14b", 90)).unwrap().warns());
    }

    #[test]
    fn a_spill_is_said_in_a_view_and_shorter_on_a_card() {
        let said = |spill: Spill| (spill.words(), spill.brief());
        assert_eq!(
            said(Spill::Warns { percent: 48 }),
            (
                "48% of it is in the PC's memory: it runs slower".to_owned(),
                "48% in RAM: slower".to_owned()
            )
        );
        assert_eq!(
            said(Spill::Accepted { percent: 93 }),
            (
                "93% of it is in the PC's memory, which you accepted".to_owned(),
                "93% in RAM".to_owned()
            )
        );
        assert_eq!(
            said(Spill::Worse {
                percent: 100,
                accepted: 20
            }),
            (
                "All of it is in the PC's memory, more than the 20% you accepted: it runs slower".to_owned(),
                "all in RAM: slower".to_owned()
            )
        );
    }

    #[test]
    fn what_is_accepted_is_kept_in_its_file_and_read_back() {
        let folder = heron_core::test_tmp().join(format!("heron-accepted-{}", std::process::id()));
        let file = folder.join("heron").join("accepted");
        let mut accepted = Accepted::at(file.clone());
        accepted.accept("ollama", "bge-m3", 93).unwrap();
        accepted.accept("llama-swap", "qwen3 8b", 51).unwrap();
        accepted.accept("ollama", "bge-m3", 85).unwrap();
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "llama-swap\tqwen3 8b\t51\nollama\tbge-m3\t85\n"
        );
        // A new window, after a restart: the same answers.
        let again = Accepted::at(file.clone());
        assert_eq!(
            again.spill("ollama", &model("bge-m3", 93)),
            Some(Spill::Accepted { percent: 93 })
        );
        assert_eq!(
            again.spill("llama-swap", &model("qwen3 8b", 51)),
            Some(Spill::Accepted { percent: 51 })
        );
        // Two windows keep each other's: one takes a model back, the other accepts another.
        let mut second = Accepted::at(file.clone());
        accepted.warn_again("llama-swap", "qwen3 8b").unwrap();
        second.accept("ollama", "phi4:14b", 48).unwrap();
        assert_eq!(
            fs::read_to_string(&file).unwrap(),
            "ollama\tbge-m3\t85\nollama\tphi4:14b\t48\n"
        );
        // A name that would break its line is refused, and lines that are not whole are skipped.
        assert!(accepted.accept("ollama", "two\nlines", 50).is_err());
        fs::write(&file, "ollama\tbge-m3\t85\nollama\tbge-m3\nnonsense\n\tx\t1\n").unwrap();
        assert_eq!(Accepted::at(file).entries.len(), 1);
        fs::remove_dir_all(folder).unwrap();
    }
}
