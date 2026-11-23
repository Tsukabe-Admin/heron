//! The card that opens over the window when a dial of the panel is clicked: what holds the
//! memory the dial shows, program by program, like a task manager's list. Each program has a
//! bar of its share of the memory in use, in the dial's colour, so the bars add up to the
//! whole of what the dial shows.

use iced::{
    Center, Color, Element, Fill, Length, Size,
    alignment::Horizontal,
    widget::{Column, column, container, row, scrollable, space},
};

use crate::{
    app::{Message, press},
    look::{self, ON_VIEW, ON_VIEW_SOFT, Press, cut, fact, title, typed},
    model::{Gauge, Holder, Meter},
    view::Seen,
};

/// How many programs in RAM are named; the rest are counted together. A card has few, so all
/// of them are named.
const NAMED: usize = 12;
/// How wide the card is at most, how far it keeps from the window's edges, and the room
/// inside it.
const WIDEST: f32 = 680.0;
const OFF_EDGE: f32 = look::S32;
const PAD: f32 = look::S28;
/// How long a bar is, and how wide the amount after it: "10.9 GB".
const BAR: f32 = look::S32 * 5.0;
const AMOUNT: f32 = look::S16 * 4.0;
/// Room between a row's words, its bar and its amount.
const GAP: f32 = look::S16;

/// The card for `meter`, as big as `window` allows. `seen` is what its source said last;
/// `colour` is its dial's.
pub fn card<'a>(meter: &'a Meter, colour: Color, seen: Option<&'a Seen>, window: Size) -> Element<'a, Message> {
    let width = (window.width - 2.0 * OFF_EDGE).min(WIDEST);
    // What is left for a row's words beside its bar and its amount.
    let words = width - 2.0 * PAD - BAR - AMOUNT - 2.0 * GAP - look::SCROLLBAR_ROOM;
    let head = row![
        title(meter.full_name(), ON_VIEW).width(Fill),
        press("Close", Press::Plain, Message::Uninspect)
    ]
    .spacing(look::S12)
    .align_y(Center);
    let total = look::memory(meter.total_mib);
    let used = look::memory(meter.used_mib);
    // "3.1 of 11.0 GB", or "880 MB of 11.0 GB".
    let used = match (used.strip_suffix(" GB"), total.ends_with(" GB")) {
        (Some(number), true) => number.to_owned(),
        _ => used,
    };
    let in_use = fact(format!("{used} of {total} in use"), ON_VIEW_SOFT);
    let list: Element<'a, Message> = match seen {
        None => fact("Looking…", ON_VIEW_SOFT).into(),
        Some(Seen::Holders(holders)) if holders.is_empty() => {
            fact("No program holds memory on it.", ON_VIEW_SOFT).into()
        }
        Some(Seen::Holders(holders)) => rows(meter, holders, colour, words),
        Some(Seen::Nothing(why)) => fact(why.as_str(), ON_VIEW_SOFT).into(),
        Some(_) => space().into(),
    };
    let page = column![
        head,
        in_use,
        space().height(look::S24),
        look::label("What uses it").color(ON_VIEW_SOFT),
        space().height(look::S8),
        scrollable(list)
            .direction(look::scrollbar())
            .style(look::scroll(ON_VIEW_SOFT)),
    ]
    .padding(PAD);
    let sheet = container(page).width(width).style(look::view);
    container(sheet)
        .padding(iced::Padding::ZERO.top(1))
        .max_height(window.height - 2.0 * OFF_EDGE)
        .style(look::view_rim)
        .into()
}

/// A row for each program that holds some of `meter`, the most first, then what no one
/// program holds.
fn rows<'a>(meter: &'a Meter, holders: &'a [Holder], colour: Color, words: f32) -> Element<'a, Message> {
    let named = match meter.gauge {
        Gauge::Ram => NAMED,
        Gauge::Card(_) => holders.len(),
    };
    let in_use = meter.used_mib.max(1) as f32;
    let line = |name: String, about: String, command: Option<&str>, mib: u64, tone: Color| {
        let mut said = column![row![fact(name, tone), fact(about, ON_VIEW_SOFT)].spacing(look::S8)].width(Fill);
        if let Some(command) = command.filter(|command| !command.is_empty()) {
            said = said.push(container(typed(cut(command, look::fits_typed(words)), ON_VIEW_SOFT)).clip(true));
        }
        row![
            said,
            look::bar(mib as f32 / in_use, colour, BAR),
            container(fact(look::memory(mib), tone))
                .width(AMOUNT)
                .align_x(Horizontal::Right),
        ]
        .spacing(GAP)
        .align_y(Center)
    };
    let mut list = Column::new().spacing(look::S12).width(Length::Fill);
    for holder in &holders[..named.min(holders.len())] {
        let about = match (holder.how, holder.processes) {
            (Some(how), _) => format!("{how}, pid {}", holder.pid),
            (None, 1) => format!("pid {}", holder.pid),
            (None, processes) => format!("{processes} processes"),
        };
        list = list.push(line(
            holder.name.clone(),
            about,
            Some(&holder.command),
            holder.mib,
            ON_VIEW,
        ));
    }
    let others = holders.get(named..).unwrap_or_default();
    if !others.is_empty() {
        let mib = others.iter().map(|holder| holder.mib).sum();
        let count = match others.len() {
            1 => "1 more program".to_owned(),
            count => format!("{count} more programs"),
        };
        list = list.push(line(count, String::new(), None, mib, ON_VIEW_SOFT));
    }
    // What the memory in use holds beyond what each program holds of its own.
    let held: u64 = holders.iter().map(|holder| holder.mib).sum();
    let rest = meter.used_mib.saturating_sub(held);
    if rest >= 10 {
        let (name, about) = match meter.gauge {
            Gauge::Ram => (
                "Shared, and the system's own",
                "files and libraries in memory, the kernel",
            ),
            Gauge::Card(_) => ("Held by no one program", "the driver's own"),
        };
        list = list.push(line(name.to_owned(), about.to_owned(), None, rest, ON_VIEW_SOFT));
    }
    list.into()
}
