//! What the view of one item shows beyond the item itself: a virtual machine's screen, a
//! container's console or log, a sandbox's snapshots, why it rests, its ports and its files,
//! a model runtime's models, the graphics cards, an agent's latest deeds.
//!
//! Each is read only while its view is open: the thread that reads it starts when the view
//! opens and ends when it closes.

use std::{
    fs,
    io::{self, Read, Write},
    os::unix::{net::UnixStream, process::CommandExt},
    path::Path,
    process::{Child, Command, Output, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use heron_core::incus;
use iced::futures::channel::mpsc;

use crate::{
    change, changes, copy,
    model::{Detail, Ending, Gauge, Holder, Isolation, Item},
    sources::{
        antigravity, docker, gpu, holders, omp,
        runtimes::{self, Runtime},
        workers,
    },
};

const INCUS_SOCKET: &str = "/var/lib/incus/unix.socket";
/// How many lines of a console or a log are shown.
const LINES: usize = 60;
/// How many of an agent's deeds are shown.
const DEEDS: usize = 40;
/// How much of a file a sandbox's view shows.
pub const FILE_START: usize = 64 * 1024;
/// The ports the system of a Linux guest listens on by itself: no page anybody made is on them.
const SYSTEM_PORTS: [u16; 13] = [22, 53, 67, 68, 111, 123, 137, 138, 139, 445, 631, 5353, 5355];
/// How often, in seconds, what an agent changed is read again when its `changes.jsonl` says
/// nothing new: each read stages the whole project in a temporary index.
const CHANGES_EVERY: u64 = 10;
/// Maximum time a view-refresh subprocess (`incus`, `docker`) may run before being killed. It
/// is there to end a command that hangs, not one that is slow: listing a large folder of a
/// Windows sandbox takes many seconds, most of them before PowerShell has started.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
// How much of what a command prints or Incus answers is read, by what it is. Some of it is a
// guest's to decide: `ss` and `find` run in it and may be its own programs that never stop
// printing, and its screen and what it says of itself are as large as it makes them. Past its
// limit a command is stopped and nothing of it is shown.
/// What `ss -ltnH` prints: a line for each socket that listens.
const PORTS_BYTES: usize = 1024 * 1024;
/// A folder's listing: `ENTRIES` entries, each with a long name.
const FOLDER_BYTES: usize = 4 * 1024 * 1024;
/// What a console or a log prints, of which the last `LINES` are shown. Incus keeps up to 8 MiB
/// of a virtual machine's console.
const LOG_BYTES: usize = 16 * 1024 * 1024;
/// What a command says on its error output when it is not a log.
const SAID_BYTES: usize = 64 * 1024;
/// A picture of a virtual machine's screen: a large one in noise.
const SCREEN_BYTES: usize = 32 * 1024 * 1024;
/// Any other answer of Incus.
const ANSWER_BYTES: usize = 8 * 1024 * 1024;
/// How many entries of a folder are listed: one that holds more says so instead.
const ENTRIES: usize = 10_000;
/// Slice duration when sleeping between `watch()` polls so closed views exit promptly.
const WATCH_SLICE: Duration = Duration::from_millis(200);
/// Raised to have what agents changed read again at once.
static POKED: AtomicU64 = AtomicU64::new(0);

/// Has what agents changed read again at once: a file was just put back.
pub fn look_at_changes_again() {
    POKED.fetch_add(1, Ordering::Relaxed);
}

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
    /// What Heron knows of a sandbox of its own beyond its card: why it rests, and the ports it
    /// listens on.
    Sandbox {
        name: String,
    },
    /// What a folder of a sandbox holds; `windows`: the sandbox runs Windows.
    Folder {
        name: String,
        path: String,
        windows: bool,
    },
    /// The start of a file of a sandbox.
    File {
        name: String,
        path: String,
    },
    /// What an agent's session says: what it did last, its model, what it said last.
    Session {
        session_file: String,
    },
    /// What holds the memory a dial shows: the programs in RAM, the processes on a card.
    Holders(Gauge),
    /// Which files an agent changed, plus its copy record when Heron made one for it.
    Changed {
        worker_id: Option<String>,
        folder: String,
        session_file: Option<String>,
    },
    /// Unified diff of one file for the Changes page.
    Diff {
        since: changes::Since,
        path: String,
        old_path: Option<String>,
        limit: usize,
    },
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
    Sandbox(Sandbox),
    /// What a folder holds: folders first, then files, each by name.
    Folder(Vec<Entry>),
    /// The first `FILE_START` bytes of a file, as text, or `None` when it is not text; and
    /// whether there is more of it.
    File {
        text: Option<String>,
        more: bool,
    },
    /// What an agent did last, oldest first, and its model and last words.
    Session {
        deeds: Vec<omp::Deed>,
        words: omp::Words,
    },
    Limits(change::DockerLimits),
    Holders(Vec<Holder>),
    Runtime(runtimes::Report),
    Changed(Box<Changed>),
    Diff(changes::Diff),
    /// Why there is nothing to show.
    Nothing(String),
}

/// What an agent changed, plus its copy record when Heron made one for it, and why what it
/// changed could not be read (its copy can still be finished then).
#[derive(Clone, PartialEq, Debug, serde::Serialize)]
pub struct Changed {
    pub since: changes::Since,
    pub copy: Option<copy::Copy>,
    pub summary: changes::Summary,
    pub problem: Option<String>,
}

impl Changed {
    /// What Undo puts one of its files back to.
    pub fn back(&self) -> changes::Back {
        changes::Back::of(&self.since, self.copy.as_ref().map(|copy| copy.base.as_str()))
    }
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
                    wants.push(Self::Sandbox { name: name.clone() });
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
            Detail::Agent {
                folder,
                session_file,
                worker,
                ..
            } => {
                let mut wants = Vec::new();
                if let Some(file) = session_file {
                    wants.push(Self::Session {
                        session_file: file.clone(),
                    });
                }
                if let Some(folder) = folder {
                    wants.push(Self::Changed {
                        worker_id: worker.as_ref().map(|w| w.id.clone()),
                        folder: folder.clone(),
                        session_file: session_file.clone(),
                    });
                }
                wants
            }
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
            // Its ports are read with a command in it: every few seconds is enough.
            Self::Sandbox { .. } => Duration::from_secs(3),
            // It changes only when it is changed, from here or by hand.
            Self::DockerLimits { .. } => Duration::from_secs(5),
            // A file or a folder changes when an agent works in it.
            Self::File { .. } | Self::Folder { windows: false, .. } => Duration::from_secs(5),
            // Only a `stat` each time: they are read anew only when `stamp` moves.
            Self::Changed { .. } | Self::Diff { .. } => Duration::from_secs(1),
            // PowerShell takes a second of the guest's processor to start.
            Self::Folder { windows: true, .. } => Duration::from_secs(15),
        }
    }

    pub fn look(&self) -> Seen {
        let seen = match self {
            Self::Screen { project, name } => {
                let (name, project) = (incus::escaped(name), incus::escaped(project));
                incus_get(
                    &format!("/1.0/instances/{name}/console?type=vga&project={project}"),
                    SCREEN_BYTES,
                )
                .map(Seen::Screen)
            }
            Self::Console { project, name } => {
                printed("incus", &["console", name, "--project", project, "--show-log"]).map(Seen::Lines)
            }
            // A log or limits read once Docker has been stopped would start it again.
            Self::DockerLog { name } => docker::awake()
                .and_then(|()| printed("docker", &["logs", "--tail", &LINES.to_string(), name]))
                .map(Seen::Lines),
            Self::DockerLimits { id } => docker::awake()
                .and_then(|()| change::docker_limits(id))
                .map(Seen::Limits),
            Self::Cards => gpu::cards().map(Seen::Cards),
            Self::Runtime { runtime, pid } => runtimes::look(*runtime, *pid).map(Seen::Runtime),
            Self::Snapshots { name } => incus_get(
                &format!("/1.0/instances/{name}/snapshots?recursion=1&project={}", incus::PROJECT),
                ANSWER_BYTES,
            )
            .and_then(|answer| snapshots(&answer))
            .map(Seen::Snapshots),
            Self::Sandbox { name } => sandbox(name).map(Seen::Sandbox),
            Self::Folder { name, path, windows } => incus::folder_line(name, path, *windows)
                .and_then(|line| incus_out(&line, FOLDER_BYTES))
                .and_then(|printed| entries(&printed))
                .map(Seen::Folder),
            Self::File { name, path } => file_start(name, path),
            Self::Session { session_file } => Ok(if antigravity::is_transcript(session_file) {
                Seen::Session {
                    deeds: antigravity::latest(session_file, DEEDS),
                    words: antigravity::last_words(session_file),
                }
            } else {
                Seen::Session {
                    deeds: omp::latest(session_file, DEEDS),
                    words: omp::last_words(session_file),
                }
            }),
            Self::Holders(Gauge::Ram) => holders::ram().map(Seen::Holders),
            Self::Holders(Gauge::Card(index)) => holders::card(*index).map(Seen::Holders),
            Self::Changed {
                worker_id,
                folder,
                session_file,
            } => {
                let copy = worker_id.as_deref().and_then(copy::record);
                if copy.is_none() {
                    changes::drop_stale_snapshots(Path::new(folder), incus::now(), workers::is_live);
                }
                Ok(read_changed(
                    worker_id.as_deref(),
                    copy,
                    folder,
                    session_file.as_deref(),
                ))
            }
            Self::Diff {
                since,
                path,
                old_path,
                limit,
            } => changes::diff(since, path, old_path.as_deref(), *limit).map(Seen::Diff),
        };
        seen.unwrap_or_else(|error| Seen::Nothing(format!("{error:#}")))
    }

    /// Something that changes whenever what `look` would return may have: lets a look be skipped.
    fn stamp(&self) -> Option<(SystemTime, u64)> {
        let changed = |file: &Path| fs::metadata(file).and_then(|about| about.modified()).ok();
        match self {
            // The deeds are written to a file of their own for OMP, and to the transcript itself
            // for Antigravity.
            Self::Session { session_file } => {
                let path = Path::new(session_file);
                if antigravity::is_transcript(session_file) {
                    fs::metadata(path)
                        .ok()
                        .and_then(|about| Some((about.modified().ok()?, about.len())))
                } else {
                    changed(&omp::deeds_file(session_file))
                        .max(changed(path))
                        .map(|at| (at, 0))
                }
            }
            // An OMP agent writes each file it changes to `changes.jsonl`; Antigravity appends to
            // its transcript; other harnesses say nothing.
            Self::Changed { session_file, .. } => Some(changes_stamp(
                session_file.as_deref().and_then(|file| {
                    if antigravity::is_transcript(file) {
                        changed(Path::new(file))
                    } else {
                        changed(&omp::deeds_file(file))
                    }
                }),
                SystemTime::now(),
                POKED.load(Ordering::Relaxed),
            )),
            Self::Diff { .. } => Some(changes_stamp(None, SystemTime::now(), POKED.load(Ordering::Relaxed))),
            _ => None,
        }
    }
}

/// The stamp of what an agent changed: moves when its `changes.jsonl` was written (`deeds`), every
/// `CHANGES_EVERY` seconds, and when the window asks (`poked`).
fn changes_stamp(deeds: Option<SystemTime>, now: SystemTime, poked: u64) -> (SystemTime, u64) {
    let seconds = now.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
    let step = UNIX_EPOCH + Duration::from_secs(seconds / CHANGES_EVERY * CHANGES_EVERY);
    (deeds.map_or(step, |written| written.max(step)), poked)
}

/// Resolves an agent's copy/snapshot base and summarizes its changed files. What it changed
/// that cannot be read leaves the rest shown, with why.
fn read_changed(worker_id: Option<&str>, copy: Option<copy::Copy>, folder: &str, session_file: Option<&str>) -> Seen {
    let folder_path = std::path::PathBuf::from(folder);
    let since = if let Some(copy) = &copy {
        copy.since()
    } else if let Some(id) = worker_id
        && let Some(sha) = changes::has_snapshot(&folder_path, id)
    {
        changes::Since::Start {
            folder: folder_path.clone(),
            commit: sha,
        }
    } else {
        changes::Since::LastCommit { folder: folder_path }
    };
    let main_repo = copy.as_ref().map(|c| c.repo.as_path());
    let (summary, problem) = match changes::summary(&since, session_file, main_repo) {
        Ok(summary) => (summary, None),
        Err(error) => (
            changes::Summary::default(),
            Some(format!("What it changed could not be read: {error:#}")),
        ),
    };
    Seen::Changed(Box::new(Changed {
        since,
        copy,
        summary,
        problem,
    }))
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
            // A view that was closed meanwhile is noticed within WATCH_SLICE instead of sleeping
            // for the whole poll period.
            sleep_while_open(&sender, want.period());
        }
    });
    receiver
}

/// Sleeps up to `duration` in short slices, returning early once `sender` is closed.
fn sleep_while_open<T>(sender: &mpsc::UnboundedSender<T>, duration: Duration) {
    let mut left = duration;
    while !left.is_zero() && !sender.is_closed() {
        let step = left.min(WATCH_SLICE);
        thread::sleep(step);
        left -= step;
    }
}

/// The body of a GET on Incus's own local address, if it is no longer than `limit`.
fn incus_get(path: &str, limit: usize) -> Result<Vec<u8>> {
    let patience = Some(Duration::from_secs(3));
    let stream = UnixStream::connect(INCUS_SOCKET).context("Incus cannot be reached")?;
    stream.set_read_timeout(patience)?;
    stream.set_write_timeout(patience)?;
    get(stream, path, limit)
}

/// The body of a GET of `path` on `stream`, if the whole answer is no longer than `limit`: some
/// answers are as large as a guest makes them. HTTP/1.0, so the answer ends when the other side
/// closes the connection.
fn get(mut stream: impl Read + Write, path: &str, limit: usize) -> Result<Vec<u8>> {
    write!(stream, "GET {path} HTTP/1.0\r\nHost: incus\r\n\r\n")?;
    let mut answer = Vec::new();
    stream
        .take(limit as u64 + 1)
        .read_to_end(&mut answer)
        .context("Incus stopped answering")?;
    ensure!(
        answer.len() <= limit,
        "Incus's answer is too long: more than {} MiB",
        limit >> 20
    );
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

/// What Heron knows of a sandbox of its own beyond its card, while its view is open.
#[derive(Clone, PartialEq, Debug, serde::Serialize)]
pub struct Sandbox {
    /// Why Heron stopped it, while it is stopped.
    pub rest: Option<incus::Rest>,
    pub windows: bool,
    /// Its address on the bridge this PC shares with it, when it has a network.
    pub address: Option<String>,
    /// The TCP ports it listens on that this PC can reach, other than the system's own: read
    /// only while it runs Linux and has an address. Or why they could not be read.
    pub ports: Result<Vec<u16>, String>,
}

/// One entry of a folder of a sandbox.
#[derive(Clone, PartialEq, Debug, serde::Serialize)]
pub struct Entry {
    pub name: String,
    pub folder: bool,
    /// Its size in bytes; none for a folder, where it says nothing of what the folder holds.
    pub bytes: Option<u64>,
    /// When it last changed, in seconds since 1970.
    pub changed: Option<u64>,
}

/// What Heron knows of its sandbox `name`, from Incus; and the ports it listens on, read with
/// `ss` in it.
fn sandbox(name: &str) -> Result<Sandbox> {
    #[derive(serde::Deserialize)]
    struct Answer {
        metadata: incus::Instance,
    }
    let answer = incus_get(
        &format!("/1.0/instances/{name}?recursion=1&project={}", incus::PROJECT),
        ANSWER_BYTES,
    )?;
    let Answer { metadata: instance } =
        serde_json::from_slice(&answer).context("Incus's answer is not the sandbox it was asked for")?;
    let address = instance.address().map(str::to_owned);
    let ports = match instance.is_running() && !instance.is_windows() && address.is_some() {
        true => incus::listening_line(name)
            .and_then(|line| incus_out(&line, PORTS_BYTES))
            .map(|printed| ports(&printed))
            .map_err(|error| format!("{error:#}")),
        false => Ok(Vec::new()),
    };
    Ok(Sandbox {
        rest: instance.rest(),
        windows: instance.is_windows(),
        address,
        ports,
    })
}

/// The ports in what `ss -ltnH` printed that this PC can reach, past the guest's loopback, and
/// that its system does not keep for itself: each once, lowest first.
fn ports(printed: &[u8]) -> Vec<u16> {
    let mut ports: Vec<u16> = String::from_utf8_lossy(printed)
        .lines()
        .filter_map(|line| {
            // "LISTEN 0 4096 0.0.0.0:3000 0.0.0.0:*": the fourth column is where it listens.
            let (host, port) = line.split_whitespace().nth(3)?.rsplit_once(':')?;
            let loopback = host.starts_with("127.") || host.starts_with("[::ffff:127.") || host == "[::1]";
            let port = port.parse().ok()?;
            (!loopback && !host.ends_with("%lo") && !SYSTEM_PORTS.contains(&port)).then_some(port)
        })
        .collect();
    ports.sort_unstable();
    ports.dedup();
    ports
}

/// The entries of a folder, as `incus::folder_line` printed them: folders first, then files,
/// each by name, as a person sorts them. No more than `ENTRIES`: a folder that holds more is
/// said to.
fn entries(printed: &[u8]) -> Result<Vec<Entry>> {
    let mut entries: Vec<Entry> = printed
        .split(|byte| *byte == 0)
        .filter_map(|record| {
            let record = String::from_utf8_lossy(record);
            let mut fields = record.splitn(4, '\t');
            let (kind, bytes, changed, name) = (fields.next()?, fields.next()?, fields.next()?, fields.next()?);
            let folder = kind == "d";
            Some(Entry {
                name: name.to_owned(),
                folder,
                bytes: bytes.parse().ok().filter(|_| !folder),
                // `find` says it to the nanosecond.
                changed: changed.split('.').next()?.parse().ok(),
            })
        })
        .take(ENTRIES + 1)
        .collect();
    ensure!(
        entries.len() <= ENTRIES,
        "This folder holds more than {ENTRIES} entries, too many to list here."
    );
    entries.sort_by_cached_key(|entry| (!entry.folder, entry.name.to_lowercase()));
    Ok(entries)
}

/// Kills a spawned child, with every program it started itself, and reaps it if dropped before
/// explicit completion. The child must lead a process group of its own.
struct ChildGuard(Option<Child>);

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn child_mut(&mut self) -> Option<&mut Child> {
        self.0.as_mut()
    }

    fn take(&mut self) -> Option<Child> {
        self.0.take()
    }

    fn kill_and_wait(&mut self) {
        if let Some(mut child) = self.0.take() {
            // The whole group: a program the child started would keep its pipes open, and the
            // readers waiting on them.
            if let Ok(group) = libc::pid_t::try_from(child.id()) {
                // SAFETY: the child leads this group (`process_group(0)`) and is not reaped yet,
                // so the number is still its own.
                unsafe {
                    libc::killpg(group, libc::SIGKILL);
                }
            }
            let _ = child.wait();
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
}

/// Runs `cmd` with null stdin, draining stdout/stderr on background threads, killing the child
/// and what it started if it does not finish within `timeout`, or once it prints more than `caps` allow
/// on stdout or on stderr: then it is refused as too long, and what it printed is dropped.
fn run_bounded(mut cmd: Command, program: &str, timeout: Duration, caps: Caps) -> Result<Output> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    let mut guard = ChildGuard::new(cmd.spawn().with_context(|| format!("could not run `{program}`"))?);
    let child = guard.child_mut().expect("child present");
    let stdout_pipe = child.stdout.take().context("no stdout pipe")?;
    let stderr_pipe = child.stderr.take().context("no stderr pipe")?;
    let too_long = Arc::new(AtomicBool::new(false));
    let out_reader = read_up_to(stdout_pipe, caps.stdout, Arc::clone(&too_long));
    let err_reader = read_up_to(stderr_pipe, caps.stderr, Arc::clone(&too_long));
    let deadline = Instant::now() + timeout;
    let status = loop {
        // A reader at its limit reads no more, so the child is left writing into a full pipe.
        if too_long.load(Ordering::Relaxed) {
            break None;
        }
        if let Some(status) = guard.child_mut().expect("child present").try_wait()? {
            guard.take();
            break Some(status);
        }
        let now = Instant::now();
        if now >= deadline {
            guard.kill_and_wait();
            let _ = out_reader.join();
            let _ = err_reader.join();
            bail!("`{program}` timed out after {}s", timeout.as_secs());
        }
        thread::sleep((deadline - now).min(Duration::from_millis(20)));
    };
    guard.kill_and_wait();
    let (stdout, out_res) = out_reader.join().unwrap_or_else(|_| (Vec::new(), Ok(0)));
    let (stderr, err_res) = err_reader.join().unwrap_or_else(|_| (Vec::new(), Ok(0)));
    // It may also have printed too much just before it ended.
    let Some(status) = status.filter(|_| !too_long.load(Ordering::Relaxed)) else {
        bail!("`{program}` printed too much and was stopped: output too long");
    };
    out_res?;
    err_res?;
    Ok(Output { status, stdout, stderr })
}

/// How much of each of its outputs `run_bounded` reads of a command.
#[derive(Clone, Copy)]
struct Caps {
    stdout: usize,
    stderr: usize,
}

/// Reads `pipe` to its end on a thread of its own, but no more than `limit` bytes: one more
/// raises `too_long`, and the rest stays unread.
fn read_up_to(
    pipe: impl Read + Send + 'static,
    limit: usize,
    too_long: Arc<AtomicBool>,
) -> JoinHandle<(Vec<u8>, io::Result<usize>)> {
    thread::spawn(move || {
        let mut buf = Vec::new();
        let res = pipe.take(limit as u64 + 1).read_to_end(&mut buf);
        if buf.len() > limit {
            too_long.store(true, Ordering::Relaxed);
        }
        (buf, res)
    })
}

/// The first `FILE_START` bytes of the file `path` of the sandbox `name`, as text when it is.
fn file_start(name: &str, path: &str) -> Result<Seen> {
    let mut cmd = Command::new("incus");
    cmd.args(incus::pull_line(name, path, "-")?)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut guard = ChildGuard::new(cmd.spawn().context("could not run `incus`")?);
    let child = guard.child_mut().expect("child present");
    let read = child.stdout.take().context("no output to read")?;
    let mut err_pipe = child.stderr.take();
    let out_reader = thread::spawn(move || -> std::io::Result<Vec<u8>> {
        let mut start = Vec::new();
        read.take(FILE_START as u64 + 1).read_to_end(&mut start)?;
        Ok(start)
    });
    let err_reader = thread::spawn(move || {
        let mut said = String::new();
        if let Some(errors) = err_pipe.as_mut() {
            let _ = errors.read_to_string(&mut said);
        }
        said
    });
    let deadline = Instant::now() + COMMAND_TIMEOUT;
    while !out_reader.is_finished() {
        let now = Instant::now();
        if now >= deadline {
            guard.kill_and_wait();
            let _ = out_reader.join();
            let _ = err_reader.join();
            bail!("`incus` timed out after {}s", COMMAND_TIMEOUT.as_secs());
        }
        thread::sleep((deadline - now).min(Duration::from_millis(20)));
    }
    let mut start = out_reader
        .join()
        .map_err(|_| anyhow::anyhow!("stdout reader panicked"))??;
    let more = start.len() > FILE_START;
    if more {
        // The rest is not wanted; the pull's exit code then says nothing.
        if let Some(child) = guard.child_mut() {
            let _ = child.kill();
        }
    }
    let status = loop {
        if let Some(status) = guard.child_mut().expect("child present").try_wait()? {
            guard.take();
            break status;
        }
        let now = Instant::now();
        if now >= deadline {
            guard.kill_and_wait();
            let _ = err_reader.join();
            bail!("`incus` timed out after {}s", COMMAND_TIMEOUT.as_secs());
        }
        thread::sleep((deadline - now).min(Duration::from_millis(20)));
    };
    let said = err_reader.join().unwrap_or_default();
    if !more && !status.success() {
        bail!("{}", said.trim().trim_start_matches("Error: "));
    }
    start.truncate(FILE_START);
    // A NUL byte is never part of text.
    let text = (!start.contains(&0)).then(|| String::from_utf8_lossy(&start).into_owned());
    Ok(Seen::File { text, more })
}

/// Runs `incus` with `line`, made by `heron_core::incus`: what it printed, up to `limit` bytes,
/// or Incus's own words when it printed nothing and failed. A listing can fail for one entry and
/// still list the rest.
fn incus_out(line: &[String], limit: usize) -> Result<Vec<u8>> {
    let mut cmd = Command::new("incus");
    cmd.args(line);
    let caps = Caps {
        stdout: limit,
        stderr: SAID_BYTES,
    };
    let out = run_bounded(cmd, "incus", COMMAND_TIMEOUT, caps)?;
    if !out.status.success() && out.stdout.is_empty() {
        let said = String::from_utf8_lossy(&out.stderr);
        bail!("{}", said.trim().trim_start_matches("Error: "));
    }
    Ok(out.stdout)
}

/// The last lines a command prints, on either of its outputs, as plain text.
fn printed(program: &str, args: &[&str]) -> Result<Vec<String>> {
    let mut cmd = Command::new(program);
    cmd.args(args);
    let caps = Caps {
        stdout: LOG_BYTES,
        stderr: LOG_BYTES,
    };
    let out = run_bounded(cmd, program, COMMAND_TIMEOUT, caps)?;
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
            asks: Vec::new(),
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
        // A sandbox of Heron's has its snapshots and why it rests, also while it is off.
        let sandbox = |running| Item {
            ending: Some(Ending::Sandbox { name: "win".to_owned() }),
            ..item(Isolation::Container, running, incus())
        };
        let snapshots = Want::Snapshots { name: "win".to_owned() };
        let rest = Want::Sandbox { name: "win".to_owned() };
        assert_eq!(Want::of(&sandbox(true)), [console, snapshots.clone(), rest.clone()]);
        assert_eq!(Want::of(&sandbox(false)), [snapshots, rest]);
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

    /// A port is offered when this PC can reach it and something other than the guest's own
    /// system listens on it; once, however many addresses it listens on.
    #[test]
    fn only_ports_this_pc_can_reach_and_the_system_does_not_keep_are_offered() {
        // As `ss -ltnH` printed it in a Debian 13 sandbox on 2026-11-23, with a few more.
        let printed = b"LISTEN 0      4096   127.0.0.53%lo:53   0.0.0.0:*
LISTEN 0      4096         0.0.0.0:5355 0.0.0.0:*
LISTEN 0      4096      127.0.0.54:53   0.0.0.0:*
LISTEN 0      4096               *:3000       *:*
LISTEN 0      511          0.0.0.0:8080 0.0.0.0:*
LISTEN 0      511             [::]:8080    [::]:*
LISTEN 0      128            [::1]:5432    [::]:*
LISTEN 0      128        127.0.0.1:6379 0.0.0.0:*
LISTEN 0      128     10.43.83.239:5000 0.0.0.0:*
LISTEN 0      128          0.0.0.0:22   0.0.0.0:*
LISTEN 0      4096            [::]:5355    [::]:*
";
        assert_eq!(ports(printed), [3000, 5000, 8080]);
        assert!(ports(b"").is_empty());
    }

    /// A folder lists its folders first, then its files, each by name whatever its case; a
    /// folder has no size, and a name keeps its tabs and spaces.
    #[test]
    fn a_folder_lists_folders_first_then_files_by_name() {
        let printed = b"f\t607\t1784307900.0000000000\t.bashrc\0d\t4096\t1795480285.5\tsrc\0\
f\t12\t1795480000\tNotes with\ttab.txt\0d\t4096\t1795480285\tBuild\0f\tx\ty\tbroken\0half\0";
        let entries = entries(printed).unwrap();
        let names: Vec<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, ["Build", "src", ".bashrc", "broken", "Notes with\ttab.txt"]);
        assert_eq!(entries[1].bytes, None);
        assert_eq!(entries[1].changed, Some(1_795_480_285));
        assert_eq!(entries[2].bytes, Some(607));
        assert_eq!((entries[3].bytes, entries[3].changed), (None, None));
    }

    /// A folder that holds more than is listed says so, instead of showing a part of it as if
    /// it were all; a guest's `find` that prints tiny records without end cannot fill the window.
    #[test]
    fn a_folder_with_more_entries_than_are_listed_says_so() {
        let printed = |count: usize| b"f\t1\t1\tx\0".repeat(count);
        assert_eq!(entries(&printed(ENTRIES)).unwrap().len(), ENTRIES);
        let error = entries(&printed(ENTRIES + 1)).unwrap_err().to_string();
        assert!(error.contains("more than 10000 entries"), "{error}");
    }

    /// An answer longer than its limit is refused, read no further than the limit: a guest
    /// makes its screen and what it says of itself as large as it likes.
    #[test]
    fn an_answer_of_incus_longer_than_its_limit_is_refused() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        // As Incus does: the request is read, then answered.
        let answer = |mut theirs: UnixStream, head: &'static [u8]| {
            let mut request = [0; 1024];
            let _ = theirs.read(&mut request);
            let _ = theirs.write_all(head);
            theirs
        };
        let answering = thread::spawn(move || {
            let mut theirs = answer(theirs, b"HTTP/1.0 200 OK\r\n\r\n");
            let chunk = vec![b'a'; 64 * 1024];
            // 64 MiB at most: once the answer is refused nothing reads it, and writing fails.
            let sent = (0..1024).take_while(|_| theirs.write_all(&chunk).is_ok()).count();
            sent * chunk.len()
        });
        let error = get(&ours, "/1.0/instances/x?recursion=1", 1024 * 1024).unwrap_err();
        drop(ours);
        assert!(error.to_string().contains("too long"), "{error:#}");
        assert!(answering.join().unwrap() < 4 * 1024 * 1024, "the answer was read on");

        let (ours, theirs) = UnixStream::pair().unwrap();
        let answering = thread::spawn(move || {
            answer(theirs, b"HTTP/1.0 200 OK\r\nX: y\r\n\r\n{}");
        });
        assert_eq!(get(&ours, "/1.0", 1024).unwrap(), b"{}");
        answering.join().unwrap();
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

    /// What an agent changed is read again when its `changes.jsonl` is written, when the window
    /// asks, or every ten seconds: each read stages the whole project.
    #[test]
    fn what_an_agent_changed_is_read_again_only_when_something_says_so() {
        let at = |seconds: u64| UNIX_EPOCH + Duration::from_secs(seconds);
        assert_eq!(
            changes_stamp(None, at(1_000_001), 0),
            changes_stamp(None, at(1_000_009), 0)
        );
        assert_ne!(
            changes_stamp(None, at(1_000_009), 0),
            changes_stamp(None, at(1_000_010), 0)
        );
        assert_ne!(
            changes_stamp(Some(at(1_000_003)), at(1_000_004), 0),
            changes_stamp(Some(at(1_000_004)), at(1_000_004), 0)
        );
        assert_ne!(
            changes_stamp(None, at(1_000_001), 0),
            changes_stamp(None, at(1_000_001), 1)
        );
        let changed = Want::Changed {
            worker_id: None,
            folder: "/nowhere".to_owned(),
            session_file: None,
        };
        let diff = Want::Diff {
            since: changes::Since::LastCommit {
                folder: "/nowhere".into(),
            },
            path: "a.txt".to_owned(),
            old_path: None,
            limit: changes::DEFAULT_CAP,
        };
        assert!(
            changed.stamp().is_some() && diff.stamp().is_some(),
            "read on every tick"
        );
    }

    /// When what an agent changed in its copy cannot be read, its copy is still known, so it can
    /// still be brought in, kept or thrown away, and why is said.
    #[test]
    fn a_copy_whose_changes_cannot_be_read_can_still_be_finished() {
        use std::os::unix::fs::PermissionsExt;
        let base = heron_core::test_tmp().join(format!("heron-view-unreadable-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (repo, records, copies) = (base.join("repo"), base.join("records"), base.join("copies"));
        fs::create_dir_all(&repo).unwrap();
        let alone = [
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_SYSTEM", "/dev/null"),
            ("GIT_AUTHOR_NAME", "Heron Test"),
            ("GIT_AUTHOR_EMAIL", "test@localhost"),
            ("GIT_COMMITTER_NAME", "Heron Test"),
            ("GIT_COMMITTER_EMAIL", "test@localhost"),
        ];
        crate::git::run_env(&repo, &["init", "-q", "-b", "main"], &alone, None).unwrap();
        fs::write(repo.join("a.txt"), "a\n").unwrap();
        crate::git::run_env(&repo, &["add", "a.txt"], &alone, None).unwrap();
        crate::git::run_env(&repo, &["commit", "-q", "--no-gpg-sign", "-m", "first"], &alone, None).unwrap();
        let made = copy::make_in("ab12cd34", &repo, "Lock a file", &records, &copies).unwrap();
        let locked = made.path.join("secret.txt");
        fs::write(&locked, "x\n").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let seen = read_changed(Some("ab12cd34"), Some(made.clone()), &made.path.to_string_lossy(), None);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o600)).unwrap();
        let _ = fs::remove_dir_all(&base);
        let Seen::Changed(changed) = seen else {
            panic!("nothing was shown: {seen:?}");
        };
        assert_eq!(changed.copy, Some(made));
        let problem = changed.problem.unwrap_or_default();
        assert!(problem.starts_with("What it changed could not be read"), "{problem}");
    }

    #[test]
    fn run_bounded_kills_hanging_process_and_captures_output() {
        let mut ok_cmd = Command::new("sh");
        ok_cmd.args(["-c", "printf 'hello\\n'"]);
        let caps = Caps {
            stdout: 1024,
            stderr: 1024,
        };
        let out = run_bounded(ok_cmd, "sh", Duration::from_secs(2), caps).unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout, b"hello\n");

        let mut hang_cmd = Command::new("sh");
        // `; :` keeps the shell waiting on `sleep` as a program of its own: some shells become
        // the last program they run, and then there is no second one to end.
        hang_cmd.args(["-c", "sleep 30; :"]);
        let begun = Instant::now();
        let err = run_bounded(hang_cmd, "sh", Duration::from_millis(100), caps).unwrap_err();
        assert!(begun.elapsed() < Duration::from_secs(2), "{:?}", begun.elapsed());
        assert!(err.to_string().contains("timed out"), "{err:#}");
    }

    /// A program that prints more than is read, as a guest's own `ss` or `find` may without
    /// end, is stopped at once and refused: neither kept running nor read for a minute.
    #[test]
    fn a_command_that_prints_too_much_is_stopped_at_its_limit() {
        let caps = Caps {
            stdout: 64 * 1024,
            stderr: 1024,
        };
        let run = |script: &str| {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script]);
            let begun = Instant::now();
            let result = run_bounded(cmd, "sh", Duration::from_secs(20), caps);
            (result.map(|out| out.stdout.len()), begun.elapsed())
        };
        // Five megabytes, then it stays, as a program that never ends would.
        let (result, took) = run("head -c 5000000 /dev/zero; exec sleep 30");
        let error = result.unwrap_err().to_string();
        assert!(error.contains("output too long"), "{error}");
        assert!(took < Duration::from_secs(5), "{took:?}");
        // Too much on its error output is refused as well.
        let error = run("head -c 100000 /dev/zero >&2; exec sleep 30")
            .0
            .unwrap_err()
            .to_string();
        assert!(error.contains("output too long"), "{error}");
        // Printing for ever: it is killed, not left running.
        let pid_file = heron_core::test_tmp().join(format!("heron-view-yes-{}", std::process::id()));
        let (result, took) = run(&format!("echo $$ > {}; exec yes", pid_file.display()));
        let pid = fs::read_to_string(&pid_file).unwrap();
        let _ = fs::remove_file(&pid_file);
        assert!(result.unwrap_err().to_string().contains("output too long"));
        assert!(took < Duration::from_secs(5), "{took:?}");
        assert!(!Path::new(&format!("/proc/{}", pid.trim())).exists(), "yes still runs");
        // Up to its limit, all of it is read.
        assert_eq!(run("head -c 65536 /dev/zero").0.unwrap(), 64 * 1024);
    }

    #[test]
    fn sleep_while_open_stops_promptly_when_receiver_closes() {
        let (sender, receiver) = mpsc::unbounded::<()>();
        drop(receiver);
        let begun = Instant::now();
        sleep_while_open(&sender, Duration::from_secs(15));
        assert!(begun.elapsed() < Duration::from_millis(500), "{:?}", begun.elapsed());
    }

    #[test]
    fn session_want_reads_antigravity_transcripts_and_tracks_file_size() {
        let base = heron_core::test_tmp().join(format!("heron-view-agy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let file = base.join("conv/.system_generated/logs/transcript.jsonl");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let line1 = r#"{"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T14:00:00Z","model":"gemini-4-neon-xhigh","content":"Ready to check.","tool_calls":[{"name":"read_file","args":{"Path":"\"/home/u/heron/Cargo.toml\""}}]}"#;
        fs::write(&file, format!("{line1}\n")).unwrap();

        let want = Want::Session {
            session_file: file.to_string_lossy().into_owned(),
        };
        let stamp1 = want.stamp().unwrap();
        let Seen::Session { deeds, words } = want.look() else {
            panic!("expected session");
        };
        assert_eq!(words.model.as_deref(), Some("gemini-4-neon-xhigh"));
        assert_eq!(words.said.as_deref(), Some("Ready to check."));
        assert_eq!(deeds.len(), 1);
        assert_eq!(
            (deeds[0].tool.as_str(), deeds[0].what.as_str()),
            ("read", "/home/u/heron/Cargo.toml")
        );

        let line2 = r#"{"step_index":2,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T14:00:01Z","model":"gemini-4-neon-xhigh","content":"Done."}"#;
        fs::write(&file, format!("{line1}\n{line2}\n")).unwrap();
        let stamp2 = want.stamp().unwrap();
        assert_ne!(stamp1, stamp2);

        let _ = fs::remove_dir_all(&base);
    }
}
