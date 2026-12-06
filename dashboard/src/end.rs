//! Ending something on the PC from the window. The window asks first; this only does it.

use std::{io, process::Command, thread, time::Duration};

use anyhow::{Context, Result, bail};

use crate::{
    change,
    model::Ending,
    sources::{procs, workers},
    worker::{Order, Phase},
};

/// How long a program has to end by itself once asked, before it is made to.
const GRACE: Duration = Duration::from_secs(5);

/// Ends a thing and says in a few words what was done.
pub fn end(ending: &Ending) -> Result<String> {
    match ending {
        Ending::Process { pid, started } => end_process(*pid, *started, GRACE),
        Ending::Worker { id } => {
            let report = workers::reports().into_iter().find(|report| report.id == *id);
            end_worker(
                report.map(|report| report.phase),
                |order| workers::order(id, order),
                || workers::forget(id),
            )
        }
        Ending::UserService { unit } => {
            // After `--`, so that a name that starts with a dash is not read as an option.
            let out = Command::new("systemctl")
                .args(["--user", "stop", "--", unit])
                .output()
                .context("could not run systemctl")?;
            if !out.status.success() {
                bail!(
                    "systemctl could not stop {unit}: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            Ok(format!("The service {unit} is stopped."))
        }
        Ending::SystemService { unit } => {
            bail!("The system keeps it running; only root can stop it: sudo systemctl stop {unit}")
        }
        Ending::Sandbox { name } => change::delete_sandbox(name),
        Ending::Container { id, name, .. } => change::remove_container(id, name),
    }
}

/// Asks the program to stop (SIGTERM), and makes it (SIGKILL) if it is still there once `grace`
/// is over. Only while it is the same program: a number that is free again can be given to a
/// new one.
fn end_process(pid: u32, started: u64, grace: Duration) -> Result<String> {
    let same = move || procs::started(pid) == Some(started);
    if !same() {
        return Ok("It had already ended.".to_owned());
    }
    signal(pid, libc::SIGTERM)?;
    thread::spawn(move || make_end(pid, grace, same));
    Ok("Asked to stop; made to in five seconds if it has not.".to_owned())
}

/// Makes program `pid` end (SIGKILL) once `grace` is over, if `same` says it is still the one
/// that was asked to.
fn make_end(pid: u32, grace: Duration, same: impl Fn() -> bool) {
    thread::sleep(grace);
    if same() {
        let _ = signal(pid, libc::SIGKILL);
    }
}

/// Ends an agent Heron started, in `phase` by its report: a running one is closed by its
/// keeper, which ends OMP and keeps its session; of an ended one only its files are left.
fn end_worker(
    phase: Option<Phase>,
    order: impl FnOnce(&Order) -> Result<()>,
    forget: impl FnOnce() -> Result<()>,
) -> Result<String> {
    match phase {
        Some(phase) if phase != Phase::Ended => {
            order(&Order::End)?;
            Ok("It is closing. Its session stays saved.".to_owned())
        }
        // Only its report is left.
        _ => {
            forget()?;
            Ok("Cleared away.".to_owned())
        }
    }
}

fn signal(pid: u32, signal: libc::c_int) -> Result<()> {
    let pid = libc::pid_t::try_from(pid).context("not a process number")?;
    // SAFETY: kill takes two numbers and touches no memory.
    if unsafe { libc::kill(pid, signal) } == -1 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::EPERM) {
            bail!("It belongs to another user: only they or root can end it.");
        }
        return Err(error).context("could not send it the signal");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        os::unix::process::{CommandExt, ExitStatusExt},
        time::Instant,
    };

    use super::*;

    #[test]
    fn a_program_is_ended_only_while_it_is_the_one_that_was_seen() {
        let mut sleeper = Command::new("sleep").arg("30").spawn().unwrap();
        let pid = sleeper.id();
        let started = procs::started(pid).unwrap();

        // Another start time: the number now belongs to another program, which is left alone.
        let other = Ending::Process {
            pid,
            started: started + 1,
        };
        assert_eq!(end(&other).unwrap(), "It had already ended.");
        assert!(sleeper.try_wait().unwrap().is_none());

        end(&Ending::Process { pid, started }).unwrap();
        assert_eq!(sleeper.wait().unwrap().signal(), Some(libc::SIGTERM));
    }

    /// A program that does not stop when asked is made to, once the grace is over. The grace
    /// is short here, so that the test does not wait the window's five seconds.
    #[test]
    fn a_program_that_will_not_stop_is_made_to_after_the_grace() {
        let grace = Duration::from_millis(200);
        let mut stubborn = Command::new("sleep");
        stubborn.arg("30");
        // SAFETY: the closure runs in the new process before sleep starts, and makes one system
        // call that touches no memory of this program. Sleep keeps ignoring the signal.
        unsafe {
            stubborn.pre_exec(|| match libc::signal(libc::SIGTERM, libc::SIG_IGN) {
                libc::SIG_ERR => Err(io::Error::last_os_error()),
                _ => Ok(()),
            });
        }
        let mut stubborn = stubborn.spawn().unwrap();
        let pid = stubborn.id();
        let started = procs::started(pid).unwrap();
        let asked = Instant::now();
        end_process(pid, started, grace).unwrap();
        // Watched for well over the grace; still there then, it is ended here.
        let ended = loop {
            if let Some(status) = stubborn.try_wait().unwrap() {
                break Some((status.signal(), asked.elapsed()));
            }
            if asked.elapsed() > grace + Duration::from_secs(10) {
                stubborn.kill().unwrap();
                stubborn.wait().unwrap();
                break None;
            }
            thread::sleep(Duration::from_millis(20));
        };
        let (by, after) = ended.expect("it was never made to end");
        assert_eq!(by, Some(libc::SIGKILL));
        assert!(after >= grace, "it was made to end after {after:?}");
    }

    /// By the time the grace is over, the number may have been given to another program: that
    /// one is left alone.
    #[test]
    fn only_the_program_that_was_asked_is_made_to_end() {
        let ended_by = |same: bool| {
            let mut sleeper = Command::new("sleep").arg("30").spawn().unwrap();
            make_end(sleeper.id(), Duration::ZERO, || same);
            // This ends it only if nothing has ended it before.
            signal(sleeper.id(), libc::SIGTERM).unwrap();
            sleeper.wait().unwrap().signal()
        };
        assert_eq!(ended_by(false), Some(libc::SIGTERM));
        assert_eq!(ended_by(true), Some(libc::SIGKILL));
    }

    /// A running agent is closed by its keeper, which keeps its session; its files are taken
    /// away only once it has ended.
    #[test]
    fn a_running_agent_is_closed_by_its_keeper_and_only_an_ended_one_cleared_away() {
        let done = |phase: Option<Phase>| {
            let (mut ordered, mut forgotten) = (None, false);
            let said = end_worker(
                phase,
                |order| {
                    ordered = Some(order.clone());
                    Ok(())
                },
                || {
                    forgotten = true;
                    Ok(())
                },
            )
            .unwrap();
            (ordered, forgotten, said)
        };
        for running in [Phase::Starting, Phase::Working, Phase::Waiting] {
            let closing = "It is closing. Its session stays saved.".to_owned();
            assert_eq!(done(Some(running)), (Some(Order::End), false, closing));
        }
        for gone in [Some(Phase::Ended), None] {
            assert_eq!(done(gone), (None, true, "Cleared away.".to_owned()));
        }
    }
}
