//! The graphics cards: which programs hold memory on them, and for what; how warm they are,
//! the power they draw, and their fans.

use std::{collections::HashMap, time::Duration};

use anyhow::{Context, Result, ensure};

use crate::{model::Health, sources::feed};

/// A program that holds memory on a graphics card.
#[derive(Clone, PartialEq, Debug)]
pub struct App {
    pub pid: u32,
    pub mib: u64,
    /// It only computes on the card and draws nothing. That is what running a model looks
    /// like; a window that draws with the card (a terminal, a browser) is listed as well,
    /// but as "G" or "C+G".
    pub computes_only: bool,
}

/// One card, for the view of a model runtime.
#[derive(Clone, PartialEq, Debug, serde::Serialize)]
pub struct Card {
    pub name: String,
    pub used_mib: u64,
    pub total_mib: u64,
    pub busy_percent: u32,
    pub health: Health,
}

/// Remembers which programs only compute. Who holds how much is asked with
/// `--query-compute-apps`; whether a program computes or draws only `nvidia-smi pmon` says,
/// and that costs twelve times as much, so it is asked once per program.
#[derive(Default)]
pub struct Kinds {
    computes_only: HashMap<u32, bool>,
}

impl Kinds {
    pub fn apps(&mut self) -> Result<Vec<App>> {
        let table = nvidia_smi(&["--query-compute-apps=pid,used_memory", "--format=csv,noheader,nounits"])?;
        let held: Vec<(u32, u64)> = table.lines().filter_map(held).collect();
        if held.iter().any(|(pid, _)| !self.computes_only.contains_key(pid)) {
            let kinds = parse_apps(&nvidia_smi(&["pmon", "--count", "1", "--select", "m"])?);
            self.computes_only = fold_kinds(kinds);
        }
        // A number that is free again may be given to another program.
        self.computes_only
            .retain(|pid, _| held.iter().any(|(holder, _)| holder == pid));
        let apps = held.into_iter().map(|(pid, mib)| App {
            pid,
            mib,
            computes_only: self.computes_only.get(&pid) == Some(&true),
        });
        Ok(apps.collect())
    }
}

/// One line of `--query-compute-apps=pid,used_memory`: "5197, 1296".
fn held(line: &str) -> Option<(u32, u64)> {
    let (pid, mib) = line.split_once(',')?;
    Some((pid.trim().parse().ok()?, mib.trim().parse().ok()?))
}

/// One look at every graphics card, keeping each card's own number.
pub fn cards_now() -> Result<Vec<Now>> {
    let table = nvidia_smi(&[QUERY, "--format=csv,noheader,nounits"])?;
    Ok(table.lines().filter_map(now).collect())
}

pub fn cards() -> Result<Vec<Card>> {
    let cards = cards_now()?.into_iter().map(|card| Card {
        name: card.model,
        used_mib: card.used_mib,
        total_mib: card.total_mib,
        busy_percent: card.busy_percent.into(),
        health: card.health,
    });
    Ok(cards.collect())
}

/// A card's model as a person says it: "RTX 2080 Ti" for "NVIDIA GeForce RTX 2080 Ti".
pub fn model(name: &str) -> String {
    let name = name.trim();
    let name = name.strip_prefix("NVIDIA ").unwrap_or(name);
    name.strip_prefix("GeForce ").unwrap_or(name).to_owned()
}

/// What `nvidia-smi` is asked about each card: its number, its memory (what is in use, what it
/// has, and what is free, which is less than the rest by what the driver keeps for itself),
/// how busy it is, how warm, its power and fan, why its clocks are held back, and its model.
/// The model is last, since it is the one field that could hold a comma. Why its clocks are
/// held back is asked by its old name, `clocks_throttle_reasons.active`: newer drivers know it
/// as `clocks_event_reasons.active` too and give the same, but older ones refuse the whole
/// query over a name they do not know.
const QUERY: &str = "--query-gpu=index,memory.used,memory.total,memory.free,utilization.gpu,temperature.gpu,\
                     power.draw,power.limit,fan.speed,clocks_throttle_reasons.active,name";

/// What `nvidia-smi` is asked every two seconds while the window is open: it keeps running
/// and prints a line per card each time, which costs far less than starting it each time.
pub const EVERY_TWO_SECONDS: &[&str] = &[QUERY, "--format=csv,noheader,nounits", "--loop-ms=2000"];

/// Why a card's clocks are held back, as bits of `clocks_throttle_reasons.active` (NVIDIA's
/// `nvml.h`): its hardware slows it down (0x8), too hot by the driver's measure (0x20) or the
/// hardware's (0x40), or its power is braked (0x80). Holding back at the power limit (0x4) is
/// what a card at full work does all the time, and no reason to warn.
const SLOWED: u64 = 0x8 | 0x20 | 0x40 | 0x80;

/// One card at one moment.
#[derive(Clone, PartialEq, Debug)]
pub struct Now {
    pub index: u32,
    pub used_mib: u64,
    pub total_mib: u64,
    pub free_mib: u64,
    pub busy_percent: u8,
    pub health: Health,
    /// As `model` says it.
    pub model: String,
}

/// One line of `QUERY`: "0, 2884, 11264, 7928, 28, 43.62, 73.14, 250.00, 52,
/// 0x0000000000000001, NVIDIA GeForce RTX 2080 Ti". A card that cannot tell its memory or how
/// busy it is gives no reading; one that cannot tell its warmth, power or fan ("[N/A]") gives
/// one without them.
pub fn now(line: &str) -> Option<Now> {
    // Each field in its turn: what a struct is built of is worked out in the order it is written.
    let mut fields = line.splitn(11, ',').map(str::trim);
    Some(Now {
        index: fields.next()?.parse().ok()?,
        used_mib: fields.next()?.parse().ok()?,
        total_mib: fields.next()?.parse().ok()?,
        free_mib: fields.next()?.parse().ok()?,
        busy_percent: fields.next()?.parse::<u8>().ok()?.min(100),
        health: Health {
            celsius: reading(fields.next()?),
            watts: reading(fields.next()?),
            watts_limit: reading(fields.next()?),
            fan_percent: reading(fields.next()?),
            slowed: fields
                .next()?
                .strip_prefix("0x")
                .and_then(|bits| u64::from_str_radix(bits, 16).ok())
                .is_some_and(|bits| bits & SLOWED != 0),
        },
        model: model(fields.next()?),
    })
}

/// A number `nvidia-smi` prints, to the nearest whole one: "43.62" °C is 44, "73.14" W is 73.
/// What it prints for a reading the card does not give ("[N/A]", "[Not Supported]") is none.
fn reading(field: &str) -> Option<u32> {
    let value: f32 = field.parse().ok()?;
    (value.is_finite() && value >= 0.0).then(|| value.round() as u32)
}

/// Every program that holds memory on the card `index`, the ones that draw too:
/// `--query-compute-apps` leaves those out. `(pid, how it uses the card, MiB)`.
pub fn held_on(index: u32) -> Result<Vec<(u32, &'static str, u64)>> {
    let text = nvidia_smi(&["-q", "-d", "PIDS", "-i", &index.to_string()])?;
    Ok(parse_pids(&text)
        .into_iter()
        .map(|(_, pid, how, mib)| (pid, how, mib))
        .collect())
}

/// What one process holds on one card.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Held {
    pub card: u32,
    pub pid: u32,
    pub mib: u64,
}

/// What every process holds on every card, in one call.
pub fn held_on_every_card() -> Result<Vec<Held>> {
    let text = nvidia_smi(&["-q", "-d", "PIDS"])?;
    let held = parse_pids(&text)
        .into_iter()
        .map(|(card, pid, _, mib)| Held { card, pid, mib });
    Ok(held.collect())
}

/// The process part of `nvidia-smi -q -d PIDS`: for each card a "GPU 00000000:01:00.0" line,
/// in the order of the cards' indexes, then for each process its "Process ID", "Type" and
/// "Used GPU Memory" lines. `(card, pid, how it uses the card, MiB)`, the card counted from
/// the first one listed. Memory the driver cannot tell is left out.
fn parse_pids(text: &str) -> Vec<(u32, u32, &'static str, u64)> {
    let mut held = Vec::new();
    let mut card = None;
    let mut pid = None;
    let mut how = None;
    for line in text.lines() {
        if line.starts_with("GPU ") {
            card = Some(card.map_or(0, |card: u32| card + 1));
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "Process ID" => (pid, how) = (value.parse().ok(), None),
            "Type" => {
                how = Some(match value {
                    "C" => "computes",
                    "G" => "draws",
                    _ => "computes and draws",
                });
            }
            "Used GPU Memory" => {
                let mib = value.strip_suffix("MiB").and_then(|mib| mib.trim().parse().ok());
                if let (Some(card), Some(pid), Some(how), Some(mib)) = (card, pid.take(), how.take(), mib) {
                    held.push((card, pid, how, mib));
                }
            }
            _ => {}
        }
    }
    held
}

fn fold_kinds(apps: impl IntoIterator<Item = App>) -> HashMap<u32, bool> {
    let mut computes_only = HashMap::new();
    for app in apps {
        computes_only
            .entry(app.pid)
            .and_modify(|only: &mut bool| *only &= app.computes_only)
            .or_insert(app.computes_only);
    }
    computes_only
}

fn nvidia_smi(args: &[&str]) -> Result<String> {
    let out = feed::output_within("nvidia-smi", args, Duration::from_secs(10))
        .context("no NVIDIA graphics card tool (`nvidia-smi`) on this PC")?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr).trim().to_owned()
    );
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Lines of "card pid type MiB MiB name"; headings start with `#`, and an idle card has
/// dashes where the numbers would be.
fn parse_apps(table: &str) -> Vec<App> {
    let rows = table.lines().filter(|line| !line.starts_with('#'));
    let apps = rows.filter_map(|row| {
        let mut fields = row.split_whitespace().skip(1);
        let pid = fields.next()?.parse().ok()?;
        let kind = fields.next()?;
        let fb = fields.next()?;
        Some(App {
            pid,
            mib: fb.parse().unwrap_or(0),
            computes_only: kind == "C",
        })
    });
    apps.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_that_compute_are_told_from_those_that_draw() {
        let table = "\
# gpu         pid   type     fb   ccpm    command 
# Idx           #    C/G     MB     MB    name 
    0       5197     C   1296      0    python         
    0       8606     G    320      0    niri           
    0     359284   C+G    696      0    tern           
    1       6892     C    868      0    llama-server   
    1          -     -      -      -    -              
";
        let apps = parse_apps(table);
        assert_eq!(apps.len(), 4);
        assert_eq!((apps[0].pid, apps[0].mib, apps[0].computes_only), (5197, 1296, true));
        assert!(!apps[1].computes_only && !apps[2].computes_only);
        assert_eq!((apps[3].pid, apps[3].mib, apps[3].computes_only), (6892, 868, true));

        // A process with `-` for fb memory is kept, and multi-GPU rows fold with AND.
        let multi = "\
# gpu         pid   type     fb   ccpm    command
    0        7000     C      -      0    python
    0        8000     G    100      0    tern
    1        8000     C    200      0    tern
    0        9000     C    100      0    llama-server
    1        9000     G    200      0    llama-server
";
        let apps = parse_apps(multi);
        assert_eq!(apps.len(), 5);
        assert_eq!((apps[0].pid, apps[0].mib, apps[0].computes_only), (7000, 0, true));
        let folded = fold_kinds(apps);
        assert_eq!(folded.get(&7000), Some(&true));
        assert_eq!(folded.get(&8000), Some(&false));
        assert_eq!(folded.get(&9000), Some(&false));
    }

    #[test]
    fn a_line_of_the_running_query_is_one_card_at_one_moment() {
        // As this PC's driver (620.70) prints it: the temperature with two decimals. What is
        // free is less than what is left of the total: the driver keeps 430 MiB for itself.
        assert_eq!(
            now("1, 876, 11264, 9958, 7, 29.97, 19.40, 150.00, 52, 0x0000000000000001, NVIDIA GeForce RTX 2080 Ti"),
            Some(Now {
                index: 1,
                used_mib: 876,
                total_mib: 11264,
                free_mib: 9958,
                busy_percent: 7,
                health: Health {
                    celsius: Some(30),
                    watts: Some(19),
                    watts_limit: Some(150),
                    fan_percent: Some(52),
                    slowed: false,
                },
                model: "RTX 2080 Ti".to_owned(),
            })
        );
        // A model with a comma in it stays whole.
        assert_eq!(
            now("0, 1, 2, 1, 3, 40, 50, 60, 70, 0x0, Card, Rev. B").map(|card| card.model),
            Some("Card, Rev. B".to_owned())
        );
        // What it prints when a card cannot be asked.
        assert_eq!(
            now("0, [N/A], 11264, [N/A], [N/A], [N/A], [N/A], [N/A], [N/A], [N/A], NVIDIA GeForce RTX 2080 Ti"),
            None
        );
        // A line cut short says nothing.
        assert_eq!(now("0, 2884, 11264, 7928, 28, NVIDIA GeForce RTX 2080 Ti"), None);
    }

    #[test]
    fn what_a_card_does_not_tell_is_left_out_and_the_rest_is_read() {
        // A card cooled by the case's fans, which cannot measure its power either.
        let quiet =
            now("0, 512, 8192, 7400, 3, 41, [N/A], [Not Supported], [N/A], 0x0000000000000000, Tesla T4").unwrap();
        assert_eq!(
            quiet.health,
            Health {
                celsius: Some(41),
                ..Health::default()
            }
        );
        assert_eq!((quiet.used_mib, quiet.busy_percent), (512, 3));
        assert_eq!(quiet.health.words(usize::MAX), "41 °C");
        assert_eq!(quiet.health.warning(usize::MAX), None);
        // Nothing told at all.
        let blind = now("0, 512, 8192, 7400, 3, [N/A], [N/A], [N/A], [N/A], [N/A], Tesla T4").unwrap();
        assert_eq!(blind.health, Health::default());
        assert_eq!(blind.health.words(usize::MAX), "");
    }

    #[test]
    fn a_hot_card_or_one_that_slows_itself_down_is_warned_of_in_the_words_that_fit() {
        let at = |line: &str| now(line).unwrap().health;
        // At full work, held at its power limit (0x4): that is no reason to warn.
        let busy = at("0, 9000, 11264, 1800, 100, 83.9, 249.6, 250.00, 78, 0x0000000000000004, RTX 2080 Ti");
        assert_eq!(busy.warning(usize::MAX), None);
        assert_eq!(busy.words(usize::MAX), "84 °C, 250 of 250 W, fan at 78%");
        // Under a dial: fewer words, as many as fit.
        assert_eq!(busy.words(16), "84 °C, 250 W");
        assert_eq!(busy.words(8), "84 °C");
        // Past the temperature it is made to hold.
        let hot = at("0, 9000, 11264, 1800, 100, 86.20, 241.08, 250.00, 100, 0x0000000000000004, RTX 2080 Ti");
        assert_eq!(hot.warning(16).as_deref(), Some("86 °C, too hot"));
        assert_eq!(hot.warning(8).as_deref(), Some("86 °C"));
        assert_eq!(
            hot.words(usize::MAX),
            "241 of 250 W, fan at 100%",
            "the warning names the temperature"
        );
        // Slowed down by heat (0x20 and 0x40 with the power limit), and hot.
        let braked = at("0, 9000, 11264, 1800, 100, 91, 180, 250, 100, 0x0000000000000064, RTX 2080 Ti");
        assert!(braked.slowed);
        assert_eq!(braked.warning(16).as_deref(), Some("91 °C, too hot"));
        assert_eq!(
            braked.warning(usize::MAX).as_deref(),
            Some("91 °C, too hot, slowed down to protect itself")
        );
        // Its hardware brakes it (0x8) while it is cool: the power supply asked it to.
        let cool = at("1, 900, 11264, 9900, 40, 52, 90, 150, 40, 0x0000000000000008, RTX 2080 Ti");
        assert_eq!(cool.warning(16).as_deref(), Some("slowed down"));
        assert_eq!(
            cool.warning(3).as_deref(),
            Some("slowed"),
            "the fewest words, even past the room"
        );
        assert_eq!(cool.words(16), "52 °C, 90 W");
    }

    #[test]
    fn every_program_on_a_card_is_listed_the_ones_that_draw_too() {
        let text = "\
==============NVSMI LOG==============
Attached GPUs                                          : 2
GPU 00000000:01:00.0
    Processes
        GPU instance ID                   : N/A
        Compute instance ID               : N/A
        Process ID                        : 5197
            Type                          : C
            Name                          : /home/u/venv/bin/python
            Used GPU Memory               : 1296 MiB
        GPU instance ID                   : N/A
        Compute instance ID               : N/A
        Process ID                        : 8606
            Type                          : G
            Name                          : niri
            Used GPU Memory               : 382 MiB
        Process ID                        : 9001
            Type                          : G
            Name                          : hidden
            Used GPU Memory               : Not available
        Process ID                        : 359284
            Type                          : C+G
            Name                          : /home/u/.omp/tern/tern
            Used GPU Memory               : 643 MiB
GPU 00000000:05:00.0
    Processes
        GPU instance ID                   : N/A
        Compute instance ID               : N/A
        Process ID                        : 8606
            Type                          : G
            Name                          : niri
            Used GPU Memory               : 4 MiB
        Process ID                        : 2133473
            Type                          : C
            Name                          : /usr/local/lib/ollama/llama-server
            Used GPU Memory               : 860 MiB
";
        // The second card's processes are on card 1: nvidia-smi lists the cards by index.
        assert_eq!(
            parse_pids(text),
            [
                (0, 5197, "computes", 1296),
                (0, 8606, "draws", 382),
                (0, 359284, "computes and draws", 643),
                (1, 8606, "draws", 4),
                (1, 2133473, "computes", 860),
            ]
        );
    }
}
