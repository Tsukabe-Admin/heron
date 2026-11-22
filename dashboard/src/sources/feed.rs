//! Feeds: `incus monitor`, `docker events` and `tern events` print a line when something
//! changes. Listening to them costs nothing while nothing happens, and tells sooner than
//! asking again and again would.

use std::{
    io::{self, BufRead, BufReader},
    os::unix::process::CommandExt,
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

/// How long to wait before starting a feed again that has ended: its program was stopped,
/// restarted, or is not installed.
const RETRY: Duration = Duration::from_secs(60);

/// Starts `program` and calls `told` with every line it prints, and once with `None` whenever
/// the program has just been started, because anything may have happened while it was away.
/// Ends, and ends the program, as soon as `told` returns false.
pub fn follow(
    program: &'static str,
    args: &'static [&'static str],
    mut told: impl FnMut(Option<&str>) -> bool + Send + 'static,
) {
    thread::spawn(move || {
        loop {
            if let Ok(mut child) = start(program, args) {
                let lines = child
                    .stdout
                    .take()
                    .map(BufReader::new)
                    .into_iter()
                    .flat_map(BufRead::lines);
                let wanted = told(None) && lines.map_while(Result::ok).all(|line| told(Some(&line)));
                let _ = child.kill();
                let _ = child.wait();
                if !wanted {
                    return;
                }
            }
            thread::sleep(RETRY);
            if !told(None) {
                return;
            }
        }
    });
}

/// A program this one starts and that must end with it: when the window is closed or
/// killed, the kernel stops the program too. Without this a feed would live on unseen until
/// its next line, which may be days away.
pub fn start(program: &str, args: &[&str]) -> io::Result<Child> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // SAFETY: the closure runs in the new process before the program starts, and only makes
    // one system call that touches no memory of this program.
    unsafe {
        command.pre_exec(|| match libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) {
            -1 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
    command.spawn()
}
