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
        Ending::Process { pid, started } => end_process(*pid, *started),
        Ending::Worker { id } => {
            let report = workers::reports().into_iter().find(|report| report.id == *id);
            match report {
                Some(report) if report.phase != Phase::Ended => {
                    workers::order(id, &Order::End)?;
                    Ok("It is closing. Its session stays saved.".to_owned())
                }
                // Only its report is left.
                _ => {
                    workers::forget(id)?;
                    Ok("Cleared away.".to_owned())
                }
            }
        }
        Ending::UserService { unit } => {
            let out = Command::new("systemctl")
                .args(["--user", "stop", unit])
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
        Ending::Container { name, .. } => change::remove_container(name),
    }
}

/// Asks the program to stop (SIGTERM), and makes it (SIGKILL) if it is still there a few
/// seconds later. Only while it is the same program: a number that is free again can be
/// given to a new one.
fn end_process(pid: u32, started: u64) -> Result<String> {
    let same = move || procs::started(pid) == Some(started);
    if !same() {
        return Ok("It had already ended.".to_owned());
    }
    signal(pid, libc::SIGTERM)?;
    thread::spawn(move || {
        thread::sleep(GRACE);
        if same() {
            let _ = signal(pid, libc::SIGKILL);
        }
    });
    Ok("Asked to stop; made to in five seconds if it has not.".to_owned())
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
    use std::os::unix::process::ExitStatusExt;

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
}
