//! A window that shows everything on this PC that runs AI or is run by one: agents, the
//! programs that run language models, containers and virtual machines.
//!
//! It works whether or not an agent or an MCP server is running. Looking changes nothing;
//! three things are done on purpose, from a thing's view: answering an agent's question,
//! giving an agent a task (`--worker` is the program that keeps such an agent), and ending
//! a program.
//!
//! `--json` prints what it sees, and `--view <name>` what the view of one thing shows, both
//! from the same code the window uses. `<name>` alone opens the window with that thing's
//! view open, `--log` with the log of what agents did in sandboxes, and `--task` with the
//! view where a task for a new agent is written.

mod app;
mod end;
mod form;
mod history;
mod look;
mod lookout;
mod model;
mod sight;
mod sources;
mod view;
mod worker;

use anyhow::Context;
use iced::{Size, window};

fn main() -> iced::Result {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let done = match arguments[..] {
        ["--json"] => Some(lookout::once().and_then(|sight| {
            println!("{}", serde_json::to_string_pretty(&sight)?);
            Ok(())
        })),
        ["--view", name] => Some(view_of(name).map(|json| println!("{json}"))),
        ["--worker", id, folder] => Some(worker::keep(id, folder)),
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
    let open = match arguments.first() {
        Some(&"--log") => Some(app::Open::Log),
        Some(&"--task") => Some(app::Open::NewTask),
        Some(name) => Some(app::Open::Thing((*name).to_owned())),
        None => None,
    };
    iced::application(move || app::App::new(open.clone()), app::App::update, app::App::view)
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
        .font(include_bytes!("../assets/fonts/ZenKakuGothicNew-Regular.ttf").as_slice())
        .font(include_bytes!("../assets/fonts/ZenKakuGothicNew-Medium.ttf").as_slice())
        .font(include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf").as_slice())
        .font(include_bytes!("../assets/fonts/HeronCaps.ttf").as_slice())
        .default_font(look::DEFAULT_FONT)
        .style(|_, _| iced::theme::Style {
            background_color: look::PAPER,
            text_color: look::INK,
        })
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
