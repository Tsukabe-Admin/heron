//! The graphics cards: which programs hold memory on them, and for what.

use std::{collections::HashMap, process::Command};

use anyhow::{Context, Result, ensure};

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
            self.computes_only = kinds.into_iter().map(|app| (app.pid, app.computes_only)).collect();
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

pub fn cards() -> Result<Vec<Card>> {
    let query = "--query-gpu=name,memory.used,memory.total,utilization.gpu";
    let table = nvidia_smi(&[query, "--format=csv,noheader,nounits"])?;
    let cards = table.lines().filter_map(|line| {
        let mut fields = line.split(',').map(str::trim);
        Some(Card {
            name: model(fields.next()?),
            used_mib: fields.next()?.parse().ok()?,
            total_mib: fields.next()?.parse().ok()?,
            busy_percent: fields.next()?.parse().ok()?,
        })
    });
    Ok(cards.collect())
}

/// A card's model as a person says it: "RTX 2080 Ti" for "NVIDIA GeForce RTX 2080 Ti".
pub fn model(name: &str) -> String {
    let name = name.trim();
    let name = name.strip_prefix("NVIDIA ").unwrap_or(name);
    name.strip_prefix("GeForce ").unwrap_or(name).to_owned()
}

/// What `nvidia-smi` is asked every two seconds while the window is open: it keeps running
/// and prints a line per card each time, which costs far less than starting it each time.
/// The model is last, since it is the one field that could hold a comma.
pub const EVERY_TWO_SECONDS: &[&str] = &[
    "--query-gpu=index,memory.used,memory.total,utilization.gpu,name",
    "--format=csv,noheader,nounits",
    "--loop-ms=2000",
];

/// One card at one moment.
#[derive(Clone, PartialEq, Debug)]
pub struct Now {
    pub index: u32,
    pub used_mib: u64,
    pub total_mib: u64,
    pub busy_percent: u8,
    /// As `model` says it.
    pub model: String,
}

/// One line `EVERY_TWO_SECONDS` prints: "0, 3080, 11264, 35, NVIDIA GeForce RTX 2080 Ti".
pub fn now(line: &str) -> Option<Now> {
    let mut fields = line.splitn(5, ',').map(str::trim);
    Some(Now {
        index: fields.next()?.parse().ok()?,
        used_mib: fields.next()?.parse().ok()?,
        total_mib: fields.next()?.parse().ok()?,
        busy_percent: fields.next()?.parse::<u8>().ok()?.min(100),
        model: model(fields.next()?),
    })
}

/// Every program that holds memory on the card `index`, the ones that draw too:
/// `--query-compute-apps` leaves those out. `(pid, how it uses the card, MiB)`.
pub fn held_on(index: u32) -> Result<Vec<(u32, &'static str, u64)>> {
    Ok(parse_pids(&nvidia_smi(&[
        "-q",
        "-d",
        "PIDS",
        "-i",
        &index.to_string(),
    ])?))
}

/// The process part of `nvidia-smi -q -d PIDS`: for each process its "Process ID", "Type"
/// and "Used GPU Memory" lines, in that order. Memory the driver cannot tell is left out.
fn parse_pids(text: &str) -> Vec<(u32, &'static str, u64)> {
    let mut held = Vec::new();
    let mut pid = None;
    let mut how = None;
    for line in text.lines() {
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
                if let (Some(pid), Some(how), Some(mib)) = (pid.take(), how.take(), mib) {
                    held.push((pid, how, mib));
                }
            }
            _ => {}
        }
    }
    held
}

fn nvidia_smi(args: &[&str]) -> Result<String> {
    let out = Command::new("nvidia-smi")
        .args(args)
        .output()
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
        Some(App {
            pid,
            mib: fields.next()?.parse().ok()?,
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
    }

    #[test]
    fn a_line_of_the_running_query_is_one_card_at_one_moment() {
        assert_eq!(
            now("1, 876, 11264, 7, NVIDIA GeForce RTX 2080 Ti"),
            Some(Now {
                index: 1,
                used_mib: 876,
                total_mib: 11264,
                busy_percent: 7,
                model: "RTX 2080 Ti".to_owned(),
            })
        );
        // A model with a comma in it stays whole.
        assert_eq!(
            now("0, 1, 2, 3, Card, Rev. B").map(|card| card.model),
            Some("Card, Rev. B".to_owned())
        );
        // What it prints when a card cannot be asked.
        assert_eq!(now("0, [N/A], 11264, [N/A], NVIDIA GeForce RTX 2080 Ti"), None);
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
";
        assert_eq!(
            parse_pids(text),
            [
                (5197, "computes", 1296),
                (8606, "draws", 382),
                (359284, "computes and draws", 643)
            ]
        );
    }
}
