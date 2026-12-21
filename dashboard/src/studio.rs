//! Heron Studio: a toggled full-window 1980s Japanese anime studio with a live CCTV
//! blob-tracking overlay, a focus lens (the room drawn again, twice as large, around the
//! agent the camera follows), living idle breakroom routines and 12 mascot- and
//! element-inspired pixel sprites. The picture runs from edge to edge of the window under one
//! dark bar ("Viewfinder"); a readout lies over its foot while an agent asks something, with
//! the answers one click gives, or while the camera is kept on one, with what that one does.
//! In a window much taller than the room the picture lies right under the bar, and the readout
//! and a list of the desks take the room under it.

pub mod clay;
mod overlay;
#[cfg(test)]
pub(crate) mod pictures;
pub mod room;
pub mod scene;
pub mod sim;
pub mod sprites;
use std::{borrow::Cow, collections::HashMap};

use iced::{
    Center, Color, Element, Fill, Padding, Point, Rectangle, Shadow, Size, Theme, Vector, border,
    widget::{
        Column, Row, button, canvas, column, container, image, opaque, pin, row, scrollable, space, stack,
        text::Wrapping, themer,
    },
};

use crate::{
    app::{Message, Open},
    look::{self, Mode, Press, Tone, cut, fact, title, typed},
    model::{Ask, Detail, Item},
    prose,
    settings::{SkyPhase, SolarBlend},
    sources::omp::Words,
    studio::{
        room::DESKS,
        scene::{AgentView, HardwareView, Portrait, Scene, clay_stage, viewport},
        sim::{Activity, State, StudioStyle, TrackingMode, display_folder, short_id},
        sprites::{Pose, SpriteKind},
    },
    view::{Seen, Want},
};

/// Actions generated inside the full-window Studio view.
#[derive(Clone, PartialEq, Debug)]
pub enum Act {
    /// One ~300 ms living-office animation step.
    Step,
    /// One ~60 ms frame of it, sent in place of steps while a sprite is walking.
    Frame,
    /// One ~35 ms RPG typewriter reveal tick (only active while text is typing).
    Type,
    /// User clicked a desk or a roaming mascot on the CCTV canvas, or a name in the row of who
    /// sits where: the camera stays on that one, or lets go of it if it was on it already.
    Lock(String),
    /// User clicked `Full room`, or pressed Escape while the camera was kept on someone.
    Unlock,
    /// User clicked `Next desk`.
    CycleFocus,
    /// User clicked `View`: shows or hides the switches and the row of who sits where.
    ToggleView,
    /// User switched the CCTV tracking overlay mode.
    Tracking(TrackingMode),
    /// User switched between 3D Clay and Pixel visual styles.
    Style(sim::StudioStyle),
    /// User toggled the YOLO prop Easter-egg tags (shown in `TrackingMode::All`).
    ToggleYoloProps,
    /// User toggled CRT scanlines.
    ToggleScanlines,
    /// User explicitly pinned Studio's sky phase (`Day` / `Sunset` / `Night`), stopping Studio sky auto-sync.
    SetSky(SkyPhase),
}

/// Strips Markdown syntax, collapses newlines/whitespace, and truncates cleanly to `limit` chars.
fn clean_dialogue_line(raw: &str, limit: usize) -> String {
    let plain = prose::plain(raw);
    let collapsed: String = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    cut(&collapsed, limit)
}

/// Builds the live dialogue string for the agent the camera is kept on: its latest thinking
/// summary while active, then its last reply / breakroom status while waiting. A question it
/// asks is not typed out: the readout shows that whole (`Question`).
pub fn dialogue_for(item: &Item, activity: Activity, words: Option<&Words>) -> (String, String) {
    let Detail::Agent { last_deed, worker, .. } = &item.detail else {
        return (item.id.clone(), String::new());
    };
    if activity.is_active() {
        if let Some(thought) = words
            .and_then(|w| w.thought.as_deref())
            .map(|t| clean_dialogue_line(t, 240))
            .filter(|t| !t.is_empty())
        {
            return (format!("{}:thought", item.id), thought);
        }
        if let Some(deed) = last_deed
            .as_deref()
            .map(|d| clean_dialogue_line(&look::short_path(d), 220))
            .filter(|d| !d.is_empty())
        {
            return (format!("{}:deed", item.id), format!("Running {deed}…"));
        }
        if let Some(task) = worker
            .as_ref()
            .map(|w| clean_dialogue_line(&w.task, 240))
            .filter(|t| !t.is_empty())
        {
            return (format!("{}:task", item.id), task);
        }
        return (
            format!("{}:work", item.id),
            format!("Working on {}…", clean_dialogue_line(&item.name, 200)),
        );
    }
    if let Some(said) = words
        .and_then(|w| w.said.as_deref())
        .or_else(|| worker.as_ref().and_then(|w| w.said.as_deref()))
        .and_then(|text| text.lines().map(prose::plain).find(|line| !line.is_empty()))
    {
        return (format!("{}:said", item.id), cut(&said, 240));
    }
    if let Some(thought) = words
        .and_then(|w| w.thought.as_deref())
        .map(|t| clean_dialogue_line(t, 240))
        .filter(|t| !t.is_empty())
    {
        return (format!("{}:thought", item.id), thought);
    }
    (
        format!("{}:idle", item.id),
        format!(
            "Taking a breather between turns on {}.",
            clean_dialogue_line(&item.name, 180)
        ),
    )
}

/// What an agent last said and thought, read from its session file while a view watches it.
fn words_of<'a>(seen: &'a HashMap<Want, Seen>, item: &Item) -> Option<&'a Words> {
    let Detail::Agent {
        session_file: Some(file),
        ..
    } = &item.detail
    else {
        return None;
    };
    match seen.get(&Want::Session {
        session_file: file.clone(),
    }) {
        Some(Seen::Session { words, .. }) => Some(words),
        _ => None,
    }
}

/// The model an agent runs on: what its session says, else what Heron told it to use.
fn model_of<'a>(seen: &'a HashMap<Want, Seen>, item: &'a Item) -> Option<&'a str> {
    let Detail::Agent { worker, .. } = &item.detail else {
        return None;
    };
    words_of(seen, item)
        .and_then(|w| w.model.as_deref())
        .or_else(|| worker.as_ref().and_then(|w| w.model.as_deref()))
}

/// One frame of the living office for the CCTV canvas: every seated or roaming agent, the
/// hardware corner, and who the camera follows.
fn scene(state: &State, solar: SolarBlend, items: &[Item], seen: &HashMap<Want, Seen>) -> Scene {
    // Detect real running sandboxes & local model runtimes for the right-side hardware corner.
    let sandbox_item = items
        .iter()
        .find(|item| item.running && matches!(item.detail, Detail::Incus { .. } | Detail::Docker { .. }));
    let local_item = items
        .iter()
        .find(|item| item.running && matches!(item.detail, Detail::Model { .. }));
    let hardware = HardwareView {
        sandbox_label: sandbox_item.map(|item| cut(&item.name, 14)),
        sandbox_active: sandbox_item.is_some_and(|item| item.active),
        local_label: local_item.map(|item| match &item.detail {
            Detail::Model { runtime, loaded, .. } => match loaded.first() {
                Some(model) => format!("{} // {}", runtime.to_ascii_uppercase(), cut(&model.name, 12)),
                None => runtime.to_ascii_uppercase(),
            },
            _ => "LOCAL".to_owned(),
        }),
        local_detail: local_item.and_then(|item| {
            let mib = item.uses.gpu_mib.or(item.uses.memory_mib)?;
            Some(look::memory(mib))
        }),
    };

    let agents: Vec<AgentView> = state
        .actors
        .iter()
        .filter_map(|actor| {
            let item = items.iter().find(|item| item.id == actor.item_id)?;
            let Detail::Agent { harness, .. } = &item.detail else {
                return None;
            };
            let activity = Activity::of(item);
            let sprite = SpriteKind::for_agent(harness, model_of(seen, item));
            let owns_sandbox = items.iter().any(|other| {
                other.running
                    && matches!(other.detail, Detail::Incus { .. } | Detail::Docker { .. })
                    && other.owner.as_deref() == Some(item.id.as_str())
            });
            let uses_local_model = sprite == SpriteKind::Local;
            Some(AgentView {
                id: item.id.clone(),
                short_id: short_id(item),
                desk: actor.desk,
                sprite,
                activity,
                routine: actor.routine,
                x: actor.x,
                y: actor.y,
                at_desk: actor.is_at_desk(),
                walking: !actor.waypoints.is_empty(),
                flip: actor.faces_right,
                facing: actor.facing,
                stride_phase: actor.stride_phase,
                clock: if actor.pose(activity) == Pose::Walking {
                    state.stride()
                } else {
                    state.tick
                },
                stepped_out: actor.is_stepped_out(activity),
                pose: actor.pose(activity),
                carry: actor.carrying,
                status_tag: actor.status_tag(activity),
                owns_sandbox,
                uses_local_model,
            })
        })
        .collect();

    Scene {
        clay: state.style == StudioStyle::Clay3d,
        solar,
        tracking: state.tracking,
        yolo_props: state.yolo_props,
        scanlines: state.scanlines,
        tick: state.tick,
        primary_id: state.primary_id(items),
        agents,
        hardware,
        covered: None,
        door_open: state.door_open,
        vending_active: state.vending_active,
        cooler_active: state.cooler_active,
    }
}

/// What Studio's readout shows of an open question: its words, and what one click answers.
pub struct Question {
    /// The question as it was asked: all of it, however many lines.
    pub headline: String,
    /// What it would run or change, in the asker's words: all of it too.
    pub detail: Option<String>,
    /// The answers one click could give, each with what it sends: none for a question that
    /// takes more than a click, or one that is answered in a terminal. The readout offers them
    /// only while the whole question can be read on it.
    pub answers: Vec<(String, Message)>,
    /// Said in place of the answers, once one is on its way.
    pub note: Option<&'static str>,
}

/// How tall the bar over the picture is.
const HEADER: f32 = 68.0;
/// The row of switches that `View` opens under the bar, in a window too narrow for them in
/// the bar itself: a button's 32, and 12 below it.
const TOOLS: f32 = 44.0;
/// How wide the window is at least for those switches to lie in the bar, beside its words.
const SWITCHES_IN_BAR: f32 = 1120.0;
/// The row of who sits where that `View` opens under the picture: 48 tall names, 8 around.
const CREW: f32 = 64.0;
/// The readout over the foot of the picture: how wide it gets at most, and how tall it is.
const READOUT: Size = Size::new(800.0, 96.0);
/// The longest line, in bytes, that the readout measures to see whether it fits: at its widest
/// it holds under a hundred letters.
const MOST_MEASURED: usize = 512;
/// The side of the square a mascot's portrait lies in.
const PORTRAIT: f32 = 64.0;
/// A line of the list of desks under the picture in a tall window: two lines of words, 8 around.
const DESK_LINE: f32 = 56.0;
/// How wide a line of that list keeps for who sits at the desk and what it does.
const DESK_WHO: f32 = 200.0;
/// How wide that list, and the readout over it, get at most.
const LIST_MOST: f32 = 1280.0;
/// How much of a window's height the picture must leave free for the list to take its place
/// under it: room for the readout and two desks. With less, the picture stays in the middle.
const LIST_LEAST: f32 = 240.0;

/// What is left of a window `size` large for the picture, under the bar and between what
/// `View` has opened.
fn stage_size(size: Size, tools: bool, crew: bool) -> Size {
    let taken = HEADER + if tools { TOOLS } else { 0.0 } + if crew { CREW } else { 0.0 };
    Size::new(size.width, (size.height - taken).max(0.0))
}

/// How tall the picture is where it lies right under the bar with the desks listed under it:
/// in a window that leaves `under_bar` for both and is so much taller than the room that the
/// list has its place there. `None` in any other window, where the picture has it all.
fn picture_over_list(under_bar: Size, clay: bool) -> Option<f32> {
    let room = viewport(under_bar, clay).rect.height;
    (under_bar.height - room >= LIST_LEAST).then_some(room)
}

/// What an agent is doing, in the words of the row and the list of who sits where.
fn doing(activity: Activity) -> &'static str {
    match activity {
        Activity::Asking => "Asks you",
        Activity::Working => "Working",
        Activity::Thinking => "Thinking",
        Activity::Waiting => "On break",
    }
}

/// Where the readout lies on a picture `stage` large: over its foot, in the middle of what
/// the focus lens leaves free there, so that neither covers the other.
fn readout_place(scene: &Scene, stage: Size) -> Rectangle {
    let view = viewport(stage, scene.clay);
    let (mut from, mut to) = (look::S16, stage.width - look::S16);
    if let Some(lens) = scene.focused().map(|agent| overlay::Lens::of(agent, &view).outer) {
        if lens.center_x() > stage.width * 0.5 {
            to = to.min(lens.x - look::S8);
        } else {
            from = from.max(lens.x + lens.width + look::S8);
        }
    }
    let width = (to - from).min(READOUT.width);
    Rectangle::new(
        Point::new(
            (from + (to - from - width) * 0.5).round(),
            stage.height - READOUT.height - look::S16,
        ),
        Size::new(width.round(), READOUT.height),
    )
}

/// Renders the full-window Studio view: one dark bar, the live 1980s CCTV canvas from edge to
/// edge under it, and the readout over the canvas's foot; in a window much taller than the
/// room, the canvas right under the bar, then the readout and the list of desks. Dark in both
/// modes, like the room behind a camera's monitor: every style in it asks the dark theme.
#[allow(clippy::too_many_arguments)]
pub fn view<'a>(
    state: &'a State,
    solar: SolarBlend,
    sky_auto: bool,
    items: &'a [Item],
    seen: &'a HashMap<Want, Seen>,
    icon: image::Handle,
    question: impl Fn(&Item, &Ask) -> Question,
    size: Size,
) -> Element<'a, Message> {
    let mut scene = scene(state, solar, items, seen);
    let agents = &scene.agents;
    let mode = solar.pixel_mode();
    let clay = state.style == StudioStyle::Clay3d;
    // Who the readout is about: whoever asks, the one whose question stands there already
    // before the others; with no question, the one the camera is kept on.
    let pinned = state
        .locked
        .as_deref()
        .and_then(|id| agents.iter().find(|agent| agent.id == id));
    let asks = |agent: &&AgentView| agent.activity == Activity::Asking;
    let asker = state
        .asker()
        .and_then(|id| agents.iter().find(|agent| agent.id == id))
        .filter(asks)
        .or_else(|| pinned.filter(asks))
        .or_else(|| agents.iter().filter(asks).min_by_key(|agent| agent.desk));

    // ---- What `View` opens: the camera's switches, in the bar where it is wide enough for
    // them beside its words, else in a row of their own under it… ----
    let in_bar = size.width >= SWITCHES_IN_BAR;
    let tools = state.expanded.then(|| {
        let mut tools = Row::new().spacing(look::S4).align_y(Center);
        tools = tools.push(fact("Tracking", Tone::Soft)).push(space().width(look::S4));
        for tracking in TrackingMode::ALL {
            tools = tools.push(switch(
                tracking.label(),
                state.tracking == tracking,
                Some(Message::Studio(Act::Tracking(tracking))),
            ));
        }
        tools = tools.push(space().width(if in_bar { look::S12.into() } else { Fill }));
        if state.tracking == TrackingMode::All {
            tools = tools.push(switch(
                "YOLO props",
                state.yolo_props,
                Some(Message::Studio(Act::ToggleYoloProps)),
            ));
        }
        tools
            .push(switch(
                "Scanlines",
                state.scanlines,
                Some(Message::Studio(Act::ToggleScanlines)),
            ))
            .push(switch(
                "Auto",
                sky_auto,
                Some(Message::Settings(crate::settings::Act::ToggleStudioSky)),
            ))
            .push(switch(
                solar.phase_label(),
                !sky_auto,
                Some(Message::Studio(Act::SetSky(solar.nearest_phase().next()))),
            ))
    });
    let (tools_in_bar, tools_under) = if in_bar { (tools, None) } else { (None, tools) };
    let tools_under = tools_under.map(|tools| {
        container(tools)
            .padding(Padding::ZERO.left(look::S16).right(look::S16))
            .height(TOOLS)
    });

    // ---- The bar: what this is, what goes on in it, and the ways out of it ----
    let active = agents.iter().filter(|agent| agent.activity.is_active()).count();
    // Beside the switches there is room for the count only.
    let hint = |hint: &str| {
        if tools_in_bar.is_some() {
            String::new()
        } else {
            format!(" · {hint}")
        }
    };
    let status: Element<'a, Message> = match (asker, agents.len(), active) {
        // The colour of what asks is a square beside the words, as in the wall's key.
        (Some(agent), ..) => row![
            look::chip(look::YELLOW),
            fact(format!("{} asks you", agent.sprite.display_name()), Tone::Soft)
        ]
        .spacing(look::S8)
        .align_y(Center)
        .into(),
        (None, 0, _) => fact(
            format!("Quiet studio{}", hint("start an agent to see it take a desk")),
            Tone::Soft,
        )
        .into(),
        (None, n, 0) => fact(
            format!("{n} on break{}", hint("select a desk to follow it")),
            Tone::Soft,
        )
        .into(),
        (None, n, a) => fact(
            format!("{n} in studio · {a} active{}", hint("select a desk to follow it")),
            Tone::Soft,
        )
        .into(),
    };
    let header = container(
        row![
            image(icon).width(40).height(40),
            container(column![title("Studio", Tone::Ink), status])
                .width(Fill)
                .clip(true),
            tools_in_bar,
            // A button only while the camera is kept on a desk, which it lets go of; else
            // the same words lie flat in the bar, in its place.
            match pinned {
                Some(_) => crate::app::press("Full room", Press::Second, Message::Studio(Act::Unlock)),
                None => container(
                    button(look::label("Full room"))
                        .padding([6.0, look::S16])
                        .style(look::switch(false))
                )
                .padding(Padding::ZERO.top(1))
                .into(),
            },
            switch("View", state.expanded, Some(Message::Studio(Act::ToggleView))),
            crate::app::press("Close", Press::Second, Message::Close),
        ]
        .spacing(look::S12)
        .align_y(Center),
    )
    .padding([0.0, look::S16])
    .height(HEADER)
    .align_y(Center);

    // ---- A window much taller than the room: the picture lies right under the bar, and
    // what it leaves free under itself goes to the readout and a list of the desks ----
    let tall = (!agents.is_empty())
        .then(|| picture_over_list(stage_size(size, tools_under.is_some(), false), clay))
        .flatten();

    // ---- …and under the picture who sits where, each a way to keep the camera on it: a
    // row that `View` opens, where the list of desks is not there all the time ----
    let crew = (state.expanded && !agents.is_empty() && tall.is_none()).then(|| {
        let mut seated: Vec<&AgentView> = agents.iter().collect();
        seated.sort_by_key(|agent| agent.desk);
        let mut crew = Row::new().spacing(look::S8);
        for agent in seated {
            let kept = pinned.is_some_and(|pinned| pinned.id == agent.id);
            let asking = agent.activity == Activity::Asking;
            let face = canvas(Portrait {
                kind: agent.sprite,
                mode,
                clay,
                tick: 0,
                pose: agent.pose,
                carry: agent.carry,
            })
            .width(40)
            .height(32);
            let words = column![
                look::label(agent.sprite.display_name()).wrapping(Wrapping::None),
                look::linked(format!(
                    "Desk {} · {}",
                    agent.desk % DESKS.len() + 1,
                    doing(agent.activity)
                ))
                .wrapping(Wrapping::None),
            ];
            crew = crew.push(
                button(
                    row![face, container(words).width(Fill).clip(true)]
                        .spacing(look::S8)
                        .align_y(Center),
                )
                .padding([look::S4, look::S8])
                .width(Fill)
                // Yellow while it asks, as its card on the wall is.
                .style(move |theme, status| match asking {
                    true => look::press(Press::Go)(theme, status),
                    false => look::switch(kept)(theme, status),
                })
                .on_press(Message::Studio(Act::Lock(agent.id.clone()))),
            );
        }
        container(crew).padding([look::S8, look::S16]).height(CREW)
    });

    // ---- The readout: over the picture's foot, laid where the lens is not, and the picture
    // told what it covers; under the picture in a tall window, as wide as the list ----
    let about = asker
        .or(pinned)
        .and_then(|agent| Some((agent, items.iter().find(|item| item.id == agent.id)?)));
    let list_width = (size.width - 2.0 * look::S16).clamp(0.0, LIST_MOST);
    let place = match tall {
        Some(_) => None,
        None => about.map(|_| readout_place(&scene, stage_size(size, tools_under.is_some(), crew.is_some()))),
    };
    let card = about.map(|(agent, item)| {
        readout(
            state,
            mode,
            agent,
            item,
            words_of(seen, item),
            agents.len() > 1,
            &question,
            place.map_or(list_width, |place| place.width),
        )
    });
    let list = tall.map(|_| desk_list(agents, pinned, items, seen, mode, clay, &question, list_width));
    scene.covered = place;

    // ---- The CCTV canvas (layered 3D Clay stack or classic 320x180 Pixel canvas) ----
    let picture: Element<'a, Message> = match state.style {
        StudioStyle::Clay3d => clay_stage(scene).map(Message::Studio),
        StudioStyle::Pixel => Element::from(canvas(scene).width(Fill).height(Fill)).map(Message::Studio),
    };
    let page = match tall {
        Some(room) => {
            let under = Column::new().spacing(look::S12).width(list_width).push(card).push(list);
            column![header]
                .push(tools_under)
                .push(container(picture).width(Fill).height(room))
                .push(container(under).center_x(Fill).padding([look::S12, look::S16]))
        }
        None => {
            let stage: Element<'a, Message> = match (place, card) {
                // A click on the readout is not a click on the desk under it.
                (Some(place), Some(card)) => stack![picture, pin(opaque(card)).x(place.x).y(place.y)]
                    .width(Fill)
                    .height(Fill)
                    .into(),
                _ => picture,
            };
            column![header].push(tools_under).push(stage).push(crew)
        }
    };
    themer(
        Some(look::theme(Mode::Dark)),
        container(page).width(Fill).height(Fill).style(shell),
    )
    .into()
}

/// The desks listed under the picture in a tall window, `width` wide, a line each: who sits
/// there and what it does, then the last it said or the question it waits on. A line keeps the
/// camera on its desk, as a click on the desk does.
#[allow(clippy::too_many_arguments)]
fn desk_list<'a>(
    agents: &[AgentView],
    pinned: Option<&AgentView>,
    items: &[Item],
    seen: &HashMap<Want, Seen>,
    mode: Mode,
    clay: bool,
    question: &impl Fn(&Item, &Ask) -> Question,
    width: f32,
) -> Element<'a, Message> {
    // What the last words get: the line without the card's and its own padding, the mascot,
    // who it is, what parts them, and the scroll bar's room.
    let room = (width - 4.0 * look::S8 - 40.0 - DESK_WHO - 2.0 * look::S12 - look::SCROLLBAR_ROOM).max(0.0);
    let mut seated: Vec<&AgentView> = agents.iter().collect();
    seated.sort_by_key(|agent| agent.desk);
    let mut lines = Column::new().spacing(look::S4);
    for agent in seated {
        let kept = pinned.is_some_and(|pinned| pinned.id == agent.id);
        let item = items.iter().find(|item| item.id == agent.id);
        let asked = match item.map(|item| &item.detail) {
            Some(Detail::Agent { asks, .. }) if agent.activity == Activity::Asking => asks.first(),
            _ => None,
        };
        let face = canvas(Portrait {
            kind: agent.sprite,
            mode,
            clay,
            tick: 0,
            pose: agent.pose,
            carry: agent.carry,
        })
        .width(40)
        .height(32);
        let mut who = Row::new().spacing(look::S8).align_y(Center);
        if agent.activity == Activity::Asking {
            who = who.push(look::chip(look::YELLOW));
        }
        who = who.push(look::status(agent.sprite.display_name(), Tone::Ink).wrapping(Wrapping::None));
        // What is kept in the camera is read in the ink, the rest of the list in the softer one.
        let tone = if kept { Tone::Ink } else { Tone::Soft };
        let desk = fact(
            format!("Desk {} · {}", agent.desk % DESKS.len() + 1, doing(agent.activity)),
            tone,
        )
        .wrapping(Wrapping::None);
        // The question it waits on, its first line as far as that fits; else up to two lines
        // of what it last did, thought or said.
        let last: Element<'a, Message> = match (item, asked) {
            (Some(item), Some(ask)) => {
                let Question { headline, .. } = question(item, ask);
                let drawn = look::drawable(match headline.trim() {
                    "" => "Waiting for your answer.",
                    words => words,
                });
                look::ordered_fact(cut(first_line(&drawn).0, look::fits(room, look::SMALL)), Tone::Ink)
                    .wrapping(Wrapping::None)
                    .into()
            }
            (Some(item), None) => {
                let words = dialogue_for(item, agent.activity, words_of(seen, item)).1;
                let letters = (2 * look::fits_typed(room)).saturating_sub(2);
                container(typed(cut(&words, letters), tone).wrapping(Wrapping::WordOrGlyph))
                    .max_height(2.0 * look::SMALL_LINE)
                    .into()
            }
            (None, _) => space().into(),
        };
        lines = lines.push(
            button(
                row![
                    face,
                    container(column![who, desk]).width(DESK_WHO).clip(true),
                    container(last).width(Fill).clip(true),
                ]
                .spacing(look::S12)
                .align_y(Center),
            )
            .padding(look::S8)
            .width(Fill)
            .height(DESK_LINE)
            .style(desk_line(kept))
            .on_press(Message::Studio(Act::Lock(agent.id.clone()))),
        );
    }
    container(
        scrollable(lines)
            .direction(look::scrollbar())
            .style(look::scroll(Tone::Soft)),
    )
    .padding(look::S8)
    .width(width)
    .style(readout_card)
    .into()
}

/// The readout about `agent`, `width` wide: the question it waits on with the answers one
/// click gives, else what it does and thinks while the camera is kept on it.
#[allow(clippy::too_many_arguments)]
fn readout<'a>(
    state: &'a State,
    mode: Mode,
    agent: &AgentView,
    item: &'a Item,
    words: Option<&Words>,
    others: bool,
    question: &impl Fn(&Item, &Ask) -> Question,
    width: f32,
) -> Element<'a, Message> {
    let (asked, folder, deed) = match &item.detail {
        Detail::Agent {
            asks,
            folder,
            last_deed,
            ..
        } => (asks.first(), folder.as_deref(), last_deed.as_deref()),
        _ => (None, None, None),
    };
    let open_view = Message::Open(Open::Thing(item.id.clone()));
    let name = agent.sprite.display_name();
    let desk = format!("Desk {}", agent.desk % DESKS.len() + 1);
    // How wide a button with these words on it is, measured, with what parts it from the next.
    let button_takes =
        |words: &str, pad: f32| look::width_of(words, look::SMALL, look::HEAD).ceil() + 2.0 * pad + look::S8;
    // What the words get: the readout without its padding, the portrait, the mark of what
    // asks, the buttons, and what parts them.
    let room =
        |buttons: f32, mark: f32| (width - 2.0 * look::S12 - PORTRAIT - 2.0 * look::S12 - mark - buttons).max(0.0);

    let mut controls = Row::new().spacing(look::S8).align_y(Center);
    let (who, facts, body, mark, room): (String, [Option<String>; 2], Element<'a, Message>, f32, f32) = match asked {
        Some(ask) => {
            let Question {
                headline,
                detail,
                answers,
                note,
            } = question(item, ask);
            // It has just come: a click now may be meant for what stood there before.
            let note = note.or_else(|| state.settling().then_some("A new question."));
            let mark = look::S4 + look::S12;
            // The readout has one line for the question and one for what it would run. Each
            // is the first line of its text as plain text draws it (`drawable` ends a line at
            // every mark that ends one); `more` says that lines follow which it does not show.
            let headline = look::drawable(match headline.trim() {
                "" => "Waiting for your answer.",
                words => words,
            });
            let (headline, headline_more) = first_line(&headline);
            let detail = detail
                .as_deref()
                .map(str::trim)
                .filter(|detail| !detail.is_empty())
                .map(look::drawable);
            let detail = detail.as_deref().map(first_line);
            // One click answers only a question that is all there to be read: no line of it
            // left out, each line no wider than its room as it is drawn (measured, in the order
            // it runs), beside answers of one line each. Whatever else is asked, like whatever
            // takes more than a click, is answered in the agent's own view: a yes to words
            // that were cut off is a yes to something nobody read.
            let drawn_width = |words: &str, size: f32, font| look::width_of(&look::in_order(words), size, font);
            // A line far longer than the readout is wide is not worth laying out to find that out.
            let short = |line: &str| line.len() <= MOST_MEASURED;
            let whole = |room: f32| {
                let room = room - look::S4;
                !headline_more
                    && short(headline)
                    && detail.is_none_or(|(line, _)| short(line))
                    && drawn_width(headline, look::BODY, look::HEAD) <= room
                    && detail.is_none_or(|(line, more)| !more && drawn_width(line, look::SMALL, look::TEXT) <= room)
            };
            let one_line = |answer: &str| !look::drawable(answer).contains(['\n', '\r']);
            let beside = answers
                .iter()
                .map(|(answer, _)| button_takes(&look::in_order(answer.as_str()), look::S16))
                .sum::<f32>()
                + button_takes("Open view", look::S12);
            let one_click = note.is_none()
                && !answers.is_empty()
                && answers.iter().all(|(answer, _)| one_line(answer))
                && whole(room(beside, mark));
            let buttons = if let Some(note) = note {
                controls = controls
                    .push(fact(note, Tone::Soft))
                    .push(switch("Open view", false, Some(open_view)));
                look::width_of(note, look::SMALL, look::TEXT).ceil() + look::S8 + button_takes("Open view", look::S12)
            } else if one_click {
                // An answer is as large as the next: none is pushed on the user.
                for (answer, message) in answers {
                    controls = controls.push(crate::app::pressed(look::ordered_label(answer), Press::Main, message));
                }
                controls = controls.push(switch("Open view", false, Some(open_view)));
                beside
            } else {
                controls = controls.push(crate::app::press("Open its view", Press::Main, open_view));
                button_takes("Open its view", look::S16)
            };
            let room = room(buttons, mark);
            // A line that does not fit is cut, and one with more lines after it says so.
            let shown = |line: &str, more: bool, letters: usize| match (one_click, cut(line, letters)) {
                (true, _) => line.to_owned(),
                (false, cut) if more && !cut.ends_with('…') => cut + " …",
                (false, cut) => cut,
            };
            let headline = look::ordered_name(shown(headline, headline_more, look::fits(room, look::BODY)), Tone::Ink);
            let body = match detail {
                Some((line, more)) => column![
                    headline,
                    look::ordered_fact(shown(line, more, look::fits(room, look::SMALL)), Tone::Soft)
                ]
                .into(),
                None => headline.into(),
            };
            (
                format!("{name} asks you"),
                [Some(cut(&item.name, 28)), folder.map(display_folder)],
                body,
                mark,
                room,
            )
        }
        None => {
            let mut buttons = button_takes("Open view", look::S12);
            if others {
                buttons += button_takes("Next desk", look::S12);
                controls = controls.push(switch("Next desk", false, Some(Message::Studio(Act::CycleFocus))));
            }
            controls = controls.push(switch("Open view", false, Some(open_view)));
            // Before the first step has typed anything, what it would type stands there whole.
            let shown = match state.has_dialogue() {
                true => Cow::Borrowed(state.visible_dialogue()),
                false => Cow::Owned(dialogue_for(item, agent.activity, words).1),
            };
            let room = room(buttons, 0.0);
            let letters = (2 * look::fits_typed(room)).saturating_sub(2);
            let body = container(typed(cut(&shown, letters), Tone::Ink).wrapping(Wrapping::WordOrGlyph))
                .max_height(2.0 * look::SMALL_LINE)
                .clip(true)
                .into();
            (
                name.to_owned(),
                [
                    Some(cut(&item.name, 28)),
                    deed.map(|deed| cut(&look::short_path(deed), 36)),
                ],
                body,
                0.0,
                room,
            )
        }
    };

    // Who it is, then where it sits and what it works on, as far as that fits beside the name.
    let mut facts_line = desk;
    for more in facts.into_iter().flatten().filter(|more| !more.is_empty()) {
        facts_line.push_str(" · ");
        facts_line.push_str(&more);
    }
    let mut who_line = Row::new().spacing(look::S8).align_y(Center);
    let mut beside = room - look::takes(who.chars().count(), look::SMALL) - look::S8;
    if asked.is_some() {
        who_line = who_line.push(look::chip(look::YELLOW));
        beside -= look::S12 + look::S8;
    }
    who_line = who_line
        .push(look::status(who, Tone::Ink).wrapping(Wrapping::None))
        .push(fact(cut(&facts_line, look::fits(beside.max(0.0), look::SMALL)), Tone::Soft).wrapping(Wrapping::None));

    // The portrait keeps the camera on the one it shows, or lets go of it.
    let portrait = canvas(Portrait {
        kind: agent.sprite,
        mode,
        clay: state.style == StudioStyle::Clay3d,
        tick: state.tick,
        pose: agent.pose,
        carry: agent.carry,
    })
    .width(PORTRAIT - 2.0 * look::S4)
    .height(PORTRAIT - 2.0 * look::S4);
    let face = button(portrait)
        .padding(look::S4)
        .style(portrait_face(asked.is_some()))
        .on_press(Message::Studio(Act::Lock(agent.id.clone())));

    let mut line = Row::new().spacing(look::S12).align_y(Center);
    if mark > 0.0 {
        line = line.push(container(space().width(look::S4).height(Fill)).style(|_| {
            container::Style::default()
                .background(look::YELLOW)
                .border(border::rounded(2))
        }));
    }
    line = line
        .push(face)
        .push(container(column![who_line, body]).width(Fill).clip(true))
        .push(controls);
    container(line)
        .padding(look::S12)
        .width(width)
        .height(READOUT.height)
        .style(readout_card)
        .into()
}

/// The first line of `drawn` text, and whether lines with anything on them follow it.
fn first_line(drawn: &str) -> (&str, bool) {
    let mut lines = drawn.split(['\n', '\r']);
    let first = lines.next().unwrap_or_default();
    (first, lines.any(|line| !line.trim().is_empty()))
}

/// A switch in Studio's bar or on its readout: filled with the ink while what it names is on,
/// flat on its ground otherwise. Without a `message` it only says so. The pixel above it is
/// the one a raised button's rim takes, so that the two stand on one line.
fn switch<'a>(label: &'a str, is_on: bool, message: Option<Message>) -> Element<'a, Message> {
    container(
        button(look::label(label))
            .padding([6.0, look::S12])
            .style(look::switch(is_on))
            .on_press_maybe(message),
    )
    .padding(Padding::ZERO.top(1))
    .into()
}

/// What Studio lies on: the night wall, whatever mode the window is in.
fn shell(_: &Theme) -> container::Style {
    container::Style::default().background(look::DARK.wall)
}

/// A line of the list of desks: flat on its card, in a groove while the camera is kept on its
/// desk, and in a fainter one under the pointer.
fn desk_line(kept: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let ground = match (kept, status) {
            (true, _) => Some(look::lighter(look::DARK.groove)),
            (false, button::Status::Hovered | button::Status::Pressed) => Some(look::DARK.groove.scale_alpha(0.6)),
            (false, _) => None,
        };
        button::Style {
            background: ground.map(Into::into),
            text_color: look::DARK.ink,
            border: border::rounded(look::ROUND_BUTTON),
            snap: true,
            ..Default::default()
        }
    }
}

/// The readout and the list of desks: a night card that stands over the picture or under it.
fn readout_card(_: &Theme) -> container::Style {
    container::Style {
        background: Some(look::DARK.card.into()),
        border: border::rounded(look::ROUND_VIEW),
        shadow: Shadow {
            color: Color::BLACK.scale_alpha(0.4),
            offset: Vector::new(0.0, 5.0),
            blur_radius: 14.0,
        },
        snap: true,
        ..Default::default()
    }
}

/// What a mascot's portrait lies in on the readout: yellow while it asks, else a hollow in
/// the card. A little lighter under the pointer, since it can be clicked.
fn portrait_face(asks: bool) -> impl Fn(&Theme, button::Status) -> button::Style {
    move |_, status| {
        let ground = if asks { look::YELLOW } else { look::DARK.wall };
        let ground = match status {
            button::Status::Hovered | button::Status::Pressed => look::lighter(ground),
            _ => ground,
        };
        button::Style {
            background: Some(ground.into()),
            border: border::rounded(look::ROUND_BUTTON),
            snap: true,
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Isolation, Kind, Source, Uses, Worker};

    fn test_agent() -> Item {
        Item {
            id: "worker:w1".to_owned(),
            source: Source::Process,
            kind: Kind::Agent,
            isolation: Isolation::Process,
            name: "Worker".to_owned(),
            running: true,
            started_by: "Heron".to_owned(),
            owner: None,
            uses: Uses::default(),
            now: "at work".to_owned(),
            active: true,
            since: Some(10),
            detail: Detail::Agent {
                state_file: None,
                harness: "codex".to_owned(),
                pid: 1,
                folder: Some("/tmp".to_owned()),
                pane: None,
                session_file: None,
                last_deed: None,
                helpers: Vec::new(),
                asks: Vec::new(),
                worker: Some(Worker {
                    id: "w1".to_owned(),
                    task: (0..25)
                        .map(|i| format!("Line {i}: refactor **module** `x`"))
                        .collect::<Vec<_>>()
                        .join("\n"),
                    model: None,
                    said: None,
                    ended: None,
                }),
            },
            ending: None,
        }
    }

    #[test]
    fn the_picture_lies_over_a_list_of_desks_only_where_a_window_is_much_taller_than_the_room() {
        // A window 1257 by 1389, less the bar: the clay room fills its width and leaves 614
        // pixels under itself.
        assert_eq!(picture_over_list(Size::new(1257.0, 1321.0), true), Some(707.0));
        // The pixel room, in whole steps: three times its 180 rows.
        assert_eq!(picture_over_list(Size::new(1257.0, 1321.0), false), Some(540.0));
        // The window Heron opens with has the room's shape: the picture has it all…
        assert_eq!(picture_over_list(Size::new(1280.0, 732.0), true), None);
        // …and so has one that leaves less than the readout and two desks take.
        assert_eq!(
            picture_over_list(Size::new(1280.0, 720.0 + LIST_LEAST - 1.0), true),
            None
        );
        assert_eq!(
            picture_over_list(Size::new(1280.0, 720.0 + LIST_LEAST), true),
            Some(720.0)
        );
    }

    #[test]
    fn dialogue_for_bounds_multiline_tasks_and_strips_markdown() {
        let item = test_agent();

        // Long multi-line worker task must be collapsed to single line, plain text, <= 240 chars.
        let (_, task_line) = dialogue_for(&item, Activity::Working, None);
        assert!(!task_line.contains('\n'));
        assert!(!task_line.contains("**"));
        assert!(task_line.chars().count() <= 241);

        // Thought Markdown is stripped to plain text.
        let words = Words {
            model: None,
            said: None,
            thought: Some("Checking **bold** and `code`.".to_owned()),
        };
        let (_, thought_line) = dialogue_for(&item, Activity::Thinking, Some(&words));
        assert_eq!(thought_line, "Checking bold and code.");
    }
}
