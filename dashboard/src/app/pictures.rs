//! Pictures of the wall drawn without a window, for looking at and for measuring.
//!
//! Twelve agents, a question or a virtual machine do not come on cue, so these tests stage
//! pretend things, feed them to the window as a look at the PC, and draw the real view with
//! Iced's headless renderer at the window's own pixel size (`studio::pictures` does the same
//! for Studio). Every test here is `#[ignore]`d: it writes PNG files and needs the graphics
//! card.
//!
//! ```text
//! HERON_PICTURES=/tmp/wall cargo test -p heron app::pictures -- --ignored --test-threads 1
//! ```

use iced::Size;

use super::{App, Message, Open, wall::Tab};
use crate::{
    folds,
    look::Mode,
    lookout::Update,
    model::{
        Ask, Choice, Detail, Gauge, Isolation, Item, Kind, Limits, Loaded, Meter, Prompt, Sight, Source, Trace, Uses,
        Worker,
    },
    studio::pictures::{BOTH, Camera, ONE_AT_A_TIME},
};

/// The window sizes pictures are taken at: the one Heron opens with, a narrow one, and one
/// under the height at which the panel is drawn lower.
const WINDOW: Size = Size::new(1280.0, 800.0);
const NARROW: Size = Size::new(900.0, 800.0);
const LOW: Size = Size::new(1280.0, 640.0);

/// The smallest window Heron allows.
const SMALLEST: Size = Size::new(900.0, 560.0);

/// What a pretend agent is doing.
#[derive(Clone, Copy, PartialEq)]
enum Does {
    Works,
    Waits,
    Asks,
    Idles,
    Ended,
}

fn now() -> u64 {
    heron_core::incus::now()
}

fn agent(number: usize, name: &str, harness: &str, model: &str, does: Does) -> Item {
    let question = Ask {
        id: Some(format!("q{number}")),
        at: now() - 130,
        prompt: Prompt::Confirm {
            title: "Run cargo test in the whole workspace?".to_owned(),
            message: String::new(),
        },
    };
    // An agent in a terminal that Heron cannot ask about waiting only "runs": no worker.
    let worker = (does != Does::Idles).then(|| Worker {
        id: format!("w{number}"),
        model: Some(model.to_owned()),
        task: "A task for the picture".to_owned(),
        said: Some("The parser handles nested lists now, and its tests pass.".to_owned()),
        ended: (does == Does::Ended).then(|| "It ended by itself: the model's server refused (529).".to_owned()),
    });
    Item {
        id: format!("pretend:{number}"),
        source: Source::Process,
        kind: Kind::Agent,
        isolation: Isolation::Process,
        name: name.to_owned(),
        running: does != Does::Ended,
        started_by: match does {
            Does::Idles => "Tern, tab 4".to_owned(),
            _ => "Heron".to_owned(),
        },
        owner: None,
        uses: Uses {
            cpu_percent: Some(if does == Does::Works { 34 } else { 0 }),
            memory_mib: Some(120 + 37 * number as u64),
            ..Uses::default()
        },
        now: match does {
            Does::Works => "working",
            Does::Idles => "runs",
            _ => "waiting for you",
        }
        .to_owned(),
        active: does == Does::Works,
        since: Some(now() - 60 * (3 + number as u64)),
        detail: Detail::Agent {
            state_file: None,
            harness: harness.to_owned(),
            pid: 0,
            folder: Some("/home/u/Projects/heron".to_owned()),
            pane: None,
            session_file: None,
            last_deed: Some("bash cargo test -p heron studio::".to_owned()),
            helpers: Vec::new(),
            asks: if does == Does::Asks { vec![question] } else { Vec::new() },
            worker,
        },
        ending: None,
    }
}

fn runtime(name: &str, kind: &str, model: Option<&str>, gpu_mib: u64) -> Item {
    Item {
        id: format!("process:{name}"),
        source: Source::Process,
        kind: Kind::Model,
        isolation: Isolation::Process,
        name: name.to_owned(),
        running: true,
        started_by: "systemd service".to_owned(),
        owner: None,
        uses: Uses {
            cpu_percent: Some(0),
            memory_mib: Some(410),
            gpu_mib: Some(gpu_mib),
            ..Uses::default()
        },
        now: match model {
            Some(model) => format!("{model} loaded"),
            None => "holds memory on a graphics card".to_owned(),
        },
        active: false,
        since: None,
        detail: Detail::Model {
            runtime: kind.to_owned(),
            pid: 0,
            loaded: model
                .map(|model| Loaded {
                    name: model.to_owned(),
                    memory_mib: gpu_mib,
                    gpu_mib,
                    ..Loaded::default()
                })
                .into_iter()
                .collect(),
        },
        ending: None,
    }
}

fn docker(name: &str, now: &str) -> Item {
    Item {
        id: format!("docker:{name}"),
        source: Source::Docker,
        kind: Kind::Machine,
        isolation: Isolation::Container,
        name: name.to_owned(),
        running: false,
        started_by: "docker compose, project shop".to_owned(),
        owner: None,
        uses: Uses::default(),
        now: now.to_owned(),
        active: false,
        since: None,
        detail: Detail::Docker {
            container_id: "0123456789ab".to_owned(),
            image: "busybox".to_owned(),
            ports: String::new(),
        },
        ending: None,
    }
}

/// A sandbox of the sandbox server: a container, or a virtual machine. `site`: it waits on a
/// yes to reach that site.
fn sandbox(name: &str, vm: bool, task: &str, site: Option<&str>) -> Item {
    let asks = site.map(|site| Ask {
        id: Some(format!("site-{site}")),
        at: now() - 70,
        prompt: Prompt::Rule {
            socket: String::new(),
            title: format!("Wants to reach {site}"),
            detail: "Its commands get \"access denied\" until you allow it.".to_owned(),
            // The three answers the site filter really offers (`server/src/proxy.rs`).
            choices: [
                ("allow-sandbox", "Allow for this sandbox"),
                ("allow-always", "Allow for every sandbox"),
                ("deny", "Keep it blocked"),
            ]
            .map(|(key, label)| Choice {
                key: key.to_owned(),
                label: label.to_owned(),
            })
            .into(),
            note: false,
            gives_up_at: None,
            tries: Some(3),
            last_tried_at: Some(now() - 20),
        },
    });
    Item {
        id: format!("incus:ai-sandbox/{name}"),
        source: Source::Incus,
        kind: Kind::Machine,
        isolation: if vm { Isolation::Vm } else { Isolation::Container },
        name: name.to_owned(),
        running: true,
        started_by: "Parser: nested lists".to_owned(),
        owner: Some("pretend:1".to_owned()),
        uses: Uses {
            cpu_percent: Some(12),
            memory_mib: Some(if vm { 2048 } else { 310 }),
            ..Uses::default()
        },
        now: "running".to_owned(),
        active: false,
        since: None,
        detail: Detail::Incus {
            project: "ai-sandbox".to_owned(),
            template: Some(if vm { "debian-13-vm" } else { "debian-13" }.to_owned()),
            task: Some(task.to_owned()),
            expires_at: Some(now() + 25 * 60),
            snapshots: Vec::new(),
            limits: Limits {
                cpus: Some(2),
                memory_mib: Some(2048),
                disk_gib: Some(10),
            },
            asks: asks.into_iter().collect(),
        },
        ending: None,
    }
}

/// What is on this PC whenever it is on: two model runtimes, and five containers that have
/// not run for months (as on the user's PC on 2026-12-03).
fn furniture() -> Vec<Item> {
    vec![
        runtime("Ollama", "ollama", Some("bge-m3"), 1_180),
        runtime("notes-rerank/serve.py", "python", None, 2_050),
        docker("shop-db-1", "Exited (0) 5 months ago"),
        docker("shop-mail-1", "Exited (2) 5 months ago"),
        docker("shop-search-1", "Exited (0) 5 months ago"),
        docker("ollama", "Created"),
        docker("open-webui", "Created"),
    ]
}

const NAMES: [(&str, &str, &str); 12] = [
    ("Parser: nested lists", "omp", "anthropic/claude-mythos-5-2"),
    ("Docs: write the README", "claude", "claude-opus-5-5"),
    ("Site filter: allow by suffix", "omp", "deepseek/deepseek-v4-pro"),
    ("Studio: label placement", "antigravity", "gemini-4-neon"),
    ("Launcher: crash on empty mods", "codex", "gpt-6.2-astra"),
    ("History: search by folder", "omp", "claude-sonnet-5"),
    ("Tern plugin: lens for diffs", "claude", "claude-opus-5-5"),
    ("Vault: dead wikilinks", "omp", "anthropic/claude-mythos-5-2"),
    ("Sandbox: Windows image", "omp", "deepseek/deepseek-v4-pro"),
    ("Usage: price table", "antigravity", "gemini-4-neon"),
    ("Skua: pill for Heron", "codex", "gpt-6.2-astra"),
    ("Audit: second opinion", "claude", "claude-sonnet-5"),
];

fn cast(does: &[Does]) -> Vec<Item> {
    does.iter()
        .enumerate()
        .map(|(number, does)| {
            let (name, harness, model) = NAMES[number];
            agent(number, name, harness, model, *does)
        })
        .collect()
}

/// The staged states, by name: what is on the PC in each.
fn stages() -> Vec<(&'static str, Vec<Item>)> {
    use Does::{Asks, Ended, Idles, Waits, Works};
    let with = |agents: Vec<Item>, more: Vec<Item>| -> Vec<Item> {
        agents.into_iter().chain(furniture()).chain(more).collect()
    };
    vec![
        ("nothing", Vec::new()),
        ("asking", with(cast(&[Works, Asks]), Vec::new())),
        (
            "twelve",
            with(
                cast(&[
                    Works, Waits, Works, Works, Idles, Waits, Works, Asks, Works, Ended, Waits, Works,
                ]),
                Vec::new(),
            ),
        ),
        // The same twelve with nobody asking: how many cards show when nothing is in the way.
        (
            "calm",
            with(
                cast(&[
                    Works, Waits, Works, Works, Idles, Waits, Works, Works, Works, Ended, Waits, Works,
                ]),
                Vec::new(),
            ),
        ),
        (
            "vm",
            with(
                cast(&[Works, Waits]),
                vec![
                    sandbox(
                        "debian-13-ab12cd",
                        false,
                        "pip install the parser's test tools",
                        Some("pypi.org"),
                    ),
                    sandbox("debian-13-vm-77e0a1", true, "boot the kernel module test", None),
                ],
            ),
        ),
    ]
}

/// A window of `study` in `mode` that has looked at `items` once, with the panel's numbers
/// as on the user's PC.
fn window(mode: Mode, items: &[Item]) -> App {
    let mut app = App::new(None, mode);
    let trace = |name: &str, card, percent: &[u8]| Trace {
        name: name.to_owned(),
        card,
        percent: percent.to_vec(),
    };
    let busy: Vec<u8> = (0..150u32).map(|at| (3 + (at * 7) % 11) as u8).collect();
    let card: Vec<u8> = (0..150u32).map(|at| (18 + (at * 5) % 23) as u8).collect();
    let _ = app.update(Message::Watch(Update::Sight(Sight {
        items: items.to_vec(),
        busy: vec![
            trace("Processor", None, &busy),
            trace("RTX 2080 Ti", Some(0), &card),
            trace("RTX 2080 Ti", Some(1), &[0; 150]),
        ],
        meters: vec![
            Meter::new(Gauge::Ram, "RAM", 14_950, 30_983),
            Meter::new(Gauge::Card(0), "RTX 2080 Ti", 3_092, 11_264),
            Meter::new(Gauge::Card(1), "RTX 2080 Ti", 2_150, 11_264),
        ],
        ..Sight::default()
    })));
    // As on the user's PC: the containers that have not run for months are folded.
    for item in items.iter().filter(|item| item.source == Source::Docker) {
        app.folds.toggle(&folds::key(item)).expect("a fold kept in memory");
    }
    app
}

/// An agent in a plain terminal: `claude` with what it says of itself (`None`: busy;
/// `Some("")`: done with its turn; else what it asks), or another program, of which only
/// its processor tells.
fn in_a_terminal(pid: u32, program: &str, folder: &str, says: Option<&str>) -> Item {
    let claude = program == "claude";
    let asks = says.filter(|asks| claude && !asks.is_empty()).map(|title| Ask {
        id: None,
        at: now() - 70,
        prompt: Prompt::Confirm {
            title: title.to_owned(),
            message: String::new(),
        },
    });
    let (now_words, active) = match (claude, says, &asks) {
        (_, _, Some(_)) => ("asks you something", false),
        (true, None, None) => ("working", true),
        (true, Some(_), None) => ("waiting for you", false),
        (false, ..) => ("quiet", false),
    };
    Item {
        id: format!("process:{pid}"),
        source: Source::Process,
        kind: Kind::Agent,
        isolation: Isolation::Process,
        name: format!("{program} in {folder}"),
        running: true,
        started_by: "a terminal".to_owned(),
        owner: None,
        uses: Uses {
            cpu_percent: Some(if active { 31 } else { 0 }),
            memory_mib: Some(180 + u64::from(pid % 7) * 40),
            ..Uses::default()
        },
        now: now_words.to_owned(),
        active,
        since: Some(now() - 190),
        detail: Detail::Agent {
            harness: program.to_owned(),
            pid,
            folder: Some(format!("/home/u/Projects/{folder}")),
            pane: None,
            state_file: claude.then(|| format!("/home/u/.claude/sessions/{pid}.json")),
            session_file: None,
            last_deed: None,
            helpers: Vec::new(),
            asks: asks.into_iter().collect(),
            worker: None,
        },
        ending: None,
    }
}

/// A window on a PC with none of Tern, Incus, Docker or nvidia-smi: Claude Code and OMP in
/// plain terminals, and Ollama.
fn stranger(mode: Mode) -> App {
    use crate::model::{NOT_INSTALLED, SourceState};
    let mut app = App::new(None, mode);
    let state = |name, missing: Option<&str>| SourceState {
        name,
        missing: missing.map(str::to_owned),
    };
    let busy: Vec<u8> = (0..150u32).map(|at| (3 + (at * 7) % 11) as u8).collect();
    let _ = app.update(Message::Watch(Update::Sight(Sight {
        items: vec![
            in_a_terminal(4101, "claude", "parser", Some("")),
            in_a_terminal(4102, "claude", "docs", Some("It asks for your permission")),
            in_a_terminal(4103, "claude", "site", None),
            in_a_terminal(4104, "omp", "launcher", None),
            runtime("Ollama", "ollama", Some("bge-m3"), 0),
        ],
        sources: vec![
            state("processes", None),
            state("tern", Some(NOT_INSTALLED)),
            state("incus", Some(NOT_INSTALLED)),
            state("docker", Some(NOT_INSTALLED)),
            state("ollama", None),
            state("graphics cards", Some(NOT_INSTALLED)),
        ],
        busy: vec![Trace {
            name: "Processor".to_owned(),
            card: None,
            percent: busy,
        }],
        meters: vec![Meter::new(Gauge::Ram, "RAM", 9_950, 15_800)],
        ..Sight::default()
    })));
    app
}

/// Every tab of a PC without Tern, Incus, Docker and nvidia-smi, in both modes:
/// `wall-stranger-<tab>-<mode>.png`.
#[test]
#[ignore = "writes pictures; needs the graphics card"]
fn strangers_pc() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut camera = Camera::new();
    for (mode, mode_name) in BOTH {
        for (tab, tab_name) in [
            (Tab::Agents, "agents"),
            (Tab::Containers, "containers"),
            (Tab::Vms, "vms"),
            (Tab::Pc, "pc"),
        ] {
            let mut app = stranger(mode);
            let _ = app.update(Message::Tab(tab));
            shoot(
                &mut camera,
                &format!("wall-stranger-{tab_name}-{mode_name}"),
                mode,
                WINDOW,
                &app,
            );
        }
    }
}

/// Draws the window twice. The app's picture is decoded off the drawing thread: the first
/// drawing asks for it and may come out without it, so the second one is the picture kept.
fn shoot(camera: &mut Camera, name: &str, mode: Mode, size: Size, app: &App) {
    camera.shoot(name, mode, size, app.view());
    std::thread::sleep(std::time::Duration::from_millis(150));
    camera.shoot(name, mode, size, app.view());
}

/// Every staged state in both modes, at the size Heron opens with: `wall-<state>-<mode>.png`.
#[test]
#[ignore = "writes pictures; needs the graphics card"]
fn states() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut camera = Camera::new();
    for (stage, items) in stages() {
        for (mode, mode_name) in BOTH {
            let app = window(mode, &items);
            shoot(&mut camera, &format!("wall-{stage}-{mode_name}"), mode, WINDOW, &app);
        }
    }
}

/// The tabs other than the agents', with a sandbox that asks and a virtual machine; a tab
/// with nothing on it; and the wall beside an open view.
#[test]
#[ignore = "writes pictures; needs the graphics card"]
fn tabs() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut camera = Camera::new();
    let stages = stages();
    let stage = |name: &str| &stages.iter().find(|(stage, _)| *stage == name).expect("the stage").1;
    for (mode, mode_name) in BOTH {
        for (tab, tab_name) in [(Tab::Containers, "containers"), (Tab::Vms, "vms"), (Tab::Pc, "pc")] {
            let mut app = window(mode, stage("vm"));
            let _ = app.update(Message::Tab(tab));
            shoot(
                &mut camera,
                &format!("wall-tab-{tab_name}-{mode_name}"),
                mode,
                WINDOW,
                &app,
            );
        }
        // Only agents on the PC: the other tabs hold nothing.
        let mut empty = window(mode, &stage("asking")[..2]);
        let _ = empty.update(Message::Tab(Tab::Vms));
        shoot(
            &mut camera,
            &format!("wall-tab-empty-{mode_name}"),
            mode,
            WINDOW,
            &empty,
        );
        // A click on the sandbox that asks: its view opens, and the wall shows its tab.
        let mut open = window(mode, stage("vm"));
        let _ = open.update(Message::Open(Open::Thing(
            "incus:ai-sandbox/debian-13-ab12cd".to_owned(),
        )));
        assert_eq!(open.tab, Tab::Containers);
        shoot(&mut camera, &format!("wall-view-open-{mode_name}"), mode, WINDOW, &open);
    }
}

/// The narrow window, the low one and the smallest, with twelve agents and with a sandbox
/// that asks.
#[test]
#[ignore = "writes pictures; needs the graphics card"]
fn sizes() {
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut camera = Camera::new();
    let stages = stages();
    for (stage, items) in stages.iter().filter(|(name, _)| matches!(*name, "twelve" | "vm")) {
        for (mode, mode_name) in BOTH {
            for (size, size_name) in [(NARROW, "900"), (LOW, "low"), (SMALLEST, "smallest")] {
                let app = window(mode, items);
                shoot(
                    &mut camera,
                    &format!("wall-{stage}-{size_name}-{mode_name}"),
                    mode,
                    size,
                    &app,
                );
            }
        }
    }
}
