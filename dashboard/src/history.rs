//! What the action log says happened, put back together: each tool call joined with its result.

use std::time::{Duration, SystemTime};

use heron_core::audit::{Entry, Event};
use serde_json::Value;

/// How many past events are kept in memory.
const KEPT: usize = 2000;
/// A command may run for an hour. A call still unanswered well after that never will be:
/// its server was stopped before it could write the result.
const NEVER_ANSWERED: Duration = Duration::from_secs(3600 + 300);

pub struct Action {
    call_id: String,
    pub at: SystemTime,
    tool: String,
    /// The sandbox it was about. Unknown for a new sandbox until the result names it.
    pub env_id: Option<String>,
    /// What was asked, in a few words: `$ make -j8`.
    pub what: String,
    /// The whole command, when it is longer than the one line `what` shows.
    pub whole: Option<String>,
    result: Option<Outcome>,
}

struct Outcome {
    ok: bool,
    summary: String,
}

/// How a call ended, or that it has not yet.
pub enum Verdict<'a> {
    Running(Duration),
    ExitCode(&'a str),
    TimedOut,
    Done,
    Failed(&'a str),
    /// No result came and none will.
    Lost,
}

impl Action {
    pub fn verdict(&self, now: SystemTime) -> Verdict<'_> {
        let Some(outcome) = &self.result else {
            let age = now.duration_since(self.at).unwrap_or_default();
            return if age > NEVER_ANSWERED {
                Verdict::Lost
            } else {
                Verdict::Running(age)
            };
        };
        if !outcome.ok {
            return Verdict::Failed(&outcome.summary);
        }
        if self.tool != "exec" {
            return Verdict::Done;
        }
        match outcome.summary.strip_prefix("exit code: ") {
            Some(code) => Verdict::ExitCode(code),
            None if outcome.summary.starts_with("timed out") => Verdict::TimedOut,
            None => Verdict::Done,
        }
    }

    pub fn is_running(&self, now: SystemTime) -> bool {
        matches!(self.verdict(now), Verdict::Running(_))
    }

    /// Looking things up is not something that happened to a sandbox.
    fn is_listing(&self) -> bool {
        self.tool.starts_with("list_")
    }
}

pub enum Item {
    Action(Action),
    /// The timer deleted a sandbox whose time limit had passed.
    Reaped {
        at: SystemTime,
        env_id: String,
    },
}

impl Item {
    pub fn env_id(&self) -> Option<&str> {
        match self {
            Item::Action(action) => action.env_id.as_deref(),
            Item::Reaped { env_id, .. } => Some(env_id),
        }
    }
}

#[derive(Default)]
pub struct History {
    /// Oldest first.
    items: Vec<Item>,
}

impl History {
    pub fn absorb(&mut self, entries: Vec<Entry>) {
        for Entry { time, event } in entries {
            match event {
                Event::Call {
                    call_id,
                    tool,
                    arguments,
                    ..
                } => {
                    let env_id = arguments.get("env_id").and_then(Value::as_str).map(str::to_owned);
                    let (what, whole) = (describe(&tool, &arguments), whole_command(&tool, &arguments));
                    self.items.push(Item::Action(Action {
                        call_id,
                        at: time,
                        tool,
                        env_id,
                        what,
                        whole,
                        result: None,
                    }));
                }
                Event::Result {
                    call_id,
                    env_id,
                    ok,
                    summary,
                    ..
                } => {
                    let asked = self.items.iter_mut().rev().find_map(|item| match item {
                        Item::Action(action) if action.call_id == call_id => Some(action),
                        _ => None,
                    });
                    // A result whose call is older than what was read from the log is left out.
                    if let Some(action) = asked {
                        action.env_id = action.env_id.take().or(env_id);
                        action.result = Some(Outcome { ok, summary });
                    }
                }
                Event::Reaped { env_id, .. } => self.items.push(Item::Reaped { at: time, env_id }),
            }
        }
        let extra = self.items.len().saturating_sub(KEPT);
        self.items.drain(..extra);
    }

    /// What happened, newest first, without the look-ups.
    pub fn newest_first(&self) -> impl Iterator<Item = &Item> {
        self.items
            .iter()
            .rev()
            .filter(|item| !matches!(item, Item::Action(action) if action.is_listing()))
    }

    /// What was done in one sandbox, newest first.
    pub fn of<'a>(&'a self, env_id: &'a str) -> impl Iterator<Item = &'a Item> {
        self.newest_first().filter(move |item| item.env_id() == Some(env_id))
    }

    /// The call an AI is waiting on in this sandbox right now, if any.
    pub fn running_in<'a>(&'a self, env_id: &'a str, now: SystemTime) -> Option<&'a Action> {
        self.of(env_id).find_map(|item| match item {
            Item::Action(action) if action.is_running(now) => Some(action),
            _ => None,
        })
    }

    pub fn anything_running(&self, now: SystemTime) -> bool {
        self.newest_first()
            .any(|item| matches!(item, Item::Action(action) if action.is_running(now)))
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

fn whole_command(tool: &str, arguments: &Value) -> Option<String> {
    let command = arguments.get("command").and_then(Value::as_str)?.trim();
    (tool == "exec" && command.contains('\n')).then(|| format!("$ {command}"))
}

fn describe(tool: &str, arguments: &Value) -> String {
    let word = |key: &str| arguments.get(key).and_then(Value::as_str).unwrap_or("?");
    match tool {
        "exec" => {
            let command = word("command").trim();
            let mut lines = command.lines();
            let first = lines.next().unwrap_or_default();
            format!("$ {first}{}", if lines.next().is_some() { " …" } else { "" })
        }
        "spawn_env" => {
            let internet = if word("network") == "internet" {
                " with internet"
            } else {
                ""
            };
            format!("new sandbox from {}{internet}", word("template"))
        }
        "destroy" => "delete the sandbox".to_owned(),
        "write_file" => format!("write {}", word("path")),
        "read_file" => format!("read {}", word("path")),
        "snapshot" => format!("save snapshot {}", word("name")),
        "restore" => format!("go back to snapshot {}", word("name")),
        // Done by a person from Heron's window, not by an agent.
        "edit" => format!("from the window: set {}", word("what")),
        "delete" => format!("from the window: {}", word("what")),
        other => other.replace('_', " "),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn entry(seconds: u64, event: Value) -> Entry {
        let time = humantime_at(seconds);
        let mut line = event;
        line["time"] = json!(time);
        serde_json::from_value(line).unwrap()
    }

    fn humantime_at(seconds: u64) -> String {
        format!("2026-11-20T21:00:{seconds:02}.000Z")
    }

    fn at(seconds: u64) -> SystemTime {
        entry(seconds, json!({"event": "reaped", "env_id": "x", "overdue_secs": 0})).time
    }

    #[test]
    fn a_new_sandbox_gets_its_name_from_the_result_and_calls_pair_up() {
        let mut history = History::default();
        history.absorb(vec![
            entry(1, json!({"event": "call", "call_id": "a", "session": "s", "client": "omp 1", "tool": "spawn_env", "arguments": {"template": "debian-13", "network": "internet"}})),
            entry(2, json!({"event": "result", "call_id": "a", "tool": "spawn_env", "env_id": "debian-13-abc123", "ok": true, "ms": 900, "summary": "env_id: debian-13-abc123"})),
            entry(3, json!({"event": "call", "call_id": "b", "session": "s", "client": "omp 1", "tool": "list_envs", "arguments": {}})),
            entry(4, json!({"event": "call", "call_id": "c", "session": "s", "client": "omp 1", "tool": "exec", "arguments": {"env_id": "debian-13-abc123", "command": "make -j8\nmake test"}})),
        ]);

        let seen: Vec<&str> = history
            .of("debian-13-abc123")
            .map(|item| match item {
                Item::Action(action) => action.what.as_str(),
                Item::Reaped { .. } => "reaped",
            })
            .collect();
        assert_eq!(seen, ["$ make -j8 …", "new sandbox from debian-13 with internet"]);
        assert_eq!(history.newest_first().count(), 2, "the look-up is left out");

        let running = history
            .running_in("debian-13-abc123", at(30))
            .expect("the command has no result yet");
        assert!(matches!(running.verdict(at(30)), Verdict::Running(age) if age == Duration::from_secs(26)));

        history.absorb(vec![entry(40, json!({"event": "result", "call_id": "c", "tool": "exec", "env_id": "debian-13-abc123", "ok": true, "ms": 36000, "summary": "exit code: 2"}))]);
        assert!(history.running_in("debian-13-abc123", at(41)).is_none());
        let Some(Item::Action(finished)) = history.of("debian-13-abc123").next() else {
            panic!("the command is still the newest item")
        };
        assert!(matches!(finished.verdict(at(41)), Verdict::ExitCode("2")));
    }

    #[test]
    fn a_call_nobody_answered_is_not_shown_as_running_for_ever() {
        let mut history = History::default();
        history.absorb(vec![entry(1, json!({"event": "call", "call_id": "a", "session": "s", "client": null, "tool": "exec", "arguments": {"env_id": "e", "command": "sleep 30"}}))]);
        let Some(Item::Action(action)) = history.newest_first().next() else {
            panic!()
        };
        assert!(matches!(
            action.verdict(action.at + Duration::from_secs(60)),
            Verdict::Running(_)
        ));
        assert!(matches!(
            action.verdict(action.at + Duration::from_secs(2 * 3600)),
            Verdict::Lost
        ));
        assert!(!history.anything_running(action.at + Duration::from_secs(2 * 3600)));
    }
}
