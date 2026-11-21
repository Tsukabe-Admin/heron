//! The window: three columns, one for each way a thing can be kept apart from the rest of
//! the PC, and beside them the view of whatever was clicked. Nothing here changes anything
//! on the PC: every click only opens or closes a view.

use std::{
    collections::HashMap,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use heron_core::config::{Budget, Config};
use iced::{
    Color, Element, Fill, Padding, Size, Subscription,
    futures::channel::mpsc,
    widget::{Column, Row, button, column, container, image, responsive, row, scrollable, space, text::Wrapping},
};

use crate::{
    history::{Action, History, Item as Happening, Verdict},
    look::{self, ACCENT, INK, INK_FAINT, INK_SOFT, cut, fact, name, title, typed},
    lookout::{self, Update},
    model::{Detail, Isolation, Item, Kind, Sight},
    view::{self, Seen, Want},
};

/// Paper left bare around the wall.
const MARGIN: f32 = 44.0;
/// Paper between two columns of the wall.
const GUTTER: f32 = 24.0;
/// Room around the words of a thing, so that the tone it lies on when open has an edge.
const PAD: f32 = 8.0;
/// From the left edge of a thing to its words: its dot sits in this.
const INDENT: f32 = 18.0;
const VIEW_WIDTH: f32 = 420.0;
const VIEW_PAD: f32 = 36.0;
/// In a window narrower than this, an open view takes the place of the wall.
const WIDE: f32 = 1150.0;
/// The time a sandbox has left is counted in seconds only for the last two minutes.
const LAST_STRETCH: u64 = 120;
/// How many lines of a console or a log, and how many deeds, a view shows.
const SHOWN: usize = 24;

/// The three ways of being kept apart, least first: the heading of each column.
const DEPTHS: [(Isolation, &str, &str); 3] = [
    (Isolation::Process, "On this PC", "sees your files and your network"),
    (
        Isolation::Container,
        "In a container",
        "its own files, this PC's kernel",
    ),
    (
        Isolation::Vm,
        "In a virtual machine",
        "its own kernel, a whole computer",
    ),
];

/// What the view beside the wall shows.
#[derive(Clone, PartialEq, Debug)]
pub enum Open {
    /// One thing, by its id or its name. By name it can also be a sandbox that is gone.
    Thing(String),
    /// Everything agents did in sandboxes, newest first.
    Log,
}

#[derive(Clone)]
pub enum Message {
    Watch(Update),
    View((Want, Seen)),
    Tick,
    Open(Open),
    Close,
}

pub struct App {
    budget: Budget,
    /// `None` until the lookout has looked once.
    sight: Option<Sight>,
    history: History,
    open: Option<Open>,
    /// What the open view's own sources said last.
    seen: HashMap<Want, Seen>,
    screen: Option<image::Handle>,
    now: SystemTime,
}

/// What a thing is doing, in words for its tile.
struct Doing {
    words: String,
    /// Work is going on in it right now: the one case that gets the accent.
    at_work: bool,
    /// A second line, and whether it is something typed into a shell.
    note: Option<(String, bool)>,
}

impl App {
    /// `open`: the view that is open from the start.
    pub fn new(open: Option<Open>) -> Self {
        let budget = Config::load()
            .expect("config.toml is compiled in and checked by the server's start")
            .budget;
        Self {
            budget,
            sight: None,
            history: History::default(),
            open,
            seen: HashMap::new(),
            screen: None,
            now: SystemTime::now(),
        }
    }

    pub fn update(&mut self, message: Message) {
        match message {
            Message::Watch(Update::Sight(sight)) => self.sight = Some(sight),
            Message::Watch(Update::Log(entries)) => self.history.absorb(entries),
            Message::View((_, Seen::Screen(png))) => self.screen = Some(image::Handle::from_bytes(png)),
            Message::View((want, seen)) => {
                self.seen.insert(want, seen);
            }
            Message::Tick => {}
            Message::Open(open) if self.open.as_ref() != Some(&open) => {
                self.seen.clear();
                self.screen = None;
                self.open = Some(open);
            }
            Message::Open(_) => {}
            Message::Close => {
                self.seen.clear();
                self.screen = None;
                self.open = None;
            }
        }
        self.now = SystemTime::now();
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let mut all = vec![Subscription::run_with((), lookout::start).map(Message::Watch)];
        // A view's own sources are read only while it is open: closing it ends them.
        let wants = self.open_thing().map(Want::of).unwrap_or_default();
        all.extend(
            wants
                .into_iter()
                .map(|want| Subscription::run_with(want, view::watch).map(Message::View)),
        );
        all.extend(
            self.clock_period()
                .map(|millis| Subscription::run_with(millis, every).map(|()| Message::Tick)),
        );
        Subscription::batch(all)
    }

    /// How often the window has to redraw without any news, in milliseconds: only as often
    /// as something on it counts time. With nothing to count, it stays still.
    fn clock_period(&self) -> Option<u64> {
        let things = self.things();
        let last_stretch = things
            .iter()
            .any(|item| self.seconds_left(item).is_some_and(|left| left <= LAST_STRETCH));
        if self.history.anything_running(self.now) || last_stretch {
            Some(1000)
        } else if !things.is_empty() || !self.history.is_empty() {
            Some(30_000)
        } else {
            None
        }
    }

    fn things(&self) -> &[Item] {
        self.sight.as_ref().map_or(&[], |sight| &sight.items)
    }

    fn find(&self, key: &str) -> Option<&Item> {
        self.things().iter().find(|item| item.id == key || item.name == key)
    }

    fn open_thing(&self) -> Option<&Item> {
        match &self.open {
            Some(Open::Thing(key)) => self.find(key),
            _ => None,
        }
    }

    fn now_secs(&self) -> u64 {
        self.now.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
    }

    fn seconds_left(&self, item: &Item) -> Option<u64> {
        match &item.detail {
            Detail::Incus {
                expires_at: Some(at), ..
            } if item.running => Some(at.saturating_sub(self.now_secs())),
            _ => None,
        }
    }

    pub fn view(&self) -> Element<'_, Message> {
        responsive(move |size| self.page(size)).into()
    }

    fn page(&self, size: Size) -> Element<'_, Message> {
        let wall = |width| column![container(self.wall(width)).height(Fill), self.foot()];
        match &self.open {
            None => wall(size.width).into(),
            // The sheet runs the whole height of the window, beside the wall and its foot.
            Some(open) if size.width >= WIDE => {
                row![wall(size.width - VIEW_WIDTH).width(Fill), self.side(open, VIEW_WIDTH)].into()
            }
            Some(open) => self.side(open, size.width),
        }
    }

    // ---- the wall --------------------------------------------------------------------------

    fn wall(&self, width: f32) -> Element<'_, Message> {
        let column_width = (width - 2.0 * MARGIN - 2.0 * GUTTER) / 3.0;
        let depths = DEPTHS.map(|(isolation, heading, explanation)| {
            let mut depth = column![
                container(title(heading)).padding(Padding::ZERO.left(PAD)).clip(true),
                container(fact(explanation, INK_FAINT))
                    .padding(Padding::ZERO.left(PAD))
                    .clip(true),
                space().height(22),
            ]
            .width(Fill);
            let mut any = false;
            for item in self.things().iter().filter(|item| item.isolation == isolation) {
                any = true;
                depth = depth.push(self.thing(item, column_width));
            }
            if !any && self.sight.is_some() {
                depth = depth.push(container(fact("Nothing here right now.", INK_FAINT)).padding(PAD));
            }
            depth.into()
        });
        scrollable(
            Row::with_children(depths)
                .spacing(GUTTER)
                .padding([MARGIN - PAD, MARGIN - PAD]),
        )
        .direction(look::scrollbar())
        .width(Fill)
        .height(Fill)
        .style(look::scroll)
        .into()
    }

    /// One thing on the wall. A click opens its view.
    fn thing<'a>(&'a self, item: &'a Item, column_width: f32) -> Element<'a, Message> {
        let room = column_width - 2.0 * PAD - INDENT;
        let doing = self.doing(item);
        let is_open = self.open_thing().is_some_and(|open| open.id == item.id);
        let indented = |line: iced::widget::Text<'a>| row![space().width(INDENT), container(line).clip(true)];

        // An open thing lies on the sheet's tone, where the faint ink is too weak to read.
        let least = if is_open { INK_SOFT } else { INK_FAINT };
        let name_tone = if item.running { INK } else { least };
        let mut lines = column![
            row![
                container(look::dot(item.running, doing.at_work))
                    .width(INDENT)
                    .height(24)
                    .padding(Padding::ZERO.top(10)),
                container(name(cut(&item.name, look::fits(room, look::BODY)), name_tone)).clip(true),
            ],
            indented(fact(
                cut(
                    &format!("{}, {}", what(item), doing.words),
                    look::fits(room, look::SMALL)
                ),
                if doing.at_work { ACCENT } else { INK_SOFT },
            )),
        ];
        if let Some((note, is_typed)) = doing.note {
            lines = lines.push(indented(match is_typed {
                true => typed(cut(&note, look::fits_typed(room)), INK_SOFT),
                false => fact(cut(&note, look::fits(room, look::SMALL)), INK_SOFT),
            }));
        }
        if item.running {
            lines = lines.push(indented(fact(cut(&who(item), look::fits(room, look::SMALL)), least)));
            lines = lines.push(indented(fact(numbers(item, true).join("    "), least)));
        }
        let key = item.id.clone();
        column![
            button(lines.spacing(1))
                .padding(PAD)
                .width(Fill)
                .style(look::thing(is_open))
                .on_press(Message::Open(Open::Thing(key))),
            space().height(if item.running { 6 } else { 0 }),
        ]
        .into()
    }

    fn doing(&self, item: &Item) -> Doing {
        let quiet = |words: String, note| Doing {
            words,
            at_work: false,
            note,
        };
        match &item.detail {
            Detail::Agent { last_deed, .. } if item.active => Doing {
                words: "working".to_owned(),
                at_work: true,
                note: last_deed.as_ref().map(|deed| (look::short_path(deed), true)),
            },
            Detail::Agent { pane: Some(_), .. } => match item.since {
                Some(since) => quiet(
                    format!("waiting for you, {}", look::span(self.now_secs().saturating_sub(since))),
                    None,
                ),
                None => quiet(item.now.clone(), None),
            },
            Detail::Incus { task, .. } => {
                let task = task.as_ref().map(|task| (task.clone(), false));
                match (self.history.running_in(&item.name, self.now), self.seconds_left(item)) {
                    (Some(action), _) => Doing {
                        words: format!("running a command, {}", ending(action, self.now).0),
                        at_work: true,
                        note: Some((action.what.clone(), true)),
                    },
                    (None, Some(0)) => quiet("being deleted".to_owned(), task),
                    (None, Some(left)) if left <= LAST_STRETCH => {
                        quiet(format!("{}:{:02} left", left / 60, left % 60), task)
                    }
                    (None, Some(left)) => quiet(format!("{} min left", left.div_ceil(60)), task),
                    (None, None) => quiet(item.now.clone(), task),
                }
            }
            Detail::Docker { .. } => quiet(item.now.to_lowercase(), None),
            Detail::Agent { .. } | Detail::Model { .. } => Doing {
                words: item.now.clone(),
                at_work: item.active,
                note: None,
            },
        }
    }

    /// The line under everything: what could not be looked at, else how much of their shared
    /// budget the sandboxes use; and the way to the log of what agents did.
    fn foot(&self) -> Element<'_, Message> {
        let left = match &self.sight {
            None => "Looking at what runs on this PC".to_owned(),
            Some(sight) => {
                // Ollama not running is no fault, and its place on the wall says so already.
                let silent = sight.sources.iter().filter(|source| source.name != "ollama");
                let silent: Vec<String> = silent
                    .filter_map(|source| Some(format!("{}: {}", source.name, source.missing.as_ref()?)))
                    .collect();
                let used = &sight.budget;
                let Budget {
                    max_sandboxes,
                    max_cpus,
                    max_memory_mib,
                    max_disk_gib,
                } = self.budget;
                match (silent.is_empty(), used.sandboxes) {
                    (false, _) => format!("Could not look at {}", silent.join("; ")),
                    (true, 0) => String::new(),
                    (true, sandboxes) => format!(
                        "Sandboxes use {sandboxes} of {max_sandboxes} places, {} of {max_cpus} CPUs, {} of {} GiB memory, {} of {max_disk_gib} GiB disk",
                        used.cpus,
                        used.memory_mib >> 10,
                        max_memory_mib >> 10,
                        used.disk_gib
                    ),
                }
            }
        };
        let log = button(look::linked("What agents did in sandboxes"))
            .padding(0)
            .style(look::link)
            .on_press(Message::Open(Open::Log));
        container(
            row![
                container(fact(cut(&left, 130), INK_FAINT)).clip(true),
                space().width(Fill),
                log
            ]
            .spacing(GUTTER),
        )
        .padding(Padding::ZERO.left(MARGIN).right(MARGIN).bottom(18))
        .into()
    }

    // ---- the view of one thing -------------------------------------------------------------

    fn side<'a>(&'a self, open: &'a Open, width: f32) -> Element<'a, Message> {
        let room = width - 2.0 * VIEW_PAD - look::SCROLLBAR_ROOM;
        let (heading, body) = match open {
            Open::Log => ("What agents did in sandboxes".to_owned(), self.log(room)),
            Open::Thing(key) => match self.find(key) {
                Some(item) => (item.name.clone(), self.about(item, room)),
                None => (key.clone(), self.gone(key, room)),
            },
        };
        let close = button(look::linked("close"))
            .padding(0)
            .style(look::link)
            .on_press(Message::Close);
        let head = row![
            title(heading).wrapping(Wrapping::WordOrGlyph).width(Fill),
            container(close).padding(Padding::ZERO.top(10).left(12))
        ];
        let page = column![head, space().height(12), body].padding([MARGIN - 4.0, VIEW_PAD]);
        container(
            scrollable(page)
                .direction(look::scrollbar())
                .width(Fill)
                .height(Fill)
                .style(look::scroll),
        )
        .width(width)
        .height(Fill)
        .style(look::sheet)
        .into()
    }

    fn about<'a>(&'a self, item: &'a Item, room: f32) -> Element<'a, Message> {
        let doing = self.doing(item);
        let mut page = Column::new();
        if let (Isolation::Vm, Some(screen)) = (item.isolation, &self.screen) {
            page = page.push(image(screen.clone()).width(Fill)).push(space().height(16));
        }
        page = page.push(
            fact(
                format!("{}, {}", what(item), doing.words),
                if doing.at_work { ACCENT } else { INK_SOFT },
            )
            .wrapping(Wrapping::WordOrGlyph),
        );
        if let Some((note, is_typed)) = doing.note {
            page = page.push(match is_typed {
                true => typed(note, INK_SOFT).wrapping(Wrapping::WordOrGlyph),
                false => fact(note, INK_SOFT).wrapping(Wrapping::WordOrGlyph),
            });
        }
        page = page.push(fact(who(item), INK_SOFT).wrapping(Wrapping::WordOrGlyph));
        if item.running {
            page = page.push(fact(numbers(item, false).join(", "), INK_SOFT).wrapping(Wrapping::WordOrGlyph));
        }

        match &item.detail {
            Detail::Agent {
                harness,
                folder,
                session_file,
                helpers,
                ..
            } => {
                page = page.push(fact(format!("a session of {harness}"), INK_SOFT));
                if let Some(folder) = folder {
                    page = page.push(typed(cut(&look::short_path(folder), look::fits_typed(room)), INK_SOFT));
                }
                page = page.push(heading("What it did last"));
                let deeds = session_file.as_ref().and_then(|file| {
                    self.seen.get(&Want::Deeds {
                        session_file: file.clone(),
                    })
                });
                match deeds {
                    Some(Seen::Deeds(deeds)) if !deeds.is_empty() => {
                        for deed in deeds.iter().rev().take(SHOWN) {
                            let ago = look::span(self.now_secs().saturating_sub(deed.at));
                            let ago = if ago.starts_with("under") {
                                "now".to_owned()
                            } else {
                                ago
                            };
                            let what = look::short_path(&deed.what);
                            page = page.push(row![
                                container(fact(ago, INK_SOFT)).width(54),
                                container(fact(deed.tool.clone(), INK_SOFT)).width(46),
                                container(typed(cut(&what, look::fits_typed(room - 100.0)), INK)).clip(true)
                            ]);
                        }
                    }
                    _ => page = page.push(fact("Nothing that is written down.", INK_SOFT)),
                }
                if !helpers.is_empty() {
                    page = page.push(heading("Running under it"));
                    for helper in helpers {
                        page = page.push(
                            container(typed(cut(&look::short_path(helper), look::fits_typed(room)), INK_SOFT))
                                .clip(true),
                        );
                    }
                }
                let made: Vec<&Item> = self
                    .things()
                    .iter()
                    .filter(|other| other.owner.as_deref() == Some(&item.id))
                    .collect();
                if !made.is_empty() {
                    page = page.push(heading("What it started"));
                    for other in made {
                        page = page.push(self.link_to(other, room));
                    }
                }
            }
            Detail::Model { loaded, .. } => {
                page = page.push(heading("Models in memory"));
                if loaded.is_empty() {
                    page = page.push(fact("None that it tells about.", INK_SOFT));
                }
                for model in loaded {
                    let kept = model
                        .unloads_at
                        .map(|at| format!(", kept for {}", look::span(at.saturating_sub(self.now_secs()))));
                    page = page
                        .push(container(name(cut(&model.name, look::fits(room, look::BODY)), INK)).clip(true))
                        .push(fact(
                            format!(
                                "{} in memory, {} of it on a graphics card",
                                look::memory(model.memory_mib),
                                look::memory(model.gpu_mib)
                            ),
                            INK_SOFT,
                        ))
                        .push(fact(
                            format!("reads {} tokens at once{}", model.context, kept.unwrap_or_default()),
                            INK_SOFT,
                        ));
                }
                page = page.push(heading("Graphics cards"));
                match self.seen.get(&Want::Cards) {
                    Some(Seen::Cards(cards)) => {
                        for (number, card) in cards.iter().enumerate() {
                            page = page.push(fact(format!("{}, card {number}", card.name), INK)).push(fact(
                                format!(
                                    "{} of {} in use, {}% busy",
                                    look::memory(card.used_mib),
                                    look::memory(card.total_mib),
                                    card.busy_percent
                                ),
                                INK_SOFT,
                            ));
                        }
                    }
                    Some(Seen::Nothing(why)) => {
                        page = page.push(fact(why.clone(), INK_SOFT).wrapping(Wrapping::WordOrGlyph))
                    }
                    _ => {}
                }
            }
            Detail::Incus {
                project,
                template,
                snapshots,
                ..
            } => {
                let made_from = match template {
                    Some(template) => format!("made from {template}"),
                    None => format!("in the Incus project {project}"),
                };
                page = page.push(fact(made_from, INK_SOFT));
                if !snapshots.is_empty() {
                    page = page.push(
                        fact(format!("snapshots: {}", snapshots.join(", ")), INK_SOFT).wrapping(Wrapping::WordOrGlyph),
                    );
                }
                page = self.story(page, &item.name, room);
                let console = Want::Console {
                    project: project.clone(),
                    name: item.name.clone(),
                };
                page = self.printed(page, "On its console", self.seen.get(&console), room);
            }
            Detail::Docker { image, ports, .. } => {
                page = page.push(container(typed(cut(image, look::fits_typed(room)), INK_SOFT)).clip(true));
                if !ports.is_empty() {
                    page = page.push(fact(format!("ports: {ports}"), INK_SOFT).wrapping(Wrapping::WordOrGlyph));
                }
                let log = Want::DockerLog {
                    name: item.name.clone(),
                };
                page = self.printed(page, "What it printed last", self.seen.get(&log), room);
            }
        }
        page.spacing(2).into()
    }

    /// The view of a sandbox that no longer exists: what was done in it is still known.
    fn gone<'a>(&'a self, name: &'a str, room: f32) -> Element<'a, Message> {
        let page = column![fact("It no longer exists.", INK_SOFT)];
        self.story(page, name, room).spacing(2).into()
    }

    /// What was done in one sandbox, newest first, each command whole.
    fn story<'a>(&'a self, mut page: Column<'a, Message>, sandbox: &'a str, room: f32) -> Column<'a, Message> {
        let mut happenings = self.history.of(sandbox).take(SHOWN * 2).peekable();
        if happenings.peek().is_none() {
            return page;
        }
        page = page.push(heading("What was done in it"));
        for happening in happenings {
            page = page
                .push(self.happening(happening, room, false))
                .push(space().height(8));
        }
        page
    }

    /// Everything agents did in sandboxes, newest first. A click opens that sandbox.
    fn log(&self, room: f32) -> Element<'_, Message> {
        let mut page = Column::new().spacing(2);
        let mut happenings = self.history.newest_first().take(200).peekable();
        if happenings.peek().is_none() {
            return fact(
                "Nothing yet. Every tool call an agent makes in a sandbox is listed here.",
                INK_SOFT,
            )
            .wrapping(Wrapping::WordOrGlyph)
            .into();
        }
        for happening in happenings {
            page = page.push(self.happening(happening, room, true)).push(space().height(8));
        }
        page.into()
    }

    /// One thing that happened in a sandbox. In the log of everything: when and where, and a
    /// click opens that sandbox. In a sandbox's own view: when and how it ended, then the
    /// whole command. Why a call was refused follows it.
    fn happening<'a>(&'a self, happening: &'a Happening, room: f32, in_log: bool) -> Element<'a, Message> {
        let (at, sandbox) = match happening {
            Happening::Action(action) => (action.at, action.env_id.as_deref()),
            Happening::Reaped { at, env_id } => (*at, Some(env_id.as_str())),
        };
        let ago = look::span(self.now.duration_since(at).unwrap_or_default().as_secs());
        let mut when = if ago.starts_with("under") {
            "just now".to_owned()
        } else {
            format!("{ago} ago")
        };
        if let (true, Some(sandbox)) = (in_log, sandbox) {
            when = format!("{when}, in {sandbox}");
        }
        let entry = match happening {
            Happening::Reaped { .. } => column![
                fact(cut(&when, look::fits(room, look::SMALL)), INK_SOFT),
                fact("deleted: its time was up", INK)
            ],
            Happening::Action(action) => {
                let (ended, tone) = ending(action, self.now);
                let when_room = room - 110.0;
                let first = row![
                    container(fact(cut(&when, look::fits(when_room, look::SMALL)), INK_SOFT)).clip(true),
                    space().width(Fill),
                    fact(ended, tone)
                ];
                let command = match (in_log, &action.whole) {
                    (false, Some(whole)) => typed(whole.as_str(), INK).wrapping(Wrapping::WordOrGlyph),
                    (false, None) => typed(action.what.as_str(), INK).wrapping(Wrapping::WordOrGlyph),
                    (true, _) => typed(cut(&action.what, look::fits_typed(room)), INK),
                };
                let entry = column![first, command];
                match action.verdict(self.now) {
                    Verdict::Failed(why) => entry.push(fact(why, INK).wrapping(Wrapping::WordOrGlyph)),
                    _ => entry,
                }
            }
        };
        match sandbox {
            Some(sandbox) if in_log => button(entry)
                .padding(0)
                .width(Fill)
                .style(look::entry)
                .on_press(Message::Open(Open::Thing(sandbox.to_owned())))
                .into(),
            _ => entry.into(),
        }
    }

    /// The last lines a console or a log holds, if it holds any.
    fn printed<'a>(
        &'a self,
        mut page: Column<'a, Message>,
        label: &'a str,
        seen: Option<&'a Seen>,
        room: f32,
    ) -> Column<'a, Message> {
        match seen {
            Some(Seen::Lines(lines)) if !lines.is_empty() => {
                page = page.push(heading(label));
                let from = lines.len().saturating_sub(SHOWN);
                for line in &lines[from..] {
                    page = page.push(container(typed(cut(line, look::fits_typed(room)), INK)).clip(true));
                }
            }
            Some(Seen::Nothing(why)) => {
                page = page
                    .push(heading(label))
                    .push(fact(why.clone(), INK_SOFT).wrapping(Wrapping::WordOrGlyph));
            }
            _ => {}
        }
        page
    }

    /// Another thing, named in a view: a click opens its view instead.
    fn link_to<'a>(&'a self, other: &'a Item, room: f32) -> Element<'a, Message> {
        let line = format!("{}, {}, {}", other.name, what(other), self.doing(other).words);
        button(look::linked(cut(&line, look::fits(room, look::SMALL))))
            .padding(0)
            .style(look::link)
            .on_press(Message::Open(Open::Thing(other.id.clone())))
            .into()
    }
}

/// The name of a part of a view. Space above it is what sets the part off.
fn heading<'a>(label: &'a str) -> Element<'a, Message> {
    column![space().height(22), fact(label, INK_SOFT), space().height(6)].into()
}

/// What kind of thing it is, in a word or two.
fn what(item: &Item) -> &'static str {
    match (&item.detail, item.isolation) {
        (Detail::Agent { .. }, _) => "agent",
        (Detail::Model { .. }, _) => "model runtime",
        (Detail::Incus { template: Some(_), .. }, _) => "sandbox",
        (Detail::Incus { .. }, Isolation::Vm) => "Incus machine",
        (Detail::Incus { .. }, _) => "Incus container",
        (Detail::Docker { .. }, _) => "Docker container",
    }
}

fn who(item: &Item) -> String {
    match item.kind {
        Kind::Agent => item.started_by.clone(),
        _ => format!("by {}", item.started_by),
    }
}

/// What it uses. `brief`: for the wall, where a column is narrow; else in whole words.
fn numbers(item: &Item, brief: bool) -> Vec<String> {
    let uses = item.uses;
    let mut numbers = Vec::new();
    numbers.extend(uses.cpu_percent.map(|percent| match brief {
        true => format!("{percent}%"),
        false => format!("{percent}% of a processor core"),
    }));
    numbers.extend(uses.memory_mib.map(|mib| match brief {
        true => look::memory(mib),
        false => format!("{} of memory", look::memory(mib)),
    }));
    numbers.extend(uses.gpu_mib.map(|mib| match brief {
        true => format!("{} GPU", look::memory(mib)),
        false => format!("{} on a graphics card", look::memory(mib)),
    }));
    if uses.network == Some(false) {
        numbers.push("no network".to_owned());
    }
    numbers
}

/// How a call ended, in words, and the tone for them. Only one that is still running gets
/// the accent; one that went wrong is said in full ink, not in another colour.
fn ending(action: &Action, now: SystemTime) -> (String, Color) {
    match action.verdict(now) {
        Verdict::Running(age) => (format!("{}:{:02}", age.as_secs() / 60, age.as_secs() % 60), ACCENT),
        Verdict::ExitCode("0") | Verdict::Done => ("done".to_owned(), INK_SOFT),
        Verdict::ExitCode(code) => (format!("exit code {code}"), INK),
        Verdict::TimedOut => ("timed out".to_owned(), INK),
        Verdict::Failed(_) => ("refused".to_owned(), INK),
        Verdict::Lost => ("no answer".to_owned(), INK_SOFT),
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
    use crate::model::{Source, Uses};

    fn clicks(app: &App, on: &str) -> Vec<Message> {
        let mut window = iced_test::simulator(app.view());
        window
            .click(on)
            .unwrap_or_else(|error| panic!("nothing to click that says {on:?}: {error:?}"));
        window.into_messages().collect()
    }

    fn sandbox(name: &str) -> Item {
        Item {
            id: format!("incus:ai-sandbox/{name}"),
            source: Source::Incus,
            kind: Kind::Machine,
            isolation: Isolation::Container,
            name: name.to_owned(),
            running: true,
            started_by: "MCP: Test the sandbox tools".to_owned(),
            owner: None,
            uses: Uses::default(),
            now: "running".to_owned(),
            active: false,
            since: None,
            detail: Detail::Incus {
                project: "ai-sandbox".to_owned(),
                template: Some("debian-13".to_owned()),
                task: Some("build the parser".to_owned()),
                expires_at: None,
                snapshots: Vec::new(),
            },
        }
    }

    #[test]
    fn a_click_opens_a_view_from_the_wall_or_from_the_log_and_close_closes_it() {
        let mut app = App::new(None);
        app.update(Message::Watch(Update::Sight(Sight {
            items: vec![sandbox("debian-13-abc123")],
            ..Sight::default()
        })));
        // A sandbox that is gone is not on the wall, only in the log of what was done.
        let gone = json!({"time": "2026-11-20T21:00:00.000Z", "event": "call", "call_id": "a", "session": "s", "client": "omp 1",
            "tool": "exec", "arguments": {"env_id": "debian-13-gone00", "command": "uname -r"}});
        app.update(Message::Watch(Update::Log(vec![serde_json::from_value(gone).unwrap()])));

        let from_wall = clicks(&app, "debian-13-abc123");
        assert!(
            matches!(&from_wall[..], [Message::Open(Open::Thing(key))] if key == "incus:ai-sandbox/debian-13-abc123")
        );
        from_wall.into_iter().for_each(|message| app.update(message));
        // Its view names who started it and what it is for.
        clicks(&app, "by MCP: Test the sandbox tools");
        clicks(&app, "build the parser");
        let closed = clicks(&app, "close");
        assert!(matches!(&closed[..], [Message::Close]));
        closed.into_iter().for_each(|message| app.update(message));

        let log = clicks(&app, "What agents did in sandboxes");
        assert!(matches!(&log[..], [Message::Open(Open::Log)]));
        log.into_iter().for_each(|message| app.update(message));
        let from_log = clicks(&app, "$ uname -r");
        assert!(matches!(&from_log[..], [Message::Open(Open::Thing(key))] if key == "debian-13-gone00"));
        from_log.into_iter().for_each(|message| app.update(message));
        clicks(&app, "It no longer exists.");
    }

    #[test]
    fn a_view_keeps_what_its_sources_say_only_while_it_is_open() {
        let mut app = App::new(Some(Open::Thing("debian-13-abc123".to_owned())));
        app.update(Message::View((Want::Cards, Seen::Lines(vec!["a line".to_owned()]))));
        assert_eq!(app.seen.len(), 1);
        // Opening what is open already is not a change.
        app.update(Message::Open(Open::Thing("debian-13-abc123".to_owned())));
        assert_eq!(app.seen.len(), 1);
        app.update(Message::Open(Open::Log));
        assert!(app.seen.is_empty());
        app.update(Message::View((Want::Cards, Seen::Lines(Vec::new()))));
        app.update(Message::Close);
        assert!(app.seen.is_empty() && app.open.is_none());
    }
}
