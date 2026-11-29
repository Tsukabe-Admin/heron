//! What holds memory: the programs in the PC's RAM, and the processes on a graphics card.
//! Read only while the card that shows it is open over the window.

use std::{
    collections::{HashMap, HashSet},
    fs,
};

use anyhow::{Context, Result};

use crate::{
    look,
    model::{Holder, shown},
    sources::{gpu, procs},
};

/// One process, as far as its memory goes.
struct Sample {
    pid: u32,
    parent: u32,
    name: String,
    /// The program's file; `None` where it cannot be read, as for another user's process.
    file: Option<String>,
    /// Its own memory: what is resident and shared with no other process. Libraries, files
    /// and shared memory it maps are left out, so that nothing is counted twice.
    own_kib: u64,
}

/// The programs in RAM, the most first. A process and its children that run the same file
/// (a browser and its tabs) are one program; the same file started apart (two Python
/// scripts) is two.
pub fn ram() -> Result<Vec<Holder>> {
    let page_kib = procs::page_kib();
    let samples = fs::read_dir("/proc")
        .context("cannot read /proc")?
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .filter_map(|pid| sample(pid, page_kib))
        .collect();
    Ok(programs(samples, procs::command_line))
}

/// What one process holds; `None` for one that ended meanwhile and for the kernel's own.
fn sample(pid: u32, page_kib: u64) -> Option<Sample> {
    let proc = procs::read(pid)?;
    // Process 2 is the parent of every kernel thread, which holds no memory of its own.
    if pid == 2 || proc.parent == 2 {
        return None;
    }
    // "size resident shared …", in pages; shared is what is mapped from files or shared memory.
    let statm = fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
    let mut pages = statm.split_whitespace().skip(1).map(|field| field.parse::<u64>().ok());
    let (resident, shared) = (pages.next()??, pages.next()??);
    Some(Sample {
        pid,
        parent: proc.parent,
        name: proc.name,
        file: fs::read_link(format!("/proc/{pid}/exe"))
            .ok()
            .map(|path| path.to_string_lossy().into_owned()),
        own_kib: resident.saturating_sub(shared) * page_kib,
    })
    .filter(|sample| sample.own_kib > 0)
}

/// Processes grouped into programs, the most memory first. `command` says how a program's
/// first process was started.
fn programs(samples: Vec<Sample>, command: impl Fn(u32) -> Option<String>) -> Vec<Holder> {
    let by_pid: HashMap<u32, &Sample> = samples.iter().map(|sample| (sample.pid, sample)).collect();
    let same_program = |one: &Sample, other: &Sample| match (&one.file, &other.file) {
        (Some(one), Some(other)) => one == other,
        // Another user's processes: their short name is all there is to go by.
        (None, None) => one.name == other.name,
        _ => false,
    };
    // Each process counts towards its program's first process: up its parents for as long
    // as they run the same file.
    let mut totals: HashMap<u32, (u32, u64)> = HashMap::new();
    for sample in &samples {
        let mut first = sample;
        let mut seen = HashSet::from([first.pid]);
        while let Some(parent) = by_pid
            .get(&first.parent)
            .filter(|parent| seen.insert(parent.pid) && same_program(parent, first))
        {
            first = *parent;
        }
        let total = totals.entry(first.pid).or_default();
        *total = (total.0 + 1, total.1 + sample.own_kib);
    }
    let mut holders: Vec<Holder> = totals
        .into_iter()
        .map(|(pid, (processes, kib))| {
            let first = by_pid[&pid];
            let command = command(pid).or_else(|| first.file.clone()).unwrap_or_default();
            Holder {
                name: whole_name(&first.name, &command),
                pid,
                processes,
                how: None,
                command: look::short_path(&command),
                mib: shown(kib / 1024),
            }
        })
        .collect();
    sort(&mut holders);
    holders
}

/// The processes that hold memory on the card `index`, the most first.
pub fn card(index: u32) -> Result<Vec<Holder>> {
    let mut holders: Vec<Holder> = gpu::held_on(index)?
        .into_iter()
        .map(|(pid, how, mib)| {
            let command = procs::command_line(pid).unwrap_or_default();
            // The card names processes by their file; the kernel's short name is what the
            // RAM list and the rest of the window use.
            let name = procs::read(pid).map_or_else(|| format!("process {pid}"), |proc| proc.name);
            Holder {
                name: whole_name(&name, &command),
                pid,
                processes: 1,
                how: Some(how),
                command: look::short_path(&command),
                mib: shown(mib),
            }
        })
        .collect();
    sort(&mut holders);
    Ok(holders)
}

/// What a process is called, here and in the rest of the window: the kernel's short name for
/// it, whole (the card names processes by their file).
pub fn name_of(pid: u32) -> String {
    let command = procs::command_line(pid).unwrap_or_default();
    let name = procs::read(pid).map_or_else(|| format!("process {pid}"), |proc| proc.name);
    whole_name(&name, &command)
}

/// The kernel keeps 15 letters of a program's name: "xdg-desktop-por". When the file the
/// program was started from begins with them, its whole name is that file's.
fn whole_name(short: &str, command: &str) -> String {
    let file = command.split(' ').next().unwrap_or_default();
    let file = file.rsplit('/').next().unwrap_or_default();
    match short.len() == 15 && file.starts_with(short) {
        true => file.to_owned(),
        false => short.to_owned(),
    }
}

/// The most memory first; the same amount by name, so that the order stays put.
fn sort(holders: &mut [Holder]) {
    holders.sort_by(|one, other| other.mib.cmp(&one.mib).then_with(|| one.name.cmp(&other.name)));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(pid: u32, parent: u32, name: &str, file: Option<&str>, own_mib: u64) -> Sample {
        Sample {
            pid,
            parent,
            name: name.to_owned(),
            file: file.map(str::to_owned),
            own_kib: own_mib * 1024,
        }
    }

    #[test]
    fn a_program_is_a_process_and_its_children_that_run_the_same_file() {
        let zen = Some("/app/zen/zen");
        let python = Some("/usr/bin/python3.14");
        let samples = vec![
            sample(10, 1, "bwrap", Some("/usr/bin/bwrap"), 1),
            sample(11, 10, "zen", zen, 900),
            sample(12, 11, "Isolated Web Co", zen, 1400),
            sample(13, 12, "Isolated Web Co", zen, 600),
            // Two scripts started apart are two programs, though they run one file.
            sample(20, 1, "python", python, 700),
            sample(30, 1, "omp", Some("/home/u/omp"), 50),
            sample(31, 30, "python3", python, 40),
            // Another user's: no file to go by, so their short name.
            sample(40, 1, "postgres", None, 30),
            sample(41, 40, "postgres", None, 20),
            // The kernel cut its name to 15 letters; its file has the whole one.
            sample(50, 1, "xdg-desktop-por", Some("/usr/lib/xdg-desktop-portal-gnome"), 5),
        ];
        let programs = programs(samples, |pid| match pid {
            50 => Some("/usr/lib/xdg-desktop-portal-gnome".to_owned()),
            pid => Some(format!("command of {pid}")),
        });
        let summary: Vec<(&str, u32, u32, u64)> = programs
            .iter()
            .map(|holder| (holder.name.as_str(), holder.pid, holder.processes, holder.mib))
            .collect();
        assert_eq!(
            summary,
            [
                ("zen", 11, 3, 2900),
                ("python", 20, 1, 700),
                ("omp", 30, 1, 50),
                ("postgres", 40, 2, 50),
                ("python3", 31, 1, 40),
                ("xdg-desktop-portal-gnome", 50, 1, 5),
                ("bwrap", 10, 1, 1),
            ]
        );
        assert_eq!(programs[0].command, "command of 11");
    }

    #[test]
    fn cyclic_parent_pids_terminate_cleanly() {
        let python = Some("/usr/bin/python3.14");
        let samples = vec![
            sample(10, 20, "python", python, 50),
            sample(20, 10, "python", python, 30),
            sample(30, 30, "python", python, 20),
        ];
        let programs = programs(samples, |pid| Some(format!("cmd {pid}")));
        let total_mib: u64 = programs.iter().map(|h| h.mib).sum();
        assert_eq!(total_mib, 100);
    }
}
