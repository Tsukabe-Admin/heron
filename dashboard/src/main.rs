//! A window that shows everything on this PC that runs AI or is run by one: agents, the
//! programs that run language models, containers and virtual machines.
//!
//! It works whether or not an agent or an MCP server is running. Looking changes nothing;
//! things are done on purpose, from a thing's view: answering an agent's question, giving an
//! agent a task (`--worker` is the program that keeps such an agent), ending a program, and
//! having Ollama let go of a model or load one again so that it goes onto a graphics card.
//! While the window is open it tells the desktop when an
//! agent starts to wait for you, and keeps the PC from sleeping while something is in use;
//! switches at its foot turn either off.
//!
//! `--json` prints what it sees, and `--view <name>` what the view of one thing shows, both
//! from the same code the window uses. `<name>` alone opens the window with that thing's
//! view open, `--task` with the view where a task for a new agent is written, `--studio` with
//! Heron Studio, `--settings` with Settings (Day & Night sync, alerts, keep-awake and Studio),
//! and `--history` with History: `--history usage` and `--history sandboxes` on those tabs (`--log`
//! is the second), `--history search <words>` with what the words find, and `--history <file>` with
//! the session kept in that file open. `--sample` writes down how busy and how full this PC was
//! over the last minute, for the panel's longer spans, unless the window does that itself: the
//! user timer `heron-sample.timer` runs it each minute.

mod accepted;
mod app;
mod awake;
mod change;
mod changes;
mod copy;
mod end;
mod folds;
mod form;
mod git;
mod graph;
mod harness;
mod history;
mod holding;
mod look;
mod lookout;
mod model;
mod notify;
mod past;
mod prose;
mod samples;
mod settings;
mod sight;
mod sources;
mod status;
mod studio;
mod switches;
mod terminal;
mod view;
mod wall_clay;
mod wall_feed;
mod worker;

use anyhow::Context;
use iced::{Size, window};

/// What `heron --help` prints, and what follows the complaint about an option it does not take.
const USAGE: &str = "\
Heron: a window that shows everything on this PC that runs AI or is run by one.

  heron                      open the window
  heron <name>               open it on the view of one thing, by the name `--json` gives it
  heron --task               open it where a task for a new agent is written
  heron --studio             open it on Heron Studio
  heron --settings           open it on Settings
  heron --history            open it on History; then also one of:
        usage | sandboxes | search <words> | <session file>
  heron --log                the same as `--history sandboxes`

  heron --json               print what the window sees, and end
  heron --view <name>        print what the view of one thing shows, and end
  heron --sample             note how busy this PC was over the last minute
                             (the timer heron-sample.timer runs this)
  heron --help, --version

`heron --worker ...` is how Heron keeps an agent it started; it is not for use by hand.
";

fn main() -> iced::Result {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    match arguments[..] {
        ["--help" | "-h"] => {
            print!("{USAGE}");
            return Ok(());
        }
        ["--version" | "-V"] => {
            println!("heron {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        _ => {}
    }
    let done = match arguments[..] {
        ["--json"] => Some(lookout::once().and_then(|sight| {
            println!("{}", serde_json::to_string_pretty(&sight)?);
            Ok(())
        })),
        ["--view", name] => Some(view_of(name).map(|json| println!("{json}"))),
        ["--worker", id, folder, harness, model] => Some(worker::keep(id, folder, harness, model)),
        ["--sample"] => Some(samples::take()),
        _ => None,
    };
    match done {
        Some(Ok(())) => return Ok(()),
        Some(Err(error)) => {
            eprintln!("{error:#}");
            std::process::exit(1);
        }
        None => {}
    }
    let (open, history) = match arguments[..] {
        ["--log"] | ["--history", "sandboxes"] => (Some(app::Open::History), Some(app::Start::Sandboxes)),
        ["--history"] => (Some(app::Open::History), Some(app::Start::Sessions)),
        ["--history", "usage"] => (Some(app::Open::History), Some(app::Start::Usage)),
        ["--history", "search", ref words @ ..] => {
            (Some(app::Open::History), Some(app::Start::Search(words.join(" "))))
        }
        ["--history", file] if !file.starts_with('-') => {
            (Some(app::Open::History), Some(app::Start::Session(file.into())))
        }
        ["--studio"] => (Some(app::Open::Studio), None),
        ["--settings"] => (Some(app::Open::Settings), None),
        ["--task"] => (Some(app::Open::NewTask), None),
        // A word that starts with a dash is an option that was mistyped or given the wrong
        // words after it, never the name of a thing: no agent, sandbox or container has such
        // a name. Opening the window on it would show "It no longer exists."
        [option, ..] if option.starts_with('-') => {
            eprint!("heron: it does not take `{}`.\n\n{USAGE}", arguments.join(" "));
            std::process::exit(2);
        }
        [name, ..] => (Some(app::Open::Thing(name.to_owned())), None),
        [] => (None, None),
    };
    let day_night = settings::DayNight::load();
    let desktop_pref = if day_night.is_window_desktop_sync() {
        look::desktop()
    } else {
        None
    };
    let start_min =
        settings::env_override_minutes().unwrap_or_else(|| settings::local_minutes(std::time::SystemTime::now()));
    let mode = day_night.initial_window_mode(look::Mode::at_start(), start_min, desktop_pref);
    iced::application(
        move || {
            let app = app::App::new(open.clone(), mode).remembering(folds::Folds::load(), accepted::Accepted::load());
            let mut app = app
                .acting(switches::Switches::load())
                .with_day_night(day_night.clone(), desktop_pref)
                .reading_history(app::Sources::of_this_pc());
            if let Some(start) = history.clone() {
                app = app.starting_history(start);
            }
            let first = app.first_task();
            (app, first)
        },
        app::App::update,
        app::App::view,
    )
    .title("Heron")
    .settings(iced::Settings {
        default_text_size: look::SMALL.into(),
        ..Default::default()
    })
    .window(window::Settings {
        size: Size::new(1280.0, 800.0),
        min_size: Some(Size::new(900.0, 560.0)),
        platform_specific: window::settings::PlatformSpecific {
            application_id: "heron".into(),
            ..Default::default()
        },
        ..Default::default()
    })
    .font(include_bytes!("../assets/fonts/Nunito-SemiBold.ttf").as_slice())
    .font(include_bytes!("../assets/fonts/Nunito-ExtraBold.ttf").as_slice())
    .font(include_bytes!("../assets/fonts/Fredoka-SemiBold.ttf").as_slice())
    .font(include_bytes!("../assets/fonts/JetBrainsMono-Medium.ttf").as_slice())
    .font(include_bytes!("../assets/fonts/SkerrieRound.ttf").as_slice())
    .font(include_bytes!("../assets/fonts/SkerrieCaps.ttf").as_slice())
    .default_font(look::DEFAULT_FONT)
    .theme(app::App::theme)
    .subscription(app::App::subscription)
    .run()
}

/// What the view of the item called `name` shows right now, as JSON.
fn view_of(name: &str) -> anyhow::Result<String> {
    let sight = lookout::once()?;
    let item = sight.items.iter().find(|item| item.name == name || item.id == name);
    let item = item.with_context(|| format!("nothing on the wall is called {name}"))?;
    let wants = view::Want::of(item).into_iter();
    let view: Vec<_> = wants
        .map(|want| (want.look(), want))
        .map(|(seen, want)| (want, seen))
        .collect();
    Ok(serde_json::to_string_pretty(
        &serde_json::json!({ "item": item, "view": view }),
    )?)
}
