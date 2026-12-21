//! Pictures of Studio drawn without a window, for looking at and for measuring.
//!
//! Real agents do not walk to the vending machine on cue, so these tests stage pretend ones
//! in a `sim::State`, run the real `State::step`, and draw the real view with Iced's headless
//! renderer at the window's own pixel size (scale factor 1, so a picture measures like a
//! screenshot of the window). Every test here is `#[ignore]`d: it writes PNG files and needs
//! the graphics card.
//!
//! ```text
//! HERON_PICTURES=/tmp/studio cargo test -p heron studio::pictures -- --ignored --test-threads 1
//! ```
//!
//! Beside the pictures goes `frames.jsonl`: one line a picture with where the room was drawn
//! (`origin`, `scale`) and where every sprite stood, so a script can find them again.

use std::{borrow::Cow, collections::HashMap, fs, io::Write as _, path::PathBuf, time::Instant};

use iced::{
    Element, Fill, Size,
    advanced::graphics::text::font_system,
    theme::Base as _,
    widget::{canvas, container},
};
use iced_test::{
    core::{
        Event, Pixels, clipboard, mouse,
        renderer::{Headless, Style},
        window,
    },
    futures::futures::executor::block_on,
    runtime::{UserInterface, user_interface::Cache},
};
use serde_json::json;

use crate::{
    look::{self, Mode},
    model::{Detail, Isolation, Item, Kind, Limits, Loaded, Source, Uses, Worker},
    studio::{
        self,
        room::seat_pos,
        scene::viewport,
        sim::{Activity, Routine, State, TrackingMode},
    },
};

const FONTS: [&[u8]; 5] = [
    include_bytes!("../../assets/fonts/Nunito-SemiBold.ttf"),
    include_bytes!("../../assets/fonts/Nunito-ExtraBold.ttf"),
    include_bytes!("../../assets/fonts/JetBrainsMono-Medium.ttf"),
    include_bytes!("../../assets/fonts/SkerrieRound.ttf"),
    include_bytes!("../../assets/fonts/SkerrieCaps.ttf"),
];

/// The window sizes pictures are taken at: the one Heron opens with, and a large one.
const WINDOW: Size = Size::new(1280.0, 800.0);
const LARGE: Size = Size::new(2400.0, 1300.0);
/// A window much taller than the room, as a tiled half of a screen turned upright is.
const TALL: Size = Size::new(1257.0, 1389.0);
/// What is left of each window for the CCTV canvas, under Studio's bar.
const STAGE: Size = Size::new(1280.0, 732.0);
const STAGE_LARGE: Size = Size::new(2400.0, 1232.0);

/// One headless renderer at a time: two at once on the graphics card end the test program.
pub(crate) static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) const BOTH: [(Mode, &str); 2] = [(Mode::Dark, "night"), (Mode::LightGrey, "day")];

/// Draws views to PNG files.
pub(crate) struct Camera {
    renderer: iced::Renderer,
    dir: PathBuf,
    log: fs::File,
}

impl Camera {
    pub(crate) fn new() -> Self {
        for font in FONTS {
            font_system()
                .write()
                .expect("the font system")
                .load_font(Cow::Borrowed(font));
        }
        let backend = std::env::var("ICED_TEST_BACKEND").ok();
        let renderer = block_on(<iced::Renderer as Headless>::new(
            look::DEFAULT_FONT,
            Pixels(look::SMALL),
            backend.as_deref(),
        ))
        .expect("a renderer");
        let dir = std::env::var_os("HERON_PICTURES").map_or_else(|| PathBuf::from("/tmp/heron-studio"), PathBuf::from);
        fs::create_dir_all(&dir).expect("the folder for the pictures");
        let log = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("frames.jsonl"))
            .expect("frames.jsonl");
        Self { renderer, dir, log }
    }

    /// `element` drawn `size` large in `mode`: its pixels, four bytes each (red, green, blue,
    /// alpha), row after row.
    fn render<'a, M>(&mut self, mode: Mode, size: Size, element: impl Fn() -> Element<'a, M>) -> Vec<u8> {
        let theme = look::theme(mode);
        let base = theme.base();
        let pixels = Size::new(size.width as u32, size.height as u32);
        // `iced_wgpu` uploads raster images larger than 2 MiB (`1280×720` room backdrops) on a
        // background worker thread on their first draw; one quick warmup pass ensures the worker
        // finishes uploading before the captured screenshot runs.
        for pass in 0..2 {
            let mut ui = UserInterface::build(element(), size, Cache::default(), &mut self.renderer);
            let mut messages = Vec::new();
            let _ = ui.update(
                &[Event::Window(window::Event::RedrawRequested(Instant::now()))],
                mouse::Cursor::Unavailable,
                &mut self.renderer,
                &mut clipboard::Null,
                &mut messages,
            );
            ui.draw(
                &mut self.renderer,
                &theme,
                &Style {
                    text_color: base.text_color,
                },
                mouse::Cursor::Unavailable,
            );
            let rgba = Headless::screenshot(&mut self.renderer, pixels, 1.0, base.background_color);
            if pass == 1 {
                return rgba;
            }
            std::thread::sleep(std::time::Duration::from_millis(35));
        }
        unreachable!()
    }
    fn save(&self, name: &str, size: Size, rgba: &[u8]) {
        image::save_buffer(
            self.dir.join(format!("{name}.png")),
            rgba,
            size.width as u32,
            size.height as u32,
            image::ExtendedColorType::Rgba8,
        )
        .expect("the picture written");
    }

    pub(crate) fn shoot<'a, M>(&mut self, name: &str, mode: Mode, size: Size, element: Element<'a, M>) {
        // async backdrop warmup, so render directly.
        let theme = look::theme(mode);
        let base = theme.base();
        let mut ui = UserInterface::build(element, size, Cache::default(), &mut self.renderer);
        let mut messages = Vec::new();
        let _ = ui.update(
            &[Event::Window(window::Event::RedrawRequested(Instant::now()))],
            mouse::Cursor::Unavailable,
            &mut self.renderer,
            &mut clipboard::Null,
            &mut messages,
        );
        ui.draw(
            &mut self.renderer,
            &theme,
            &Style {
                text_color: base.text_color,
            },
            mouse::Cursor::Unavailable,
        );
        let pixels = Size::new(size.width as u32, size.height as u32);
        let rgba = Headless::screenshot(&mut self.renderer, pixels, 1.0, base.background_color);
        self.save(name, size, &rgba);
    }

    /// The whole Studio view, as the window shows it. A pretend agent's question is a yes or
    /// no that the readout answers, as one of an agent Heron started is.
    fn window(&mut self, name: &str, mode: Mode, size: Size, stage: &Stage) {
        let seen = HashMap::new();
        let icon = iced::widget::image::Handle::from_bytes(include_bytes!("../../assets/heron-icon-64.png").as_slice());
        let rgba = self.render(mode, size, || {
            studio::view(
                &stage.state,
                crate::settings::SolarBlend::from_mode(mode),
                false,
                &stage.items,
                &seen,
                icon.clone(),
                |_, ask| match &ask.prompt {
                    crate::model::Prompt::Confirm { title, message } => studio::Question {
                        headline: title.clone(),
                        detail: Some(message.clone()),
                        answers: ["Yes", "No"]
                            .map(|answer| (answer.to_owned(), crate::app::Message::Close))
                            .into(),
                        note: None,
                    },
                    _ => unreachable!("a pretend agent asks a yes or no"),
                },
                size,
            )
        });
        self.save(name, size, &rgba);
    }

    /// Only the CCTV canvas, `size` large, and a line in `frames.jsonl` saying where things are.
    fn stage(&mut self, name: &str, mode: Mode, size: Size, stage: &Stage) {
        let seen = HashMap::new();
        let scene = studio::scene(
            &stage.state,
            crate::settings::SolarBlend::from_mode(mode),
            &stage.items,
            &seen,
        );
        let view = viewport(size, scene.clay);
        let agents: Vec<_> = scene
            .agents
            .iter()
            .map(|a| {
                json!({
                    "desk": a.desk, "x": a.x, "y": a.y, "at_desk": a.at_desk,
                    "stepped_out": a.stepped_out, "status": a.status_tag,
                })
            })
            .collect();
        let line = json!({
            "file": format!("{name}.png"), "tick": stage.state.tick,
            "origin": [view.origin.x, view.origin.y], "scale": view.scale, "agents": agents,
        });
        writeln!(self.log, "{line}").expect("frames.jsonl written");
        let element: Element<'_, studio::Act> = container(canvas(scene).width(Fill).height(Fill))
            .width(Fill)
            .height(Fill)
            .into();
        self.shoot(name, mode, size, element);
    }
}

/// Six pretend agents, one a desk, and the state the real simulation keeps for them.
struct Stage {
    state: State,
    items: Vec<Item>,
}

/// Who sits where: the program that runs it and its model, which pick the mascot.
const CAST: [(&str, &str); 6] = [
    ("antigravity", "gemini-4-neon"),
    ("claude", "claude-opus-5-5"),
    ("omp", "anthropic/claude-mythos-5-2"),
    ("codex", "gpt-6.2-astra"),
    ("omp", "deepseek/deepseek-v4-pro"),
    ("omp", "claude-sonnet-5"),
];

fn pretend(desk: usize) -> Item {
    let (harness, model) = CAST[desk];
    Item {
        id: format!("pretend:{desk}"),
        source: Source::Process,
        kind: Kind::Agent,
        isolation: Isolation::Process,
        name: format!("Pretend agent at desk {}", desk + 1),
        running: true,
        started_by: "the picture test".to_owned(),
        owner: None,
        uses: Uses::default(),
        now: "waiting for you".to_owned(),
        active: false,
        since: Some(100),
        detail: Detail::Agent {
            state_file: None,
            harness: harness.to_owned(),
            pid: 0,
            folder: Some("/home/u/Projects/heron".to_owned()),
            pane: None,
            session_file: None,
            last_deed: Some("bash cargo test -p heron".to_owned()),
            helpers: Vec::new(),
            asks: Vec::new(),
            worker: Some(Worker {
                id: format!("p{desk}"),
                model: Some(model.to_owned()),
                task: "Draw the studio".to_owned(),
                said: Some("All six desks are staged for the picture.".to_owned()),
                ended: None,
            }),
        },
        ending: None,
    }
}

impl Stage {
    /// Everybody waiting, seated at desk 1 to 6 in order, and staying put until sent somewhere.
    fn new() -> Self {
        let items: Vec<Item> = (0..6).map(pretend).collect();
        let mut state = State::default();
        state.sync(&items);
        for actor in &mut state.actors {
            let desk: usize = actor.item_id["pretend:".len()..].parse().expect("a desk number");
            actor.desk = desk;
            (actor.x, actor.y) = seat_pos(desk);
            actor.routine = Routine::Desk;
            actor.routine_timer = 100_000;
            actor.waypoints.clear();
        }
        Self { state, items }
    }

    /// With a sandbox on the rack (owned by desk 1's agent) and a local model at the station.
    fn with_hardware(mut self) -> Self {
        self.items.push(Item {
            id: "incus:ai-sandbox/debian-13-ab12cd".to_owned(),
            source: Source::Incus,
            kind: Kind::Machine,
            isolation: Isolation::Container,
            name: "debian-13-ab12cd".to_owned(),
            running: true,
            started_by: "Heron".to_owned(),
            owner: Some("pretend:0".to_owned()),
            uses: Uses::default(),
            now: "running".to_owned(),
            active: true,
            since: Some(100),
            detail: Detail::Incus {
                project: "ai-sandbox".to_owned(),
                template: Some("debian-13".to_owned()),
                task: None,
                expires_at: None,
                snapshots: Vec::new(),
                limits: Limits::default(),
                asks: Vec::new(),
            },
            ending: None,
        });
        self.items.push(Item {
            id: "process:ollama".to_owned(),
            source: Source::Process,
            kind: Kind::Model,
            isolation: Isolation::Process,
            name: "Ollama".to_owned(),
            running: true,
            started_by: "systemd service ollama".to_owned(),
            owner: None,
            uses: Uses {
                gpu_mib: Some(9_100),
                ..Uses::default()
            },
            now: "holds a model".to_owned(),
            active: false,
            since: Some(100),
            detail: Detail::Model {
                runtime: "ollama".to_owned(),
                pid: 0,
                loaded: vec![Loaded {
                    name: "qwen3:14b".to_owned(),
                    ..Loaded::default()
                }],
            },
            ending: None,
        });
        self
    }

    fn idx(&self, desk: usize) -> usize {
        self.state
            .actors
            .iter()
            .position(|actor| actor.desk == desk)
            .expect("an actor at that desk")
    }

    /// Sets what the agent at `desk` is doing, as the wall would report it.
    fn set(&mut self, desk: usize, activity: Activity) {
        let item = &mut self.items[desk];
        item.active = activity.is_active();
        let Detail::Agent { last_deed, asks, .. } = &mut item.detail else {
            return;
        };
        asks.clear();
        *last_deed = Some(
            match activity {
                Activity::Thinking => "read dashboard/src/studio/sim.rs",
                _ => "bash cargo test -p heron",
            }
            .to_owned(),
        );
        if activity == Activity::Asking {
            asks.push(crate::model::Ask {
                id: None,
                at: 1,
                prompt: crate::model::Prompt::Confirm {
                    title: "Run the tests for the whole workspace?".to_owned(),
                    message: "cargo test --workspace".to_owned(),
                },
            });
        }
    }

    /// Seats the waiting agent at `desk` with a quiet pastime.
    fn pastime(&mut self, desk: usize, routine: Routine) {
        let idx = self.idx(desk);
        self.state.actors[idx].routine = routine;
    }

    fn send(&mut self, desk: usize, routine: Routine) {
        let idx = self.idx(desk);
        self.state.send(idx, routine, &self.items);
    }

    fn step(&mut self) {
        self.state.step(&self.items);
    }

    fn walking(&self, desk: usize) -> bool {
        !self.state.actors[self.idx(desk)].waypoints.is_empty()
    }

    /// Steps until every agent of `desks` has arrived, keeping those already there in place.
    fn arrive_all(&mut self, desks: &[usize]) {
        for _ in 0..400 {
            if desks.iter().all(|&desk| !self.walking(desk)) {
                return;
            }
            self.step();
            for actor in &mut self.state.actors {
                if actor.waypoints.is_empty() {
                    actor.routine_timer = 100_000;
                }
            }
        }
        panic!("not every agent arrived");
    }

    /// Keeps whoever stands somewhere from leaving again before the picture is taken.
    fn hold(&mut self) {
        for actor in &mut self.state.actors {
            actor.routine_timer = 100_000;
        }
    }
}

/// Agents at their desks: two at work, one reading, one asking, two idle, the lens open.
fn at_desks() -> Stage {
    let mut stage = Stage::new().with_hardware();
    stage.set(0, Activity::Working);
    stage.set(1, Activity::Thinking);
    stage.set(3, Activity::Working);
    stage.set(4, Activity::Asking);
    stage.pastime(2, Routine::YouTube);
    stage.pastime(5, Routine::Phone);
    stage.step();
    stage
}

/// Everybody on break: at the vending machine, at the cooler, out of the door, two chatting,
/// one on the phone.
fn on_break() -> Stage {
    let mut stage = Stage::new().with_hardware();
    stage.state.tracking = TrackingMode::All;
    stage.pastime(5, Routine::Phone);
    stage.send(0, Routine::Vending);
    stage.send(3, Routine::Cooler);
    stage.send(4, Routine::Away);
    // Desk 3's agent visits desk 2's: desk 6's is made unavailable while it picks a partner.
    let sixth = stage.idx(5);
    stage.state.actors[sixth].routine_timer = 0;
    stage.send(2, Routine::Chat);
    stage.arrive_all(&[0, 2, 3, 4]);
    stage.step();
    stage.hold();
    stage
}

/// The window in both modes and sizes: at desks, on break, and the lens on a seated and on a
/// walking agent.
#[test]
#[ignore = "writes pictures; needs the graphics card"]
fn states() {
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut camera = Camera::new();
    for (mode, mode_name) in BOTH {
        for (size, size_name) in [(WINDOW, "1280"), (LARGE, "large")] {
            let desks = at_desks();
            camera.window(&format!("desks-{size_name}-{mode_name}"), mode, size, &desks);

            let breaks = on_break();
            camera.window(&format!("break-{size_name}-{mode_name}"), mode, size, &breaks);

            // The lens on a seated agent on the left (the lens then sits bottom right)…
            let mut seated = at_desks();
            seated.state.locked = Some("pretend:0".to_owned());
            camera.window(&format!("lens-seated-{size_name}-{mode_name}"), mode, size, &seated);

            // …and on one walking through the aisle (every agent is tracked in "All").
            let mut walker = Stage::new().with_hardware();
            walker.state.tracking = TrackingMode::All;
            walker.state.locked = Some("pretend:1".to_owned());
            walker.send(1, Routine::Vending);
            for _ in 0..14 {
                walker.step();
            }
            camera.window(&format!("lens-walking-{size_name}-{mode_name}"), mode, size, &walker);

            // The smallest window Heron allows, where the room is drawn smallest.
            if size == WINDOW {
                camera.window(&format!("desks-900-{mode_name}"), mode, Size::new(900.0, 560.0), &desks);

                // Nobody asks and the camera is kept on nobody: the picture has it all.
                let mut quiet = at_desks();
                quiet.set(4, Activity::Waiting);
                camera.window(&format!("quiet-{size_name}-{mode_name}"), mode, size, &quiet);

                // Nobody asks, and the camera is kept on a desk: the readout says what it does.
                quiet.state.locked = Some("pretend:1".to_owned());
                camera.window(&format!("kept-{size_name}-{mode_name}"), mode, size, &quiet);

                // `View` open: the camera's switches, and the row of who sits where.
                let mut opened = at_desks();
                opened.state.expanded = true;
                camera.window(&format!("view-{size_name}-{mode_name}"), mode, size, &opened);

                // A window much taller than the room: the picture under the bar, then the
                // readout (a question; a desk the camera is kept on) and the list of desks.
                quiet.state.locked = None;
                camera.window(&format!("tall-quiet-{mode_name}"), mode, TALL, &quiet);
                quiet.state.locked = Some("pretend:1".to_owned());
                camera.window(&format!("tall-kept-{mode_name}"), mode, TALL, &quiet);
                camera.window(&format!("tall-asks-{mode_name}"), mode, TALL, &desks);
                // One too short for all six desks: the list scrolls.
                camera.window(
                    &format!("tall-short-{mode_name}"),
                    mode,
                    Size::new(1280.0, 1100.0),
                    &desks,
                );
            }
        }
    }
}

/// A run of frames, one a step, of each walk: to the vending machine, the cooler and the door,
/// over to a neighbour for a chat, and hurrying back to the desk on waking.
#[test]
#[ignore = "writes pictures; needs the graphics card"]
fn walks() {
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut camera = Camera::new();
    let mode = Mode::Dark;

    // (name, the desk that walks, where to, the desk of the only free chat partner)
    let trips: [(&str, usize, Routine, Option<usize>); 8] = [
        ("vending-from-desk1", 0, Routine::Vending, None),
        ("vending-from-desk4", 3, Routine::Vending, None),
        ("vending-from-desk6", 5, Routine::Vending, None),
        ("cooler-from-desk5", 4, Routine::Cooler, None),
        ("door-from-desk3", 2, Routine::Away, None),
        ("door-from-desk6", 5, Routine::Away, None),
        ("chat-desk1-visits-desk2", 0, Routine::Chat, Some(1)),
        ("chat-desk4-visits-desk5", 3, Routine::Chat, Some(4)),
    ];
    for (name, desk, routine, partner) in trips {
        let mut stage = Stage::new();
        stage.state.tracking = TrackingMode::Off;
        if let Some(partner) = partner {
            // Everybody but the two is at work, so the visitor can only pick its neighbour.
            for other in (0..6).filter(|&other| other != desk && other != partner) {
                stage.set(other, Activity::Working);
            }
        }
        stage.send(desk, routine);
        let mut frame = 0;
        camera.stage(&format!("walk-{name}-{frame:03}"), mode, STAGE, &stage);
        while stage.walking(desk) && frame < 200 {
            stage.step();
            frame += 1;
            camera.stage(&format!("walk-{name}-{frame:03}"), mode, STAGE, &stage);
        }
        // What it looks like standing there, a few steps later.
        stage.hold();
        for _ in 0..2 {
            stage.step();
            frame += 1;
            camera.stage(&format!("walk-{name}-{frame:03}"), mode, STAGE, &stage);
        }

        // Then its agent wakes, and it hurries back.
        if routine != Routine::Chat {
            stage.set(desk, Activity::Working);
            let mut back = 0;
            loop {
                stage.step();
                back += 1;
                camera.stage(&format!("wake-{name}-{back:03}"), mode, STAGE, &stage);
                let actor = &stage.state.actors[stage.idx(desk)];
                if actor.is_at_desk() || back >= 80 {
                    break;
                }
            }
        }
    }

    // One still of the room at the large size, for measuring how even the pixels are.
    let stage = at_desks();
    camera.stage("stage-desks-1280-night", Mode::Dark, STAGE, &stage);
    camera.stage("stage-desks-large-night", Mode::Dark, STAGE_LARGE, &stage);
}

/// Sprites put where no walk takes them any more, half behind things, to show what is drawn
/// over what: one between the rack and the GPU station, one behind desk 5's monitor, one in
/// front of the plant.
#[test]
#[ignore = "writes pictures; needs the graphics card"]
fn depth() {
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut camera = Camera::new();
    let mut stage = Stage::new().with_hardware();
    stage.state.tracking = TrackingMode::Off;
    stage.state.scanlines = false;
    for (desk, x, y) in [(0, 288.0, 80.0), (1, 122.0, 104.0), (2, 13.0, 55.0)] {
        let idx = stage.idx(desk);
        (stage.state.actors[idx].x, stage.state.actors[idx].y) = (x, y);
    }
    for (mode, mode_name) in BOTH {
        camera.stage(&format!("depth-{mode_name}"), mode, STAGE, &stage);
    }
}

/// Phase 3 vertical slice: captures 6 real 1280×800 Heron Studio frames demonstrating multi-facing
/// Neon & Opus claymation locomotion, EXIT door opening with warm hallway spill, glowing vending
/// dispenser + 3D clay can, active water cooler + 3D clay cup, and face-to-face chat + 2× Focus Lock.
#[test]
#[ignore = "writes pictures; needs the graphics card"]
fn vertical_slice() {
    use crate::studio::{
        room::{AISLE_Y, COOLER_SPOT, DOOR_SPOT, VENDING_SPOT, seat_pos},
        sim::Facing,
        sprites::Carry,
    };
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut camera = Camera::new();

    // Frame 1: Seated working (Neon at desk 0, Opus at desk 1 — both facing Back toward CRTs!)
    let mut s1 = Stage::new().with_hardware();
    s1.items[0].active = true;
    s1.items[0].now = "working".to_owned();
    s1.items[1].active = true;
    s1.items[1].now = "working".to_owned();
    s1.state.sync(&s1.items);
    s1.state.tick = 1;
    s1.state.locked = Some(s1.items[1].id.clone());
    let n0 = s1.idx(0);
    let o1 = s1.idx(1);
    s1.state.actors[n0].facing = Facing::Back;
    s1.state.actors[o1].facing = Facing::Back;
    camera.window("vs-01-desks-back-work", Mode::LightGrey, WINDOW, &s1);

    // Frame 2: Mid-aisle 3/4 side walk-cycle stride (Opus walking Right, Neon walking Left)
    let mut s2 = Stage::new().with_hardware();
    s2.state.tracking = TrackingMode::All;
    s2.state.locked = Some(s2.items[1].id.clone());
    let n0 = s2.idx(0);
    let o1 = s2.idx(1);
    s2.state.actors[o1].x = 122.0;
    s2.state.actors[o1].y = AISLE_Y;
    s2.state.actors[o1].waypoints = vec![(220.0, AISLE_Y)];
    s2.state.actors[o1].facing = Facing::Right;
    s2.state.actors[o1].faces_right = true;
    s2.state.actors[o1].stride_phase = 0.25;
    s2.state.actors[n0].x = 76.0;
    s2.state.actors[n0].y = AISLE_Y;
    s2.state.actors[n0].waypoints = vec![DOOR_SPOT];
    s2.state.actors[n0].facing = Facing::Left;
    s2.state.actors[n0].stride_phase = 0.75;
    camera.window("vs-02-side-stride-walk", Mode::LightGrey, WINDOW, &s2);

    // Frame 3: EXIT door swung open 68° with warm hallway spill at Night as Neon steps out!
    let mut s3 = Stage::new().with_hardware();
    s3.state.tracking = TrackingMode::All;
    s3.state.locked = Some(s3.items[0].id.clone());
    let n0 = s3.idx(0);
    s3.state.actors[n0].x = DOOR_SPOT.0 + 4.0;
    s3.state.actors[n0].y = DOOR_SPOT.1;
    s3.state.actors[n0].routine = Routine::Away;
    s3.state.actors[n0].waypoints = vec![DOOR_SPOT];
    s3.state.actors[n0].facing = Facing::Left;
    s3.state.actors[n0].stride_phase = 0.25;
    s3.state.door_open = 1.0;
    camera.window("vs-03-door-open-night", Mode::Dark, WINDOW, &s3);

    // Frame 4: Vending machine glowing + dispensed can + Opus facing Back, Neon carrying 3D clay can!
    let mut s4 = Stage::new().with_hardware();
    s4.state.tracking = TrackingMode::All;
    s4.state.locked = Some(s4.items[1].id.clone());
    let n0 = s4.idx(0);
    let o1 = s4.idx(1);
    s4.state.actors[o1].x = VENDING_SPOT.0;
    s4.state.actors[o1].y = VENDING_SPOT.1;
    s4.state.actors[o1].routine = Routine::Vending;
    s4.state.actors[o1].facing = Facing::Back;
    s4.state.actors[o1].carrying = Carry::Can;
    s4.state.vending_active = 1.0;
    s4.state.actors[n0].x = 188.0;
    s4.state.actors[n0].y = AISLE_Y;
    s4.state.actors[n0].waypoints = vec![seat_pos(0)];
    s4.state.actors[n0].facing = Facing::Left;
    s4.state.actors[n0].carrying = Carry::Can;
    s4.state.actors[n0].stride_phase = 0.25;
    camera.window("vs-04-vending-can-night", Mode::Dark, WINDOW, &s4);

    // Frame 5: Water cooler active (stream + filling cup + bubbles) + Neon facing cooler, Opus carrying 3D cup!
    let mut s5 = Stage::new().with_hardware();
    s5.state.tracking = TrackingMode::All;
    s5.state.locked = Some(s5.items[0].id.clone());
    let n0 = s5.idx(0);
    let o1 = s5.idx(1);
    s5.state.actors[n0].x = COOLER_SPOT.0;
    s5.state.actors[n0].y = COOLER_SPOT.1;
    s5.state.actors[n0].routine = Routine::Cooler;
    s5.state.actors[n0].facing = Facing::Back;
    s5.state.actors[n0].carrying = Carry::Cup;
    s5.state.cooler_active = 1.0;
    s5.state.actors[o1].x = 200.0;
    s5.state.actors[o1].y = AISLE_Y;
    s5.state.actors[o1].waypoints = vec![seat_pos(1)];
    s5.state.actors[o1].facing = Facing::Left;
    s5.state.actors[o1].carrying = Carry::Cup;
    s5.state.actors[o1].stride_phase = 0.75;
    camera.window("vs-05-cooler-cup-day", Mode::LightGrey, WINDOW, &s5);

    // Frame 6: Face-to-face chat in front aisle + Neon carrying 3D Bento + Opus facing Neon + 2x Focus Lock!
    let mut s6 = Stage::new().with_hardware();
    s6.state.tracking = TrackingMode::All;
    s6.state.locked = Some(s6.items[0].id.clone());
    let n0 = s6.idx(0);
    let o1 = s6.idx(1);
    s6.state.actors[n0].x = 122.0;
    s6.state.actors[n0].y = AISLE_Y;
    s6.state.actors[n0].routine = Routine::Chat;
    s6.state.actors[n0].chat_partner = Some(s6.items[1].id.clone());
    s6.state.actors[n0].facing = Facing::Right;
    s6.state.actors[n0].carrying = Carry::Bento;
    s6.state.actors[o1].x = 148.0;
    s6.state.actors[o1].y = AISLE_Y;
    s6.state.actors[o1].routine = Routine::Chat;
    s6.state.actors[o1].chat_partner = Some(s6.items[0].id.clone());
    s6.state.actors[o1].facing = Facing::Left;
    camera.window("vs-06-chat-bento-lens", Mode::LightGrey, WINDOW, &s6);
}
