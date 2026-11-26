//! Running `git` in one place: fixed flags so the user's own diff settings or colours never
//! change what Heron reads, no shell, read-only calls never take the repo's `index.lock`, and a
//! path is always that one file: `app/[id]/page.tsx` never reaches `app/i/page.tsx`.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

use anyhow::{Context, Result, bail};

/// Runs `git` in `dir` with `args`, returning stdout on success or git's own stderr words.
/// Sets `GIT_OPTIONAL_LOCKS=0` so read-only commands never block on the user's index lock, and
/// `GIT_LITERAL_PATHSPECS=1` so a path with `*`, `?` or `[` in it names only itself.
pub fn run(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    run_env(dir, args, &[], None)
}

/// Runs `git` in `dir` with `args`, extra `env` pairs, and optional `stdin` bytes.
pub fn run_env(dir: &Path, args: &[&str], env: &[(&str, &str)], stdin: Option<&[u8]>) -> Result<Vec<u8>> {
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
        let said = String::from_utf8_lossy(&out.stderr);
        let said = said.trim();
        let said = if said.is_empty() {
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        } else {
            said.to_owned()
        };
        bail!("{}", said.trim_start_matches("fatal: ").trim_start_matches("error: "));
    }
    Ok(out.stdout)
}

/// Runs `git` in `dir` and returns trimmed UTF-8 stdout.
pub fn text(dir: &Path, args: &[&str]) -> Result<String> {
    let out = run(dir, args)?;
    Ok(String::from_utf8_lossy(&out).trim().to_owned())
}

/// A temporary git index file seeded from `dir`'s real index (if present), with every tracked
/// and untracked non-ignored file added to it. The user's own index and `git status` are never
/// touched. Removed on drop.
pub struct TempIndex {
    path: PathBuf,
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

impl TempIndex {
    /// Builds a temporary index containing the current working tree of `dir` (tracked +
    /// untracked non-ignored files).
    pub fn of(dir: &Path) -> Result<Self> {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("heron-git-index-{}-{n}", std::process::id()));
        // Copy the real index if one exists so unchanged files stay stat-cached and fast.
        if let Ok(real) = text(dir, &["rev-parse", "--git-path", "index"]) {
            let real_path = PathBuf::from(&real);
            let real_path = if real_path.is_absolute() {
                real_path
            } else {
                dir.join(real_path)
            };
            if real_path.is_file() {
                let _ = fs::copy(&real_path, &path);
            }
        }
        let guard = Self { path };
        let idx = guard.path_str()?;
        run_env(dir, &["add", "-A"], &[("GIT_INDEX_FILE", idx)], None)?;
        Ok(guard)
    }

    pub fn path_str(&self) -> Result<&str> {
        self.path.to_str().context("temporary index path is not UTF-8")
    }
}

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
