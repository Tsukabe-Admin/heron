//! A window that shows the AI sandboxes and what is being done in them.
//!
//! It only reads. The sandboxes come from Incus and the history from the action log, so the
//! window works whether or not an agent or an MCP server is running.

mod app;
mod history;
mod look;
mod watch;

use iced::{Size, window};

fn main() -> iced::Result {
    // `ai-container-shell-dashboard <sandbox>` starts with that sandbox's story in the side panel.
    let open = std::env::args().nth(1);
    iced::application(move || app::App::new(open.clone()), app::App::update, app::App::view)
        .title("AI sandboxes")
        .settings(iced::Settings {
            default_text_size: look::SIZE.into(),
            ..Default::default()
        })
        .window(window::Settings {
            size: Size::new(1280.0, 800.0),
            min_size: Some(Size::new(900.0, 560.0)),
            platform_specific: window::settings::PlatformSpecific {
                application_id: "ai-container-shell-dashboard".into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .font(include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf").as_slice())
        .font(include_bytes!("../assets/fonts/JetBrainsMono-SemiBold.ttf").as_slice())
        .default_font(look::MONO)
        .style(|_, _| iced::theme::Style {
            background_color: look::GROUND,
            text_color: look::INK,
        })
        .subscription(app::App::subscription)
        .run()
}
