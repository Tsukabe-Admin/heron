//! Heron's own questions: what its sandbox server asks before a tool call the user's rules say
//! to ask about, and what its site filter asks when a sandbox tries a site it was not given.
//! Read from `~/.local/state/heron/asks/` and hung on the things they are about.

use std::time::SystemTime;

use heron_core::{
    asks::{self, Kind, Question},
    incus,
};

use crate::model::{Ask, Choice, Detail, Isolation, Item, Kind as ItemKind, Prompt, Source, Uses};

/// The open questions, oldest first: those whose asker still lives.
pub fn questions() -> Vec<Question> {
    asks::dir().map(|dir| asks::open_questions(&dir)).unwrap_or_default()
}

/// When the questions' folder last changed: one `stat`.
pub fn changed_at() -> Option<SystemTime> {
    asks::changed_at(&asks::dir().ok()?)
}

/// Gives the question `id`, asked over `socket`, the answer `choice`, with `note`.
pub fn answer(socket: &str, id: &str, choice: &str, note: Option<&str>) -> anyhow::Result<()> {
    asks::answer(&asks::dir()?, socket, id, choice, note)
}

/// `question` as the window shows it.
pub fn ask_of(question: &Question) -> Ask {
    Ask {
        id: Some(question.id.clone()),
        at: question.asked_at,
        prompt: Prompt::Rule {
            socket: question.asker.socket.clone(),
            title: question.title.clone(),
            detail: question.detail.clone(),
            choices: question
                .choices
                .iter()
                .map(|choice| Choice {
                    key: choice.key.clone(),
                    label: choice.label.clone(),
                })
                .collect(),
            note: question.note,
            gives_up_at: question.gives_up_at,
            tries: question.about.tries,
            last_tried_at: question.about.last_tried_at,
        },
    }
}

/// Hangs each of `questions` on what it is about. A site's goes on its sandbox. A tool call's
/// goes on the agent that made the call, found by its Tern pane or by the programs above its
/// server, as a sandbox's maker is found; else on an item of its own, named after the agent's
/// program.
pub fn attach(items: &mut Vec<Item>, questions: &[Question]) {
    for question in questions {
        let ask = ask_of(question);
        match question.about.kind {
            Kind::Site => {
                let env_id = question.about.env_id.as_deref();
                // A sandbox that is gone asks nothing.
                let sandbox = items.iter_mut().find_map(|item| match &mut item.detail {
                    Detail::Incus { project, asks, .. }
                        if project == incus::PROJECT && Some(item.name.as_str()) == env_id =>
                    {
                        Some(asks)
                    }
                    _ => None,
                });
                if let Some(asks) = sandbox {
                    asks.push(ask);
                }
            }
            Kind::Tool => match agent_of(items, question) {
                Some(at) => {
                    let item = &mut items[at];
                    if let Detail::Agent { asks, .. } = &mut item.detail {
                        if asks.is_empty() {
                            item.since = Some(question.asked_at);
                        }
                        asks.push(ask);
                    }
                    item.now = "asks you something".to_owned();
                    item.active = false;
                }
                None => items.push(stand_in(question, ask)),
            },
        }
    }
}

/// Where in `items` the agent is that asks `question`.
fn agent_of(items: &[Item], question: &Question) -> Option<usize> {
    let agent = question.agent.as_ref()?;
    let pane: Option<u64> = agent.tern_pane.as_deref().and_then(|pane| pane.parse().ok());
    let by_pane = pane.and_then(|pane| {
        items
            .iter()
            .position(|item| item.running && matches!(item.detail, Detail::Agent { pane: Some(of), .. } if of == pane))
    });
    by_pane.or_else(|| {
        agent.ancestors.split(',').find_map(|entry| {
            let pid: u32 = entry.split_once(':')?.0.parse().ok()?;
            items.iter().position(|item| {
                item.running && matches!(item.detail, Detail::Agent { pid: of, .. } if of != 0 && of == pid)
            })
        })
    })
}

/// An item for an agent the window does not see as one, which asks `question`: a harness
/// without a terminal, or a program that is not a harness at all.
fn stand_in(question: &Question, ask: Ask) -> Item {
    let client = question.agent.as_ref().and_then(|agent| agent.client.clone());
    let pid = question
        .agent
        .as_ref()
        .and_then(|agent| agent.ancestors.split(',').next()?.split_once(':')?.0.parse().ok())
        .unwrap_or(0);
    Item {
        id: format!("ask:{}", question.id),
        source: Source::Process,
        kind: ItemKind::Agent,
        isolation: Isolation::Process,
        name: client.clone().unwrap_or_else(|| "An agent".to_owned()),
        running: true,
        started_by: "a program that uses Heron's sandboxes".to_owned(),
        owner: None,
        uses: Uses::default(),
        now: "asks you something".to_owned(),
        active: false,
        since: Some(question.asked_at),
        detail: Detail::Agent {
            state_file: None,
            harness: client
                .as_deref()
                .and_then(|client| client.split(' ').next())
                .unwrap_or("agent")
                .to_owned(),
            pid,
            folder: None,
            pane: None,
            session_file: None,
            last_deed: None,
            helpers: Vec::new(),
            asks: vec![ask],
            worker: None,
        },
        ending: None,
    }
}

#[cfg(test)]
mod tests {
    use heron_core::asks::Agent;
    use serde_json::json;

    use super::*;
    use crate::model::Limits;

    fn question(kind: Kind, agent: Option<Agent>, env_id: Option<&str>) -> Question {
        serde_json::from_value(json!({
            "v": 1, "id": "q-3f9a1c2b7d10", "asked_at": 1_795_430_000_u64, "gives_up_at": null,
            "asker": {"pid": 1, "started": 1, "socket": "proxy.sock"},
            "about": {"kind": "site", "rule": "network.blocked", "env_id": env_id, "host": "pypi.org", "tries": 3},
            "agent": agent, "title": "Wants to reach pypi.org", "detail": "d",
            "choices": [{"key": "deny", "label": "Keep it blocked"}], "note": false
        }))
        .map(|mut question: Question| {
            question.about.kind = kind;
            question
        })
        .unwrap()
    }

    fn item(id: &str, name: &str, detail: Detail) -> Item {
        Item {
            id: id.to_owned(),
            source: Source::Process,
            kind: ItemKind::Agent,
            isolation: Isolation::Process,
            name: name.to_owned(),
            running: true,
            started_by: String::new(),
            owner: None,
            uses: Uses::default(),
            now: "working".to_owned(),
            active: true,
            since: None,
            detail,
            ending: None,
        }
    }

    fn agent(pid: u32, pane: Option<u64>) -> Detail {
        Detail::Agent {
            state_file: None,
            harness: "omp".to_owned(),
            pid,
            folder: None,
            pane,
            session_file: None,
            last_deed: None,
            helpers: Vec::new(),
            asks: Vec::new(),
            worker: None,
        }
    }

    fn sandbox(project: &str) -> Detail {
        Detail::Incus {
            project: project.to_owned(),
            template: Some("debian-13".to_owned()),
            task: None,
            expires_at: None,
            snapshots: Vec::new(),
            limits: Limits::default(),
            asks: Vec::new(),
        }
    }

    fn asks_of(item: &Item) -> usize {
        match &item.detail {
            Detail::Agent { asks, .. } | Detail::Incus { asks, .. } => asks.len(),
            _ => 0,
        }
    }

    #[test]
    fn a_question_hangs_on_what_it_is_about() {
        let mut items = vec![
            item("process:20", "in Tern", agent(20, Some(7))),
            item("process:30", "by its parent", agent(30, None)),
            item(
                "incus:ai-sandbox/debian-13-ab12cd",
                "debian-13-ab12cd",
                sandbox("ai-sandbox"),
            ),
            item("incus:lab/debian-13-ab12cd", "debian-13-ab12cd", sandbox("lab")),
        ];
        let by = |ancestors: &str, pane: Option<&str>| {
            Some(Agent {
                ancestors: ancestors.to_owned(),
                tern_pane: pane.map(str::to_owned),
                client: Some("omp 19.1.1".to_owned()),
            })
        };
        let questions = [
            question(Kind::Site, None, Some("debian-13-ab12cd")),
            question(Kind::Site, None, Some("debian-13-gone00")),
            question(Kind::Tool, by("999:sh,20:omp", Some("7")), None),
            question(Kind::Tool, by("5:sh,30:omp", None), None),
            question(Kind::Tool, by("4444:node", None), None),
        ];
        attach(&mut items, &questions);
        let counts: Vec<usize> = items.iter().map(asks_of).collect();
        assert_eq!(counts, [1, 1, 1, 0, 1], "not the other project's machine of that name");
        assert_eq!((items[0].now.as_str(), items[0].active), ("asks you something", false));
        let stand_in = &items[4];
        assert_eq!(
            (stand_in.id.as_str(), stand_in.name.as_str()),
            ("ask:q-3f9a1c2b7d10", "omp 19.1.1")
        );
        let Detail::Incus { asks, .. } = &items[2].detail else {
            unreachable!()
        };
        let Prompt::Rule { socket, tries, .. } = &asks[0].prompt else {
            panic!("a rule's question");
        };
        assert_eq!(
            (socket.as_str(), *tries, asks[0].id.as_deref()),
            ("proxy.sock", Some(3), Some("q-3f9a1c2b7d10"))
        );
    }

    #[test]
    fn ended_or_zero_pid_agents_do_not_claim_new_tool_asks() {
        let mut ended = item("worker:old", "ended worker", agent(20, Some(7)));
        ended.running = false;
        let zero_pid = item("worker:starting", "starting worker", agent(0, None));
        let live = item("process:20", "live agent", agent(20, None));
        let mut items = vec![ended, zero_pid, live];
        let q = question(
            Kind::Tool,
            Some(Agent {
                ancestors: "0:sh,20:omp".to_owned(),
                tern_pane: Some("7".to_owned()),
                client: Some("omp".to_owned()),
            }),
            None,
        );
        attach(&mut items, &[q]);
        let counts: Vec<usize> = items.iter().map(asks_of).collect();
        assert_eq!(counts, [0, 0, 1]);
    }
}
