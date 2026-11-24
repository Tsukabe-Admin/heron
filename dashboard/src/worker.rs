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

use std::{
    fs::{self, DirBuilder},
    io::{self, BufRead, BufReader, Read, Write},
    net::SocketAddr,
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt},
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{ChildStdin, Stdio},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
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
        server: OnceLock::new(),
        ending: AtomicBool::new(false),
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
    // SAFETY: the closure runs in the new process before the harness starts, and makes one
    // system call that touches no memory of this program. The harness ends with its keeper;
    // the keeper is this thread, which lives until the harness has ended.
    unsafe {
        command.pre_exec(|| match libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) {
            -1 => Err(io::Error::last_os_error()),
            _ => Ok(()),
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
    {
        let keeper = Arc::clone(&keeper);
        thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                keeper.obey(stream, pid);
            }
        });
    }

    let lines = child
        .stdout
        .take()
        .map(BufReader::new)
        .into_iter()
        .flat_map(BufRead::lines)
        .map_while(Result::ok);
    match launch.password {
        Some(password) => keeper.serve(lines, &password, pid),
        None => {
            keeper.open();
            for line in lines {
                if let Ok(frame) = serde_json::from_str::<Value>(&line) {
                    keeper.hear(&frame);
                }
            }
        }
    }
    let status = child.wait();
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
    /// opencode's server, once it has said where it listens.
    server: OnceLock<Server>,
    /// The window asked for the end: no report is left behind.
    ending: AtomicBool,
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
    fn open(&self) {
        let outs = self.with(|speaker, report, now| {
            let task = report.task.clone();
            Ok(speaker.open(&task, report, now))
        });
        if let Err(error) = outs.and_then(|outs| self.deliver(outs)) {
            self.note(format!("The task could not be handed to {}: {error:#}", self.harness));
        }
    }

    /// Takes in one frame from the harness, and sends what it calls for.
    fn hear(&self, frame: &Value) {
        let outs = self.with(|speaker, report, now| Ok(speaker.hear(frame, report, now)));
        if let Err(error) = outs.and_then(|outs| self.deliver(outs)) {
            self.note(format!("{} could not be reached: {error:#}", self.harness));
        }
    }

    /// Sends what a speaker said to send, in order.
    fn deliver(&self, outs: Vec<Out>) -> Result<()> {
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
    fn serve(self: &Arc<Self>, mut lines: impl Iterator<Item = String>, password: &str, pid: u32) {
        let address = lines.next().and_then(|line| {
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
                match listening.recv_timeout(LISTENING) {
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
        // What it prints is read to its end, which is when it has ended: unread, it would wait.
        for _ in lines {}
    }

    /// Follows opencode's events for as long as it runs, opening the stream again when it drops.
    fn listen(&self, heard: mpsc::Sender<()>, pid: u32) {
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
            if closed || !Path::new(&format!("/proc/{pid}")).exists() {
                return;
            }
            thread::sleep(Duration::from_millis(500));
        }
    }

    /// Carries out the one order a connection brings, and answers it.
    fn obey(&self, mut stream: UnixStream, pid: u32) {
        let _ = stream.set_read_timeout(Some(ORDER_TIME));
        let mut line = String::new();
        let done = BufReader::new(&stream)
            .read_line(&mut line)
            .context("the order did not arrive")
            .and_then(|_| serde_json::from_str::<Order>(&line).context("the order was not understood"))
            .and_then(|order| self.carry_out(order, pid));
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

    fn carry_out(&self, order: Order, pid: u32) -> Result<()> {
        if order == Order::End {
            self.ending.store(true, Ordering::SeqCst);
            // Closing its input tells the harness to finish what it has to write and end.
            self.input
                .lock()
                .expect("a thread holding the harness's input panicked")
                .take();
            thread::spawn(move || {
                let gone = || !Path::new(&format!("/proc/{pid}")).exists();
                for (wait, signal) in [(CLOSING, libc::SIGTERM), (STOPPING, libc::SIGKILL)] {
                    thread::sleep(wait);
                    if gone() {
                        return;
                    }
                    // SAFETY: kill takes two numbers and touches no memory. The harness is this
                    // keeper's child and has not been waited for, so its number is still its own.
                    unsafe { libc::kill(pid as libc::pid_t, signal) };
                }
            });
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
        let dir = std::env::temp_dir().join(format!("heron-worker-clear-{}", std::process::id()));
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
            server: OnceLock::new(),
            ending: AtomicBool::new(true),
            quit: Mutex::new(None),
            report_file: report_file.clone(),
            socket_file: socket_file.clone(),
        };
        keeper.clear_away();
        assert!(!report_file.exists() && !socket_file.exists());
        assert!(crate::changes::has_snapshot(&dir, "ab12").is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
