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
            name: fields.next()?.trim_start_matches("NVIDIA ").to_owned(),
            used_mib: fields.next()?.parse().ok()?,
            total_mib: fields.next()?.parse().ok()?,
            busy_percent: fields.next()?.parse().ok()?,
        })
    });
    Ok(cards.collect())
}

/// What `nvidia-smi` is asked every two seconds while the window is open: it keeps running
/// and prints a line per card each time, which costs far less than starting it each time.
pub const EVERY_TWO_SECONDS: &[&str] = &[
    "--query-gpu=index,memory.used,memory.total,utilization.gpu",
    "--format=csv,noheader,nounits",
    "--loop-ms=2000",
];

/// One card at one moment.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Now {
    pub index: u32,
    pub used_mib: u64,
    pub total_mib: u64,
    pub busy_percent: u8,
}

/// One line `EVERY_TWO_SECONDS` prints: "0, 3080, 11264, 35".
pub fn now(line: &str) -> Option<Now> {
    let mut fields = line.split(',').map(str::trim);
    Some(Now {
        index: fields.next()?.parse().ok()?,
        used_mib: fields.next()?.parse().ok()?,
        total_mib: fields.next()?.parse().ok()?,
        busy_percent: fields.next()?.parse::<u8>().ok()?.min(100),
    })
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
            now("1, 876, 11264, 7"),
            Some(Now {
                index: 1,
                used_mib: 876,
                total_mib: 11264,
                busy_percent: 7
            })
        );
        // What it prints when a card cannot be asked.
        assert_eq!(now("0, [N/A], 11264, [N/A]"), None);
    }
}
