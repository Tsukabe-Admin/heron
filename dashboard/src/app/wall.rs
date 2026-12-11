//! The wall: the window's main page, laid out like a monitoring station.
//!
//! From the top: the app's line; what asks, as rows that stay in sight; the bar with a tab
//! for each kind of thing and, at its right, the panel's readout, which opens "This PC"; the
//! cards of the open tab in a grid of equally tall cards; and the key at the foot. The agents
//! are the tab the window opens on.

use super::*;
// The macros by name: a glob does not take them over the ones every file is given.
use iced::widget::{column, row};

/// The narrowest a monitor card gets before the grid takes a column fewer: four near-square
/// monitors across (`~296×234 px`, `1.26:1`) in the 1280×800 window Heron opens with, and two
/// beside an open side-view or in the 900×560 smallest window.
const CARD_LEAST: f32 = 280.0;
/// The most cards the grid has in a row, however wide the window.
const ACROSS_MOST: usize = 4;
/// How wide the name of what asks is in a row of "Asks you", so that the questions line up;
/// and in a wall narrower than `WIDE`.
const ASKER: f32 = 280.0;
const ASKER_NARROW: f32 = 216.0;
/// How many rows of "Asks you" show before the rest is only counted; and in a short window.
const ASKS_SHOWN: usize = 2;
const ASKS_SHOWN_SHORT: usize = 1;

/// One tab of the wall: a kind of thing.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Tab {
    #[default]
    Agents,
    Containers,
    Vms,
    /// This PC's own instruments, and the model runtimes, which hold its memory.
    Pc,
}

impl Tab {
    /// The tabs of the bar, in order. "This PC" is the readout at their right.
    const BAR: [Self; 3] = [Self::Agents, Self::Containers, Self::Vms];

    /// The tab `item` is on: an agent with the agents; a model runtime with this PC's
    /// instruments; a sandbox, another Incus machine or a Docker container by whether it is a
    /// container or a whole virtual machine.
    pub fn of(item: &Item) -> Self {
        match (item.kind, item.isolation) {
            (Kind::Agent, _) => Self::Agents,
            (Kind::Model, _) => Self::Pc,
            (Kind::Machine, Isolation::Vm) => Self::Vms,
            (Kind::Machine, _) => Self::Containers,
        }
    }

    /// Its name; in a `narrow` wall the virtual machines' short one, which leaves the readout
    /// room beside the tabs.
    pub(super) fn words(self, narrow: bool) -> &'static str {
        match self {
            Self::Agents => "Agents",
            Self::Containers => "Containers",
            Self::Vms if narrow => "VMs",
            Self::Vms => "Virtual machines",
            Self::Pc => "This PC",
        }
    }

    /// How far its things are kept apart from the rest of the PC, above its cards.
    fn explanation(self) -> &'static str {
        match self {
            Self::Agents => "On this PC: an agent sees your files and your network.",
            Self::Containers => "Sandboxes and Docker containers: each has its own files, on this PC's kernel.",
            Self::Vms => "Each has its own kernel: a whole computer.",
            Self::Pc => "",
        }
    }

    /// What it says while it holds nothing.
    pub(super) fn nothing(self) -> &'static str {
        match self {
            Self::Agents => {
                "No agent runs. One you start in a terminal shows up here by itself, and so does one you give a task."
            }
            Self::Containers => {
                "No container. A sandbox an agent asks the sandbox server for shows up here, and so does every Docker \
                 container."
            }
            Self::Vms => {
                "No virtual machine. One shows up here when an agent asks the sandbox server for a whole computer."
            }
            Self::Pc => "No model runtime runs. Ollama, llama.cpp and the like show up here once they are started.",
        }
    }

    /// Whether its things are read from the place the window calls `source`.
    fn reads(self, source: &str) -> bool {
        matches!(
            (self, source),
            (Self::Agents, "tern")
                | (Self::Containers, "docker" | "incus")
                | (Self::Vms, "incus")
                | (Self::Pc, "graphics cards")
        )
    }
}

/// How many cards the grid has in a row on a wall `width` wide, and how wide each is.
fn across(width: f32) -> (usize, f32) {
    let room = width - 2.0 * MARGIN;
    let count = (((room + GUTTER) / (CARD_LEAST + GUTTER)).floor() as usize).clamp(1, ACROSS_MOST);
    (count, ((room - GUTTER * (count as f32 - 1.0)) / count as f32).floor())
}

#[cfg(test)]
pub(super) fn across_for_test(width: f32) -> (usize, f32) {
    across(width)
}

impl App {
    /// Shows the tab that the thing `key` names is on, so that its card is in sight when its
    /// view opens.
    pub(super) fn show_tab_of(&mut self, key: &str) {
        if let Some(tab) = self.find(key).map(Tab::of) {
            self.tab = tab;
        }
    }

    /// Whether Tern is on this PC, as far as the window has seen: until it has looked, it says so.
    pub(super) fn sees_tern(&self) -> bool {
        let tern = self
            .sight
            .iter()
            .flat_map(|sight| &sight.sources)
            .find(|source| source.name == "tern");
        !tern.is_some_and(crate::model::SourceState::is_absent)
    }

    /// The wall, `width` wide; in a `short` window with fewer rows of what asks and a lower
    /// panel.
    pub(super) fn wall(&self, width: f32, short: bool) -> Column<'_, Message> {
        let sides = |top: f32| Padding::new(MARGIN).top(top).bottom(0);
        let mut page = Column::new().push(container(self.top_line(width)).padding(sides(look::S16)));
        if let Some(asks) = self.asking(width, short) {
            page = page.push(container(asks).padding(sides(look::S20)));
        }
        page = page.push(container(self.tab_bar(width)).padding(sides(look::S20)));
        // Room under the last card for the shadow it throws.
        let cards = scrollable(
            container(self.tab_page(width, short)).padding(Padding::new(MARGIN).top(look::S16).bottom(SECTION)),
        )
        .direction(look::scrollbar_over())
        .width(Fill)
        .height(Fill)
        .style(look::scroll(Tone::Ink));
        page.push(container(cards).height(Fill)).push(self.key(width))
    }

    /// The tabs, and at their right the readout that opens "This PC"; under them where the
    /// wall is too narrow for both in one line.
    fn tab_bar(&self, width: f32) -> Element<'_, Message> {
        let narrow = width < WIDE;
        let tabs = Row::with_children(Tab::BAR.map(|tab| self.tab_button(tab, narrow)))
            .spacing(look::S8)
            .align_y(Center);
        let Some(sight) = &self.sight else {
            return tabs.into();
        };
        let taken: f32 = Tab::BAR.iter().map(|tab| self.tab_width(*tab, narrow) + look::S8).sum();
        match self.readout(sight, width - 2.0 * MARGIN - taken - look::S8) {
            Some(readout) => row![tabs, space().width(Fill), readout].align_y(Center).into(),
            None => column![tabs]
                .push(self.readout(sight, f32::INFINITY))
                .spacing(look::S8)
                .into(),
        }
    }

    /// How many things `tab` holds, running or not: as many as it has cards.
    fn holds(&self, tab: Tab) -> usize {
        self.on_tab(tab).count()
    }

    /// One tab: its name, how many things it holds, and on a yellow plate how many of them
    /// ask or warn. The open one is filled, as the mode picked is at the foot.
    fn tab_button(&self, tab: Tab, narrow: bool) -> Element<'_, Message> {
        let on = self.tab == tab;
        let (ink, soft): (Tone, Tone) = match on {
            true => (self.mode.palette().wall.into(), self.mode.palette().wall.into()),
            false => (Tone::Ink, Tone::Soft),
        };
        let face = row![name(tab.words(narrow), ink), fact(self.holds(tab).to_string(), soft)]
            .push(self.calls(tab).map(plate))
            .spacing(look::S8)
            .align_y(Center);
        button(face)
            .padding([look::S4, look::S12])
            .style(look::switch(on))
            .on_press(Message::Tab(tab))
            .into()
    }

    /// How wide `tab_button` draws `tab`, about.
    fn tab_width(&self, tab: Tab, narrow: bool) -> f32 {
        let count = self.holds(tab).to_string().len();
        let plate = self.calls(tab).map_or(0.0, |words| {
            look::S8 + 2.0 * look::PLATE_PAD[1] + look::takes(words.len(), look::SMALL)
        });
        2.0 * look::S12
            + look::takes(tab.words(narrow).len(), look::BODY)
            + look::S8
            + look::takes(count, look::SMALL)
            + plate
    }

    pub(super) fn on_tab(&self, tab: Tab) -> impl Iterator<Item = &Item> {
        self.things().iter().filter(move |item| Tab::of(item) == tab)
    }

    /// What on `tab` calls for the person in front of the window, in a word or two: its open
    /// questions, else the warnings of its model runtimes and of the graphics cards.
    fn calls(&self, tab: Tab) -> Option<String> {
        let asks = self.questions().filter(|(item, _)| Tab::of(item) == tab).count();
        let spills = self.on_tab(tab).filter(|item| match &item.detail {
            Detail::Model { runtime, loaded, .. } => loaded
                .iter()
                .filter_map(|model| self.accepted.spill(runtime, model))
                .any(|spill| spill.warns()),
            _ => false,
        });
        let cards = self
            .sight
            .iter()
            .flat_map(|sight| &sight.meters)
            .filter(|meter| tab == Tab::Pc && meter.card_warning(24).is_some());
        match (asks, spills.count() + cards.count()) {
            (0, 0) => None,
            (0, 1) => Some("1 warns".to_owned()),
            (0, warns) => Some(format!("{warns} warn")),
            (1, _) => Some("1 asks".to_owned()),
            (asks, _) => Some(format!("{asks} ask")),
        }
    }

    /// The panel folded into the bar of the tabs: for the processor and each graphics card how
    /// busy it is now and how much of its memory is in use, in the panel's own colours and on
    /// its navy, raised like the panel. A click opens "This PC", where the panel is in full;
    /// while that is open the readout lies pressed in. `None` where `room` is too narrow even
    /// for how busy they are alone.
    fn readout<'a>(&'a self, sight: &'a Sight, room: f32) -> Option<Element<'a, Message>> {
        let calls = self.calls(Tab::Pc);
        let taken = 2.0 * look::S12
            + look::takes(Tab::Pc.words(false).len(), look::SMALL)
            + calls.as_ref().map_or(0.0, |words| {
                look::S16 + 2.0 * look::PLATE_PAD[1] + look::takes(words.len(), look::SMALL)
            });
        let readings = readings(sight, room - taken)?;
        let face = row![look::label(Tab::Pc.words(false)).color(ON_VIEW)]
            .extend(readings)
            .push(calls.map(plate))
            .spacing(look::S16)
            .align_y(Center);
        Some(match self.tab == Tab::Pc {
            // As tall as the raised one: the hollow's lips take three pixels, its rim one.
            true => look::sunk_floor(
                container(face)
                    .padding([5.0, look::S12])
                    .style(look::hollow(Square::Open)),
                Square::Open,
            ),
            false => {
                let face = button(face)
                    .padding([6.0, look::S12])
                    .style(look::gauge)
                    .on_press(Message::Tab(Tab::Pc));
                container(container(face).style(look::panel))
                    .padding(Padding::ZERO.top(1))
                    .style(look::panel_rim)
                    .into()
            }
        })
    }

    /// What asks, as rows that stay above the tabs whichever is open: who asks, what, since
    /// when and where it is answered, oldest first. Two rows at most (one in a `short`
    /// window), then how many more there are.
    fn asking(&self, width: f32, short: bool) -> Option<Element<'_, Message>> {
        let mut questions: Vec<(&Item, &Ask)> = self.questions().collect();
        if questions.is_empty() {
            return None;
        }
        questions.sort_by_key(|(_, ask)| ask.at);
        let shown = if short { ASKS_SHOWN_SHORT } else { ASKS_SHOWN };
        let asker = if width >= WIDE { ASKER } else { ASKER_NARROW };
        let room = width - 2.0 * MARGIN - 2.0 * PAD - asker - 2.0 * look::S16;
        let mut rows = Column::new().spacing(look::S8);
        for (item, ask) in questions.iter().take(shown) {
            let is_open = self.open_thing().is_some_and(|open| open.id == item.id);
            let square = if is_open { Square::Open } else { Square::Asks };
            let ink = Tone::Card(square);
            let asked = match look::span(self.now_secs().saturating_sub(ask.at)) {
                ago if ago.starts_with("under") => "asked just now".to_owned(),
                ago => format!("asked {ago} ago"),
            };
            let place = match &item.detail {
                _ if matches!(ask.prompt, Prompt::Rule { .. }) => format!("{asked}, answer it here"),
                Detail::Agent { worker: Some(_), .. } => format!("{asked}, answer it here"),
                _ => format!("{asked}, answer it in {}", item.started_by),
            };
            // The question keeps at least a third of the room; where it is answered gets the rest.
            let place = cut(&place, look::fits(room * 2.0 / 3.0, look::SMALL));
            let words_room = room - look::takes(place.chars().count(), look::SMALL);
            let named = card_name(
                &item.name,
                square,
                asker + 2.0 * PAD,
                1.0,
                None,
                self.sprite_for(item).map(|(kind, _)| {
                    (
                        kind,
                        self.mode,
                        self.studio.style == crate::studio::sim::StudioStyle::Clay3d,
                    )
                }),
            );
            let line = row![
                container(named).width(asker),
                look::status(cut(&self.headline(item, ask), look::fits(words_room, look::SMALL)), ink),
                space().width(Fill),
                fact(place, ink),
            ]
            .spacing(look::S16)
            .align_y(Center);
            rows = rows.push(crate::wall_clay::monitor_card(
                column![line],
                square,
                self.mode,
                Message::Open(Open::Thing(item.id.clone())),
            ));
        }
        if questions.len() > shown {
            let more = questions.len() - shown;
            rows = rows.push(fact(format!("And {more} more: press n for the next one."), Tone::Soft));
        }
        Some(column![name("Asks you", Tone::Ink), rows].spacing(look::S8).into())
    }

    /// What the open tab holds: its cards, or what it says while it holds none; on "This PC"
    /// the panel, and under it the model runtimes. Under the line that says how far the tab's
    /// things are kept apart, what it cannot show: a program it reads from that is not on this
    /// PC, or one that did not answer.
    fn tab_page(&self, width: f32, short: bool) -> Element<'_, Message> {
        let (count, column_width) = across(width);
        let Some(sight) = &self.sight else {
            return Column::new().into();
        };
        let nothing = || fact(self.tab.nothing(), Tone::Soft).wrapping(Wrapping::Word);
        let heard = self.heard(self.tab);
        if self.tab == Tab::Pc {
            let runtimes: Vec<&Item> = self.on_tab(Tab::Pc).collect();
            let mut page = column![self.panel(sight, short, width)];
            if let Some(heard) = heard {
                page = page.push(space().height(look::S16)).push(heard);
            }
            let page = page
                .push(space().height(SECTION))
                .push(headed(
                    "Model runtimes",
                    "the programs that keep language models loaded".to_owned(),
                ))
                .push(space().height(look::S16));
            return match runtimes.is_empty() {
                true => page.push(nothing()).into(),
                false => page.push(self.grid(runtimes, count, column_width, true)).into(),
            };
        }
        // An agent that ended by itself is news, and stays among the agents; a container or a
        // virtual machine that does not run steps back, under the ones that do.
        let (first, rest): (Vec<&Item>, Vec<&Item>) = self
            .on_tab(self.tab)
            .partition(|item| self.tab == Tab::Agents || item.running);
        if first.is_empty() && rest.is_empty() {
            return column![].push(heard).push(nothing()).spacing(look::S16).into();
        }
        // In a short window the line that says how far these are kept apart gives its room to
        // the cards.
        let mut page = match short {
            true => Column::new(),
            false => column![fact(self.tab.explanation(), Tone::Soft)],
        };
        page = page.push(heard);
        page = page.push(space().height(look::S16));
        page = match first.is_empty() {
            true => page.push(fact("None of them runs.", Tone::Soft)),
            false => page.push(self.grid(first, count, column_width, true)),
        };
        if !rest.is_empty() {
            page = page
                .push(space().height(SECTION))
                .push(headed("Not running", format!("{} kept on this PC", rest.len())))
                .push(space().height(look::S16))
                .push(self.grid(rest, count, column_width, false));
        }
        page.into()
    }

    /// What `tab` says of the programs its things are read from: one that is not on this PC,
    /// one that has not been started, and one that did not answer, with why. `None` when each
    /// answered.
    fn heard(&self, tab: Tab) -> Option<Column<'_, Message>> {
        let sources = self.sight.iter().flat_map(|sight| &sight.sources);
        let lines: Vec<Element<'_, Message>> = sources
            .filter(|source| tab.reads(source.name))
            .filter_map(|source| match source.failed() {
                Some(why) => Some(format!("{} did not answer: {why}", capital(&said(source.name)))),
                None if source.is_absent() => absent(source.name).map(str::to_owned),
                None if source.is_stopped() => stopped(source.name).map(str::to_owned),
                None => None,
            })
            .map(|line| fact(line, Tone::Soft).wrapping(Wrapping::Word).into())
            .collect();
        (!lines.is_empty()).then(|| Column::with_children(lines))
    }

    /// `items` as cards, `count` in a row, each `column_width` wide.
    fn grid<'a>(&'a self, items: Vec<&'a Item>, count: usize, column_width: f32, even: bool) -> Element<'a, Message> {
        let mut rows = Column::new().spacing(GUTTER);
        for row in items.chunks(count) {
            let cards = row.iter().map(|item| {
                container(self.thing(item, column_width, even))
                    .width(column_width)
                    .into()
            });
            rows = rows.push(Row::with_children(cards).spacing(GUTTER));
        }
        rows.into()
    }
}

/// A reading for the processor and each graphics card, "CPU 1% · 14.6 GB", after a square of
/// its colour; without the memory where `room` is too narrow for it, and `None` where it is
/// too narrow for that too.
fn readings<'a>(sight: &'a Sight, room: f32) -> Option<Vec<Element<'a, Message>>> {
    let reading = |trace: &Trace, with_memory: bool| {
        let which = match trace.card {
            Some(index) => format!("Card {index}"),
            None => "CPU".to_owned(),
        };
        let busy = trace
            .percent
            .last()
            .map_or_else(|| "…".to_owned(), |busy| format!("{busy}%"));
        let gauge = trace.card.map_or(Gauge::Ram, Gauge::Card);
        let memory = sight.meters.iter().find(|meter| meter.gauge == gauge);
        match memory.filter(|_| with_memory) {
            Some(meter) => format!("{which} {busy} · {}", look::memory(meter.used_mib)),
            None => format!("{which} {busy}"),
        }
    };
    let takes = |with_memory: bool| -> f32 {
        let entry =
            |trace| look::S12 + look::S8 + look::takes(reading(trace, with_memory).chars().count(), look::SMALL);
        sight.busy.iter().map(entry).sum::<f32>() + look::S16 * sight.busy.len() as f32
    };
    let with_memory = takes(true) <= room;
    if !with_memory && takes(false) > room {
        return None;
    }
    let entries = sight.busy.iter().map(|trace| {
        row![
            look::chip(look::trace_colour(trace.card)),
            fact(reading(trace, with_memory), ON_VIEW)
        ]
        .spacing(look::S8)
        .align_y(Center)
        .into()
    });
    Some(entries.collect())
}

/// The name of a part of a tab, and beside it, in the softer ink, what it holds.
fn headed<'a>(words: &'static str, soft: String) -> Element<'a, Message> {
    row![name(words, Tone::Ink), fact(soft, Tone::Soft)]
        .spacing(look::S12)
        .align_y(iced::Alignment::End)
        .into()
}

/// A place the window reads from, in words: "Docker", "the graphics cards".
pub(super) fn said(source: &str) -> String {
    match source {
        "tern" => "Tern".to_owned(),
        "incus" => "Incus".to_owned(),
        "docker" => "Docker".to_owned(),
        other => format!("the {other}"),
    }
}

/// `words` with its first letter a capital.
fn capital(words: &str) -> String {
    let mut letters = words.chars();
    letters
        .next()
        .map_or_else(String::new, |first| first.to_uppercase().chain(letters).collect())
}

/// What a tab says of a program it reads from that is not on this PC; nothing of Tern, which
/// only names the tabs agents run in.
fn absent(source: &str) -> Option<&'static str> {
    match source {
        "incus" => Some("Incus is not installed: Heron's sandboxes and virtual machines need it."),
        "docker" => Some("Docker is not installed."),
        "graphics cards" => {
            Some("nvidia-smi is not installed: Heron reads graphics cards with NVIDIA's own tool only.")
        }
        _ => None,
    }
}

/// What a tab says of a program it reads from that has not been started, when Heron leaves
/// it so.
fn stopped(source: &str) -> Option<&'static str> {
    (source == "docker")
        .then_some("Docker is not running. Heron does not start it: its containers show up here once it runs.")
}

/// A count on a yellow plate, on a tab: yellow asks for your eye, as on the card of what asks.
fn plate<'a>(words: String) -> Element<'a, Message> {
    let face = container(fact(words, Tone::Card(Square::Asks)))
        .padding(look::PLATE_PAD)
        .style(look::plate(Square::Asks));
    container(face)
        .padding(Padding::ZERO.top(1))
        .style(look::plate_rim(Square::Asks))
        .into()
}
