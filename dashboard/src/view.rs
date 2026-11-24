//! What the view of one item shows beyond the item itself: a virtual machine's screen, a
//! container's console or log, a sandbox's snapshots, a model runtime's models, the graphics
//! cards, an agent's latest deeds.
//!
//! Each is read only while its view is open: the thread that reads it starts when the view
//! opens and ends when it closes.

use std::{
    fs,
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::Path,
    process::Command,
    thread,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use heron_core::incus;
use iced::futures::channel::mpsc;

use crate::{
    change,
    model::{Detail, Ending, Gauge, Holder, Isolation, Item},
    sources::{
        gpu, holders, omp,
        runtimes::{self, Runtime},
    },
};

const INCUS_SOCKET: &str = "/var/lib/incus/unix.socket";
/// How many lines of a console or a log are shown.
const LINES: usize = 60;
/// How many of an agent's deeds are shown.
const DEEDS: usize = 40;

/// Something a view wants to watch.
#[derive(Clone, PartialEq, Eq, Hash, Debug, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Want {
    /// A picture of a virtual machine's screen. Incus takes it on request, so the screen's
    /// one connection stays free for whoever wants to use the machine.
    Screen {
        project: String,
        name: String,
    },
    /// What a container or a virtual machine has printed on its console.
    Console {
        project: String,
        name: String,
    },
    DockerLog {
        name: String,
    },
    /// What a Docker container may use: its processors, its memory, its restart policy; and
    /// whether it was made with `--rm`. By Docker's full id for it, as all the window does to it.
    DockerLimits {
        id: String,
    },
    Cards,
    /// What a model runtime holds in memory and has: each model, on which card, how fast; and
    /// the models it could load. By the kind of runtime and its topmost process.
    Runtime {
        runtime: Runtime,
        pid: u32,
    },
    /// The snapshots of a sandbox of Heron's own project, by its name: each with when it was
    /// taken.
    Snapshots {
        name: String,
    },
    /// What an agent's session says: what it did last, its model, what it said last.
    Session {
        session_file: String,
    },
    /// What holds the memory a dial shows: the programs in RAM, the processes on a card.
    Holders(Gauge),
}

#[derive(Clone, PartialEq, Debug, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Seen {
    /// A PNG picture. In JSON only its size is given.
    #[serde(serialize_with = "size_only")]
    Screen(Vec<u8>),
    Lines(Vec<String>),
    Cards(Vec<gpu::Card>),
    /// A sandbox's snapshots, newest first.
    Snapshots(Vec<incus::Snapshot>),
    /// What an agent did last, oldest first, and its model and last words.
    Session {
        deeds: Vec<omp::Deed>,
        words: omp::Words,
    },
    Limits(change::DockerLimits),
    Holders(Vec<Holder>),
    Runtime(runtimes::Report),
    /// Why there is nothing to show.
    Nothing(String),
}

#[expect(clippy::ptr_arg, reason = "serde hands a field over as it is declared")]
fn size_only<S: serde::Serializer>(png: &Vec<u8>, to: S) -> Result<S::Ok, S::Error> {
    to.serialize_str(&format!("{} bytes of PNG", png.len()))
}

impl Want {
    /// What the view of `item` watches.
    pub fn of(item: &Item) -> Vec<Self> {
        match &item.detail {
            Detail::Incus { project, .. } => {
                let (project, name) = (project.clone(), item.name.clone());
                let mut wants = match (item.running, item.isolation) {
                    (false, _) => Vec::new(),
                    (true, Isolation::Vm) => vec![
                        Self::Screen {
                            project: project.clone(),
                            name: name.clone(),
                        },
                        Self::Console { project, name },
                    ],
                    (true, _) => vec![Self::Console { project, name }],
                };
                // Only the sandboxes of Heron's own project are the window's to change.
                if let Some(Ending::Sandbox { name }) = &item.ending {
                    wants.push(Self::Snapshots { name: name.clone() });
                }
                wants
            }
            Detail::Docker { container_id, .. } => vec![
                Self::DockerLog {
                    name: item.name.clone(),
                },
                Self::DockerLimits {
                    id: container_id.clone(),
                },
            ],
            Detail::Model { runtime, pid, .. } => {
                let asked = Runtime::of(runtime).map(|runtime| Self::Runtime { runtime, pid: *pid });
                asked.into_iter().chain([Self::Cards]).collect()
            }
            Detail::Agent { session_file, .. } => session_file
                .iter()
                .map(|file| Self::Session {
                    session_file: file.clone(),
                })
                .collect(),
        }
    }

    /// How often it is looked at while its view is open.
    fn period(&self) -> Duration {
        match self {
            Self::Screen { .. } | Self::Session { .. } => Duration::from_secs(1),
            Self::Console { .. }
            | Self::DockerLog { .. }
            | Self::Cards
            | Self::Runtime { .. }
            | Self::Holders(_)
            | Self::Snapshots { .. } => Duration::from_secs(2),
            // It changes only when it is changed, from here or by hand.
            Self::DockerLimits { .. } => Duration::from_secs(5),
        }
    }

    pub fn look(&self) -> Seen {
        let seen = match self {
            Self::Screen { project, name } => {
                incus_get(&format!("/1.0/instances/{name}/console?type=vga&project={project}")).map(Seen::Screen)
            }
            Self::Console { project, name } => {
                printed("incus", &["console", name, "--project", project, "--show-log"]).map(Seen::Lines)
            }
            Self::DockerLog { name } => {
                printed("docker", &["logs", "--tail", &LINES.to_string(), name]).map(Seen::Lines)
            }
            Self::DockerLimits { id } => change::docker_limits(id).map(Seen::Limits),
            Self::Cards => gpu::cards().map(Seen::Cards),
            Self::Runtime { runtime, pid } => runtimes::look(*runtime, *pid).map(Seen::Runtime),
            Self::Snapshots { name } => incus_get(&format!(
                "/1.0/instances/{name}/snapshots?recursion=1&project={}",
                incus::PROJECT
            ))
            .and_then(|answer| snapshots(&answer))
            .map(Seen::Snapshots),
            Self::Session { session_file } => Ok(Seen::Session {
                deeds: omp::latest(session_file, DEEDS),
                words: omp::last_words(session_file),
            }),
            Self::Holders(Gauge::Ram) => holders::ram().map(Seen::Holders),
            Self::Holders(Gauge::Card(index)) => holders::card(*index).map(Seen::Holders),
        };
        seen.unwrap_or_else(|error| Seen::Nothing(format!("{error:#}")))
    }

    /// Something that changes whenever what `look` would return may have: lets a look be skipped.
    fn stamp(&self) -> Option<std::time::SystemTime> {
        let changed = |file: &Path| fs::metadata(file).and_then(|about| about.modified()).ok();
        match self {
            // The deeds are written to a file of their own, the words to the session itself.
            Self::Session { session_file } => {
                changed(&omp::deeds_file(session_file)).max(changed(Path::new(session_file)))
            }
            _ => None,
        }
    }
}

/// Builds the stream for `Subscription::run_with`: what `want` shows, sent whenever it has
/// changed. The thread ends soon after the view is closed.
pub fn watch(want: &Want) -> mpsc::UnboundedReceiver<(Want, Seen)> {
    let (sender, receiver) = mpsc::unbounded();
    let want = want.clone();
    thread::spawn(move || {
        let mut shown = None;
        let mut stamp = None;
        while !sender.is_closed() {
            let now = want.stamp();
            if shown.is_none() || now.is_none() || now != stamp {
                stamp = now;
                let seen = want.look();
                if shown.as_ref() != Some(&seen) {
                    shown = Some(seen.clone());
                    if sender.unbounded_send((want.clone(), seen)).is_err() {
                        return;
                    }
                }
            }
            // A view that was closed meanwhile is noticed at the next look: by then at most
            // one look was made for nothing.
            thread::sleep(want.period());
        }
    });
    receiver
}

/// The body of a GET on Incus's own local address. HTTP/1.0, so the answer ends when Incus
/// closes the connection.
fn incus_get(path: &str) -> Result<Vec<u8>> {
    let patience = Some(Duration::from_secs(3));
    let mut stream = UnixStream::connect(INCUS_SOCKET).context("Incus cannot be reached")?;
    stream.set_read_timeout(patience)?;
    stream.set_write_timeout(patience)?;
    write!(stream, "GET {path} HTTP/1.0\r\nHost: incus\r\n\r\n")?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).context("Incus stopped answering")?;
    let end = answer
        .windows(4)
        .position(|bytes| bytes == b"\r\n\r\n")
        .context("Incus's answer is not HTTP")?;
    let head = String::from_utf8_lossy(&answer[..end]);
    ensure!(
        head.contains(" 200 "),
        "Incus answered: {}",
        head.lines().next().unwrap_or("")
    );
    Ok(answer.split_off(end + 4))
}

/// The snapshots in what Incus answers when asked for an instance's snapshots in full, newest
/// first.
fn snapshots(answer: &[u8]) -> Result<Vec<incus::Snapshot>> {
    #[derive(serde::Deserialize)]
    struct Answer {
        metadata: Vec<incus::Snapshot>,
    }
    let answer: Answer = serde_json::from_slice(answer).context("Incus's answer is not its list of snapshots")?;
    let mut snapshots = answer.metadata;
    snapshots.sort_by_key(|snapshot| std::cmp::Reverse(snapshot.taken()));
    Ok(snapshots)
}

/// The last lines a command prints, on either of its outputs, as plain text.
fn printed(program: &str, args: &[&str]) -> Result<Vec<String>> {
    let out = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("could not run `{program}`"))?;
    let text = [out.stdout, out.stderr].concat();
    let text = plain(&String::from_utf8_lossy(&text));
    ensure!(out.status.success(), "{}", text.trim().to_owned());
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .collect();
    Ok(lines[lines.len().saturating_sub(LINES)..]
        .iter()
        .map(|line| (*line).to_owned())
        .collect())
}

/// Text without the codes a terminal reads as colours and cursor moves.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            // "ESC [ … letter" and "ESC ] … BEL" are instructions; so is ESC with one character.
            '\u{1b}' => match chars.next() {
                Some('[') => drop(chars.by_ref().find(|c| ('@'..='~').contains(c))),
                Some(']') => drop(chars.by_ref().find(|c| *c == '\u{7}')),
                _ => {}
            },
            '\n' | '\t' => out.push(c),
            // A carriage return alone redraws the line: what follows it is what stays.
            '\r' if chars.peek() != Some(&'\n') => {
                let line_start = out.rfind('\n').map_or(0, |at| at + 1);
                out.truncate(line_start);
            }
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Kind, Limits, Source, Uses};

    #[test]
    fn terminal_codes_are_taken_out_of_a_log() {
        assert_eq!(plain("\u{1b}[1;32mok\u{1b}[0m done\r\n"), "ok done\n");
        assert_eq!(plain("\u{1b}]0;title\u{7}line"), "line");
        assert_eq!(plain("first\n 10%\r 50%\r100%\nlast"), "first\n100%\nlast");
    }

    #[test]
    fn a_view_watches_what_fits_its_item() {
        let item = |isolation, running, detail| Item {
            id: "x".to_owned(),
            source: Source::Incus,
            kind: Kind::Machine,
            isolation,
            name: "win".to_owned(),
            running,
            started_by: String::new(),
            owner: None,
            uses: Uses::default(),
            now: String::new(),
            active: false,
            since: None,
            detail,
            ending: None,
        };
        let incus = || Detail::Incus {
            project: "ai-sandbox".to_owned(),
            template: None,
            task: None,
            expires_at: None,
            snapshots: Vec::new(),
            limits: Limits::default(),
        };
        let screen = Want::Screen {
            project: "ai-sandbox".to_owned(),
            name: "win".to_owned(),
        };
        let console = Want::Console {
            project: "ai-sandbox".to_owned(),
            name: "win".to_owned(),
        };
        assert_eq!(Want::of(&item(Isolation::Vm, true, incus())), [screen, console.clone()]);
        assert_eq!(
            Want::of(&item(Isolation::Container, true, incus())),
            std::slice::from_ref(&console)
        );
        // A machine that is off has no screen and no console to show.
        assert!(Want::of(&item(Isolation::Vm, false, incus())).is_empty());
        // A sandbox of Heron's has its snapshots, also while it is off.
        let sandbox = |running| Item {
            ending: Some(Ending::Sandbox { name: "win".to_owned() }),
            ..item(Isolation::Container, running, incus())
        };
        let snapshots = Want::Snapshots { name: "win".to_owned() };
        assert_eq!(Want::of(&sandbox(true)), [console, snapshots.clone()]);
        assert_eq!(Want::of(&sandbox(false)), [snapshots]);
        // A model runtime the window knows how to ask is asked about its models; any other
        // program on a card shows the cards alone.
        let runtime = |runtime: &str| Detail::Model {
            runtime: runtime.to_owned(),
            pid: 4123,
            loaded: Vec::new(),
        };
        assert_eq!(
            Want::of(&item(Isolation::Process, true, runtime("llama-swap"))),
            [
                Want::Runtime {
                    runtime: Runtime::LlamaSwap,
                    pid: 4123
                },
                Want::Cards
            ]
        );
        assert_eq!(
            Want::of(&item(Isolation::Process, true, runtime("python"))),
            [Want::Cards]
        );
    }

    #[test]
    fn snapshots_are_read_from_incus_newest_first() {
        let answer = br#"{"type": "sync", "status": "Success", "metadata": [
            {"name": "first", "created_at": "2026-11-23T21:45:17.668115171Z", "stateful": false, "size": -1},
            {"name": "second", "created_at": "2026-11-23T22:01:02Z", "stateful": false, "size": -1}
        ]}"#;
        let names: Vec<String> = snapshots(answer)
            .unwrap()
            .into_iter()
            .map(|snapshot| snapshot.name)
            .collect();
        assert_eq!(names, ["second", "first"]);
        assert!(snapshots(br#"{"type": "sync", "metadata": []}"#).unwrap().is_empty());
        assert!(snapshots(b"not json").is_err());
    }
}
