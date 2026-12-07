//! An agent Heron starts: OMP, Claude Code, Codex or opencode with no terminal, kept by a
//! small program of its own, `heron --worker`, so that it goes on working when the window is
//! closed.
//!
//! The keeper starts the harness in the mode a program drives it in and follows what it does:
//! OMP, Claude Code and Codex speak one JSON object per line on their standard input and
//! output; opencode runs a small web server of its own. What a frame means and what to send
//! for an order is each harness's own (`Speaker`, one module each); the keeper does the
//! sending, and ends the harness by closing its input. Whenever something the window shows
//! changes, it writes a report to `~/.local/state/heron/workers/<id>.json`; the window reads
//! those files like any other source. The window gives orders through `<id>.sock`: one order
//! per connection, answered with one line.

mod claude;
mod codex;
mod omp;
mod opencode;
pub mod questions;
pub mod trust;

use std::{
    fs::{self, DirBuilder},
    io::{self, BufRead, BufReader, Read, Write},
    net::SocketAddr,
    ops::ControlFlow,
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt},
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ExitStatus, Stdio},
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

pub use self::{
    claude::{Claude, models as claude_models},
    codex::Codex,
    omp::Omp,
    opencode::{Opencode, Server, models as opencode_models},
};
use crate::{harness::Harness, model::Ask};

/// How long a harness has to finish once its input is closed, and then once it is asked to stop.
const CLOSING: Duration = Duration::from_secs(10);
const STOPPING: Duration = Duration::from_secs(5);
/// How long an order may take to arrive whole.
pub const ORDER_TIME: Duration = Duration::from_secs(5);
/// How much of what a harness prints on its error output is kept, to say why it ended.
const LAST_WORDS: usize = 2000;
/// How long opencode may take to open the stream of what it does.
const LISTENING: Duration = Duration::from_secs(10);
/// How often the keeper checks `child.try_wait()` while reading stdout.
const POLL: Duration = Duration::from_millis(50);
/// How long the keeper still reads what a harness that has ended printed last. Its output
/// usually ends with it; a program it started may hold the output open for ever.
const LAST_LINES: Duration = Duration::from_secs(1);

/// What the keeper writes down for the window.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Report {
    pub id: String,
    /// The keeper's own process.
    pub keeper: u32,
    /// The harness's process, once it runs. Keepers from before Claude Code, Codex and opencode
    /// could be started called it `omp`.
    #[serde(alias = "omp")]
    pub pid: Option<u32>,
    pub folder: String,
    /// What it was asked to do.
    pub task: String,
    /// The program that works on it.
    #[serde(default)]
    pub harness: Harness,
    /// The model it was told to use; `None` when it picks its own.
    #[serde(default)]
    pub model: Option<String>,
    /// Seconds since 1970.
    pub started_at: u64,
    /// Where the harness writes the session down: OMP's session, Claude Code's transcript,
    /// Codex's rollout. opencode keeps its sessions in a database.
    pub session_file: Option<String>,
    pub phase: Phase,
    /// When it came into this phase, in seconds since 1970.
    pub since: u64,
    /// Questions it waits on answers to, oldest first.
    pub asks: Vec<Ask>,
    /// What it said when it last finished a turn, or why a turn went wrong.
    pub said: Option<String>,
    /// Why it ended, when it ended by itself. One that was ended on purpose leaves no report.
    pub ended: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    /// The harness is starting and has not begun the task yet.
    Starting,
    /// It works on a turn.
    Working,
    /// It has finished and waits for what it is told next.
    Waiting,
    Ended,
}

/// What the window can tell a keeper to do.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(tag = "do", rename_all = "kebab-case")]
pub enum Order {
    /// Tell the agent something: it begins a turn when it waits, and takes it in at its
    /// next step when it works.
    Say { text: String },
    /// Stop the turn it is in.
    Stop,
    /// Answer one of its questions. `reply` is in OMP's words, whatever the harness: `data`
    /// (a form's answers), `value` (a pick, or written words), `confirmed`, or `cancelled`
    /// (not answered); each speaker puts it in its harness's.
    Answer { id: String, reply: Map<String, Value> },
    /// Close the harness; the keeper goes with it.
    End,
}

/// What a keeper answers an order with.
#[derive(Serialize, Deserialize, Debug)]
pub struct Answer {
    pub ok: bool,
    pub error: Option<String>,
}

/// One thing the keeper sends to its harness.
#[derive(Clone, PartialEq, Debug)]
pub enum Out {
    /// A line on its standard input: OMP, Claude Code, Codex.
    Line(Value),
    /// A request to its web server: opencode. The answer comes back to `Speaker::hear` as
    /// `{"heron": "answer", "tag": tag, "status": …, "body": …}` when `tag` is set (`status` 0:
    /// the server could not be reached); else one that is not a success is the order's error.
    Call {
        method: Method,
        path: String,
        body: Option<Value>,
        tag: Option<&'static str>,
    },
    /// It cannot go on: its input is closed, and once it has ended the report says why.
    Quit(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Method {
    Get,
    Post,
    Delete,
}

/// What a keeper needs to know of one harness's protocol: what a frame it hears means for the
/// report, and what to send for an order. A state machine that does no sending itself.
pub trait Speaker: Send {
    /// What is sent before anything is heard: Claude Code's `initialize`, Codex's `initialize`,
    /// opencode's new session; nothing for OMP, which says first that it is ready.
    fn open(&mut self, task: &str, report: &mut Report, now: u64) -> Vec<Out>;
    /// Takes in one frame: a line the harness printed, an event of its server, or the answer
    /// to a tagged call. Changes `report`, and says what to send in return.
    fn hear(&mut self, frame: &Value, report: &mut Report, now: u64) -> Vec<Out>;
    /// What to send to carry out `order`, never `End`, which the keeper carries out itself. The
    /// keeper takes an answered question out of `report.asks` once the answer went out.
    fn order(&mut self, order: &Order, report: &mut Report, now: u64) -> Result<Vec<Out>>;
}

impl Report {
    pub(crate) fn enter(&mut self, phase: Phase, now: u64) {
        if self.phase != phase {
            self.phase = phase;
            self.since = now;
        }
    }
}

/// The frame a tagged call's answer comes back to its speaker as.
fn answer_frame(tag: &str, status: u16, body: Value) -> Value {
    json!({"heron": "answer", "tag": tag, "status": status, "body": body})
}

/// Why a server refused a call, from the body of its answer.
pub(crate) fn refusal(status: u16, body: &Value) -> String {
    let said = body["message"]
        .as_str()
        .or(body["error"]["message"].as_str())
        .or(body["error"].as_str())
        .or(body.as_str())
        .unwrap_or_default();
    match (status, said) {
        (0, _) => format!("it could not be reached: {said}"),
        (_, "") => format!("it answered {status}"),
        (_, said) => said.to_owned(),
    }
}

/// Where the reports and the keepers' sockets are.
pub fn dir() -> Result<PathBuf> {
    Ok(heron_core::state_dir()?.join("workers"))
}

/// The folder a harness is started in to list its models: `models` in Heron's own state folder
/// `state`, which only the user may enter. Each loads what the folder it starts in configures for
/// it (OMP its extensions, opencode its plugins and MCP servers, and those of every folder above
/// it too), so it is not the temporary folder, which any program may write to, a sandboxed
/// agent's too. The same one each time: opencode keeps each folder it is started in as one of
/// the user's projects.
pub(crate) fn listing_folder(state: &Path) -> Result<PathBuf> {
    let folder = state.join("models");
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&folder)
        .with_context(|| format!("could not create {}", folder.display()))?;
    Ok(folder)
}

pub fn report_file(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.json"))
}

pub fn socket_file(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.sock"))
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

/// The keeper: `heron --worker <id> <folder> <harness> <model>`, with the task on its standard
/// input; an empty `model` leaves the choice to the harness. Runs until the harness has ended.
pub fn keep(id: &str, folder: &str, harness: &str, model: &str) -> Result<()> {
    let harness = Harness::from_key(harness).with_context(|| format!("no harness is called {harness}"))?;
    let model = (!model.is_empty()).then_some(model);
    let mut task = String::new();
    io::stdin()
        .read_to_string(&mut task)
        .context("could not read the task")?;
    anyhow::ensure!(!task.trim().is_empty(), "no task came on the standard input");
    let dir = dir()?;
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .with_context(|| format!("could not create {}", dir.display()))?;
    let copy_note = crate::copy::record(id).map(|copy| crate::copy::agent_note(&copy));
    let launch = harness.launch(folder, model, copy_note.as_deref())?;
    let now = now();
    let keeper = Arc::new(Keeper {
        report: Mutex::new(Report {
            id: id.to_owned(),
            keeper: std::process::id(),
            pid: None,
            folder: folder.to_owned(),
            task: task.trim().to_owned(),
            harness,
            model: model.map(str::to_owned),
            started_at: now,
            session_file: None,
            phase: Phase::Starting,
            since: now,
            asks: Vec::new(),
            said: None,
            ended: None,
        }),
        speaker: Mutex::new(launch.speaker),
        harness,
        input: Mutex::new(None),
        pid: OnceLock::new(),
        server: OnceLock::new(),
        ending: AtomicBool::new(false),
        escalating: AtomicBool::new(false),
        reaped: (Mutex::new(false), Condvar::new()),
        quit: Mutex::new(None),
        report_file: report_file(&dir, id),
        socket_file: socket_file(&dir, id),
    });
    keeper.save();

    let _ = fs::remove_file(&keeper.socket_file);
    let listener = UnixListener::bind(&keeper.socket_file)
        .with_context(|| format!("could not listen on {}", keeper.socket_file.display()))?;
    fs::set_permissions(&keeper.socket_file, fs::Permissions::from_mode(0o600))?;

    let mut command = launch.command;
    command
        .current_dir(folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: the closure runs in the new process before the harness starts, and makes two
    // async-signal-safe system calls that touch no memory of this program. The harness ends with
    // its keeper and runs in its own process group so `Order::End` / `Out::Quit` can stop its
    // whole tree.
    unsafe {
        command.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) == -1 {
                return Err(io::Error::last_os_error());
            }
            if libc::setpgid(0, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            keeper.finish(format!("{harness} could not be started: {error}"));
            return Ok(());
        }
    };
    let pid = child.id();
    let _ = keeper.pid.set(pid);
    keeper.report.lock().expect("a thread holding the report panicked").pid = Some(pid);
    keeper.save();
    *keeper
        .input
        .lock()
        .expect("a thread holding the harness's input panicked") = child.stdin.take();

    let last_words = Arc::new(Mutex::new(String::new()));
    if let Some(errors) = child.stderr.take() {
        let last_words = Arc::clone(&last_words);
        thread::spawn(move || {
            for line in BufReader::new(errors).lines().map_while(Result::ok) {
                let mut kept = last_words.lock().expect("a thread holding the last words panicked");
                kept.push_str(&line);
                kept.push('\n');
                let over = kept.len().saturating_sub(LAST_WORDS);
                let cut = (over..kept.len()).find(|at| kept.is_char_boundary(*at)).unwrap_or(0);
                kept.drain(..cut);
            }
        });
    }
    keeper.take_orders(listener);

    let (stdout_tx, stdout_rx) = mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if stdout_tx.send(line).is_err() {
                    break;
                }
            }
        });
    }
    let exit_status = match launch.password {
        Some(password) => keeper.serve(&stdout_rx, &mut child, &password, pid, LISTENING),
        None => {
            keeper.open();
            pump_lines(&stdout_rx, &mut child, &keeper.reaped, None, |line| {
                if let Ok(frame) = serde_json::from_str::<Value>(&line) {
                    keeper.hear(&frame);
                }
                ControlFlow::Continue(())
            })
        }
    };
    let status = match exit_status {
        Some(status) => status,
        // Nothing more is read from the harness, but it still runs. It is waited for by asking
        // again and again, not in one wait: End and Quit stop it only while it is not marked
        // as gone, and one wait would have to mark it so before it is.
        None => loop {
            if let Some(status) = check_child_exit(&mut child, &keeper.reaped) {
                break status;
            }
            thread::sleep(POLL);
        },
    };
    if keeper.ending.load(Ordering::SeqCst) {
        keeper.clear_away();
        return Ok(());
    }
    // The keeper's own reason, when it closed the harness, says it all; else what the harness
    // printed last says why it ended.
    let quit = keeper
        .quit
        .lock()
        .expect("a thread holding the reason to quit panicked")
        .take();
    let why = quit.unwrap_or_else(|| {
        let how = match status {
            Ok(status) => format!("{harness} ended by itself ({status})"),
            Err(error) => format!("{harness} ended by itself; its end could not be read: {error}"),
        };
        let words = last_words.lock().expect("a thread holding the last words panicked");
        match words.trim() {
            "" => format!("{how}."),
            words => format!("{how}: {words}"),
        }
    });
    keeper.finish(why);
    Ok(())
}

/// How the keeper starts a harness and speaks with it.
pub struct Launch {
    pub command: std::process::Command,
    pub speaker: Box<dyn Speaker>,
    /// Set for a harness that is a web server: the password it is started with.
    pub password: Option<String>,
}

struct Keeper {
    report: Mutex<Report>,
    speaker: Mutex<Box<dyn Speaker>>,
    harness: Harness,
    /// The harness's standard input; `None` once it is closed, which tells it to finish.
    input: Mutex<Option<ChildStdin>>,
    /// The harness's process (and process group) id once spawned.
    pid: OnceLock<u32>,
    /// opencode's server, once it has said where it listens.
    server: OnceLock<Server>,
    /// The window asked for the end: no report is left behind.
    ending: AtomicBool,
    /// Whether escalation to SIGTERM -> SIGKILL has already been scheduled.
    escalating: AtomicBool,
    /// Set to `true` atomically with reaping `child` (or right before `child.wait()`) so an
    /// escalation thread never signals a recycled PID.
    reaped: (Mutex<bool>, Condvar),
    /// Why the keeper itself closed the harness, when it could not go on.
    quit: Mutex<Option<String>>,
    report_file: PathBuf,
    socket_file: PathBuf,
}

impl Keeper {
    /// Writes the report anew, whole: the window never reads half of one.
    fn save(&self) {
        let report = self.report.lock().expect("a thread holding the report panicked");
        let Ok(json) = serde_json::to_vec(&*report) else { return };
        let fresh = self.report_file.with_extension("json.new");
        if fs::write(&fresh, json).is_ok() {
            let _ = fs::rename(&fresh, &self.report_file);
        }
    }

    /// Says something went wrong with a turn, where the window shows what it said last.
    fn note(&self, words: String) {
        self.report.lock().expect("a thread holding the report panicked").said = Some(words);
        self.save();
    }

    /// The harness has ended by itself: the report stays, saying why, until the window clears it.
    fn finish(&self, why: String) {
        {
            let mut report = self.report.lock().expect("a thread holding the report panicked");
            report.phase = Phase::Ended;
            report.since = now();
            report.asks.clear();
            report.ended = Some(why);
        }
        self.save();
        let _ = fs::remove_file(&self.socket_file);
    }

    /// The window asked for the end: nothing is left behind, its start snapshot neither, which
    /// the window drops only with a report it finds.
    fn clear_away(&self) {
        let _ = fs::remove_file(&self.report_file);
        let _ = fs::remove_file(&self.socket_file);
        let report = self.report.lock().expect("a thread holding the report panicked");
        crate::changes::drop_snapshot(Path::new(&report.folder), &report.id);
    }

    /// Lets the speaker work on the report, and saves it when it changed.
    fn with<T>(&self, work: impl FnOnce(&mut dyn Speaker, &mut Report, u64) -> Result<T>) -> Result<T> {
        let mut speaker = self.speaker.lock().expect("a thread holding the speaker panicked");
        let mut report = self.report.lock().expect("a thread holding the report panicked");
        let before = report.clone();
        let done = work(speaker.as_mut(), &mut report, now());
        let changed = *report != before;
        drop(report);
        drop(speaker);
        if changed {
            self.save();
        }
        done
    }

    /// Hands the harness the task.
    fn open(self: &Arc<Self>) {
        let outs = self.with(|speaker, report, now| {
            let task = report.task.clone();
            Ok(speaker.open(&task, report, now))
        });
        if let Err(error) = outs.and_then(|outs| self.deliver(outs)) {
            self.note(format!("The task could not be handed to {}: {error:#}", self.harness));
        }
    }

    /// Takes in one frame from the harness, and sends what it calls for.
    fn hear(self: &Arc<Self>, frame: &Value) {
        let outs = self.with(|speaker, report, now| Ok(speaker.hear(frame, report, now)));
        if let Err(error) = outs.and_then(|outs| self.deliver(outs)) {
            self.note(format!("{} could not be reached: {error:#}", self.harness));
        }
    }

    /// Sends what a speaker said to send, in order.
    fn deliver(self: &Arc<Self>, outs: Vec<Out>) -> Result<()> {
        for out in outs {
            match out {
                Out::Line(frame) => self.send(frame)?,
                Out::Call {
                    method,
                    path,
                    body,
                    tag,
                } => {
                    let server = self
                        .server
                        .get()
                        .with_context(|| format!("{} has not said where it listens", self.harness))?;
                    let answer = server.call(method, &path, body.as_ref());
                    match (tag, answer) {
                        (Some(tag), answer) => {
                            let (status, body) = answer.unwrap_or_else(|error| (0, json!(format!("{error:#}"))));
                            let frame = answer_frame(tag, status, body);
                            let more = self.with(|speaker, report, now| Ok(speaker.hear(&frame, report, now)))?;
                            self.deliver(more)?;
                        }
                        (None, Ok((status, _))) if (200..300).contains(&status) => {}
                        (None, Ok((status, body))) => bail!("{} refused it: {}", self.harness, refusal(status, &body)),
                        (None, Err(error)) => return Err(error),
                    }
                }
                Out::Quit(why) => {
                    *self.quit.lock().expect("a thread holding the reason to quit panicked") = Some(why);
                    self.input
                        .lock()
                        .expect("a thread holding the harness's input panicked")
                        .take();
                    self.escalate_end();
                }
            }
        }
        Ok(())
    }

    fn send(&self, frame: Value) -> Result<()> {
        let mut input = self
            .input
            .lock()
            .expect("a thread holding the harness's input panicked");
        let input = input
            .as_mut()
            .with_context(|| format!("{} is being closed", self.harness))?;
        writeln!(input, "{frame}")?;
        input.flush()?;
        Ok(())
    }

    /// opencode: reads where its server listens from the first line it prints, follows its
    /// events, hands it the task, and keeps reading what it prints until it ends.
    fn serve(
        self: &Arc<Self>,
        stdout_rx: &mpsc::Receiver<String>,
        child: &mut Child,
        password: &str,
        pid: u32,
        listening_timeout: Duration,
    ) -> Option<io::Result<ExitStatus>> {
        let mut first_line = None;
        let exit_status = pump_lines(
            stdout_rx,
            child,
            &self.reaped,
            Some(Instant::now() + listening_timeout),
            |line| {
                first_line = Some(line);
                ControlFlow::Break(())
            },
        );
        let address = first_line.and_then(|line| {
            let said: Value = serde_json::from_str(&line).ok()?;
            let url = said["url"].as_str()?;
            url.strip_prefix("http://")?
                .trim_end_matches('/')
                .parse::<SocketAddr>()
                .ok()
        });
        // Without its address or its events the keeper cannot follow it: it is closed.
        let lost = match address {
            Some(address) => {
                let _ = self.server.set(Server::new(address, password));
                let (heard, listening) = mpsc::channel();
                let keeper = Arc::clone(self);
                thread::spawn(move || keeper.listen(heard, pid));
                match listening.recv_timeout(listening_timeout) {
                    Ok(()) => {
                        self.open();
                        None
                    }
                    Err(_) => Some(format!("{} did not open the stream of what it does.", self.harness)),
                }
            }
            None => Some(format!("{} did not say where it listens.", self.harness)),
        };
        if let Some(why) = lost {
            let _ = self.deliver(vec![Out::Quit(why)]);
        }
        if exit_status.is_some() {
            return exit_status;
        }
        // Drain stdout while waiting for the child process to exit (without blocking on any
        // grandchild that holds stdout open).
        pump_lines(stdout_rx, child, &self.reaped, None, |_| ControlFlow::Continue(()))
    }

    /// Follows opencode's events for as long as it runs, opening the stream again when it drops.
    fn listen(self: &Arc<Self>, heard: mpsc::Sender<()>, pid: u32) {
        let mut heard = Some(heard);
        let Some(server) = self.server.get() else { return };
        loop {
            if let Ok(events) = server.events() {
                if let Some(heard) = heard.take() {
                    let _ = heard.send(());
                }
                for event in events {
                    self.hear(&event);
                }
            }
            let closed = self
                .input
                .lock()
                .expect("a thread holding the harness's input panicked")
                .is_none();
            if closed || !is_running(pid) {
                return;
            }
            thread::sleep(Duration::from_millis(500));
        }
    }

    /// Takes the window's orders for as long as the keeper lives, each on a thread of its own:
    /// one that waits on the harness must not hold up the next, an End least of all.
    fn take_orders(self: &Arc<Self>, listener: UnixListener) {
        let keeper = Arc::clone(self);
        thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                let keeper = Arc::clone(&keeper);
                thread::spawn(move || keeper.obey(stream));
            }
        });
    }

    /// Carries out the one order a connection brings, and answers it.
    fn obey(self: &Arc<Self>, mut stream: UnixStream) {
        let _ = stream.set_read_timeout(Some(ORDER_TIME));
        let mut line = String::new();
        let done = BufReader::new(&stream)
            .read_line(&mut line)
            .context("the order did not arrive")
            .and_then(|_| serde_json::from_str::<Order>(&line).context("the order was not understood"))
            .and_then(|order| self.carry_out(order));
        let answer = match done {
            Ok(()) => Answer { ok: true, error: None },
            Err(error) => Answer {
                ok: false,
                error: Some(format!("{error:#}")),
            },
        };
        if let Ok(json) = serde_json::to_string(&answer) {
            let _ = writeln!(stream, "{json}");
        }
    }

    fn carry_out(self: &Arc<Self>, order: Order) -> Result<()> {
        if order == Order::End {
            self.ending.store(true, Ordering::SeqCst);
            // Closing its input tells the harness to finish what it has to write and end.
            self.input
                .lock()
                .expect("a thread holding the harness's input panicked")
                .take();
            self.escalate_end();
            return Ok(());
        }
        let outs = self.with(|speaker, report, now| speaker.order(&order, report, now))?;
        self.deliver(outs)?;
        if let Order::Answer { id, .. } = order {
            self.report
                .lock()
                .expect("a thread holding the report panicked")
                .asks
                .retain(|ask| ask.id.as_ref() != Some(&id));
            self.save();
        }
        Ok(())
    }

    fn escalate_end(self: &Arc<Self>) {
        self.escalate_end_with(CLOSING, STOPPING);
    }

    fn escalate_end_with(self: &Arc<Self>, closing: Duration, stopping: Duration) {
        let Some(&pid) = self.pid.get() else { return };
        if self.escalating.swap(true, Ordering::SeqCst) {
            return;
        }
        let keeper = Arc::clone(self);
        thread::spawn(move || {
            let mut guard = keeper.reaped.0.lock().expect("a thread holding reap state panicked");
            for (wait, signal) in [(closing, libc::SIGTERM), (stopping, libc::SIGKILL)] {
                let (next_guard, _) = keeper
                    .reaped
                    .1
                    .wait_timeout_while(guard, wait, |reaped| !*reaped)
                    .expect("a thread holding reap state panicked");
                guard = next_guard;
                if *guard || !is_running(pid) {
                    return;
                }
                // SAFETY: kill takes two numbers and touches no memory. The harness is this
                // keeper's child in its own process group (`pid`) and `*guard == false` ensures
                // it has not been reaped yet, so its pgid is still its own.
                unsafe { libc::kill(-(pid as libc::pid_t), signal) };
            }
        });
    }
}

fn proc_state(stat: &str) -> Option<char> {
    let close = stat.rfind(')')?;
    stat[close + 1..].trim_start().chars().next()
}

fn is_running(pid: u32) -> bool {
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(stat) => !matches!(proc_state(&stat), None | Some('Z' | 'X')),
        Err(_) => false,
    }
}

fn check_child_exit(child: &mut Child, reaped: &(Mutex<bool>, Condvar)) -> Option<io::Result<ExitStatus>> {
    let mut guard = reaped.0.lock().expect("a thread holding reap state panicked");
    match child.try_wait() {
        Ok(Some(status)) => {
            *guard = true;
            reaped.1.notify_all();
            Some(Ok(status))
        }
        Ok(None) => None,
        Err(err) => {
            *guard = true;
            reaped.1.notify_all();
            Some(Err(err))
        }
    }
}

fn pump_lines(
    rx: &mpsc::Receiver<String>,
    child: &mut Child,
    reaped: &(Mutex<bool>, Condvar),
    deadline: Option<Instant>,
    mut on_line: impl FnMut(String) -> ControlFlow<()>,
) -> Option<io::Result<ExitStatus>> {
    loop {
        while let Ok(line) = rx.try_recv() {
            if on_line(line).is_break() {
                return None;
            }
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            return None;
        }
        let wait = deadline.map_or(POLL, |d| POLL.min(d.saturating_duration_since(Instant::now())));
        match rx.recv_timeout(wait) {
            Ok(line) => {
                if on_line(line).is_break() {
                    return None;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if let Some(status) = check_child_exit(child, reaped) {
                    // What it printed last may still be on its way: read to the output's end.
                    let until = Instant::now() + LAST_LINES;
                    while let Ok(line) = rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
                        if on_line(line).is_break() || Instant::now() >= until {
                            break;
                        }
                    }
                    return Some(status);
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn report() -> Report {
        Report {
            id: "ab12".to_owned(),
            keeper: 1,
            pid: Some(2),
            folder: "/home/u/work".to_owned(),
            task: "tidy the parser".to_owned(),
            harness: Harness::Omp,
            model: None,
            started_at: 100,
            session_file: None,
            phase: Phase::Starting,
            since: 100,
            asks: Vec::new(),
            said: None,
            ended: None,
        }
    }

    /// The one line each `Out::Line` in `outs` is, as the harness reads it.
    pub(crate) fn lines(outs: &[Out]) -> Vec<Value> {
        outs.iter()
            .map(|out| match out {
                Out::Line(line) => line.clone(),
                other => panic!("not a line: {other:?}"),
            })
            .collect()
    }

    /// The reply the window sends for `pairs`.
    pub(crate) fn reply(pairs: Value) -> Map<String, Value> {
        pairs.as_object().cloned().expect("an object")
    }

    /// A folder of the test's alone in the temporary folder, made anew under a name no one can
    /// guess, so that nothing planted there first is followed or used.
    pub(crate) fn private_folder(tag: &str) -> PathBuf {
        let folder = heron_core::test_tmp().join(format!("heron-{tag}-{}", heron_core::random_hex(12).unwrap()));
        DirBuilder::new().mode(0o700).create(&folder).unwrap();
        folder
    }

    /// Reports written before a harness and a model could be picked are still read.
    #[test]
    fn a_report_from_before_the_picker_means_omp_on_its_own_model() {
        let mut old = serde_json::to_value(report()).unwrap();
        let fields = old.as_object_mut().unwrap();
        fields.remove("harness");
        fields.remove("model");
        let read: Report = serde_json::from_value(old).unwrap();
        assert_eq!((read.harness, read.model), (Harness::Omp, None));
    }

    /// A keeper started by the build before this one, still running, writes its harness's
    /// process as `omp`.
    #[test]
    fn a_report_from_a_keeper_of_the_last_build_still_names_its_process() {
        let mut old = serde_json::to_value(report()).unwrap();
        let fields = old.as_object_mut().unwrap();
        fields.remove("pid");
        fields.insert("omp".to_owned(), json!(81));
        let read: Report = serde_json::from_value(old).unwrap();
        assert_eq!(read.pid, Some(81));
    }

    #[test]
    fn a_refusal_says_what_the_server_said() {
        assert_eq!(
            refusal(
                404,
                &json!({"_tag": "FormNotFoundError", "message": "Form not found: frm_x"})
            ),
            "Form not found: frm_x"
        );
        assert_eq!(refusal(500, &json!(null)), "it answered 500");
        assert_eq!(
            refusal(0, &json!("connection refused")),
            "it could not be reached: connection refused"
        );
    }

    /// An agent the window ends leaves nothing behind: its report, its socket, and its start
    /// snapshot, which the window can no longer drop once the report is gone.
    #[test]
    fn an_agent_ended_from_the_window_leaves_no_start_snapshot() {
        let dir = heron_core::test_tmp().join(format!("heron-worker-clear-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let alone = [("GIT_CONFIG_GLOBAL", "/dev/null"), ("GIT_CONFIG_SYSTEM", "/dev/null")];
        crate::git::run_env(&dir, &["init", "-q", "-b", "main"], &alone, None).unwrap();
        fs::write(dir.join("a.txt"), "a\n").unwrap();
        crate::changes::snapshot(&dir, "ab12").unwrap();
        let files = dir.join("state");
        fs::create_dir_all(&files).unwrap();
        let (report_file, socket_file) = (report_file(&files, "ab12"), socket_file(&files, "ab12"));
        fs::write(&report_file, "{}").unwrap();
        fs::write(&socket_file, "").unwrap();
        let keeper = Keeper {
            report: Mutex::new(Report {
                folder: dir.to_string_lossy().into_owned(),
                ..report()
            }),
            speaker: Mutex::new(Box::new(omp::Omp::default())),
            harness: Harness::Omp,
            input: Mutex::new(None),
            pid: OnceLock::new(),
            server: OnceLock::new(),
            ending: AtomicBool::new(true),
            escalating: AtomicBool::new(false),
            reaped: (Mutex::new(false), Condvar::new()),
            quit: Mutex::new(None),
            report_file: report_file.clone(),
            socket_file: socket_file.clone(),
        };
        keeper.clear_away();
        assert!(!report_file.exists() && !socket_file.exists());
        assert!(crate::changes::has_snapshot(&dir, "ab12").is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn proc_state_treats_zombie_dead_and_missing_as_not_running() {
        assert_eq!(proc_state("123 (sh) S 1 2"), Some('S'));
        assert_eq!(proc_state("123 (a ) b) Z 1 2"), Some('Z'));
        assert_eq!(proc_state("123 (x) X 1 2"), Some('X'));
        assert!(!is_running(u32::MAX));
    }

    #[test]
    fn pump_lines_exits_promptly_when_grandchild_holds_stdout_open() {
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "(sleep 30) & echo '{\"type\":\"ready\"}'; exit 0"])
            .stdout(Stdio::piped());
        // Put in its own process group so we can clean up the background sleep.
        unsafe {
            cmd.pre_exec(|| match libc::setpgid(0, 0) {
                -1 => Err(io::Error::last_os_error()),
                _ => Ok(()),
            });
        }
        let mut child = cmd.spawn().unwrap();
        let pid = child.id();
        let (tx, rx) = mpsc::channel();
        let stdout = child.stdout.take().unwrap();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let reaped = (Mutex::new(false), Condvar::new());
        let mut seen = Vec::new();
        let start = Instant::now();
        let status = pump_lines(&rx, &mut child, &reaped, None, |line| {
            seen.push(line);
            ControlFlow::Continue(())
        });
        unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "hung for {:?}",
            start.elapsed()
        );
        assert_eq!(seen, [r#"{"type":"ready"}"#]);
        assert!(matches!(status, Some(Ok(s)) if s.success()));
    }

    #[test]
    fn serve_times_out_listening_when_stdout_hangs_and_escalates_quit() {
        let dir = heron_core::test_tmp().join(format!("heron-worker-serve-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "exec sleep 30"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped());
        unsafe {
            cmd.pre_exec(|| match libc::setpgid(0, 0) {
                -1 => Err(io::Error::last_os_error()),
                _ => Ok(()),
            });
        }
        let mut child = cmd.spawn().unwrap();
        let pid = child.id();
        let (tx, rx) = mpsc::channel();
        let stdout = child.stdout.take().unwrap();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let keeper = Arc::new(Keeper {
            report: Mutex::new(report()),
            speaker: Mutex::new(Box::new(opencode::Opencode::new("/tmp", None, None))),
            harness: Harness::Opencode,
            input: Mutex::new(child.stdin.take()),
            pid: OnceLock::new(),
            server: OnceLock::new(),
            ending: AtomicBool::new(false),
            escalating: AtomicBool::new(false),
            reaped: (Mutex::new(false), Condvar::new()),
            quit: Mutex::new(None),
            report_file: report_file(&dir, "ab12"),
            socket_file: socket_file(&dir, "ab12"),
        });
        let _ = keeper.pid.set(pid);
        // `serve` itself: it gives up waiting for the line that says where opencode listens,
        // and closes it, instead of waiting for as long as it runs.
        let serving = {
            let keeper = Arc::clone(&keeper);
            thread::spawn(move || {
                let served = keeper.serve(&rx, &mut child, "pw", pid, Duration::from_millis(80));
                // Its output may end before it is seen to have ended: `keep` then waits for it.
                served.unwrap_or_else(|| child.wait())
            })
        };
        let mut why = None;
        for _ in 0..80 {
            why = keeper.quit.lock().unwrap().clone();
            if why.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert_eq!(why.as_deref(), Some("opencode did not say where it listens."));
        // Closing it started the steps that stop one that does not end: here with the real
        // waits of 10 s and 5 s. The same steps with short waits stop its process group.
        assert!(keeper.escalating.swap(false, Ordering::SeqCst));
        keeper.escalate_end_with(Duration::from_millis(40), Duration::from_millis(40));
        let (told, ended) = mpsc::channel();
        thread::spawn(move || told.send(serving.join()));
        let status = ended.recv_timeout(Duration::from_secs(5));
        if status.is_err() {
            unsafe { libc::kill(-(pid as libc::pid_t), libc::SIGKILL) };
        }
        let _ = fs::remove_dir_all(&dir);
        let status = status.expect("escalation should stop the process group").unwrap();
        assert!(matches!(status, Ok(status) if !status.success()), "{status:?}");
    }

    #[test]
    fn order_end_is_not_blocked_by_slow_in_flight_order() {
        let dir = heron_core::test_tmp().join(format!("heron-worker-end-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let sock_path = socket_file(&dir, "ab12");
        let listener = UnixListener::bind(&sock_path).unwrap();

        // Slow HTTP server that accepts and holds the connection for 1.5s.
        let http = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = http.local_addr().unwrap();
        let http_thread = thread::spawn(move || {
            if let Ok((stream, _)) = http.accept() {
                thread::sleep(Duration::from_millis(1500));
                drop(stream);
            }
        });

        let mut oc = opencode::Opencode::new("/tmp", None, None);
        let mut rep = report();
        oc.open("task", &mut rep, 0);
        oc.hear(
            &json!({"heron": "answer", "tag": "session", "status": 200, "body": {"data": {"id": "s1"}}}),
            &mut rep,
            1,
        );
        let keeper = Arc::new(Keeper {
            report: Mutex::new(rep),
            speaker: Mutex::new(Box::new(oc)),
            harness: Harness::Opencode,
            input: Mutex::new(None),
            pid: OnceLock::new(),
            server: OnceLock::new(),
            ending: AtomicBool::new(false),
            escalating: AtomicBool::new(false),
            reaped: (Mutex::new(false), Condvar::new()),
            quit: Mutex::new(None),
            report_file: report_file(&dir, "ab12"),
            socket_file: sock_path.clone(),
        });
        let _ = keeper.server.set(Server::new(addr, "pw"));

        keeper.take_orders(listener);

        // Send a slow `Order::Stop` (makes HTTP POST) on one client connection.
        let sock_stop = sock_path.clone();
        let stop_client = thread::spawn(move || {
            let mut s = UnixStream::connect(&sock_stop).unwrap();
            writeln!(s, "{}", json!({"do": "stop"})).unwrap();
            let mut resp = String::new();
            let _ = BufReader::new(&s).read_line(&mut resp);
        });
        thread::sleep(Duration::from_millis(40));

        // Send `Order::End` on a second connection; it must complete immediately.
        let start = Instant::now();
        let mut s = UnixStream::connect(&sock_path).unwrap();
        writeln!(s, "{}", json!({"do": "end"})).unwrap();
        let mut resp = String::new();
        BufReader::new(&s).read_line(&mut resp).unwrap();
        let answer: Answer = serde_json::from_str(&resp).unwrap();
        assert!(answer.ok);
        assert!(keeper.ending.load(Ordering::SeqCst));
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "Order::End took {:?}",
            start.elapsed()
        );

        let _ = stop_client.join();
        let _ = http_thread.join();
        let _ = fs::remove_dir_all(&dir);
    }
}
