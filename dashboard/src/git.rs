//! Running `git` in one place: fixed flags so the user's own diff settings or colours never
//! change what Heron reads, no shell, read-only calls never take the repo's `index.lock`, and a
//! path is always that one file: `app/[id]/page.tsx` never reaches `app/i/page.tsx`.

use std::{
    fs,
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, anyhow};

/// A real index larger than this is not copied: the temporary index then starts from the last
/// commit, which costs git only reading the files again. A project of 100,000 files has an index
/// of about 10 MiB, while a sparse file of any size costs whoever makes it nothing.
const MAX_INDEX_COPY: u64 = 16 * 1024 * 1024;

/// Runs `git` in `dir` with `args`, returning stdout on success or git's own stderr words.
/// Sets `GIT_OPTIONAL_LOCKS=0` so read-only commands never block on the user's index lock, and
/// `GIT_LITERAL_PATHSPECS=1` so a path with `*`, `?` or `[` in it names only itself.
pub fn run(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    run_env(dir, args, &[], None)
}

/// `git` in `dir` with `args`, Heron's fixed flags and settings, extra `env` pairs, and its
/// output piped.
fn command(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.quotepath=off", "-c", "color.ui=never"])
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("LC_ALL", "C")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in env {
        command.env(key, value);
    }
    command
}

/// Git's own words for why it failed: its stderr, or its stdout when that is empty.
fn failed(stdout: &[u8], stderr: &[u8]) -> anyhow::Error {
    let said = String::from_utf8_lossy(stderr);
    let said = said.trim();
    let said = if said.is_empty() {
        String::from_utf8_lossy(stdout).trim().to_owned()
    } else {
        said.to_owned()
    };
    anyhow!("{}", said.trim_start_matches("fatal: ").trim_start_matches("error: "))
}

/// Runs `git` in `dir` with `args`, extra `env` pairs, and optional `stdin` bytes.
pub fn run_env(dir: &Path, args: &[&str], env: &[(&str, &str)], stdin: Option<&[u8]>) -> Result<Vec<u8>> {
    let mut command = command(dir, args, env);
    if stdin.is_some() {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    let mut child = command.spawn().context("could not run `git`")?;
    let (out, write_err) = if let Some(bytes) = stdin {
        let pipe = child.stdin.take();
        std::thread::scope(|scope| {
            let writer = scope.spawn(move || -> std::io::Result<()> {
                use std::io::{ErrorKind, Write};
                if let Some(mut pipe) = pipe
                    && let Err(err) = pipe.write_all(bytes)
                    && err.kind() != ErrorKind::BrokenPipe
                {
                    return Err(err);
                }
                Ok(())
            });
            let out = child.wait_with_output();
            let write_res = match writer.join() {
                Ok(res) => res,
                Err(_) => Err(std::io::Error::other("git stdin writer panicked")),
            };
            (out, write_res)
        })
    } else {
        (child.wait_with_output(), Ok(()))
    };
    write_err.context("could not write to `git` stdin")?;
    let out = out.context("could not wait for `git`")?;
    if !out.status.success() {
        return Err(failed(&out.stdout, &out.stderr));
    }
    Ok(out.stdout)
}

/// Runs `git` in `dir` and returns trimmed UTF-8 stdout.
pub fn text(dir: &Path, args: &[&str]) -> Result<String> {
    let out = run(dir, args)?;
    Ok(String::from_utf8_lossy(&out).trim().to_owned())
}

/// Runs `git` in `dir` with `args` and extra `env` pairs, keeping at most `max` bytes of what it
/// prints: past them git is stopped and what was read is returned, so the diff of a huge file
/// is never held whole.
pub fn run_capped(dir: &Path, args: &[&str], env: &[(&str, &str)], max: usize) -> Result<Vec<u8>> {
    let mut child = command(dir, args, env)
        .stdin(Stdio::null())
        .spawn()
        .context("could not run `git`")?;
    let mut stdout = child.stdout.take().expect("git's stdout is piped");
    let mut stderr = child.stderr.take().expect("git's stderr is piped");
    let (read, cut, said) = std::thread::scope(|scope| {
        // Read alongside, so that git never waits on a full pipe of its own words.
        let said = scope.spawn(move || {
            let mut said = Vec::new();
            let _ = stderr.read_to_end(&mut said);
            said
        });
        let mut out = Vec::new();
        let read = (&mut stdout).take(max as u64).read_to_end(&mut out);
        // One more byte means git has more to say than is wanted.
        let cut = read.is_ok() && matches!(stdout.read(&mut [0]), Ok(1..));
        if cut || read.is_err() {
            let _ = child.kill();
        }
        // Closed before git's words are awaited: a program git started then ends at its next write.
        drop(stdout);
        (read.map(|_| out), cut, said.join().unwrap_or_default())
    });
    let status = child.wait().context("could not wait for `git`")?;
    let out = read.context("could not read what `git` printed")?;
    if !cut && !status.success() {
        return Err(failed(&out, &said));
    }
    Ok(out)
}

/// A temporary git index seeded from `dir`'s real index (or, when that is not a plain file of a
/// sane size, from its last commit), with every tracked and untracked non-ignored file added to
/// it. The user's own index and `git status` are never touched. It lives in a folder of its own
/// that only the user may enter, under a name no one can guess, and both go on drop.
pub struct TempIndex {
    folder: PathBuf,
    path: PathBuf,
}

impl TempIndex {
    /// Builds a temporary index containing the current working tree of `dir` (tracked +
    /// untracked non-ignored files).
    pub fn of(dir: &Path) -> Result<Self> {
        // Made anew, so a link planted at the name is refused rather than followed. Git writes
        // the index readable by all, so the folder is the user's alone.
        let name = format!("heron-index-{}", heron_core::random_hex(12)?);
        let folder = std::env::temp_dir().join(&name);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&folder)
            .context("could not make a folder for a temporary index")?;
        let guard = Self {
            path: folder.join(&name),
            folder,
        };
        let env = [("GIT_INDEX_FILE", guard.path_str()?)];
        if let Some(mut real) = real_index(dir) {
            // A copy of the real index keeps unchanged files stat-cached and fast.
            let mut copy = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&guard.path)
                .context("could not make a temporary index")?;
            io::copy(&mut real, &mut copy).context("could not copy the project's index")?;
        } else {
            // Nothing to copy (no index yet, not a plain file, or larger than `MAX_INDEX_COPY`):
            // start from the last commit. A project with no commit yet has no `HEAD` and starts
            // empty. One thing a copy has that this has not: a file added by force though
            // ignored (`git add -f`) and not committed yet is not seen as a change.
            let _ = run_env(dir, &["read-tree", "HEAD"], &env, None);
        }
        run_env(dir, &["add", "-A"], &env, None)?;
        Ok(guard)
    }

    pub fn path_str(&self) -> Result<&str> {
        self.path.to_str().context("temporary index path is not UTF-8")
    }
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

/// `dir`'s real index, to be copied, when it is a plain file of at most `MAX_INDEX_COPY` bytes.
/// Opened without following a link, and without waiting on a pipe planted at its name.
fn real_index(dir: &Path) -> Option<io::Take<fs::File>> {
    let real = text(dir, &["rev-parse", "--git-path", "index"]).ok()?;
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join(real))
        .ok()?;
    let meta = file.metadata().ok()?;
    (meta.is_file() && meta.len() <= MAX_INDEX_COPY).then(|| file.take(MAX_INDEX_COPY))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    /// Creates a minimal hermetic git repo in a temp dir with one commit.
    pub fn init_repo(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("heron-git-test-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let env = [
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_SYSTEM", "/dev/null"),
            ("GIT_AUTHOR_NAME", "Heron Test"),
            ("GIT_AUTHOR_EMAIL", "test@localhost"),
            ("GIT_COMMITTER_NAME", "Heron Test"),
            ("GIT_COMMITTER_EMAIL", "test@localhost"),
        ];
        run_env(&dir, &["init", "-q", "-b", "main"], &env, None).unwrap();
        run_env(&dir, &["config", "user.name", "Heron Test"], &env, None).unwrap();
        run_env(&dir, &["config", "user.email", "test@localhost"], &env, None).unwrap();
        run_env(&dir, &["config", "commit.gpgsign", "false"], &env, None).unwrap();
        fs::write(dir.join("hello.txt"), "hello\nworld\n").unwrap();
        run_env(&dir, &["add", "hello.txt"], &env, None).unwrap();
        run_env(&dir, &["commit", "-q", "-m", "initial"], &env, None).unwrap();
        dir
    }

    #[test]
    fn temp_index_sees_untracked_files_without_touching_real_status() {
        let repo = init_repo("temp-index");
        fs::write(repo.join("fresh.txt"), "brand new\n").unwrap();
        let before = text(&repo, &["status", "--porcelain"]).unwrap();
        let idx = TempIndex::of(&repo).unwrap();
        let diff = run_env(
            &repo,
            &["diff", "--cached", "--name-status", "HEAD"],
            &[("GIT_INDEX_FILE", idx.path_str().unwrap())],
            None,
        )
        .unwrap();
        let diff = String::from_utf8_lossy(&diff);
        assert!(diff.contains("A\tfresh.txt"), "{diff}");
        drop(idx);
        let after = text(&repo, &["status", "--porcelain"]).unwrap();
        assert_eq!(before, after, "real git status changed");
        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn run_env_pipes_large_stdin_without_deadlock() {
        let repo = init_repo("large-stdin");
        let payload = "hello world\n".repeat(30_000); // > 350 KiB
        assert!(payload.len() > 256 * 1024);
        let out = run_env(&repo, &["stripspace"], &[], Some(payload.as_bytes())).unwrap();
        assert_eq!(out, payload.as_bytes());
        // BrokenPipe when git exits early without reading stdin still surfaces git's error.
        let err = run_env(&repo, &["--not-a-git-flag"], &[], Some(payload.as_bytes())).unwrap_err();
        assert!(!err.to_string().is_empty());
        let _ = fs::remove_dir_all(&repo);
    }

    /// The temporary index is made in a folder of its own that only the user may enter, under a
    /// name no one can guess, and goes with it: a link planted at the name it once had in the
    /// shared temporary folder leads nowhere.
    #[test]
    fn a_temporary_index_lives_in_a_private_folder_and_follows_no_planted_link() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let repo = init_repo("planted-link");
        let victim = repo.join(".git/victim.txt");
        fs::write(&victim, "the user's file\n").unwrap();
        let planted: Vec<PathBuf> = (0..256)
            .map(|n| std::env::temp_dir().join(format!("heron-git-index-{}-{n}", std::process::id())))
            .collect();
        for name in &planted {
            let _ = symlink(&victim, name);
        }
        let idx = TempIndex::of(&repo).unwrap();
        let own = idx.path.parent().unwrap().to_path_buf();
        let mode = fs::metadata(&own).unwrap().permissions().mode() & 0o7777;
        drop(idx);
        for name in &planted {
            let _ = fs::remove_file(name);
        }
        assert_eq!(fs::read_to_string(&victim).unwrap(), "the user's file\n");
        assert_eq!(mode, 0o700, "{}", own.display());
        assert!(!own.exists(), "the temporary index's folder was left behind");
        let _ = fs::remove_dir_all(&repo);
    }

    /// An index far larger than a real one (a sparse file costs its maker nothing), one behind a
    /// link, or a pipe is not copied: the temporary index starts from the last commit instead,
    /// and still sees exactly what changed.
    #[test]
    fn an_index_too_large_or_not_a_plain_file_is_not_copied() {
        use std::os::unix::{ffi::OsStrExt, fs::symlink};

        let repo = init_repo("odd-index");
        fs::write(repo.join("fresh.txt"), "brand new\n").unwrap();
        let real = repo.join(".git/index");
        let big = repo.join(".git/big-index");
        fs::File::create(&big).unwrap().set_len(64 << 20).unwrap();
        for planted in ["large", "link", "pipe"] {
            fs::remove_file(&real).unwrap();
            match planted {
                "large" => fs::File::create(&real).unwrap().set_len(64 << 20).unwrap(),
                "link" => symlink(&big, &real).unwrap(),
                _ => {
                    let name = std::ffi::CString::new(real.as_os_str().as_bytes()).unwrap();
                    // SAFETY: the name is a live C string for the whole call.
                    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
                }
            }
            let idx = TempIndex::of(&repo).unwrap_or_else(|error| panic!("{planted}: {error:#}"));
            let diff = run_env(
                &repo,
                &["diff", "--cached", "--name-status", "HEAD"],
                &[("GIT_INDEX_FILE", idx.path_str().unwrap())],
                None,
            )
            .unwrap();
            assert_eq!(String::from_utf8_lossy(&diff), "A\tfresh.txt\n", "{planted}");
        }
        let _ = fs::remove_dir_all(&repo);
    }

    /// What git prints past the bound is never read: git is stopped there, so the diff of a huge
    /// file is not held whole.
    #[test]
    fn a_capped_run_stops_git_at_its_bound() {
        let repo = init_repo("capped");
        let done = repo.join(".git/flood-done");
        let flood = format!(
            "alias.flood=!yes x | head -c {} && touch '{}'",
            64 << 20,
            done.display()
        );
        let out = run_capped(&repo, &["-c", &flood, "flood"], &[], 1 << 20).unwrap();
        assert_eq!(out.len(), 1 << 20);
        assert!(!done.exists(), "git ran to its end");
        let _ = fs::remove_dir_all(&repo);
    }
}
