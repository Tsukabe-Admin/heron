//! The switches at the foot of the wall that are on or off: notifications, and keeping the PC
//! awake while something is in use. Both are on until they are switched off. What is switched
//! off is remembered between starts in `~/.config/heron/switched-off`, one switch a line, like
//! the mode in `~/.config/heron/look`.

use std::{fs, io, path::PathBuf};

use crate::look;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Switch {
    /// Tells the desktop when an agent starts to wait for you (`notify`).
    Notify,
    /// Keeps the PC from going to sleep while something is in use (`awake`).
    Awake,
}

impl Switch {
    /// Both, in the order the foot of the wall shows them, with their words.
    pub const BOTH: [(Self, &str); 2] = [(Self::Notify, "Notify me"), (Self::Awake, "Keep awake")];

    fn word(self) -> &'static str {
        match self {
            Self::Notify => "notify",
            Self::Awake => "awake",
        }
    }
}

#[derive(Default)]
pub struct Switches {
    off: Vec<Switch>,
    /// Where it is kept. `None` keeps it only while the window is open, as tests do.
    file: Option<PathBuf>,
}

impl Switches {
    /// The switches as they were left, from `~/.config/heron/switched-off`.
    pub fn load() -> Self {
        look::config_dir().map_or_else(Self::default, |folder| Self::at(folder.join("switched-off")))
    }

    /// The switches remembered in `file`, which need not exist yet.
    pub fn at(file: PathBuf) -> Self {
        let off = off_in(&fs::read_to_string(&file).unwrap_or_default());
        Self { off, file: Some(file) }
    }

    pub fn is_on(&self, switch: Switch) -> bool {
        !self.off.contains(&switch)
    }

    /// Turns `switch` off when it is on, and on when it is off, and remembers that. Another
    /// window may have flipped the other switch since this one read the file: the change is
    /// made to what the file holds now, so that the other window's choice stays.
    pub fn flip(&mut self, switch: Switch) -> io::Result<()> {
        let on = self.is_on(switch);
        if let Some(text) = self.file.as_ref().and_then(|file| fs::read_to_string(file).ok()) {
            self.off = off_in(&text);
        }
        self.off.retain(|off| *off != switch);
        if on {
            self.off.push(switch);
        }
        let Some(file) = &self.file else {
            return Ok(());
        };
        if let Some(folder) = file.parent() {
            fs::create_dir_all(folder)?;
        }
        // Written whole beside it, then put in its place, as the folds are.
        let fresh = file.with_extension(format!("{}.new", std::process::id()));
        let text: String = self.off.iter().map(|switch| format!("{}\n", switch.word())).collect();
        fs::write(&fresh, text)?;
        fs::rename(&fresh, file)
    }
}

/// The switches a file says are off.
fn off_in(text: &str) -> Vec<Switch> {
    Switch::BOTH
        .into_iter()
        .map(|(switch, _)| switch)
        .filter(|switch| text.lines().any(|line| line.trim() == switch.word()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_switch_is_on_until_it_is_switched_off_and_stays_so() {
        let folder = heron_core::test_tmp().join(format!("heron-switches-{}", std::process::id()));
        let file = folder.join("heron").join("switched-off");
        let mut switches = Switches::at(file.clone());
        assert!(switches.is_on(Switch::Notify) && switches.is_on(Switch::Awake));
        switches.flip(Switch::Awake).unwrap();
        assert!(!switches.is_on(Switch::Awake) && switches.is_on(Switch::Notify));
        assert_eq!(fs::read_to_string(&file).unwrap(), "awake\n");
        // The next window starts with it off.
        assert!(!Switches::at(file.clone()).is_on(Switch::Awake));
        switches.flip(Switch::Notify).unwrap();
        switches.flip(Switch::Awake).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "notify\n");
        let next = Switches::at(file);
        assert!(!next.is_on(Switch::Notify) && next.is_on(Switch::Awake));
        fs::remove_dir_all(folder).unwrap();
    }

    /// Two windows: what one switches off, the other's flip of the other switch keeps.
    #[test]
    fn two_windows_keep_each_others_switches() {
        let folder = heron_core::test_tmp().join(format!("heron-switches-two-{}", std::process::id()));
        let file = folder.join("switched-off");
        let mut one = Switches::at(file.clone());
        let mut two = Switches::at(file.clone());
        one.flip(Switch::Notify).unwrap();
        two.flip(Switch::Awake).unwrap();
        let both = Switches::at(file);
        assert!(!both.is_on(Switch::Notify) && !both.is_on(Switch::Awake));
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn switches_that_are_not_loaded_are_kept_only_while_the_window_is_open() {
        let mut switches = Switches::default();
        assert!(switches.is_on(Switch::Notify));
        switches.flip(Switch::Notify).unwrap();
        assert!(!switches.is_on(Switch::Notify));
    }
}
