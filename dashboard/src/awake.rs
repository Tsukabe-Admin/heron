//! Keeps the PC from going to sleep while something on it is in use: an agent at work, a
//! command running in a sandbox, a busy container. It holds a lock of systemd's for as long
//! as that lasts, which says who holds it and why (`systemd-inhibit --list` shows it), and lets
//! go of it as soon as nothing is in use, the switch at the foot of the wall is turned off, or
//! the window closes. Only sleep is held off: the screen still goes dark and locks.

use std::{
    io,
    process::Child,
    time::{Duration, Instant},
};

use crate::{look, sources::feed};

/// How many things the lock names; the rest it counts.
const NAMED: usize = 3;
/// How many characters of each name it keeps.
const NAME: usize = 40;
/// How long to wait before trying again after `systemd-inhibit` could not be started, or
/// started and ended at once (the lock was refused).
const RETRY: Duration = Duration::from_secs(10);

/// The lock, while it is held.
#[derive(Default)]
pub struct Awake {
    /// What is in use, by name, as the lock says it. Empty while no lock is held.
    names: Vec<String>,
    /// The program that holds the lock: while it runs, the PC does not sleep.
    lock: Option<Child>,
    /// When `systemd-inhibit` last failed to start or ended by itself, so that a missing tool
    /// or a refused lock is not tried again on every message.
    failed_at: Option<Instant>,
    /// Whether the lock is really taken. Off in tests, which only see what it would say.
    real: bool,
}

impl Awake {
    /// Takes a real lock while something is in use.
    pub fn real() -> Self {
        Self {
            names: Vec::new(),
            lock: None,
            failed_at: None,
            real: true,
        }
    }

    /// Checks whether a held lock process is still running, clearing it if it has exited. One
    /// that has exited did not keep the lock: taking it again waits `RETRY`, as after a start
    /// that failed.
    pub fn alive(&mut self) -> bool {
        if let Some(child) = self.lock.as_mut()
            && !matches!(child.try_wait(), Ok(None))
        {
            self.lock = None;
            self.names.clear();
            self.failed_at = Some(Instant::now());
        }
        self.is_held()
    }

    /// Whether the lock is held for these things in use, by name, already.
    pub fn is_for<'a>(&self, names: impl Iterator<Item = &'a str>) -> bool {
        self.names.iter().map(String::as_str).eq(names)
    }

    /// Holds the lock for as long as `names` are in use, and lets go of it when none is. Once
    /// held it stays held while what is in use changes: taken anew each time, it would be let go
    /// of for a moment whenever a busy container crossed the line. Its words stay those of when
    /// it was taken. Called on the window's own thread: the kernel ends the lock's program when
    /// the thread that started it ends, and that thread lives as long as the window.
    pub fn keep(&mut self, names: Vec<String>) -> io::Result<()> {
        self.keep_with(names, |args| feed::start("systemd-inhibit", args))
    }

    fn keep_with(&mut self, names: Vec<String>, start: impl FnOnce(&[&str]) -> io::Result<Child>) -> io::Result<()> {
        let held = self.alive();
        match turn(held, !names.is_empty()) {
            Some(true) if self.real => {
                if self.failed_at.is_some_and(|at| at.elapsed() < RETRY) {
                    return Ok(());
                }
                let args = command(&why(&names));
                match start(&args.each_ref().map(String::as_str)) {
                    Ok(child) => {
                        self.failed_at = None;
                        self.lock = Some(child);
                        self.names = names;
                    }
                    Err(err) => {
                        self.failed_at = Some(Instant::now());
                        return Err(err);
                    }
                }
            }
            Some(true) => self.names = names,
            Some(false) => {
                self.release();
                self.failed_at = None;
                self.names = names;
            }
            None if !names.is_empty() => {
                self.names = names;
            }
            None => {}
        }
        Ok(())
    }

    /// Whether the PC is kept awake now.
    pub fn is_held(&self) -> bool {
        !self.names.is_empty() && (self.lock.is_some() || !self.real)
    }

    fn release(&mut self) {
        // Its program ends with the lock it holds, and takes `sleep` with it.
        if let Some(mut lock) = self.lock.take() {
            let _ = lock.kill();
            let _ = lock.wait();
        }
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        self.release();
    }
}

/// What to do with the lock: take it (`Some(true)`) when something is wanted in use and it is
/// not held, let go of it (`Some(false)`) when nothing is, and leave it as it is otherwise.
fn turn(held: bool, wanted: bool) -> Option<bool> {
    (held != wanted).then_some(wanted)
}

/// What the lock says is in use: "In use: Tidy the notes, debian-13-ab12cd and 2 more".
fn why(names: &[String]) -> String {
    let shown: Vec<String> = names.iter().take(NAMED).map(|name| look::cut(name, NAME)).collect();
    match names.len().saturating_sub(NAMED) {
        0 => format!("In use: {}", shown.join(", ")),
        more => format!("In use: {} and {more} more", shown.join(", ")),
    }
}

/// The program that holds the lock: systemd's own, which keeps it while the command it runs
/// runs, here one that waits for ever. It holds off sleep only, and blocks it rather than
/// delaying it. `feed::start` ends it when the window ends, however that happens.
fn command(why: &str) -> [String; 6] {
    [
        "--what=sleep".to_owned(),
        "--mode=block".to_owned(),
        "--who=Heron".to_owned(),
        format!("--why={why}"),
        "sleep".to_owned(),
        "infinity".to_owned(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lock_holds_off_sleep_only_and_says_what_is_in_use() {
        let names = |count: usize| (1..=count).map(|n| format!("agent {n}")).collect::<Vec<_>>();
        assert_eq!(
            command(&why(&names(1))),
            [
                "--what=sleep",
                "--mode=block",
                "--who=Heron",
                "--why=In use: agent 1",
                "sleep",
                "infinity"
            ]
        );
        assert_eq!(why(&names(3)), "In use: agent 1, agent 2, agent 3");
        assert_eq!(why(&names(5)), "In use: agent 1, agent 2, agent 3 and 2 more");
        assert_eq!(why(&["x".repeat(60)]).chars().count(), "In use: ".len() + NAME);
    }

    #[test]
    fn a_lock_is_held_while_something_is_in_use_and_kept_while_that_changes() {
        // Taken when something comes in use, kept while what is in use changes, let go of when
        // nothing is.
        assert_eq!(turn(false, true), Some(true));
        assert_eq!(turn(true, true), None);
        assert_eq!(turn(true, false), Some(false));
        assert_eq!(turn(false, false), None);
        let mut awake = Awake::default();
        assert!(!awake.is_held() && awake.is_for(std::iter::empty()));
        awake.keep(vec!["Tidy the notes".to_owned()]).unwrap();
        assert!(awake.is_held());
        assert!(awake.is_for(["Tidy the notes"].into_iter()));
        assert!(!awake.is_for(["Tidy the notes", "debian-13-ab12cd"].into_iter()));
        awake.keep(Vec::new()).unwrap();
        assert!(!awake.is_held());
    }

    #[test]
    fn exited_lock_is_cleared_by_alive_and_reacquired() {
        let mut awake = Awake::real();
        awake
            .keep_with(vec!["agent 1".to_owned()], |_| feed::start("sh", &["-c", "exit 0"]))
            .unwrap();
        // Wait for the short-lived child to exit.
        let mut exited = false;
        for _ in 0..50 {
            if !awake.alive() {
                exited = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(exited, "alive() should detect exited child and clear lock");
        assert!(!awake.is_held());
        assert!(awake.is_for(std::iter::empty()));

        // A lock that was refused is not asked for again at once: the window gets a message
        // five times a second, and each try is a new program.
        let mut called = false;
        awake
            .keep_with(vec!["agent 1".to_owned()], |_| {
                called = true;
                feed::start("sleep", &["30"])
            })
            .unwrap();
        assert!(!called && !awake.is_held());

        // After the wait, re-acquiring succeeds with a live child.
        awake.failed_at = Some(Instant::now() - RETRY - Duration::from_secs(1));
        awake
            .keep_with(vec!["agent 1".to_owned()], |_| feed::start("sleep", &["30"]))
            .unwrap();
        assert!(awake.alive());
        assert!(awake.is_held());
        assert!(awake.is_for(["agent 1"].into_iter()));
    }

    #[test]
    fn failed_start_leaves_names_empty_and_backs_off() {
        let mut awake = Awake::real();
        let err = awake
            .keep_with(vec!["agent 1".to_owned()], |_| {
                Err(io::Error::new(io::ErrorKind::NotFound, "missing"))
            })
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(!awake.is_held());
        assert!(awake.is_for(std::iter::empty()));

        // Within the 10s backoff window, keep_with does not invoke `start` again.
        let mut called = false;
        awake
            .keep_with(vec!["agent 1".to_owned()], |_| {
                called = true;
                feed::start("sleep", &["30"])
            })
            .unwrap();
        assert!(!called);
        assert!(!awake.is_held());

        // Once the backoff has elapsed, keep_with retries and succeeds.
        awake.failed_at = Some(Instant::now() - RETRY - Duration::from_secs(1));
        awake
            .keep_with(vec!["agent 1".to_owned()], |_| feed::start("sleep", &["30"]))
            .unwrap();
        assert!(awake.alive());
        assert!(awake.is_for(["agent 1"].into_iter()));
    }
}
