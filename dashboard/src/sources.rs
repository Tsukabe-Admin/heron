//! The places the window reads from. Each one answers on its own: when Docker is stopped or
//! the PC has no graphics card, that part stays empty and the rest goes on.

pub mod antigravity;
pub mod asks;
pub mod claude;
pub mod docker;
pub mod feed;
pub mod gpu;
pub mod holders;
pub mod http;
pub mod llama_server;
pub mod llama_swap;
pub mod lm_studio;
pub mod ollama;
pub mod omp;
pub mod procs;
pub mod runtimes;
pub mod tern;
pub mod vllm;
pub mod workers;

use std::{
    fs::{self, File, OpenOptions},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

/// `path` opened to be read, with its size, when it is a plain file. The files read here are
/// named by other programs (their commands, their surroundings) or sit in folders they write
/// in, so any path can be a pipe, which never answers, or a device, which never ends
/// ("/dev/zero" once filled the PC's memory). It is opened without waiting on a pipe, and what
/// it is, is asked of the file opened: asked of the path, the answer can be out of date by the
/// time the path is opened. The path is asked first all the same, so that what is plainly a
/// pipe or a device is not opened at all: opening alone starts a pipe's writer and can reset
/// what hangs on a serial port. A link is followed only where `follow` says so; a device it
/// leads to is refused all the same. A read of the file still needs a cap: a plain file can grow.
pub(crate) fn open_plain(path: &Path, follow: bool) -> Option<(File, u64)> {
    let named = if follow {
        fs::metadata(path)
    } else {
        fs::symlink_metadata(path)
    };
    if !named.ok()?.is_file() {
        return None;
    }
    let link = if follow { 0 } else { libc::O_NOFOLLOW };
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY | link)
        .open(path)
        .ok()?;
    let about = file.metadata().ok()?;
    about.is_file().then_some((file, about.len()))
}

/// What the tests of the files read here share.
#[cfg(test)]
pub(crate) mod tests {
    use std::{ffi::CString, os::unix::ffi::OsStrExt, path::Path, sync::mpsc, thread, time::Duration};

    /// A named pipe made at `path`, which nothing ever writes to: a read of it that waits, waits
    /// for ever.
    pub(crate) fn pipe_at(path: &Path) {
        let name = CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: `name` is a valid C string that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "no pipe at {path:?}");
    }

    /// What `read` gives, run on a thread of its own so that a read that waits on a pipe fails
    /// the test instead of holding it for ever.
    pub(crate) fn promptly<T: Send + 'static>(read: impl FnOnce() -> T + Send + 'static) -> T {
        let (send, given) = mpsc::channel();
        thread::spawn(move || send.send(read()));
        given
            .recv_timeout(Duration::from_secs(10))
            .expect("the read waited on a pipe")
    }
}
