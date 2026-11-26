//! OMP's side of a keeper: `omp --mode rpc-ui`, one JSON object per line each way
//! (`omp://rpc.md` describes them). OMP says first that it is ready; then it is told which
//! events to send, asked where its session is written, and handed the task.

use anyhow::Result;
use serde_json::{Value, json};

use super::{Order, Out, Phase, Report, Speaker};
use crate::model::{Ask, Prompt};

#[derive(Default)]
pub struct Omp {
    task: String,
}

impl Speaker for Omp {
    fn open(&mut self, task: &str, _: &mut Report, _: u64) -> Vec<Out> {
        self.task = task.to_owned();
        Vec::new()
    }

    fn hear(&mut self, frame: &Value, report: &mut Report, now: u64) -> Vec<Out> {
        if frame["type"] == "ready" {
            // Only what the report needs: without this every word streamed is printed.
            let events = ["agent_start", "agent_end", "message_end"];
            return vec![
                Out::Line(json!({"id": "filter", "type": "set_event_filter", "events": events})),
                Out::Line(json!({"id": "state", "type": "get_state"})),
                Out::Line(json!({"id": "task", "type": "prompt", "message": self.task})),
            ];
        }
        report.absorb(frame, now);
        Vec::new()
    }

    fn order(&mut self, order: &Order, _: &mut Report, _: u64) -> Result<Vec<Out>> {
        Ok(match order {
            Order::Say { text } => vec![Out::Line(json!({
                "id": "say",
                "type": "prompt",
                "message": text,
                // Taken in at the agent's next step when it works; ignored when it waits.
                "streamingBehavior": "steer",
            }))],
            Order::Stop => vec![Out::Line(json!({"id": "stop", "type": "abort"}))],
            Order::Answer { id, reply } => {
                let mut reply = reply.clone();
                reply.insert("type".to_owned(), "extension_ui_response".into());
                reply.insert("id".to_owned(), id.clone().into());
                vec![Out::Line(Value::Object(reply))]
            }
            Order::End => Vec::new(),
        })
    }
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
                    if frame["id"] == "task" && self.phase == Phase::Starting {
                        self.enter(Phase::Waiting, now);
                    }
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::tests::{lines, reply, report};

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

    /// OMP is handed the task only once it says it is ready, after being told what to send.
    #[test]
    fn the_task_goes_out_once_omp_is_ready() {
        let (mut omp, mut report) = (Omp::default(), report());
        assert!(omp.open("tidy the parser", &mut report, 100).is_empty());
        let sent = lines(&omp.hear(&json!({"type": "ready"}), &mut report, 101));
        let kinds: Vec<&str> = sent.iter().filter_map(|line| line["type"].as_str()).collect();
        assert_eq!(kinds, ["set_event_filter", "get_state", "prompt"]);
        assert_eq!(sent[2]["message"], "tidy the parser");
    }

    #[test]
    fn orders_go_out_in_omp_s_words() {
        let (mut omp, mut report) = (Omp::default(), report());
        let mut said = |order: Order| lines(&omp.order(&order, &mut report, 0).unwrap());
        assert_eq!(
            said(Order::Say {
                text: "hurry".to_owned()
            }),
            [json!({"id": "say", "type": "prompt", "message": "hurry", "streamingBehavior": "steer"})]
        );
        assert_eq!(said(Order::Stop), [json!({"id": "stop", "type": "abort"})]);
        assert_eq!(
            said(Order::Answer {
                id: "f1".to_owned(),
                reply: reply(json!({"data": {"colour": "blue"}})),
            }),
            [json!({"type": "extension_ui_response", "id": "f1", "data": {"colour": "blue"}})]
        );
    }

    #[test]
    fn task_refusal_while_starting_enters_waiting() {
        let mut report = report();
        assert_eq!(report.phase, Phase::Starting);
        assert!(report.absorb(
            &json!({"type": "response", "id": "task", "command": "prompt", "success": false, "error": "no provider"}),
            105
        ));
        assert_eq!((report.phase, report.since), (Phase::Waiting, 105));
        assert_eq!(report.said.as_deref(), Some("OMP refused it: no provider"));
    }
}
