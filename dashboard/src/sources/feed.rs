//! Feeds: `incus monitor`, `docker events` and `tern events` print a line when something
//! changes. Listening to them costs nothing while nothing happens, and tells sooner than
//! asking again and again would.

use std::{
    io::{self, BufRead, BufReader, Read},
    os::unix::process::CommandExt,
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

/// How long to wait before starting a feed again that has ended: its program was stopped,
/// restarted, or is not installed.
const RETRY: Duration = Duration::from_secs(60);

/// Starts `program` and calls `told` with every line it prints, and once with `None` whenever
/// the program has just been started, because anything may have happened while it was away.
/// While `ready` says no the program is not started, and `ready` is asked again after `RETRY`.
/// Ends, and ends the program, as soon as `told` returns false.
pub fn follow(
    program: &'static str,
    args: &'static [&'static str],
    ready: fn() -> bool,
    mut told: impl FnMut(Option<&str>) -> bool + Send + 'static,
) {
    thread::spawn(move || {
        loop {
            if ready()
                && let Ok(mut child) = start(program, args)
            {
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

/// Runs `program` with `args`, returning its output if it exits within `timeout`.
/// Drains stdout and stderr on background threads so pipes never stall, and kills the child's
/// process group if the deadline passes.
pub fn output_within(program: &str, args: &[&str], timeout: Duration) -> io::Result<Output> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: runs in the child before `exec` and only invokes async-signal-safe `setpgid`.
    unsafe {
        command.pre_exec(|| {
            let _ = libc::setpgid(0, 0);
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    let out_thread = read_pipe(child.stdout.take());
    let err_thread = read_pipe(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            // Kill the whole process group so forked grandchildren cannot linger or hold pipes open.
            if let Ok(pgid) = libc::pid_t::try_from(child.id()) {
                // SAFETY: `pgid` is the child's process group created via `setpgid(0, 0)`.
                unsafe {
                    libc::killpg(pgid, libc::SIGKILL);
                }
            }
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("{program} did not finish within {timeout:?}"),
            ));
        };
        thread::sleep(remaining.min(Duration::from_millis(10)));
    };
    let stdout = out_thread
        .join()
        .map_err(|_| io::Error::other("stdout reader panicked"))??;
    let stderr = err_thread
        .join()
        .map_err(|_| io::Error::other("stderr reader panicked"))??;
    Ok(Output { status, stdout, stderr })
}

/// Runs `program` with `args` within `timeout`, retaining at most the final `max_stdout` bytes of
/// stdout (and 4 KiB of stderr) in memory so noisy or hung subprocesses can never OOM or wedge a
/// caller. Kills the child's entire process group if the deadline passes.
pub fn output_within_tail(program: &str, args: &[&str], timeout: Duration, max_stdout: usize) -> io::Result<Output> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: runs in the child before `exec` and only invokes async-signal-safe `setpgid`.
    unsafe {
        command.pre_exec(|| {
            let _ = libc::setpgid(0, 0);
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    let out_thread = read_pipe_tail(child.stdout.take(), max_stdout);
    let err_thread = read_pipe_tail(child.stderr.take(), 4096);
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            if let Ok(pgid) = libc::pid_t::try_from(child.id()) {
                // SAFETY: `pgid` is the child's process group created via `setpgid(0, 0)`.
                unsafe {
                    libc::killpg(pgid, libc::SIGKILL);
                }
            }
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("{program} did not finish within {timeout:?}"),
            ));
        };
        thread::sleep(remaining.min(Duration::from_millis(10)));
    };
    let stdout = out_thread
        .join()
        .map_err(|_| io::Error::other("stdout reader panicked"))??;
    let stderr = err_thread
        .join()
        .map_err(|_| io::Error::other("stderr reader panicked"))??;
    Ok(Output { status, stdout, stderr })
}

fn read_pipe_tail(
    pipe: Option<impl Read + Send + 'static>,
    max_bytes: usize,
) -> thread::JoinHandle<io::Result<Vec<u8>>> {
    thread::spawn(move || {
        let Some(mut pipe) = pipe else {
            return Ok(Vec::new());
        };
        let cap = max_bytes.max(1);
        let mut buf = Vec::with_capacity(cap.min(64 * 1024));
        let mut chunk = [0u8; 8192];
        loop {
            let n = pipe.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            if n >= cap {
                buf.clear();
                buf.extend_from_slice(&chunk[n - cap..n]);
            } else {
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > cap * 2 {
                    let drop_n = buf.len() - cap;
                    buf.drain(..drop_n);
                }
            }
        }
        if buf.len() > cap {
            let drop_n = buf.len() - cap;
            buf.drain(..drop_n);
        }
        Ok(buf)
    })
}

fn read_pipe(pipe: Option<impl Read + Send + 'static>) -> thread::JoinHandle<io::Result<Vec<u8>>> {
    thread::spawn(move || {
        let Some(mut pipe) = pipe else {
            return Ok(Vec::new());
        };
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes)?;
        Ok(bytes)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_within_returns_output_for_fast_commands_and_times_out_for_slow_ones() {
        let ok = output_within("sh", &["-c", "printf 'out'; printf 'err' >&2"], Duration::from_secs(2)).unwrap();
        assert!(ok.status.success());
        assert_eq!(ok.stdout, b"out");
        assert_eq!(ok.stderr, b"err");

        let started = Instant::now();
        let err = output_within("sh", &["-c", "sleep 5"], Duration::from_millis(100)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "took {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn output_within_tail_bounds_memory_and_enforces_timeout() {
        // Oversized output (~100 KiB) must retain only the final 256 bytes without error.
        let out = output_within_tail(
            "sh",
            &["-c", "head -c 100000 /dev/zero | tr '\\0' 'A'; printf 'TAIL_MARKER'"],
            Duration::from_secs(2),
            256,
        )
        .unwrap();
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), 256);
        assert!(out.stdout.ends_with(b"TAIL_MARKER"));

        // Slow command times out and kills its process group promptly.
        let started = Instant::now();
        let err = output_within_tail("sh", &["-c", "sleep 5"], Duration::from_millis(100), 256).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn follow_starts_its_program_only_when_it_may() {
        // Docker behind `docker.socket` is started by any `docker` command: a feed that may
        // not start must leave its program alone.
        // `$PPID` in the script is this test's own process, which names the file apart.
        const READY: &[&str] = &["-c", r#"touch "${TMPDIR:-/tmp}/heron-feed-ready-$PPID""#];
        const NOT_READY: &[&str] = &["-c", r#"touch "${TMPDIR:-/tmp}/heron-feed-not-ready-$PPID""#];
        let made = |name: &str, args: &'static [&'static str], ready: fn() -> bool, wait: Duration| {
            let file = std::env::temp_dir().join(format!("heron-feed-{name}-{}", std::process::id()));
            let _ = std::fs::remove_file(&file);
            follow("sh", args, ready, |_| true);
            let since = Instant::now();
            while !file.exists() && since.elapsed() < wait {
                thread::sleep(Duration::from_millis(10));
            }
            let made = file.exists();
            let _ = std::fs::remove_file(&file);
            made
        };
        assert!(made("ready", READY, || true, Duration::from_secs(5)));
        assert!(!made("not-ready", NOT_READY, || false, Duration::from_millis(300)));
    }
}
