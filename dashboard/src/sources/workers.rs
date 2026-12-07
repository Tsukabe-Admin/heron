//! The agents Heron started (see `worker`): their reports, read from the files their keepers
//! write, and the way the window gives them orders and starts new ones.

use std::{
    ffi::OsString,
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

/// Whether agent `id` is still known: its report is there, or its keeper still runs.
pub fn is_live(id: &str) -> bool {
    let Ok(dir) = worker::dir() else { return true };
    worker::report_file(&dir, id).exists() || keeper_runs(id)
}

/// Whether a keeper of agent `id` runs, whatever its report says.
fn keeper_runs(id: &str) -> bool {
    fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .any(|pid| keeps(pid, id))
}

/// An order that went into the keeper's socket but drew no answer: it may still be carried out.
#[derive(Debug)]
pub struct Unanswered;

impl std::fmt::Display for Unanswered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("its keeper did not answer")
    }
}

/// Gives an agent's keeper an order and waits for it to be carried out. When the order went
/// out but no answer came, the error is an `Unanswered`.
pub fn order(id: &str, order: &Order) -> Result<()> {
    let socket = worker::socket_file(&worker::dir()?, id);
    let mut stream = UnixStream::connect(&socket).context("its keeper does not answer")?;
    stream.set_read_timeout(Some(ORDER_TIME))?;
    stream.set_write_timeout(Some(ORDER_TIME))?;
    writeln!(stream, "{}", serde_json::to_string(order)?)?;
    let mut line = String::new();
    let read = BufReader::new(&stream).read_line(&mut line).context(Unanswered)?;
    ensure!(read > 0, Unanswered);
    let answer: Answer = serde_json::from_str(&line).context(Unanswered)?;
    match answer {
        Answer { ok: true, .. } => Ok(()),
        Answer { error, .. } => bail!(error.unwrap_or_else(|| "its keeper refused".to_owned())),
    }
}

/// Starts an agent on `task` in `folder` with `harness`, on `model` or on the one the harness
/// picks itself, and gives back its id, with a note when what it changes can only be shown
/// since the last commit. When `own_copy` is true and `folder` is a git project, a git worktree
/// copy is made first so the user's checkout stays untouched; otherwise, if `folder` is a git
/// project, a start snapshot ref (`refs/heron/<id>`) is recorded so changes since start can
/// still be diffed. Its keeper runs in a session of its own, so that closing the window does
/// not end it.
pub fn start(
    folder: &str,
    task: &str,
    harness: Harness,
    model: Option<&str>,
    own_copy: bool,
) -> Result<(String, Option<String>)> {
    ensure!(Path::new(folder).is_dir(), "There is no folder {folder}.");
    ensure!(!task.trim().is_empty(), "Write what it should do.");
    ensure!(
        model.is_some() || !harness.needs_model(),
        "Pick one of your Ollama models: {harness} runs on those for now."
    );
    let id = heron_core::random_hex(8)?;
    let abs = std::path::absolute(folder).context("could not tell where the folder is")?;
    let can_copy = own_copy && crate::copy::facts(&abs).is_some_and(|facts| facts.head.is_some());
    let mut unmarked = None;
    let made_copy = match can_copy {
        true => Some(crate::copy::make(&id, &abs, task)?),
        false => {
            unmarked = mark_start(&abs, &id);
            None
        }
    };
    let run_folder = match &made_copy {
        Some(copy) => copy.work_dir().to_string_lossy().into_owned(),
        None => abs.to_string_lossy().into_owned(),
    };
    let launched = spawn_keeper(&id, &run_folder, task, harness, model);
    if let Err(error) = launched {
        if let Some(copy) = &made_copy {
            let _ = crate::copy::finish(copy, crate::copy::Finish::ThrowAway, task, || Ok(()));
        } else {
            crate::changes::drop_snapshot(&abs, &id);
        }
        return Err(error);
    }
    Ok((id, unmarked))
}

/// Marks how `folder` is before agent `id` starts in it, so that what it changes is shown since
/// then. When that fails in a git project, says why: its changes are then shown since the last
/// commit, together with the user's own.
fn mark_start(folder: &Path, id: &str) -> Option<String> {
    let error = crate::changes::snapshot(folder, id).err()?;
    crate::git::text(folder, &["rev-parse", "--show-toplevel"]).ok()?;
    Some(format!(
        "Heron could not note how the folder was before it started ({error:#}), so what it changes is shown since the last commit, together with your own changes."
    ))
}

fn spawn_keeper(id: &str, folder: &str, task: &str, harness: Harness, model: Option<&str>) -> Result<()> {
    // Through `/proc/self/exe`, the program that runs now is started even when a newer build
    // has been installed over it since.
    let mut command = Command::new("/proc/self/exe");
    command
        .arg0("heron")
        .args(keeper_args(id, folder, harness, model)?)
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
    on_its_own(&mut command);
    let mut keeper = command.spawn().context("could not start the agent's keeper")?;
    let handed = keeper
        .stdin
        .take()
        .context("the keeper has no input")
        .and_then(|mut input| Ok(input.write_all(task.as_bytes())?));
    // The keeper is this program's child: waiting for it here keeps it from lingering as a
    // zombie when it ends while the window is open.
    thread::spawn(move || keeper.wait());
    handed.context("could not hand the task to the agent's keeper")
}

/// The words a keeper is started with, as `worker::keep` takes them; `keeps` knows it by the
/// id after `--worker`.
fn keeper_args(id: &str, folder: &str, harness: Harness, model: Option<&str>) -> Result<Vec<OsString>> {
    // OMP is started in the folder and also told to go to the folder from there, so a folder
    // written from where the window runs would be gone into twice. It is made whole first,
    // from the same place `start` looked it up.
    let folder = std::path::absolute(folder).context("could not tell where the folder is")?;
    Ok(vec![
        "--worker".into(),
        id.into(),
        folder.into(),
        harness.key().into(),
        model.unwrap_or("").into(),
    ])
}

/// Makes `command` start its program in a session of its own, so that closing the window does
/// not end it, and with none of this program's files but its standard input and outputs: the
/// window's own, such as its graphics card's, are not the program's to hold.
pub fn on_its_own(command: &mut Command) {
    // SAFETY: the closures run in the new process before the program starts, and each makes
    // one system call that touches no memory of this program.
    unsafe {
        command.pre_exec(|| match libc::setsid() {
            -1 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        });
        // Marked to be closed when the program starts rather than closed now: Rust still
        // listens on one of them to hear whether the program could be started.
        command.pre_exec(
            || match libc::close_range(3, libc::c_uint::MAX, libc::CLOSE_RANGE_CLOEXEC as libc::c_int) {
                -1 => Err(std::io::Error::last_os_error()),
                _ => Ok(()),
            },
        );
    }
}

/// Takes away what is left of an agent that has ended, and drops any start snapshot ref it left.
pub fn forget(id: &str) -> Result<()> {
    let dir = worker::dir()?;
    let report_path = worker::report_file(&dir, id);
    if let Ok(bytes) = fs::read(&report_path)
        && let Ok(report) = serde_json::from_slice::<Report>(&bytes)
    {
        crate::changes::drop_snapshot(Path::new(&report.folder), id);
    }
    for file in [report_path, worker::socket_file(&dir, id)] {
        match fs::remove_file(&file) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error).with_context(|| format!("could not remove {}", file.display()));
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{os::fd::AsRawFd, process::Child};

    use super::*;

    fn words(args: Vec<OsString>) -> Vec<String> {
        args.into_iter().map(|arg| arg.into_string().unwrap()).collect()
    }

    /// `sh` with `words` on its command line, waiting for input that never comes.
    fn stand_in(words: Vec<OsString>) -> Command {
        let mut command = Command::new("sh");
        command
            .args(["-c", "echo && read _", "heron"])
            .args(words)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        command
    }

    /// Starts `command` and gives it back once it has said a line: until then, what `/proc`
    /// shows of it can still be partly this program's.
    fn started(command: &mut Command) -> Child {
        let mut child = command.spawn().unwrap();
        let output = child.stdout.as_mut().unwrap();
        BufReader::new(output).read_line(&mut String::new()).unwrap();
        child
    }

    /// Codex is not started on its own choice of model, one of OpenAI's, which needs a login:
    /// nothing is made or started for it.
    #[test]
    fn codex_is_started_only_on_a_model_picked() {
        let folder = std::env::temp_dir();
        let error = start(folder.to_str().unwrap(), "say hi", Harness::Codex, None, false).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Pick one of your Ollama models: Codex runs on those for now."
        );
    }

    /// OMP is started in the folder and given it again as `--cwd`: written from where the window
    /// runs, it would be looked for inside itself, and OMP would not start.
    #[test]
    fn a_folder_written_from_where_the_window_runs_is_made_whole() {
        let whole = std::env::current_dir().unwrap().join("p/q");
        assert_eq!(
            words(keeper_args("ab12", "p/q", Harness::Omp, Some("openai/b")).unwrap()),
            ["--worker", "ab12", whole.to_str().unwrap(), "omp", "openai/b"]
        );
        assert_eq!(
            words(keeper_args("ab12", "/w", Harness::Omp, None).unwrap()),
            ["--worker", "ab12", "/w", "omp", ""]
        );
    }

    /// An agent whose keeper is not found is shown as ended, and the window clears it away
    /// without asking: a keeper has to be known by the words `start` gives it.
    #[test]
    fn a_keeper_is_known_by_the_words_it_is_started_with() {
        let mut keeper = started(&mut stand_in(keeper_args("ab12", "/w", Harness::Omp, None).unwrap()));
        let pid = keeper.id();
        let seen = [
            keeps(pid, "ab12"),
            keeps(pid, "cd34"),
            keeps(std::process::id(), "ab12"),
        ];
        keeper.kill().unwrap();
        keeper.wait().unwrap();
        assert_eq!(seen, [true, false, false]);
        assert!(!keeps(pid, "ab12"), "a keeper that has ended was still found");
    }

    /// A copy's agent still works while its keeper runs, also once its report is gone.
    #[test]
    fn a_running_keeper_is_found_without_its_report() {
        let id = "zq81k4x0";
        assert!(!keeper_runs(id));
        let mut keeper = started(&mut stand_in(keeper_args(id, "/w", Harness::Omp, None).unwrap()));
        let found = keeper_runs(id);
        keeper.kill().unwrap();
        keeper.wait().unwrap();
        assert!(found, "a running keeper was not found");
        assert!(!keeper_runs(id), "a keeper that has ended was still found");
    }

    /// A start that cannot be marked in a git project says so, and why; one that can, or a
    /// folder git does not hold, says nothing.
    #[test]
    fn a_start_that_cannot_be_marked_in_a_git_project_says_so() {
        let base = heron_core::test_tmp().join(format!("heron-mark-start-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let alone = [("GIT_CONFIG_GLOBAL", "/dev/null"), ("GIT_CONFIG_SYSTEM", "/dev/null")];
        let (marked, unmarkable, plain) = (base.join("marked"), base.join("unmarkable"), base.join("plain"));
        for folder in [&marked, &unmarkable, &plain] {
            fs::create_dir_all(folder).unwrap();
            fs::write(folder.join("a.txt"), "a\n").unwrap();
        }
        for repo in [&marked, &unmarkable] {
            crate::git::run_env(repo, &["init", "-q", "-b", "main"], &alone, None).unwrap();
        }
        // A file where the snapshots' folder of refs would go: no snapshot can be noted.
        fs::write(unmarkable.join(".git/refs/heron"), "").unwrap();

        assert_eq!(mark_start(&marked, "ok11"), None);
        assert!(crate::changes::has_snapshot(&marked, "ok11").is_some());
        assert_eq!(mark_start(&plain, "no22"), None);
        let note = mark_start(&unmarkable, "bad3").expect("the failure was not reported");
        assert!(note.contains("since the last commit"), "{note}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn a_keeper_starts_alone_with_none_of_the_window_s_files() {
        // A file left open for the programs this one starts, as some of the window's graphics
        // card's are.
        let file = fs::File::open("/dev/null").unwrap();
        // SAFETY: fcntl takes three numbers and touches no memory; `file` stays open to the end.
        assert_ne!(unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) }, -1);
        let mut command = stand_in(Vec::new());
        on_its_own(&mut command);
        let mut child = started(&mut command);
        let pid = libc::pid_t::try_from(child.id()).unwrap();
        let mut open: Vec<String> = fs::read_dir(format!("/proc/{pid}/fd"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        open.sort();
        // SAFETY: getsid takes a number and touches no memory.
        let session = unsafe { libc::getsid(pid) };
        child.kill().unwrap();
        child.wait().unwrap();
        assert_eq!(open, ["0", "1", "2"]);
        assert_eq!(session, pid);
    }
}
