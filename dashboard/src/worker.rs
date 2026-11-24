//! An agent Heron starts: OMP with no terminal (`omp --mode rpc-ui`), kept by a small program
//! of its own, `heron --worker`, so that it goes on working when the window is closed.
//!
//! The keeper talks to OMP over OMP's standard input and output, one JSON object per line
//! (`omp://rpc.md` describes them). Whenever something the window shows changes, it writes
//! a report to `~/.local/state/heron/workers/<id>.json`; the window reads those files like
//! any other source. The window gives orders through `<id>.sock`: one order per connection,
//! answered with one line.

use std::{
    fs::{self, DirBuilder},
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, PermissionsExt},
        net::{UnixListener, UnixStream},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{ChildStdin, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{
    harness::Harness,
    model::{Ask, Prompt},
};

/// How long OMP has to finish once its input is closed, and then once it is asked to stop.
const CLOSING: Duration = Duration::from_secs(10);
const STOPPING: Duration = Duration::from_secs(5);
/// How long an order may take to arrive whole.
pub const ORDER_TIME: Duration = Duration::from_secs(5);
/// How much of what OMP prints on its error output is kept, to say why it ended.
const LAST_WORDS: usize = 2000;

/// What the keeper writes down for the window.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Report {
    pub id: String,
    /// The keeper's own process.
    pub keeper: u32,
    /// OMP's process, once it runs.
    pub omp: Option<u32>,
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
    /// OMP is starting and has not begun the task yet.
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
    /// Answer one of its questions. `reply` holds what OMP takes besides the question's id:
    /// `data`, `value`, `confirmed`, or `cancelled`.
    Answer { id: String, reply: Map<String, Value> },
    /// Close OMP; the keeper goes with it.
    End,
}

/// What a keeper answers an order with.
#[derive(Serialize, Deserialize, Debug)]
pub struct Answer {
    pub ok: bool,
    pub error: Option<String>,
}

impl Report {
    /// Takes in one frame OMP printed and says whether the report changed.
    pub fn absorb(&mut self, frame: &Value, now: u64) -> bool {
        let before = self.clone();
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        match frame["type"].as_str().unwrap_or_default() {
            "agent_start" => self.enter(Phase::Working, now),
            "session_settled" => self.enter(Phase::Waiting, now),
            "prompt_result" => {
                if frame["status"] == "error" {
                    self.said = Some(format!("It stopped on an error: {}", text(&frame["error"]["message"])));
                }
                if frame["sessionSettled"] == true {
                    self.enter(Phase::Waiting, now);
                }
            }
            "message_end" if frame["message"]["role"] == "assistant" => {
                let blocks = frame["message"]["content"].as_array().into_iter().flatten();
                let words: Vec<&str> = blocks
                    .filter(|block| block["type"] == "text")
                    .filter_map(|block| block["text"].as_str())
                    .map(str::trim)
                    .filter(|words| !words.is_empty())
                    .collect();
                if !words.is_empty() {
                    self.said = Some(words.join("\n\n"));
                }
            }
            "response" => {
                if frame["id"] == "state" {
                    self.session_file = frame["data"]["sessionFile"].as_str().map(str::to_owned);
                }
                if frame["success"] == false && frame["id"] != "state" {
                    self.said = Some(format!("OMP refused it: {}", text(&frame["error"])));
                }
            }
            "extension_ui_request" => {
                let id = text(&frame["id"]);
                let options = frame["options"].as_array().into_iter().flatten();
                let prompt = match frame["method"].as_str().unwrap_or_default() {
                    "form" => Prompt::Form {
                        html: text(&frame["html"]),
                    },
                    "select" => Prompt::Pick {
                        title: text(&frame["title"]),
                        options: options.map(text).collect(),
                    },
                    "confirm" => Prompt::Confirm {
                        title: text(&frame["title"]),
                        message: text(&frame["message"]),
                    },
                    "input" | "editor" => Prompt::Write {
                        title: text(&frame["title"]),
                        placeholder: frame["placeholder"].as_str().map(str::to_owned),
                        prefill: frame["prefill"].as_str().map(str::to_owned),
                        lines: frame["method"] == "editor",
                    },
                    "cancel" => {
                        self.asks.retain(|ask| ask.id.as_deref() != frame["targetId"].as_str());
                        return *self != before;
                    }
                    // Status lines, widgets and notes are for a terminal; nothing is asked.
                    _ => return false,
                };
                self.asks.push(Ask {
                    id: Some(id),
                    at: now,
                    prompt,
                });
            }
            _ => {}
        }
        *self != before
    }

    fn enter(&mut self, phase: Phase, now: u64) {
        if self.phase != phase {
            self.phase = phase;
            self.since = now;
        }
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
    let now = now();
    let keeper = Arc::new(Keeper {
        report: Mutex::new(Report {
            id: id.to_owned(),
            keeper: std::process::id(),
            omp: None,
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
        input: Mutex::new(None),
        ending: AtomicBool::new(false),
        report_file: report_file(&dir, id),
        socket_file: socket_file(&dir, id),
    });
    keeper.save();

    let _ = fs::remove_file(&keeper.socket_file);
    let listener = UnixListener::bind(&keeper.socket_file)
        .with_context(|| format!("could not listen on {}", keeper.socket_file.display()))?;
    fs::set_permissions(&keeper.socket_file, fs::Permissions::from_mode(0o600))?;

    let copy_note = crate::copy::record(id).map(|copy| crate::copy::agent_note(&copy));
    let mut command = harness.command(folder, model, copy_note.as_deref());
    command
        .current_dir(folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: the closure runs in the new process before OMP starts, and makes one system
    // call that touches no memory of this program. OMP ends with its keeper; the keeper is
    // this thread, which lives until OMP has ended.
    unsafe {
        command.pre_exec(|| match libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) {
            -1 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
    let mut omp = match command.spawn() {
        Ok(omp) => omp,
        Err(error) => {
            keeper.finish(format!("OMP could not be started: {error}"));
            return Ok(());
        }
    };
    keeper.report.lock().expect("a thread holding the report panicked").omp = Some(omp.id());
    keeper.save();
    *keeper.input.lock().expect("a thread holding OMP's input panicked") = omp.stdin.take();

    let last_words = Arc::new(Mutex::new(String::new()));
    if let Some(errors) = omp.stderr.take() {
        let last_words = Arc::clone(&last_words);
        thread::spawn(move || {
            for line in BufReader::new(errors).lines().map_while(Result::ok) {
                let mut kept = last_words.lock().expect("a thread holding OMP's last words panicked");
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
        let omp_pid = omp.id();
        thread::spawn(move || {
            for stream in listener.incoming().map_while(Result::ok) {
                keeper.obey(stream, omp_pid);
            }
        });
    }

    let lines = omp
        .stdout
        .take()
        .map(BufReader::new)
        .into_iter()
        .flat_map(BufRead::lines);
    for line in lines.map_while(Result::ok) {
        let Ok(frame) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if frame["type"] == "ready" {
            // Only what the report needs: without this every word streamed is printed.
            let events = ["agent_start", "agent_end", "message_end"];
            let task = keeper
                .report
                .lock()
                .expect("a thread holding the report panicked")
                .task
                .clone();
            let begun = keeper
                .send(json!({"id": "filter", "type": "set_event_filter", "events": events}))
                .and_then(|()| keeper.send(json!({"id": "state", "type": "get_state"})))
                .and_then(|()| keeper.send(json!({"id": "task", "type": "prompt", "message": task})));
            if let Err(error) = begun {
                keeper.note(format!("The task could not be handed to OMP: {error:#}"));
            }
            continue;
        }
        let changed = keeper
            .report
            .lock()
            .expect("a thread holding the report panicked")
            .absorb(&frame, self::now());
        if changed {
            keeper.save();
        }
    }
    let status = omp.wait();
    if keeper.ending.load(Ordering::SeqCst) {
        keeper.clear_away();
        return Ok(());
    }
    let words = last_words
        .lock()
        .expect("a thread holding OMP's last words panicked")
        .clone();
    let how = match status {
        Ok(status) => format!("OMP ended by itself ({status})"),
        Err(error) => format!("OMP ended by itself; its end could not be read: {error}"),
    };
    keeper.finish(match words.trim() {
        "" => format!("{how}."),
        words => format!("{how}: {words}"),
    });
    Ok(())
}

struct Keeper {
    report: Mutex<Report>,
    /// OMP's standard input; `None` once it is closed, which tells OMP to finish.
    input: Mutex<Option<ChildStdin>>,
    /// The window asked for the end: no report is left behind.
    ending: AtomicBool,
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

    /// OMP has ended by itself: the report stays, saying why, until the window clears it.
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

    fn send(&self, frame: Value) -> Result<()> {
        let mut input = self.input.lock().expect("a thread holding OMP's input panicked");
        let input = input.as_mut().context("OMP is being closed")?;
        writeln!(input, "{frame}")?;
        input.flush()?;
        Ok(())
    }

    /// Carries out the one order a connection brings, and answers it.
    fn obey(&self, mut stream: UnixStream, omp: u32) {
        let _ = stream.set_read_timeout(Some(ORDER_TIME));
        let mut line = String::new();
        let done = BufReader::new(&stream)
            .read_line(&mut line)
            .context("the order did not arrive")
            .and_then(|_| serde_json::from_str::<Order>(&line).context("the order was not understood"))
            .and_then(|order| self.carry_out(order, omp));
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

    fn carry_out(&self, order: Order, omp: u32) -> Result<()> {
        match order {
            Order::Say { text } => self.send(json!({
                "id": "say",
                "type": "prompt",
                "message": text,
                // Taken in at the agent's next step when it works; ignored when it waits.
                "streamingBehavior": "steer",
            })),
            Order::Stop => self.send(json!({"id": "stop", "type": "abort"})),
            Order::Answer { id, mut reply } => {
                reply.insert("type".to_owned(), "extension_ui_response".into());
                reply.insert("id".to_owned(), id.clone().into());
                self.send(Value::Object(reply))?;
                self.report
                    .lock()
                    .expect("a thread holding the report panicked")
                    .asks
                    .retain(|ask| ask.id.as_ref() != Some(&id));
                self.save();
                Ok(())
            }
            Order::End => {
                self.ending.store(true, Ordering::SeqCst);
                // Closing its input tells OMP to finish what it has to write and end.
                self.input.lock().expect("a thread holding OMP's input panicked").take();
                thread::spawn(move || {
                    let gone = || !Path::new(&format!("/proc/{omp}")).exists();
                    for (wait, signal) in [(CLOSING, libc::SIGTERM), (STOPPING, libc::SIGKILL)] {
                        thread::sleep(wait);
                        if gone() {
                            return;
                        }
                        // SAFETY: kill takes two numbers and touches no memory. OMP is this
                        // keeper's child and has not been waited for, so its number is still its own.
                        unsafe { libc::kill(omp as libc::pid_t, signal) };
                    }
                });
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> Report {
        Report {
            id: "ab12".to_owned(),
            keeper: 1,
            omp: Some(2),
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

    /// The frames of a real run (`omp --mode rpc-ui`, 2026-11-22), shortened.
    #[test]
    fn a_turn_with_a_question_is_followed_from_start_to_end() {
        let mut report = report();
        let frames = [
            json!({"id": "state", "type": "response", "command": "get_state", "success": true,
                "data": {"sessionFile": "/s/x.jsonl"}}),
            json!({"type": "agent_start"}),
            json!({"type": "extension_ui_request", "id": "w1", "method": "setWidget", "widgetKey": "autoresearch"}),
            json!({"type": "extension_ui_request", "id": "f1", "method": "form",
                "html": "<form><legend>Red or blue?</legend></form>"}),
        ];
        for (at, frame) in frames.iter().enumerate() {
            report.absorb(frame, 200 + at as u64);
        }
        assert_eq!(report.session_file.as_deref(), Some("/s/x.jsonl"));
        assert_eq!((report.phase, report.since), (Phase::Working, 201));
        assert_eq!(report.asks.len(), 1);
        assert_eq!(report.asks[0].id.as_deref(), Some("f1"));

        // The answer is taken away by the keeper itself; a question OMP drops is cancelled.
        report.absorb(
            &json!({"type": "extension_ui_request", "id": "c1", "method": "cancel", "targetId": "f1"}),
            210,
        );
        assert!(report.asks.is_empty());
        let said = json!({"type": "message_end", "message": {"role": "assistant",
            "content": [{"type": "thinking", "thinking": "hm"}, {"type": "text", "text": " Blue \n"}]}});
        assert!(report.absorb(&said, 211));
        assert!(!report.absorb(&json!({"type": "agent_end", "isTerminal": true}), 212));
        report.absorb(
            &json!({"type": "prompt_result", "id": "task", "agentInvoked": true, "status": "completed",
                "sessionSettled": true}),
            213,
        );
        assert_eq!((report.phase, report.since), (Phase::Waiting, 213));
        assert_eq!(report.said.as_deref(), Some("Blue"));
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

    #[test]
    fn a_turn_that_fails_says_why() {
        let mut report = report();
        report.absorb(
            &json!({"type": "prompt_result", "id": "say", "agentInvoked": true, "status": "error",
                "error": {"message": "overloaded", "retryable": true}, "sessionSettled": true}),
            300,
        );
        assert_eq!(report.said.as_deref(), Some("It stopped on an error: overloaded"));
        assert_eq!(report.phase, Phase::Waiting);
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
            input: Mutex::new(None),
            ending: AtomicBool::new(true),
            report_file: report_file.clone(),
            socket_file: socket_file.clone(),
        };
        keeper.clear_away();
        assert!(!report_file.exists() && !socket_file.exists());
        assert!(crate::changes::has_snapshot(&dir, "ab12").is_none());
        let _ = fs::remove_dir_all(&dir);
    }
}
