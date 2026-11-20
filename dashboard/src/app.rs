//! The window: the shared budget on top, a wall of sandbox tiles, and a side panel that shows
//! everything that happened, or one sandbox's own story once its tile is clicked.

use std::{
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use acs_core::config::{Budget, Config};
use iced::{
    Color, Element, Fill, Subscription,
    futures::channel::mpsc,
    widget::{Column, Row, button, column, container, row, scrollable, space},
};

use crate::{
    history::{Action, History, Item, Verdict},
    look::{self, BAD, CHAR, FROST, GAP, GOOD, INK, INK_2, INK_3, LINE, WARN, line, strong, wrapped},
    watch::{self, Fleet, Sandbox, Update},
};

const TILE_WIDTH: f32 = 384.0;
const TILE_PAD: f32 = 12.0;
/// Characters that fit on one line inside a tile.
const TILE_CHARS: usize = ((TILE_WIDTH - 2.0 * TILE_PAD - 2.0) / CHAR) as usize;
/// The last few things done in a sandbox, shown on its tile.
const TILE_FEED: usize = 5;
const PANEL_WIDTH: f32 = 420.0;
/// Characters that fit on one line of the side panel, beside its scroll bar.
const PANEL_CHARS: usize = ((PANEL_WIDTH - 2.0 * TILE_PAD - 2.0 - look::SCROLLBAR_ROOM) / CHAR) as usize;
/// The time left is counted in seconds only for the last two minutes.
const LAST_STRETCH: u64 = 120;

#[derive(Clone)]
pub enum Message {
    Watch(Update),
    Tick,
    Open(String),
    Close,
}

pub struct App {
    budget: Budget,
    /// `None` until Incus has been asked once.
    fleet: Option<Result<Fleet, String>>,
    history: History,
    /// The sandbox whose story the side panel tells.
    open: Option<String>,
    now: SystemTime,
}

impl App {
    /// `open`: a sandbox whose story the side panel tells from the start.
    pub fn new(open: Option<String>) -> Self {
        let budget = Config::load()
            .expect("config.toml is compiled in and checked by the server's start")
            .budget;
        Self {
            budget,
            fleet: None,
            history: History::default(),
            open,
            now: SystemTime::now(),
        }
    }

    pub fn update(&mut self, message: Message) {
        match message {
            Message::Watch(Update::Fleet(fleet)) => self.fleet = Some(fleet),
            Message::Watch(Update::Log(entries)) => self.history.absorb(entries),
            Message::Tick => {}
            Message::Open(name) => self.open = Some(name),
            Message::Close => self.open = None,
        }
        self.now = SystemTime::now();
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let watcher = Subscription::run_with((), watch::start).map(Message::Watch);
        match self.clock_period() {
            Some(millis) => {
                Subscription::batch([watcher, Subscription::run_with(millis, every).map(|()| Message::Tick)])
            }
            None => watcher,
        }
    }

    /// How often the window has to redraw without any news, in milliseconds: only as often as
    /// something on it counts time. With nothing to count, it stays still.
    fn clock_period(&self) -> Option<u64> {
        let sandboxes = self.sandboxes();
        if self.history.anything_running(self.now) {
            Some(500)
        } else if sandboxes
            .iter()
            .any(|sandbox| self.seconds_left(sandbox).is_some_and(|left| left <= LAST_STRETCH))
        {
            Some(1000)
        } else if !sandboxes.is_empty() {
            Some(15_000)
        } else if !self.history.is_empty() {
            Some(30_000)
        } else {
            None
        }
    }

    fn sandboxes(&self) -> &[Sandbox] {
        match &self.fleet {
            Some(Ok(fleet)) => &fleet.sandboxes,
            _ => &[],
        }
    }

    fn seconds_left(&self, sandbox: &Sandbox) -> Option<u64> {
        let now = self.now.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
        sandbox.expires_at.map(|at| at.saturating_sub(now))
    }

    pub fn view(&self) -> Element<'_, Message> {
        let below = row![container(self.wall()).width(Fill).height(Fill), self.panel()].spacing(GAP);
        column![self.header(), below].spacing(GAP).padding(GAP).into()
    }

    fn header(&self) -> Element<'_, Message> {
        let working = self
            .sandboxes()
            .iter()
            .filter(|sandbox| self.history.running_in(&sandbox.name, self.now).is_some())
            .count();
        let (summary, tone) = match &self.fleet {
            None => ("Asking Incus what is running".to_owned(), INK_3),
            Some(Err(_)) => ("Incus cannot be reached".to_owned(), BAD),
            Some(Ok(fleet)) => match (fleet.sandboxes.len(), working) {
                (0, _) => ("No sandboxes right now".to_owned(), INK_2),
                (count, 0) => (
                    format!("{count} {}, no AI at work", plural(count, "sandbox", "sandboxes")),
                    INK_2,
                ),
                (count, busy) => (
                    format!(
                        "{count} {}, an AI is working in {busy}",
                        plural(count, "sandbox", "sandboxes")
                    ),
                    FROST,
                ),
            },
        };
        let title = column![strong("AI sandboxes", INK), line(summary, tone)];

        // Without an answer from Incus nothing is known about the budget, so no meters are drawn.
        let Some(Ok(Fleet { usage: used, .. })) = &self.fleet else {
            return container(row![title, space().width(Fill)])
                .padding([8.0, TILE_PAD])
                .style(look::framed)
                .into();
        };
        let Budget {
            max_sandboxes,
            max_cpus,
            max_memory_mib,
            max_disk_gib,
        } = self.budget;
        // Two columns, so the meters line up whatever their numbers are.
        let meters = row![
            column![
                budget_meter("sandboxes", used.sandboxes, max_sandboxes.into(), ""),
                budget_meter("CPUs", used.cpus, max_cpus.into(), "")
            ],
            column![
                budget_meter("memory", used.memory_mib >> 10, u64::from(max_memory_mib) >> 10, " GiB"),
                budget_meter("disk", used.disk_gib, max_disk_gib.into(), " GiB")
            ],
        ]
        .spacing(GAP * 2.0);
        container(row![title, space().width(Fill), meters])
            .padding([8.0, TILE_PAD])
            .style(look::framed)
            .into()
    }

    fn wall(&self) -> Element<'_, Message> {
        match &self.fleet {
            None => line("", INK_3).into(),
            Some(Err(why)) => column![
                strong("Incus cannot be reached", BAD),
                wrapped(why.as_str(), INK_2),
                space().height(LINE),
                wrapped(
                    "The sandboxes run in Incus. Check that it is up with: systemctl status incus",
                    INK_3
                ),
            ]
            .max_width(640)
            .into(),
            Some(Ok(fleet)) if fleet.sandboxes.is_empty() => column![
                strong("No sandboxes right now", INK_2),
                wrapped(
                    "An agent makes one with the spawn_env tool. It appears here as soon as it starts.",
                    INK_3
                ),
            ]
            .max_width(640)
            .into(),
            Some(Ok(fleet)) => {
                let tiles = fleet.sandboxes.iter().map(|sandbox| self.tile(sandbox));
                scrollable(Row::with_children(tiles).spacing(GAP).wrap().vertical_spacing(GAP))
                    .direction(look::scrollbar())
                    .width(Fill)
                    .style(look::scroll)
                    .into()
            }
        }
    }

    fn tile<'a>(&'a self, sandbox: &'a Sandbox) -> Element<'a, Message> {
        let working = self.history.running_in(&sandbox.name, self.now);
        let chosen = self.open.as_deref() == Some(&sandbox.name);

        let left = self.seconds_left(sandbox);
        let (time_left, time_tone) = match left {
            None => ("no time limit".to_owned(), INK_3),
            Some(0) => ("being deleted".to_owned(), WARN),
            Some(seconds) if seconds <= LAST_STRETCH => (format!("{}:{:02} left", seconds / 60, seconds % 60), WARN),
            Some(seconds) => (format!("{} min left", seconds.div_ceil(60)), INK_2),
        };
        let name_room = TILE_CHARS - time_left.chars().count() - 1;
        let title = row![
            strong(
                look::cut(&sandbox.name, name_room),
                if working.is_some() { FROST } else { INK }
            ),
            space().width(Fill),
            line(time_left, time_tone)
        ];

        let (dot, dot_tone) = if sandbox.running { ("*", GOOD) } else { ("o", INK_3) };
        let facts = format!(
            " {}, {}, {}",
            sandbox.status,
            sandbox.template.as_deref().unwrap_or("made by hand"),
            if sandbox.internet { "internet" } else { "no network" }
        );
        let state = row![line(dot, dot_tone), line(look::cut(&facts, TILE_CHARS - 1), INK_2)];

        let task = match &sandbox.task {
            Some(task) => line(look::cut(task, TILE_CHARS), INK_2),
            None => line("no task was given", INK_3),
        };
        let who = match working {
            Some(action) => line(
                look::cut(&format!("> {} is working here", agent(action)), TILE_CHARS),
                FROST,
            ),
            None => line(self.quiet_for(&sandbox.name), INK_3),
        };

        let mut feed: Vec<Element<'_, Message>> = self
            .history
            .of(&sandbox.name)
            .filter_map(|item| match item {
                Item::Action(action) => Some(self.feed_line(action, TILE_CHARS)),
                Item::Reaped { .. } => None,
            })
            .take(TILE_FEED)
            .collect();
        // Oldest on top, like a terminal; short feeds are padded so every tile is the same height.
        feed.reverse();
        feed.resize_with(TILE_FEED, || line("", INK_3).into());

        let meters = row![
            tile_meter("cpu", sandbox.cpu_cells),
            space().width(Fill),
            tile_meter("mem", sandbox.memory_cells)
        ];
        let content = column![
            title,
            state,
            task,
            who,
            divider(),
            Column::with_children(feed),
            divider(),
            meters
        ]
        .spacing(2)
        .padding(TILE_PAD);
        button(content)
            .padding(0)
            .width(TILE_WIDTH)
            .style(look::tile(working.is_some(), chosen))
            .on_press(Message::Open(sandbox.name.clone()))
            .into()
    }

    /// How a call ended, in a word, with the tone for that word and for what was asked.
    fn ending(&self, action: &Action) -> (String, Color, Color) {
        match action.verdict(self.now) {
            Verdict::Running(age) => {
                // The block blinks twice a second while the command runs.
                let seconds = age.as_secs();
                let block = if age.subsec_millis() < 500 { "█" } else { " " };
                (format!("{}:{:02} {block}", seconds / 60, seconds % 60), FROST, INK)
            }
            Verdict::ExitCode("0") => ("0".to_owned(), INK_3, INK_2),
            Verdict::ExitCode(code) => (code.to_owned(), WARN, INK_2),
            Verdict::TimedOut => ("timed out".to_owned(), WARN, INK_2),
            Verdict::Done => ("ok".to_owned(), INK_3, INK_2),
            Verdict::Failed(_) => ("refused".to_owned(), BAD, INK_2),
            Verdict::Lost => ("no answer".to_owned(), INK_3, INK_3),
        }
    }

    /// One thing that was done, on one line: what on the left, how it ended on the right.
    fn feed_line<'a>(&self, action: &'a Action, chars: usize) -> Element<'a, Message> {
        let (ending, ending_tone, what_tone) = self.ending(action);
        let room = chars.saturating_sub(ending.chars().count() + 2);
        row![
            line(look::cut(&action.what, room), what_tone),
            space().width(Fill),
            line(ending, ending_tone)
        ]
        .into()
    }

    /// "quiet for 3 min": how long ago the last thing was done in a sandbox.
    fn quiet_for(&self, name: &str) -> String {
        let last = self.history.of(name).find_map(|item| match item {
            Item::Action(action) => Some(action.at),
            Item::Reaped { .. } => None,
        });
        match last {
            Some(at) => format!("quiet for {}", age(self.now, at)),
            None => "nothing has been done here yet".to_owned(),
        }
    }

    fn panel(&self) -> Element<'_, Message> {
        let (heading, body) = match &self.open {
            Some(name) => (self.story_heading(name), self.story(name)),
            None => (strong("Everything that happened", INK).into(), self.everything()),
        };
        let list = scrollable(body)
            .direction(look::scrollbar())
            .width(Fill)
            .height(Fill)
            .style(look::scroll);
        let content = column![heading, divider(), list].spacing(8).padding(TILE_PAD);
        container(content)
            .width(PANEL_WIDTH)
            .height(Fill)
            .style(look::framed)
            .into()
    }

    fn everything(&self) -> Element<'_, Message> {
        let chars = PANEL_CHARS;
        let rows: Vec<Element<'_, Message>> = self
            .history
            .newest_first()
            .take(200)
            .map(|item| self.happening(item, chars, true))
            .collect();
        if rows.is_empty() {
            return wrapped(
                "Nothing yet. Every tool call an agent makes is listed here, newest first.",
                INK_3,
            )
            .into();
        }
        Column::with_children(rows).spacing(8).into()
    }

    fn story_heading<'a>(&'a self, name: &'a str) -> Element<'a, Message> {
        let back = button(line("[ all ]", INK_2))
            .padding(0)
            .style(look::bracket)
            .on_press(Message::Close);
        let mut heading = column![row![strong(name, INK), space().width(Fill), back]];
        match self.sandboxes().iter().find(|sandbox| sandbox.name == name) {
            Some(sandbox) => {
                if let Some(task) = &sandbox.task {
                    heading = heading.push(wrapped(task.as_str(), INK_2));
                }
                let snapshots = if sandbox.snapshots.is_empty() {
                    "none".to_owned()
                } else {
                    sandbox.snapshots.join(", ")
                };
                heading = heading.push(wrapped(format!("snapshots: {snapshots}"), INK_3));
            }
            None => heading = heading.push(line("this sandbox no longer exists", INK_3)),
        }
        heading.into()
    }

    fn story<'a>(&'a self, name: &'a str) -> Element<'a, Message> {
        let chars = PANEL_CHARS;
        let rows: Vec<Element<'_, Message>> = self
            .history
            .of(name)
            .map(|item| self.happening(item, chars, false))
            .collect();
        if rows.is_empty() {
            return wrapped("Nothing has been done in this sandbox yet.", INK_3).into();
        }
        Column::with_children(rows).spacing(8).into()
    }

    /// One entry of the side panel. In the list of everything: when and where, then one line
    /// of what; a click opens that sandbox's story, also when the sandbox is gone. In a story:
    /// when and how it ended, then the whole command. The reason follows a refused call.
    fn happening<'a>(&'a self, item: &'a Item, chars: usize, everything: bool) -> Element<'a, Message> {
        let (at, sandbox) = match item {
            Item::Action(action) => (action.at, action.env_id.as_deref()),
            Item::Reaped { at, env_id } => (*at, Some(env_id.as_str())),
        };
        let mut when = format!("{} ago", age(self.now, at));
        if let (true, Some(sandbox)) = (everything, sandbox) {
            when = format!("{when}, in {sandbox}");
        }
        let when = line(look::cut(&when, chars), INK_3);
        let entry = match item {
            Item::Reaped { .. } => column![when, line("deleted: its time limit passed", WARN)],
            Item::Action(action) => {
                let entry = if everything {
                    column![when, self.feed_line(action, chars)]
                } else {
                    let (ending, ending_tone, _) = self.ending(action);
                    let whole = action.whole.as_deref().unwrap_or(&action.what);
                    column![
                        row![when, space().width(Fill), line(ending, ending_tone)],
                        wrapped(whole, INK)
                    ]
                };
                match action.verdict(self.now) {
                    Verdict::Failed(why) => entry.push(wrapped(why, BAD)),
                    _ => entry,
                }
            }
        };
        match sandbox {
            Some(sandbox) if everything => button(entry)
                .padding(0)
                .width(Fill)
                .style(look::entry)
                .on_press(Message::Open(sandbox.to_owned()))
                .into(),
            _ => entry.into(),
        }
    }
}

fn plural<'a>(count: usize, one: &'a str, many: &'a str) -> &'a str {
    if count == 1 { one } else { many }
}

/// Who asked: the name the MCP client gave, without its version.
fn agent(action: &Action) -> &str {
    action
        .client
        .as_deref()
        .and_then(|client| client.split(' ').next())
        .unwrap_or("an agent")
}

/// How long ago, in steps coarse enough that the window need not redraw every second.
fn age(now: SystemTime, then: SystemTime) -> String {
    match now.duration_since(then).unwrap_or_default().as_secs() {
        0..60 => "under a minute".to_owned(),
        seconds @ 60..3600 => format!("{} min", seconds / 60),
        seconds @ 3600..86_400 => format!("{} h", seconds / 3600),
        seconds => format!("{} d", seconds / 86_400),
    }
}

fn divider<'a>() -> Element<'a, Message> {
    container(space()).width(Fill).height(1).style(look::rule).into()
}

fn meter_row<'a>(label: String, filled: usize, fill_tone: Color, value: String) -> Row<'a, Message> {
    let (used, free) = look::meter(filled);
    row![
        line(label, INK_2),
        line("[", INK_3),
        line(used, fill_tone),
        line(free, INK_3),
        line("]", INK_3),
        line(value, INK_2)
    ]
}

fn budget_meter<'a>(label: &str, used: u64, limit: u64, unit: &str) -> Element<'a, Message> {
    let filled = look::cells(used, limit);
    let tone = if used >= limit { WARN } else { INK };
    meter_row(
        format!("{label:<10}"),
        filled,
        tone,
        format!(" {used:>3} of {limit}{unit}"),
    )
    .into()
}

fn tile_meter<'a>(label: &str, cells: Option<usize>) -> Element<'a, Message> {
    match cells {
        Some(filled) => meter_row(format!("{label} "), filled, INK_2, String::new()).into(),
        None => line(format!("{label} not measured"), INK_3).into(),
    }
}

/// A stream that fires every `millis`, on a thread of its own that ends when the stream is dropped.
fn every(millis: &u64) -> mpsc::UnboundedReceiver<()> {
    let (sender, receiver) = mpsc::unbounded();
    let period = Duration::from_millis(*millis);
    thread::spawn(move || {
        loop {
            thread::sleep(period);
            if sender.unbounded_send(()).is_err() {
                break;
            }
        }
    });
    receiver
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn clicks(app: &App, on: &str) -> Vec<Message> {
        let mut window = iced_test::simulator(app.view());
        window
            .click(on)
            .unwrap_or_else(|error| panic!("nothing to click that says {on:?}: {error:?}"));
        window.into_messages().collect()
    }

    #[test]
    fn a_click_opens_a_story_from_a_tile_or_from_the_history_and_all_closes_it() {
        let mut app = App::new(None);
        let sandbox = Sandbox {
            name: "debian-13-abc123".to_owned(),
            template: Some("debian-13".to_owned()),
            running: true,
            status: "running".to_owned(),
            internet: false,
            task: Some("build the parser".to_owned()),
            expires_at: None,
            snapshots: Vec::new(),
            cpu_cells: None,
            memory_cells: None,
        };
        app.update(Message::Watch(Update::Fleet(Ok(Fleet {
            sandboxes: vec![sandbox],
            usage: Default::default(),
        }))));
        // A sandbox that is gone has no tile, only its lines in the history.
        let gone = json!({"time": "2026-11-20T21:00:00.000Z", "event": "call", "call_id": "a", "session": "s", "client": "omp 1",
            "tool": "exec", "arguments": {"env_id": "debian-13-gone00", "command": "uname -r"}});
        app.update(Message::Watch(Update::Log(vec![serde_json::from_value(gone).unwrap()])));

        let from_tile = clicks(&app, "build the parser");
        assert!(matches!(&from_tile[..], [Message::Open(name)] if name == "debian-13-abc123"));
        let from_history = clicks(&app, "$ uname -r");
        assert!(matches!(&from_history[..], [Message::Open(name)] if name == "debian-13-gone00"));

        from_history.into_iter().for_each(|message| app.update(message));
        clicks(&app, "this sandbox no longer exists");
        let back = clicks(&app, "[ all ]");
        assert!(matches!(&back[..], [Message::Close]));
    }
}
