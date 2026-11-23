//! The agents Heron started (see `worker`): their reports, read from the files their keepers
//! write, and the way the window gives them orders and starts new ones.

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{net::UnixStream, process::CommandExt},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::SystemTime,
};

use anyhow::{Context, Result, bail, ensure};

use crate::{
    harness::Harness,
    worker::{self, Answer, ORDER_TIME, Order, Phase, Report},
};

/// Every report there is, by when the agent was started. An agent whose keeper is gone
/// without a word is shown as ended.
pub fn reports() -> Vec<Report> {
    let Ok(dir) = worker::dir() else { return Vec::new() };
    let files = fs::read_dir(&dir).into_iter().flatten().flatten();
    let mut reports: Vec<Report> = files
        .filter(|file| file.path().extension().is_some_and(|extension| extension == "json"))
        .filter_map(|file| serde_json::from_slice(&fs::read(file.path()).ok()?).ok())
        .collect();
    for report in &mut reports {
        if report.phase != Phase::Ended && !keeps(report.keeper, &report.id) {
            report.phase = Phase::Ended;
            report.asks.clear();
            report.ended = Some("Its keeper stopped without a word.".to_owned());
        }
    }
    reports.sort_by(|a, b| (a.started_at, &a.id).cmp(&(b.started_at, &b.id)));
    reports
}

/// When an agent was last started, ended, or changed: a keeper writes its report anew
/// whenever something changes, and that changes the folder. One `stat` call.
pub fn changed_at() -> Option<SystemTime> {
    fs::metadata(worker::dir().ok()?)
        .and_then(|about| about.modified())
        .ok()
}

/// Whether process `pid` is the keeper of agent `id`.
fn keeps(pid: u32, id: &str) -> bool {
    let Ok(command) = fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    let mut words = command.split(|byte| *byte == 0);
    words.any(|word| word == b"--worker") && words.next() == Some(id.as_bytes())
}

/// Gives an agent's keeper an order and waits for it to be carried out.
pub fn order(id: &str, order: &Order) -> Result<()> {
    let socket = worker::socket_file(&worker::dir()?, id);
    let mut stream = UnixStream::connect(&socket).context("its keeper does not answer")?;
    stream.set_read_timeout(Some(ORDER_TIME))?;
    stream.set_write_timeout(Some(ORDER_TIME))?;
    writeln!(stream, "{}", serde_json::to_string(order)?)?;
    let mut line = String::new();
    BufReader::new(&stream)
        .read_line(&mut line)
        .context("its keeper did not answer")?;
    let answer: Answer = serde_json::from_str(&line).context("its keeper's answer was not understood")?;
    match answer {
        Answer { ok: true, .. } => Ok(()),
        Answer { error, .. } => bail!(error.unwrap_or_else(|| "its keeper refused".to_owned())),
    }
}

/// Starts an agent on `task` in `folder` with `harness`, on `model` or on the one the harness
/// picks itself, and gives back its id. Its keeper runs in a session of its own, so that
/// closing the window does not end it.
pub fn start(folder: &str, task: &str, harness: Harness, model: Option<&str>) -> Result<String> {
    ensure!(Path::new(folder).is_dir(), "There is no folder {folder}.");
    ensure!(!task.trim().is_empty(), "Write what it should do.");
    let id = heron_core::random_hex(8)?;
    // Through `/proc/self/exe`, the program that runs now is started even when a newer build
    // has been installed over it since.
    let mut command = Command::new("/proc/self/exe");
    command
        .arg0("heron")
        .args(["--worker", &id, folder, harness.key(), model.unwrap_or("")])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // Tern tells the programs in a pane which pane they are in. The agent is in none: were it
    // to inherit the window's, its sandboxes would be put down to that pane.
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("TERN_") {
            command.env_remove(name);
        }
    }
    // SAFETY: the closure runs in the new process before the program starts, and makes one
    // system call that touches no memory of this program.
    unsafe {
        command.pre_exec(|| match libc::setsid() {
            -1 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
    let mut keeper = command.spawn().context("could not start the agent's keeper")?;
    let handed = keeper
        .stdin
        .take()
        .context("the keeper has no input")
        .and_then(|mut input| Ok(input.write_all(task.as_bytes())?));
    // The keeper is this program's child: waiting for it here keeps it from lingering as a
    // zombie when it ends while the window is open.
    thread::spawn(move || keeper.wait());
    handed.context("could not hand the task to the agent's keeper")?;
    Ok(id)
}

/// Takes away what is left of an agent that has ended.
pub fn forget(id: &str) -> Result<()> {
    let dir = worker::dir()?;
    for file in [worker::report_file(&dir, id), worker::socket_file(&dir, id)] {
        match fs::remove_file(&file) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error).with_context(|| format!("could not remove {}", file.display()));
            }
            _ => {}
        }
    }
    Ok(())
}
