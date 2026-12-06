//! Telling an agent that runs in a Tern pane something, from its view: Tern pastes it into the
//! pane, as if the user typed it there, and presses Enter. Only while Heron can tell that the
//! agent shows no question or dialog, where Enter would pick an answer: otherwise the view says
//! why, and nothing is typed. Heron looks again once the text is in, and when a question showed
//! up meanwhile it leaves Enter to the user.

use iced::{
    Task,
    widget::{Column, space, text_input},
};

use super::{App, Message, background, heading, press, saying_id};
use crate::{
    look::{self, FIELD_PAD, ON_VIEW_SOFT, Press, fact},
    model::{Detail, Ending, Item},
    sources::tern::{Agent, Typing},
};

/// What the view says under the field.
const TYPED_THERE: &str = "It is typed into its pane in Tern, as if you typed it there.";

/// The agent in a Tern pane that `item` is, as far as typing to it goes. Heron's own agents
/// are told through their keepers.
pub(super) fn agent(item: &Item) -> Option<Agent> {
    match &item.detail {
        Detail::Agent {
            pane: Some(pane),
            worker: None,
            harness,
            pid,
            session_file,
            ..
        } => Some(Agent {
            pane: *pane,
            harness: harness.clone(),
            pid: *pid,
            // The wall ends an agent in Tern as the process it saw; 0 names no process.
            started: match item.ending {
                Some(Ending::Process { pid: seen, started }) if seen == *pid => started,
                _ => 0,
            },
            session_file: session_file.clone(),
        }),
        _ => None,
    }
}

/// Whether the view offers to type to the agent: for OMP, from the question the wall already
/// read off its session; for Claude Code, from the cached async `tern::typing` result keyed by
/// `(pid, started)`; for others, `Typing::Unknown`. The keeper of the field (`tern::tell`)
/// reads it afresh before it types.
enum Shown {
    Ready(Typing),
    Pending,
}

pub(super) fn typing_key(agent: &Agent) -> (u32, u64) {
    (agent.pid, agent.started)
}

impl App {
    fn shown_typing(&self, item: &Item, agent: &Agent) -> Shown {
        match (&item.detail, agent.harness.as_str(), &agent.session_file) {
            (Detail::Agent { asks, .. }, ..) if !asks.is_empty() => Shown::Ready(Typing::Asks),
            (_, "omp", Some(_)) => Shown::Ready(Typing::Free),
            (_, "omp", None) => Shown::Ready(Typing::Unknown),
            (_, "claude", _) => match self.tern_typing.get(&typing_key(agent)) {
                Some(&typing) => Shown::Ready(typing),
                None => Shown::Pending,
            },
            _ => Shown::Ready(Typing::Unknown),
        }
    }

    /// Refreshes Claude Code's `tern::typing` asynchronously for the open agent view so `view()`
    /// never reads `/proc` or session JSON synchronously.
    pub(super) fn refresh_tern_typing(&mut self) -> Task<Message> {
        let Some(item) = self.open_thing() else {
            return Task::none();
        };
        if !item.running {
            return Task::none();
        }
        let Some(agent) = agent(item) else {
            return Task::none();
        };
        if agent.harness != "claude" {
            return Task::none();
        }
        let key = typing_key(&agent);
        if !self.tern_typing_pending.insert(key) {
            return Task::none();
        }
        let probe = self.tern_typing_probe;
        Task::perform(background(move || probe(&agent)), move |typing| {
            Message::TernTyping(key, typing)
        })
    }

    /// "Tell it something" under an agent in Tern: its field and Send while it shows no question,
    /// else why nothing can be typed.
    pub(super) fn tell_in_tern<'a>(&'a self, mut page: Column<'a, Message>, item: &'a Item) -> Column<'a, Message> {
        let Some(agent) = agent(item) else { return page };
        if !item.running {
            return page;
        }
        page = page.push(heading("Tell it something"));
        match self.shown_typing(item, &agent) {
            Shown::Pending => {
                return page.push(fact("Checking whether it asks something…", ON_VIEW_SOFT));
            }
            Shown::Ready(typing) => {
                if let Some(why) = typing.why_not() {
                    return page.push(fact(why, ON_VIEW_SOFT));
                }
            }
        }
        let id = item.id.clone();
        let saying = self.sayings.get(&id).map_or("", String::as_str);
        page.push(
            text_input("What it should know, or do next", saying)
                .id(saying_id(&id))
                .on_input({
                    let id = id.clone();
                    move |text| Message::Saying(id.clone(), text)
                })
                .on_submit(Message::Tell(id.clone()))
                .padding(FIELD_PAD)
                .size(look::SMALL)
                .style(look::field),
        )
        .push(space().height(look::S8))
        .push(press("Send", Press::Plain, Message::Tell(id)))
        .push(fact(TYPED_THERE, ON_VIEW_SOFT))
    }

    /// Has what was written for the agent in Tern `item` typed into its pane. The text leaves its
    /// field at once, so that a second Send does not type it again, and comes back when it was
    /// not typed.
    pub(super) fn type_in_tern(&mut self, item: String) -> Task<Message> {
        let Some(text) = self.sayings.remove(&item).filter(|text| !text.trim().is_empty()) else {
            return Task::none();
        };
        let Some(agent) = self.find(&item).and_then(agent) else {
            self.sayings.insert(item, text);
            return Task::none();
        };
        let teller = self.teller;
        Task::perform(
            background(move || teller(&agent, &text).map_err(|error| (text, format!("{error:#}")))),
            move |result| match result {
                // Pasted, so the text does not come back to the field, whether it was sent or not.
                Ok(told) => Message::Done(item.clone(), Ok(told.words().to_owned())),
                Err((text, problem)) => Message::Untold {
                    item: item.clone(),
                    text,
                    problem,
                },
            },
        )
    }

    /// What was not typed goes back into the field, before whatever was written since, and the
    /// view says why.
    pub(super) fn untyped(&mut self, item: String, text: String, problem: String) -> Task<Message> {
        let back = match self.sayings.remove(&item).filter(|typed| !typed.trim().is_empty()) {
            Some(typed) => format!("{text} {typed}"),
            None => text,
        };
        self.sayings.insert(item.clone(), back);
        let caret = iced::widget::operation::move_cursor_to_end(saying_id(&item));
        let done = self.update(Message::Done(item, Err(problem)));
        Task::batch([caret, done])
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::{
        app::tests::{clicks, feed, outputs, shows},
        lookout::Update,
        model::{Ask, Isolation, Kind, Prompt, Sight, Source, Uses},
        sources::tern::Told,
    };

    /// What the stand-in for Tern was asked to type, and where.
    static TYPED: Mutex<Vec<(u64, String)>> = Mutex::new(Vec::new());

    fn typed(agent: &Agent, text: &str) -> anyhow::Result<Told> {
        TYPED.lock().unwrap().push((agent.pane, text.to_owned()));
        Ok(Told::Sent)
    }

    fn refused(_: &Agent, _: &str) -> anyhow::Result<Told> {
        anyhow::bail!("It asks you something in Tern: answer it there first.")
    }

    /// Pasted, when a question showed up meanwhile: Enter was not pressed.
    fn pasted(_: &Agent, _: &str) -> anyhow::Result<Told> {
        Ok(Told::Pasted(
            "Pasted into its pane in Tern but not sent: press Enter there.".to_owned(),
        ))
    }

    /// An agent the user started in Tern pane `pane`.
    fn in_tern(harness: &str, pane: u64, session_file: Option<&str>, asks: Vec<Ask>) -> Item {
        Item {
            id: format!("process:{}", 9000 + pane),
            source: Source::Process,
            kind: Kind::Agent,
            isolation: Isolation::Process,
            name: "Fix the parser".to_owned(),
            running: true,
            started_by: "Tern, tab 2".to_owned(),
            owner: None,
            uses: Uses::default(),
            now: "waiting for you".to_owned(),
            active: false,
            since: None,
            detail: Detail::Agent {
                state_file: None,
                harness: harness.to_owned(),
                // A number no process of this PC has: nothing of a real Claude Code is read.
                pid: u32::MAX - 1,
                folder: Some("/home/u/p".to_owned()),
                pane: Some(pane),
                session_file: session_file.map(str::to_owned),
                last_deed: None,
                helpers: Vec::new(),
                asks,
                worker: None,
            },
            ending: None,
        }
    }

    fn viewing(item: Item, teller: fn(&Agent, &str) -> anyhow::Result<Told>) -> App {
        let mut app = App::new(Some(super::super::Open::Thing(item.id.clone())), look::Mode::LightGrey);
        app.teller = teller;
        let _ = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![item],
            ..Sight::default()
        })));
        app
    }

    /// What is written for an OMP agent in Tern that asks nothing is handed to Tern for its pane,
    /// and the view says it was typed.
    #[test]
    fn a_reply_to_an_agent_in_tern_is_typed_into_its_pane() {
        let mut app = viewing(in_tern("omp", 41, Some("/s/41.jsonl"), Vec::new()), typed);
        assert!(shows(&app, TYPED_THERE));
        let _ = app.update(Message::Saying(
            "process:9041".to_owned(),
            "use the blue one".to_owned(),
        ));
        let sent = clicks(&app, "Send");
        assert!(matches!(&sent[..], [Message::Tell(item)] if item == "process:9041"));
        let task = app.update(sent.into_iter().next().unwrap());
        assert!(
            !app.sayings.contains_key("process:9041"),
            "the text stayed while it was typed"
        );
        feed(&mut app, outputs(task));
        assert!(TYPED.lock().unwrap().contains(&(41, "use the blue one".to_owned())));
        assert!(matches!(&app.outcome, Some((item, words)) if item == "process:9041" && words == "Typed into Tern."));
    }

    /// While the agent shows a question, nothing can be typed: Enter there would answer it.
    #[test]
    fn nothing_is_typed_to_an_agent_in_tern_that_asks_something() {
        let ask = Ask {
            id: None,
            at: 1_795_306_134,
            prompt: Prompt::Form {
                html: "<form><legend>Red or blue?</legend></form>".to_owned(),
            },
        };
        let app = viewing(in_tern("omp", 42, Some("/s/42.jsonl"), vec![ask]), typed);
        assert!(shows(&app, "It asks you something in Tern: answer it there first."));
        assert!(!shows(&app, TYPED_THERE));
        assert!(!shows(&app, "What it should know, or do next"));
        // Codex keeps its state in a server of its own, not yet seen at work.
        let app = viewing(in_tern("codex", 43, None, Vec::new()), typed);
        assert!(shows(
            &app,
            "Heron cannot tell whether it is in the middle of a question here."
        ));
        assert!(!shows(&app, TYPED_THERE));
    }

    /// A question that showed up after the view was drawn: the text is not typed, and goes back.
    #[test]
    fn what_could_not_be_typed_goes_back_into_its_field() {
        let mut app = viewing(in_tern("omp", 44, Some("/s/44.jsonl"), Vec::new()), refused);
        let _ = app.update(Message::Saying(
            "process:9044".to_owned(),
            "use the blue one".to_owned(),
        ));
        let task = app.update(Message::Tell("process:9044".to_owned()));
        feed(&mut app, outputs(task));
        assert_eq!(
            app.sayings.get("process:9044").map(String::as_str),
            Some("use the blue one")
        );
        assert!(matches!(&app.outcome, Some((item, words))
            if item == "process:9044" && words == "It asks you something in Tern: answer it there first."));
    }

    /// A question that showed up while the text was pasted: Enter was not pressed, the text is in
    /// its pane and not back in the field, and the view says to press Enter in Tern.
    #[test]
    fn what_was_pasted_but_not_sent_is_left_to_the_user() {
        let mut app = viewing(in_tern("omp", 45, Some("/s/45.jsonl"), Vec::new()), pasted);
        let _ = app.update(Message::Saying(
            "process:9045".to_owned(),
            "use the blue one".to_owned(),
        ));
        let task = app.update(Message::Tell("process:9045".to_owned()));
        feed(&mut app, outputs(task));
        assert_eq!(app.sayings.get("process:9045").map(String::as_str), None);
        assert!(matches!(&app.outcome, Some((item, words))
            if item == "process:9045" && words == "Pasted into its pane in Tern but not sent: press Enter there."));
        assert!(shows(
            &app,
            "Pasted into its pane in Tern but not sent: press Enter there."
        ));
    }

    #[test]
    fn claude_code_typing_is_cached_asynchronously_not_read_in_view() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static PROBES: AtomicUsize = AtomicUsize::new(0);
        fn probe_free(_: &Agent) -> Typing {
            PROBES.fetch_add(1, Ordering::Relaxed);
            Typing::Free
        }

        let mut item = in_tern("claude", 46, None, Vec::new());
        item.ending = Some(crate::model::Ending::Process {
            pid: u32::MAX - 1,
            started: 777,
        });
        let mut app = App::new(Some(super::super::Open::Thing(item.id.clone())), look::Mode::LightGrey);
        app.tern_typing_probe = probe_free;

        let initial = PROBES.load(Ordering::Relaxed);
        let sight_task = app.update(Message::Watch(Update::Sight(Sight {
            items: vec![item],
            ..Sight::default()
        })));
        assert!(shows(&app, "Checking whether it asks something…"));

        feed(&mut app, outputs(sight_task));
        assert_eq!(
            app.tern_typing.get(&(u32::MAX - 1, 777)),
            Some(&Typing::Free),
            "cached under (pid, started)"
        );
        let after_task = PROBES.load(Ordering::Relaxed);
        assert_eq!(after_task, initial + 1);
        assert!(shows(&app, TYPED_THERE));
        assert!(shows(&app, TYPED_THERE));
        assert_eq!(
            PROBES.load(Ordering::Relaxed),
            after_task,
            "repeated view() calls must use the cache"
        );
    }
}
