//! Heron Studio: a toggled full-window 1980s Japanese anime studio with a live CCTV
//! blob-tracking overlay, a focus lens (the room drawn again, twice as large, around the
//! agent the camera follows), living idle breakroom routines, 12 mascot- and
//! element-inspired pixel sprites, and a retro RPG typewriter dialogue box.

pub mod clay;
mod overlay;
#[cfg(test)]
pub(crate) mod pictures;
pub mod room;
pub mod scene;
pub mod sim;
pub mod sprites;
use std::collections::HashMap;

use iced::{
    Border, Center, Color, Element, Fill, Padding, Size, color,
    widget::{Row, button, canvas, column, container, row, space, text::Wrapping},
};

use crate::{
    app::Message,
    look::{self, Mode, ON_VIEW, ON_VIEW_SOFT, Press, cut, fact, title, typed},
    model::{Detail, Item},
    prose,
    sources::omp::Words,
    studio::{
        room::DESKS,
        scene::{AgentView, HardwareView, Portrait, Scene, clay_stage},
        sim::{Activity, State, StudioStyle, TrackingMode, display_folder, short_id},
        sprites::{Carry, Pose, SpriteKind},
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
    /// User clicked a desk or roaming mascot on the CCTV canvas.
    Lock(String),
    /// User clicked `Switch subject`.
    CycleFocus,
    /// User switched the CCTV tracking overlay mode.
    Tracking(TrackingMode),
    /// User switched between 3D Clay and Pixel visual styles.
    Style(sim::StudioStyle),
    /// User toggled the YOLO prop Easter-egg tags (shown in `TrackingMode::All`).
    ToggleYoloProps,
    /// User toggled CRT scanlines.
    ToggleScanlines,
    /// User explicitly switched Day/Night lighting from Studio's top bar (stops auto-sync).
    SetLighting(Mode),
}

/// Strips Markdown syntax, collapses newlines/whitespace, and truncates cleanly to `limit` chars.
fn clean_dialogue_line(raw: &str, limit: usize) -> String {
    let plain = prose::plain(raw);
    let collapsed: String = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    cut(&collapsed, limit)
}

/// Builds the live dialogue string for the currently focused agent: open question first, then
/// latest thinking summary while active, then last reply / breakroom status while waiting.
pub fn dialogue_for(
    item: &Item,
    activity: Activity,
    words: Option<&Words>,
    ask_headline: Option<String>,
) -> (String, String) {
    let Detail::Agent {
        last_deed,
        worker,
        asks,
        ..
    } = &item.detail
    else {
        return (item.id.clone(), String::new());
    };
    if !asks.is_empty() {
        let q = ask_headline
            .map(|head| clean_dialogue_line(&head, 220))
            .filter(|head| !head.is_empty())
            .unwrap_or_else(|| "Waiting for your answer.".to_owned());
        let text = format!("QUESTION: {q}");
        return (format!("{}:ask", item.id), text);
    }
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
fn scene(state: &State, mode: Mode, items: &[Item], seen: &HashMap<Want, Seen>) -> Scene {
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
                // A walking sprite's legs go by the faster clock, so that they move with
                // every frame the window draws of its walk.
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
        mode,
        tracking: state.tracking,
        yolo_props: state.yolo_props,
        scanlines: state.scanlines,
        tick: state.tick,
        primary_id: state.primary_id(items),
        agents,
        hardware,
    }
}

/// Renders the full-window Studio view: top controls, live 1980s CCTV canvas, and RPG dialogue box.
pub fn view<'a>(
    state: &'a State,
    mode: Mode,
    auto_sync: bool,
    items: &'a [Item],
    seen: &'a HashMap<Want, Seen>,
    headline: impl Fn(&Item, &crate::model::Ask) -> String,
    size: Size,
) -> Element<'a, Message> {
    let scene = scene(state, mode, items, seen);
    let primary_item = scene
        .primary_id
        .as_deref()
        .and_then(|id| items.iter().find(|item| item.id == id));
    let primary_agent = scene
        .primary_id
        .as_deref()
        .and_then(|id| scene.agents.iter().find(|a| a.id == id))
        .cloned();

    let agents = &scene.agents;
    let active_count = agents.iter().filter(|a| a.activity.is_active()).count();
    let compact_head = size.width < 1120.0;
    let subtitle = match (agents.len(), active_count, compact_head) {
        (0, _, true) => "Quiet studio".to_owned(),
        (0, _, false) => "Quiet studio · waiting for agents".to_owned(),
        (n, 0, true) => format!("{n} on break"),
        (n, 0, false) => format!("{n} on break · click any buddy to lock focus"),
        (n, a, true) => format!("{n} in studio · {a} active"),
        (n, a, false) => format!("{n} in studio · {a} active · click any desk to lock focus"),
    };

    // ---- Top control bar ----
    let mut track_row = Row::new().spacing(look::S4).align_y(Center);
    track_row = track_row.push(fact("Tracking", ON_VIEW_SOFT));
    for tr in TrackingMode::ALL {
        track_row = track_row.push(choice_pill(
            tr.label(),
            state.tracking == tr,
            Message::Studio(Act::Tracking(tr)),
        ));
    }

    let mut toggles = Row::new().spacing(look::S8).align_y(Center);
    if state.tracking == TrackingMode::All {
        toggles = toggles.push(choice_pill(
            "YOLO props",
            state.yolo_props,
            Message::Studio(Act::ToggleYoloProps),
        ));
    }
    toggles = toggles.push(choice_pill(
        "Scanlines",
        state.scanlines,
        Message::Studio(Act::ToggleScanlines),
    ));
    toggles = toggles.push(choice_pill(
        "Auto",
        auto_sync,
        Message::Settings(crate::settings::Act::ToggleSync),
    ));
    let next_mode = match mode {
        Mode::LightGrey => Mode::Dark,
        Mode::Dark => Mode::LightGrey,
    };
    let mode_label = match mode {
        Mode::LightGrey => "Night",
        Mode::Dark => "Day",
    };
    toggles = toggles.push(choice_pill(
        mode_label,
        false,
        Message::Studio(Act::SetLighting(next_mode)),
    ));

    let top_bar = row![
        container(column![title("Studio", ON_VIEW), fact(subtitle, ON_VIEW_SOFT)])
            .width(Fill)
            .clip(true),
        track_row,
        toggles,
        crate::app::press("Close", Press::Plain, Message::Close),
    ]
    .spacing(look::S12)
    .align_y(Center);

    // ---- Center CCTV Canvas (layered 3D Clay stack or classic 320x180 Pixel canvas) ----
    let stage_canvas: Element<'a, Message> = match state.style {
        StudioStyle::Clay3d => clay_stage(scene).map(Message::Studio),
        StudioStyle::Pixel => Element::from(canvas(scene).width(Fill).height(Fill)).map(Message::Studio),
    };
    let stage_box = container(stage_canvas)
        .width(Fill)
        .height(Fill)
        .padding(2)
        .style(|_| container::Style {
            background: Some(color!(0x0d121d).into()),
            border: Border {
                color: look::GRID,
                width: 1.5,
                radius: look::ROUND_BUTTON.into(),
            },
            ..Default::default()
        });

    // ---- Bottom Retro RPG Dialogue Box ----
    let dialogue_box = rpg_dialogue(
        state,
        mode,
        primary_agent.as_ref(),
        primary_item,
        primary_item.and_then(|item| words_of(seen, item)),
        &headline,
        size.width,
    );
    let inner = column![top_bar, stage_box, dialogue_box]
        .spacing(look::S12)
        .padding(look::S16)
        .height(Fill);

    let sheet = container(inner).width(Fill).height(Fill).style(look::view);

    container(container(sheet).padding(Padding::ZERO.top(1)).style(look::view_rim))
        .padding(look::S12)
        .width(Fill)
        .height(Fill)
        .into()
}

fn rpg_dialogue<'a>(
    state: &'a State,
    mode: Mode,
    agent: Option<&AgentView>,
    item: Option<&'a Item>,
    words: Option<&Words>,
    headline: &impl Fn(&Item, &crate::model::Ask) -> String,
    width: f32,
) -> Element<'a, Message> {
    let clay = state.style == StudioStyle::Clay3d;
    let Some((agent, item)) = agent.zip(item) else {
        let empty_portrait = canvas(Portrait {
            kind: SpriteKind::Neon,
            mode,
            clay,
            tick: state.tick,
            pose: Pose::Waiting,
            carry: Carry::None,
        })
        .width(80)
        .height(64);
        let frame = container(empty_portrait)
            .padding(look::S4)
            .style(|_| portrait_style(look::GRID));
        let body = column![
            fact("HERON STUDIO // STANDBY", ON_VIEW),
            fact(
                "The studio is quiet. Start an agent or open Antigravity to see them take a desk.",
                ON_VIEW_SOFT,
            )
            .wrapping(Wrapping::WordOrGlyph),
        ]
        .spacing(look::S4)
        .width(Fill);
        return container(row![frame, body].spacing(look::S16).align_y(Center))
            .padding(look::S12)
            .width(Fill)
            .style(|_| rpg_outer_style())
            .into();
    };

    let border_colour = overlay::accent(agent.activity);
    let portrait = canvas(Portrait {
        kind: agent.sprite,
        mode,
        clay,
        tick: state.tick,
        pose: agent.pose,
        carry: agent.carry,
    })
    .width(84)
    .height(64);
    let portrait_box = container(portrait)
        .padding(look::S4)
        .style(move |_| portrait_style(border_colour));

    let harness_label = match &item.detail {
        Detail::Agent { harness, .. } => match harness.as_str() {
            "antigravity" => "Antigravity",
            "agy" => "Antigravity CLI",
            "omp" => "OMP",
            "claude" => "Claude Code",
            "codex" => "Codex",
            "opencode" => "opencode",
            other => other,
        },
        _ => "Agent",
    };
    let left_col = column![portrait_box, fact(harness_label, ON_VIEW_SOFT)]
        .spacing(look::S4)
        .align_x(Center);

    // The mascot's own colour is a square beside its name, as in the wall's legends: the
    // name itself is in the view's ink, so that the well carries no third ink.
    let model_chip = container(
        row![
            look::chip(agent.sprite.accent()),
            typed(agent.sprite.display_name(), ON_VIEW)
        ]
        .spacing(look::S8)
        .align_y(Center),
    )
    .padding([2.0, 8.0])
    .style(|_| chip_style(look::WELL));

    let folder_str = match &item.detail {
        Detail::Agent {
            folder: Some(folder), ..
        } => display_folder(folder),
        _ => String::new(),
    };
    let (tool_max, name_max, folder_max) = if width < 1040.0 {
        (14, 18, 0)
    } else if width < 1200.0 {
        (20, 24, 0)
    } else if width < 1340.0 {
        (26, 26, 18)
    } else {
        (36, 34, 26)
    };
    let tool_str = match &item.detail {
        Detail::Agent { asks, .. } if !asks.is_empty() => "[INPUT REQUIRED]".to_owned(),
        Detail::Agent {
            last_deed: Some(deed), ..
        } => {
            let (tool, rest) = deed.split_once(' ').unwrap_or((deed.as_str(), ""));
            format!(
                "[{}] {}",
                tool.to_ascii_uppercase(),
                cut(&look::short_path(rest), tool_max)
            )
        }
        _ => format!("[{}]", agent.status_tag),
    };
    // What it is doing, likewise: a square in the colour of its tracking box, plain words.
    let tool_row = if agent.activity.is_active() {
        row![look::chip(border_colour), typed(tool_str, ON_VIEW)]
    } else {
        row![typed(tool_str, ON_VIEW_SOFT)]
    };
    let tool_chip = container(tool_row.spacing(look::S8).align_y(Center))
        .padding([2.0, 8.0])
        .style(|_| chip_style(look::WELL));

    let mut header = row![model_chip, fact(cut(&item.name, name_max), ON_VIEW),]
        .spacing(look::S8)
        .align_y(Center);
    if !folder_str.is_empty() && folder_max > 0 {
        header = header.push(typed(cut(&folder_str, folder_max), ON_VIEW_SOFT));
    }

    let mut controls = Row::new().spacing(look::S8).align_y(Center);
    controls = controls.push(tool_chip);
    if state.actors.len() > 1 {
        controls = controls.push(choice_pill("Switch", false, Message::Studio(Act::CycleFocus)));
    }
    controls = controls.push(choice_pill(
        "Open view",
        false,
        Message::Open(crate::app::Open::Thing(item.id.clone())),
    ));

    let header_bar = row![container(header).width(Fill).clip(true), controls]
        .spacing(look::S8)
        .align_y(Center);

    // Fallback instant preview only before any dialogue buffer has synced
    let shown_text = if state.has_dialogue() {
        state.visible_dialogue().to_owned()
    } else {
        let ask_head = match &item.detail {
            Detail::Agent { asks, .. } => asks.first().map(|ask| headline(item, ask)),
            _ => None,
        };
        dialogue_for(item, agent.activity, words, ask_head).1
    };

    let caret = if state.is_typing() || state.tick.is_multiple_of(2) {
        "▼"
    } else {
        " "
    };
    let (_, _, desk_name) = DESKS[agent.desk % DESKS.len()];
    let footer = row![
        container(typed(
            format!("{} · {} ({})", agent.status_tag, desk_name, agent.short_id),
            ON_VIEW_SOFT
        ))
        .width(Fill)
        .clip(true),
        typed(caret, color!(0xf5b61a)),
    ]
    .align_y(Center);

    let dialogue_text = container(typed(shown_text, ON_VIEW).wrapping(Wrapping::WordOrGlyph))
        .width(Fill)
        .max_height(84.0)
        .clip(true);
    let well = container(column![dialogue_text, space().height(look::S4), footer].width(Fill))
        .padding([8.0, 12.0])
        .width(Fill)
        .style(|_| container::Style {
            background: Some(look::WELL.into()),
            border: Border {
                color: look::GRID,
                width: 1.0,
                radius: look::ROUND_BUTTON.into(),
            },
            ..Default::default()
        });

    let right_col = column![header_bar, well].spacing(look::S8).width(Fill);

    container(row![left_col, right_col].spacing(look::S12).align_y(Center))
        .padding(look::S12)
        .width(Fill)
        .style(|_| rpg_outer_style())
        .into()
}

fn choice_pill<'a>(label: &'a str, active: bool, message: Message) -> Element<'a, Message> {
    let style = move |_theme: &iced::Theme, status: button::Status| {
        let bg = match (active, status) {
            (true, _) => look::WELL,
            (false, button::Status::Hovered) => look::RISE,
            (false, button::Status::Pressed) => look::DEEP,
            (false, _) => look::GHOST,
        };
        button::Style {
            background: Some(bg.into()),
            text_color: if active { ON_VIEW } else { ON_VIEW_SOFT },
            border: Border {
                color: if active { color!(0x58bfae) } else { look::GRID },
                width: 1.0,
                radius: look::ROUND_BUTTON.into(),
            },
            ..Default::default()
        }
    };
    button(fact(label, if active { ON_VIEW } else { ON_VIEW_SOFT }))
        .padding([4.0, 10.0])
        .style(style)
        .on_press(message)
        .into()
}

fn portrait_style(rim: Color) -> container::Style {
    container::Style {
        background: Some(look::DEEP.into()),
        border: Border {
            color: rim,
            width: 2.0,
            radius: look::ROUND_BUTTON.into(),
        },
        ..Default::default()
    }
}

fn chip_style(bg: Color) -> container::Style {
    container::Style {
        background: Some(bg.into()),
        border: Border {
            color: look::GRID,
            width: 1.0,
            radius: look::ROUND_BUTTON.into(),
        },
        ..Default::default()
    }
}

fn rpg_outer_style() -> container::Style {
    container::Style {
        background: Some(look::WELL.into()),
        border: Border {
            color: look::RISE,
            width: 1.5,
            radius: look::ROUND_CARD.into(),
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Ask, Isolation, Kind, Prompt, Source, Uses, Worker};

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
    fn dialogue_for_bounds_multiline_tasks_strips_markdown_and_guards_blank_asks() {
        let mut item = test_agent();

        // Long multi-line worker task must be collapsed to single line, plain text, <= 240 chars.
        let (_, task_line) = dialogue_for(&item, Activity::Working, None, None);
        assert!(!task_line.contains('\n'));
        assert!(!task_line.contains("**"));
        assert!(task_line.chars().count() <= 241);

        // Thought Markdown is stripped to plain text.
        let words = Words {
            model: None,
            said: None,
            thought: Some("Checking **bold** and `code`.".to_owned()),
        };
        let (_, thought_line) = dialogue_for(&item, Activity::Thinking, Some(&words), None);
        assert_eq!(thought_line, "Checking bold and code.");

        // Blank ask_headline falls back cleanly instead of "QUESTION: ".
        if let Detail::Agent { asks, .. } = &mut item.detail {
            asks.push(Ask {
                id: None,
                at: 1,
                prompt: Prompt::Form {
                    html: "<form></form>".to_owned(),
                },
            });
        }
        let (_, q_line) = dialogue_for(&item, Activity::Asking, None, Some("   ".to_owned()));
        assert_eq!(q_line, "QUESTION: Waiting for your answer.");
    }
}
