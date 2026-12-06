//! Running `git` in one place: fixed flags so the user's own diff settings or colours never
//! change what Heron reads, no shell, read-only calls never take the repo's `index.lock`, and a
//! path is always that one file: `app/[id]/page.tsx` never reaches `app/i/page.tsx`.
//!
//! Looking at a project runs no program the project names. Git runs what a repository's own
//! settings name (a file-system monitor, hooks, the filters, diff and merge drivers its
//! attributes pick, the upload-pack of a remote it fetches a missing object from), and an agent
//! can write a repository of its own into its folder or point a submodule's `.git` file at one.
//! So Heron reads a project's files through a `Room`, a git folder of Heron's own where only the
//! user's own settings count, and takes what it needs of the project's git folder (which commit
//! `HEAD` names, its branches) from `Project`, which runs only commands that read or write refs
//! and objects, with every hook switched off. No git run fetches anything, and none runs for
//! ever.

use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{LazyLock, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};

/// A real index larger than this is not copied: the temporary index then starts from the last
/// commit, which costs git only reading the files again. A project of 100,000 files has an index
/// of about 10 MiB, while a sparse file of any size costs whoever makes it nothing.
const MAX_INDEX_COPY: u64 = 16 * 1024 * 1024;

/// A small file of a project's git folder (`HEAD`, a `.git` file, ignore patterns) larger than
/// this is not read: real ones are a few lines.
const MAX_SMALL: u64 = 1024 * 1024;

/// How long git may take to read a project for a look: a pipe planted where git reads a file of
/// the project would otherwise hold it, and the thread waiting on it, for ever.
#[cfg(not(test))]
const LOOK_LIMIT: Duration = Duration::from_secs(60);
/// Tests wait less for git held by a planted pipe.
#[cfg(test)]
const LOOK_LIMIT: Duration = Duration::from_secs(5);

/// How long git may take to write on a click: a hook of the user's own (one that runs tests
/// before a commit) can take minutes.
const WRITE_LIMIT: Duration = Duration::from_secs(15 * 60);

/// Every hook event git knows (githooks(5)): all are switched off wherever Heron runs git on a
/// project's own git folder, and in a room.
const HOOK_EVENTS: [&str; 24] = [
    "applypatch-msg",
    "pre-applypatch",
    "post-applypatch",
    "pre-commit",
    "pre-merge-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-commit",
    "pre-rebase",
    "post-checkout",
    "post-merge",
    "pre-push",
    "pre-receive",
    "update",
    "proc-receive",
    "post-receive",
    "post-update",
    "reference-transaction",
    "push-to-checkout",
    "pre-auto-gc",
    "post-rewrite",
    "sendemail-validate",
    "fsmonitor-watchman",
    "post-index-change",
];

/// A project's own settings a room keeps: they change how its files read (line endings, file
/// modes, links, the hash it names objects by) and name no program.
const KEPT_SETTINGS: &str =
    r"^core\.(autocrlf|eol|filemode|ignorecase|precomposeunicode|symlinks)$|^extensions\.objectformat$";

/// `git add` taking every file of the work tree but its submodules: the pathspecs come on stdin.
const ADD_ALL: [&str; 4] = ["add", "-A", "--pathspec-from-file=-", "--pathspec-file-nul"];

/// Runs `git` in `dir` with `args`, returning stdout on success or git's own stderr words.
/// Sets `GIT_OPTIONAL_LOCKS=0` so read-only commands never block on the user's index lock, and
/// `GIT_LITERAL_PATHSPECS=1` so a path with `*`, `?` or `[` in it names only itself.
pub fn run(dir: &Path, args: &[&str]) -> Result<Vec<u8>> {
    run_env(dir, args, &[], None)
}

/// `git` in `dir` with `args`, Heron's fixed flags and settings, and its output piped. An
/// object git lacks is never fetched on demand (`GIT_NO_LAZY_FETCH`): the remote of a partial
/// clone would run the upload-pack the project's settings name.
fn command<A: AsRef<OsStr>>(dir: &Path, args: &[A]) -> Command {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.quotepath=off", "-c", "color.ui=never"])
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("LC_ALL", "C")
        // A group of its own, so that git and what it starts can be asked to end together.
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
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

/// Runs `git` in `dir` with `args`, extra `env` pairs, and optional `stdin` bytes, with the
/// settings and hooks of the project git finds there: for what Heron writes on a click in the
/// user's own project.
pub fn run_env(dir: &Path, args: &[&str], env: &[(&str, &str)], stdin: Option<&[u8]>) -> Result<Vec<u8>> {
    let mut command = command(dir, args);
    command.envs(env.iter().copied());
    output(command, stdin, WRITE_LIMIT)
}

/// Runs `command` with optional `stdin` bytes for at most `limit`, returning stdout on success
/// or git's own words.
fn output(mut command: Command, stdin: Option<&[u8]>, limit: Duration) -> Result<Vec<u8>> {
    if stdin.is_some() {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    let mut child = command.spawn().context("could not run `git`")?;
    let deadline = Deadline::of(&child, limit);
    let (out, write_err) = if let Some(bytes) = stdin {
        let pipe = child.stdin.take();
        thread::scope(|scope| {
            let writer = scope.spawn(move || -> std::io::Result<()> {
                use std::io::ErrorKind;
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
    let late = deadline.passed();
    write_err.context("could not write to `git` stdin")?;
    let out = out.context("could not wait for `git`")?;
    if !out.status.success() {
        if late {
            return Err(Stopped::After(limit).into());
        }
        return Err(failed(&out.stdout, &out.stderr));
    }
    Ok(out.stdout)
}

/// Runs `git` in `dir` and returns trimmed UTF-8 stdout.
pub fn text(dir: &Path, args: &[&str]) -> Result<String> {
    let out = run(dir, args)?;
    Ok(String::from_utf8_lossy(&out).trim().to_owned())
}

/// The pathspecs, each ended by a NUL, of the whole work tree but the submodules an index lists
/// (`git ls-files -s -z`), each taken by its exact name: for a submodule `git add` would run
/// `git status` inside it, with the settings of the submodule's own git folder.
fn all_but_submodules(listed: &[u8]) -> Vec<u8> {
    let mut specs = b".\0".to_vec();
    for entry in listed.split(|&byte| byte == 0) {
        if let Some(rest) = entry.strip_prefix(b"160000 ")
            && let Some(tab) = rest.iter().position(|&byte| byte == b'\t')
        {
            specs.extend_from_slice(b":(exclude,literal)");
            specs.extend_from_slice(&rest[tab + 1..]);
            specs.push(0);
        }
    }
    specs
}

/// What `git update-index -z --index-info` is given so that each submodule an index lists
/// (`ls-files -s -z`) names the commit checked out in its folder under `top`, as `git add`
/// would have it. That commit is read from the files of the submodule's git folder: git is
/// never run inside it, where its own settings would count. A submodule whose folder is gone is
/// dropped; one not checked out, or whose commit cannot be read so, stays as it is.
fn submodule_moves(top: &Path, listed: &[u8]) -> Vec<u8> {
    let mut moves = Vec::new();
    for entry in listed.split(|&byte| byte == 0) {
        let Some(rest) = entry.strip_prefix(b"160000 ") else {
            continue;
        };
        let Some(tab) = rest.iter().position(|&byte| byte == b'\t') else {
            continue;
        };
        let (named, path) = (&rest[..tab], &rest[tab + 1..]);
        // `<id> <stage>`: one in a merge conflict is left to git.
        let Some(id) = named.strip_suffix(b" 0") else { continue };
        let folder = top.join(OsStr::from_bytes(path));
        let now = if fs::symlink_metadata(&folder).is_err() {
            None
        } else {
            let here = fs::canonicalize(&folder).ok();
            match Project::find(&folder) {
                Some(sub) if here.as_ref() == Some(&sub.top) => match sub.head_by_files() {
                    Some(commit) => Some(commit),
                    None => continue,
                },
                _ => continue,
            }
        };
        let line = match now {
            Some(commit) if commit.as_bytes() != id => format!("160000 {commit}\t"),
            Some(_) => continue,
            None => format!("0 {}\t", "0".repeat(id.len())),
        };
        moves.extend_from_slice(line.as_bytes());
        moves.extend_from_slice(path);
        moves.push(0);
    }
    moves
}

/// Runs `command` for at most `limit`, keeping at most `max` bytes of what it prints: past
/// them git is stopped and what was read is returned, so the diff of a huge file is never held
/// whole.
fn capped(mut command: Command, max: usize, limit: Duration) -> Result<Vec<u8>> {
    let mut child = command.stdin(Stdio::null()).spawn().context("could not run `git`")?;
    let deadline = Deadline::of(&child, limit);
    let mut stdout = child.stdout.take().expect("git's stdout is piped");
    let mut stderr = child.stderr.take().expect("git's stderr is piped");
    let (read, cut, said) = thread::scope(|scope| {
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
    let late = deadline.passed();
    let out = read.context("could not read what `git` printed")?;
    if !cut && !status.success() {
        if late {
            return Err(Stopped::After(limit).into());
        }
        return Err(failed(&out, &said));
    }
    Ok(out)
}

/// Why a git run failed when it took longer than its limit.
#[derive(Debug)]
enum Stopped {
    /// It was stopped after this long.
    After(Duration),
    /// It was not started: git was stopped in that project a moment ago (see `HELD`).
    Held,
}

impl std::fmt::Display for Stopped {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::After(limit) => write!(
                formatter,
                "git took longer than {} seconds and was stopped",
                limit.as_secs()
            ),
            Self::Held => formatter.write_str(
                "git took too long in this project a moment ago, so it is not run there again for a few minutes",
            ),
        }
    }
}

impl std::error::Error for Stopped {}

/// Whether `error` says git took too long.
fn stopped(error: &anyhow::Error) -> bool {
    error.is::<Stopped>()
}

/// Projects (by their shared git folder) where git was stopped for taking too long, and when: a
/// pipe planted where git reads a file of the project holds every git run there, so for a few
/// minutes none is started, and a look there ends at its first time-out.
static HELD: Mutex<Vec<(PathBuf, Instant)>> = Mutex::new(Vec::new());

/// How long git is not run again in a project where it was stopped.
const HELD_FOR: Duration = Duration::from_secs(5 * 60);

/// Runs `look`, a git run that reads the project whose shared git folder is `common`, unless
/// git was stopped there a moment ago; when it is stopped, that is noted.
fn unless_held(common: &Path, look: impl FnOnce() -> Result<Vec<u8>>) -> Result<Vec<u8>> {
    let mut held = HELD.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    held.retain(|(_, at)| at.elapsed() < HELD_FOR);
    if held.iter().any(|(project, _)| project == common) {
        return Err(Stopped::Held.into());
    }
    drop(held);
    let out = look();
    if let Err(error) = &out
        && stopped(error)
    {
        let mut held = HELD.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        held.push((common.to_owned(), Instant::now()));
    }
    out
}

/// How long git has to end once asked, before it is ended outright.
const GRACE: Duration = Duration::from_secs(5);

/// Stops git once it has run for longer than its limit: it, and the filters and hooks it
/// started, are asked to end (git then removes its lock files: one left behind would stop
/// every git write in the project), and are ended outright a few seconds later. Git is held by
/// a descriptor, not by its id, so one that ended and was reaped meanwhile is never mistaken
/// for another.
struct Deadline {
    stop: Option<mpsc::Sender<()>>,
    watch: Option<JoinHandle<bool>>,
}

impl Deadline {
    fn of(child: &Child, limit: Duration) -> Self {
        let group = child.id() as libc::pid_t;
        // SAFETY: a plain system call; the child is not reaped yet, so its id names it.
        let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, group, 0) };
        // SAFETY: pidfd_open has just returned this descriptor, and nothing else owns it.
        let process = (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd as i32) });
        let (stop, stopped) = mpsc::channel::<()>();
        let watch = thread::spawn(move || {
            let late = matches!(stopped.recv_timeout(limit), Err(mpsc::RecvTimeoutError::Timeout));
            if late && let Some(process) = &process {
                end(process, group, libc::SIGTERM);
                if matches!(stopped.recv_timeout(GRACE), Err(mpsc::RecvTimeoutError::Timeout)) {
                    end(process, group, libc::SIGKILL);
                }
            }
            late
        });
        Self {
            stop: Some(stop),
            watch: Some(watch),
        }
    }

    /// Whether git ran past its limit and was stopped; asked once it has ended.
    fn passed(mut self) -> bool {
        drop(self.stop.take());
        self.watch.take().is_some_and(|watch| watch.join().unwrap_or(false))
    }
}

impl Drop for Deadline {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(watch) = self.watch.take() {
            let _ = watch.join();
        }
    }
}

/// Sends `signal` to the process group git leads (`group`, its own id), while git (`process`)
/// is not reaped: until then no other process can take that id.
fn end(process: &OwnedFd, group: libc::pid_t, signal: libc::c_int) {
    // SAFETY: the descriptor is open for the whole call; signal 0 only asks whether git is there.
    let there = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            process.as_raw_fd(),
            0,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        )
    } == 0;
    if there {
        // SAFETY: a plain system call on a group whose leader is not reaped.
        unsafe { libc::kill(-group, signal) };
    }
}

/// `prefix` and then `path`, as one argument.
fn flag(prefix: &str, path: &Path) -> OsString {
    let mut flag = OsString::from(prefix);
    flag.push(path);
    flag
}

/// The `safe.directory` values of the user's own git settings (the system's, then the user's;
/// never a project's), in order, read once.
static SAFE_DIRECTORIES: LazyLock<Vec<Vec<u8>>> = LazyLock::new(|| {
    let mut listed = Vec::new();
    for scope in ["--system", "--global"] {
        let read = ["config", scope, "--includes", "-z", "--get-all", "safe.directory"];
        // Git says nothing, and fails, when there is none.
        let Ok(values) = run(Path::new("/"), &read) else {
            continue;
        };
        let values = values.strip_suffix(b"\0").unwrap_or(&values);
        listed.extend(values.split(|&byte| byte == 0).map(<[u8]>::to_vec));
    }
    listed
});

/// Whether `listed` (`safe.directory` values, in order) lets git read the project whose files
/// are at `top` though another user owns it, as git reads them: `*`, its folder, or a folder
/// above it given as `<folder>/*`, with `~/` for the user's home; an empty value forgets those
/// before it.
fn listed_safe(top: &Path, listed: &[Vec<u8>]) -> bool {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let folder = |named: &[u8]| {
        let named = match named.strip_prefix(b"~/") {
            Some(inside) => home.as_ref()?.join(OsStr::from_bytes(inside)),
            None => PathBuf::from(OsStr::from_bytes(named)),
        };
        fs::canonicalize(named).ok()
    };
    listed.iter().fold(false, |safe, value| match value.as_slice() {
        b"" => false,
        b"*" => true,
        named => {
            safe || match named.strip_suffix(b"/*") {
                Some(above) => folder(above).is_some_and(|above| top.starts_with(above)),
                None => folder(named).is_some_and(|named| named == top),
            }
        }
    })
}

/// The git project holding a folder, found the way git finds it (the nearest `.git` above,
/// a folder or a file naming one, on the same file system, owned by the user) but by reading
/// names on disk, so none of its settings is read on the way. Its files are where its `.git`
/// is: a `core.worktree` setting saying they are elsewhere is not followed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Project {
    /// The top folder of its files.
    pub top: PathBuf,
    /// The git folder of this work tree: `<top>/.git`, or what a `.git` file names.
    git_dir: PathBuf,
    /// The git folder all its work trees share: objects, branches, `info/`.
    common: PathBuf,
}

/// What holds a folder: a project of the user's, or one another user owns, which Heron does
/// not read (git does not either).
enum Holder {
    Yours(Project),
    Others,
}

impl Project {
    /// The project of the user's holding `folder`, if it is in one.
    pub fn find(folder: &Path) -> Option<Self> {
        // SAFETY: geteuid always succeeds.
        Self::find_as(folder, unsafe { libc::geteuid() }, &SAFE_DIRECTORIES)
    }

    /// Whether `folder` is in a git project another user owns, which the user's own
    /// `safe.directory` setting does not list: Heron does not read it, as git does not.
    pub fn others(folder: &Path) -> bool {
        // SAFETY: geteuid always succeeds.
        let uid = unsafe { libc::geteuid() };
        matches!(Self::search(folder, uid, &SAFE_DIRECTORIES), Some(Holder::Others))
    }

    /// `find` for the user `uid`, whose git settings list `safe` in `safe.directory`.
    fn find_as(folder: &Path, uid: u32, safe: &[Vec<u8>]) -> Option<Self> {
        match Self::search(folder, uid, safe)? {
            Holder::Yours(project) => Some(project),
            Holder::Others => None,
        }
    }

    /// The project holding `folder`, and whether it is the user `uid`'s. One whose `.git`, top
    /// folder or git folders another user owns is not theirs unless `safe` (their
    /// `safe.directory` values) lists it: git refuses it too, as its settings would run as them.
    fn search(folder: &Path, uid: u32, safe: &[Vec<u8>]) -> Option<Holder> {
        let start = fs::canonicalize(folder).ok()?;
        let device = fs::metadata(&start).ok()?.dev();
        for dir in start.ancestors() {
            if fs::metadata(dir).ok()?.dev() != device {
                return None;
            }
            let dot = dir.join(".git");
            let Ok(about) = fs::metadata(&dot) else { continue };
            let project = if about.is_file() {
                // A `.git` file names the git folder; one that names none ends the search, as in git.
                let named = read_small(&dot)?;
                let named = line(named.strip_prefix(b"gitdir: ")?);
                Self::at(dir, dir.join(OsStr::from_bytes(named)))?
            } else {
                match about.is_dir().then(|| Self::at(dir, dot.clone())).flatten() {
                    Some(project) => project,
                    None => continue,
                }
            };
            let yours = project.owned_by(&dot, uid) || listed_safe(&project.top, safe);
            return Some(if yours { Holder::Yours(project) } else { Holder::Others });
        }
        None
    }

    /// Whether `dot` (its `.git`), its top folder and its git folders are all the user `uid`'s.
    fn owned_by(&self, dot: &Path, uid: u32) -> bool {
        [dot, &self.top, &self.git_dir, &self.common]
            .iter()
            .all(|path| fs::symlink_metadata(path).is_ok_and(|about| about.uid() == uid))
    }

    /// The project at `top` whose git folder is `git_dir`, when that is one: a `HEAD` naming a
    /// branch or a commit, and objects and refs in the shared git folder.
    fn at(top: &Path, git_dir: PathBuf) -> Option<Self> {
        let git_dir = fs::canonicalize(git_dir).ok()?;
        let common = match read_small(&git_dir.join("commondir")) {
            Some(named) => fs::canonicalize(git_dir.join(OsStr::from_bytes(line(&named)))).ok()?,
            None => git_dir.clone(),
        };
        let head = read_small(&git_dir.join("HEAD"))?;
        let head = line(&head);
        let names = head
            .strip_prefix(b"ref:")
            .is_some_and(|name| name.trim_ascii_start().starts_with(b"refs/"));
        let commit = head.len() >= 40 && head.iter().all(u8::is_ascii_hexdigit);
        ((names || commit) && common.join("objects").is_dir() && common.join("refs").is_dir()).then(|| Self {
            top: top.to_owned(),
            git_dir,
            common,
        })
    }

    /// Runs `git` on the project's git folder with `args`, a command that reads or writes only
    /// refs and objects (`rev-parse`, `symbolic-ref`, `for-each-ref`, `update-ref`, `config`,
    /// `worktree remove`), or one index entry (`rm --cached -f`): its settings are read, but no
    /// hook runs, nothing is fetched, and no file of its work tree is read.
    pub fn run(&self, args: &[&str]) -> Result<Vec<u8>> {
        let mut all = vec![flag("--git-dir=", &self.git_dir), flag("--work-tree=", &self.top)];
        for setting in [
            "core.fsmonitor=false",
            "core.hooksPath=/dev/null",
            "gc.auto=0",
            "maintenance.auto=false",
        ] {
            all.extend(["-c".into(), setting.into()]);
        }
        for event in HOOK_EVENTS {
            all.extend(["-c".into(), format!("hook.{event}.enabled=false").into()]);
        }
        all.extend(args.iter().map(OsString::from));
        unless_held(&self.common, || output(command(&self.top, &all), None, LOOK_LIMIT))
    }

    /// `run`, as trimmed UTF-8.
    pub fn text(&self, args: &[&str]) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.run(args)?).trim().to_owned())
    }

    /// Runs `git` in the project's work tree with `args`, extra `env` pairs and optional `stdin`
    /// bytes, with the project's own settings and hooks: for what Heron writes on a click in a
    /// project it has checked is the user's own. Its git folder is named, so git does not look
    /// for it again behind a `.git` file changed meanwhile.
    pub fn run_own(&self, args: &[&str], env: &[(&str, &str)], stdin: Option<&[u8]>) -> Result<Vec<u8>> {
        let mut all = vec![flag("--git-dir=", &self.git_dir), flag("--work-tree=", &self.top)];
        all.extend(args.iter().map(OsString::from));
        let mut command = command(&self.top, &all);
        command.envs(env.iter().copied());
        output(command, stdin, WRITE_LIMIT)
    }

    /// `run_own` with no more, as trimmed UTF-8.
    pub fn own_text(&self, args: &[&str]) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.run_own(args, &[], None)?)
            .trim()
            .to_owned())
    }

    /// The commit its `HEAD` names; none on a branch with no commit yet.
    pub fn head(&self) -> Option<String> {
        self.text(&["rev-parse", "--verify", "-q", "HEAD"]).ok()
    }

    /// The branch it is on; none when `HEAD` names a commit.
    pub fn branch(&self) -> Option<String> {
        self.text(&["symbolic-ref", "--short", "-q", "HEAD"]).ok()
    }

    /// Stages every change of the work tree in its own index with its own settings, as
    /// `git add -A` does, but inside its submodules (see `submodule_moves`).
    pub fn add_all(&self) -> Result<()> {
        let listed = self.run_own(&["ls-files", "-s", "-z"], &[], None)?;
        let specs = all_but_submodules(&listed);
        self.run_own(&ADD_ALL, &[("GIT_LITERAL_PATHSPECS", "0")], Some(&specs))?;
        let moves = submodule_moves(&self.top, &listed);
        if !moves.is_empty() {
            self.run_own(&["update-index", "-z", "--index-info"], &[], Some(&moves))?;
        }
        Ok(())
    }

    /// Whether this is a work tree git made for the project `main` (as `git worktree add`
    /// does): its git folder is one `main` keeps for it, and that folder names this work tree
    /// back. Its `.git` file alone says nothing: an agent may rewrite it to name a git folder of
    /// its own.
    pub fn is_work_tree_of(&self, main: &Project) -> bool {
        self.common == main.common
            && self.git_dir.parent() == Some(main.common.join("worktrees").as_path())
            && read_small(&self.git_dir.join("gitdir")).is_some_and(|named| {
                // Named from the git folder when relative (`worktree.useRelativePaths`).
                let named = self.git_dir.join(OsStr::from_bytes(line(&named)));
                fs::canonicalize(named).is_ok_and(|named| named == self.top.join(".git"))
            })
    }

    /// The commit its `HEAD` names, read from its git folder's files only: a commit itself, or a
    /// branch kept in a file of its own or in `packed-refs`. None when it is kept some other way.
    fn head_by_files(&self) -> Option<String> {
        let id = |bytes: &[u8]| {
            (matches!(bytes.len(), 40 | 64) && bytes.iter().all(u8::is_ascii_hexdigit))
                .then(|| String::from_utf8_lossy(bytes).into_owned())
        };
        let head = read_small(&self.git_dir.join("HEAD"))?;
        let head = line(&head);
        if let Some(commit) = id(head) {
            return Some(commit);
        }
        let name = head.strip_prefix(b"ref:")?.trim_ascii_start();
        // A branch by a plain name: never a way out of the git folder.
        let plain = name.starts_with(b"refs/heads/")
            && name
                .split(|&byte| byte == b'/')
                .all(|part| !part.is_empty() && part != b"." && part != b"..");
        if !plain {
            return None;
        }
        if let Some(own) = read_small(&self.common.join(OsStr::from_bytes(name))) {
            return id(line(&own));
        }
        let packed = read_small(&self.common.join("packed-refs"))?;
        packed.split(|&byte| byte == b'\n').find_map(|row| {
            let space = row.iter().position(|&byte| byte == b' ')?;
            (&row[space + 1..] == name).then(|| id(&row[..space])).flatten()
        })
    }
}

/// A git folder of Heron's own through which it reads a project's files: git there reads the
/// files and the objects, but none of the settings, hooks or attributes kept in the project's
/// git folder, nor those of a submodule, so a filter or driver its attributes pick runs only
/// when the user set it up in their own settings (as git-lfs is). It holds Heron's few
/// settings, the commit the project's `HEAD` names, a copy of its ignore patterns, attributes
/// and list of shallow commits, and an index of its own. It is made in Heron's own folder of
/// passing files (`rooms`), only the user may enter it, under a name no one can guess, and it
/// goes on drop.
pub struct Room {
    folder: PathBuf,
    top: PathBuf,
    /// The project's shared git folder, whose objects the room reads.
    common: PathBuf,
    /// The project's own git folder, which holds its index.
    source: PathBuf,
    /// How many bytes name an object: 20, or 32 in a project that names them by SHA-256.
    hash: usize,
}

impl Room {
    /// A room on `project`, with no index yet; none when git was stopped reading the project
    /// for taking too long, which ends the look.
    pub fn open(project: &Project) -> Result<Self> {
        let kept = match project.run(&["config", "-z", "--get-regexp", KEPT_SETTINGS]) {
            Ok(kept) => kept,
            Err(error) if stopped(&error) => return Err(error),
            // It says nothing, and fails, when none of these is set.
            Err(_) => Vec::new(),
        };
        let head = match project.text(&["rev-parse", "--verify", "-q", "HEAD"]) {
            Ok(commit) => format!("{commit}\n"),
            Err(error) if stopped(&error) => return Err(error),
            Err(_) => "ref: refs/heads/unborn\n".to_owned(),
        };
        // Made anew, so a link planted at the name is refused rather than followed. Git writes
        // the index readable by all, so the folder is the user's alone.
        let folder = rooms()?.join(format!("heron-git-{}", heron_core::random_hex(12)?));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&folder)
            .context("could not make a git folder to read the project through")?;
        let long = kept
            .split(|&byte| byte == 0)
            .any(|entry| entry == b"extensions.objectformat\nsha256");
        let room = Self {
            folder,
            top: project.top.clone(),
            common: project.common.clone(),
            source: project.git_dir.clone(),
            hash: if long { 32 } else { 20 },
        };
        room.write("HEAD", head.as_bytes())?;
        room.write("config", &settings(&kept, &project.common))?;
        fs::create_dir(room.folder.join("refs"))?;
        fs::create_dir(room.folder.join("info"))?;
        for name in ["info/exclude", "info/attributes", "shallow"] {
            if let Some(bytes) = read_small(&project.common.join(name)) {
                room.write(name, &bytes)?;
            }
        }
        Ok(room)
    }

    /// Writes a new file `name` in the room.
    fn write(&self, name: &str, bytes: &[u8]) -> Result<()> {
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(self.folder.join(name))
            .and_then(|mut file| file.write_all(bytes))
            .with_context(|| format!("could not write {name} to read the project through"))
    }

    /// `git` in the room with `args`.
    fn command<A: AsRef<OsStr>>(&self, args: &[A]) -> Command {
        let mut command = command(&self.top, args);
        command
            .env("GIT_DIR", &self.folder)
            .env("GIT_WORK_TREE", &self.top)
            .env("GIT_OBJECT_DIRECTORY", self.common.join("objects"))
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_INDEX_FILE");
        command
    }

    /// Runs `git` in the room with `args`.
    pub fn run(&self, args: &[&str]) -> Result<Vec<u8>> {
        unless_held(&self.common, || output(self.command(args), None, LOOK_LIMIT))
    }

    /// Runs `git` in the room with `args`, extra `env` pairs and optional `stdin` bytes.
    pub fn run_env(&self, args: &[&str], env: &[(&str, &str)], stdin: Option<&[u8]>) -> Result<Vec<u8>> {
        let mut command = self.command(args);
        command.envs(env.iter().copied());
        unless_held(&self.common, || output(command, stdin, LOOK_LIMIT))
    }

    /// `run`, as trimmed UTF-8.
    pub fn text(&self, args: &[&str]) -> Result<String> {
        Ok(String::from_utf8_lossy(&self.run(args)?).trim().to_owned())
    }

    /// Runs `git` in the room with `args`, keeping at most `max` bytes of what it prints.
    pub fn run_capped(&self, args: &[&str], max: usize) -> Result<Vec<u8>> {
        unless_held(&self.common, || capped(self.command(args), max, LOOK_LIMIT))
    }

    /// A room on `project` whose index is a copy of the project's own, so staged changes and
    /// unchanged files stay known, or, when that is not a plain file of a sane size, its last
    /// commit.
    pub fn indexed(project: &Project) -> Result<Self> {
        let room = Self::open(project)?;
        room.copy_index()?;
        Ok(room)
    }

    /// A room on `project` whose index holds its work tree: every tracked and untracked
    /// non-ignored file, but what is inside a submodule (see `add_all`).
    pub fn work(project: &Project) -> Result<Self> {
        let room = Self::indexed(project)?;
        room.add_all()?;
        Ok(room)
    }

    fn copy_index(&self) -> Result<()> {
        // An index split in two (`core.splitIndex`) is read with the shared index it names.
        if let Some(index) = plain_index(&self.source.join("index"))
            && let Some(shared) = shared_index(&index, self.hash)
        {
            let whole = match &shared {
                None => true,
                Some(name) => {
                    plain_index(&self.source.join(name)).is_some_and(|bytes| self.write(name, &bytes).is_ok())
                }
            };
            if whole {
                return self.write("index", &index);
            }
        }
        // A project with no commit yet has no `HEAD` and starts empty. One thing a copy has
        // that this has not: a file added by force though ignored (`git add -f`) and not
        // committed yet is not seen as a change.
        let _ = self.run(&["read-tree", "HEAD"]);
        Ok(())
    }

    /// Adds every tracked and untracked non-ignored file of the work tree to the room's index,
    /// reading again only what changed since, but what is inside a submodule: each one names
    /// the commit checked out in it (see `submodule_moves`).
    pub fn add_all(&self) -> Result<()> {
        let listed = self.run(&["ls-files", "-s", "-z"])?;
        let specs = all_but_submodules(&listed);
        self.run_env(&ADD_ALL, &[("GIT_LITERAL_PATHSPECS", "0")], Some(&specs))?;
        let moves = submodule_moves(&self.top, &listed);
        if !moves.is_empty() {
            self.run_env(&["update-index", "-z", "--index-info"], &[], Some(&moves))?;
        }
        Ok(())
    }
}

/// A room older than this was left by a Heron that ended while it read: none takes this long.
const STALE_ROOM: Duration = Duration::from_secs(60 * 60);

/// Where rooms are made: `$XDG_CACHE_HOME/heron/git`, else `~/.cache/heron/git`, without the
/// rooms left there by a Heron that ended while it read. Not the shared temporary folder: an
/// agent in a sandbox may write there, as the user, and so change a room's settings while git
/// runs in it.
fn rooms() -> Result<PathBuf> {
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|folder| folder.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .context("HOME is not set")?;
    let rooms = cache.join("heron/git");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&rooms)
        .with_context(|| format!("could not make {}", rooms.display()))?;
    for room in fs::read_dir(&rooms).into_iter().flatten().flatten() {
        let made = room.metadata().and_then(|about| about.modified());
        if made.is_ok_and(|made| made.elapsed().is_ok_and(|age| age > STALE_ROOM)) {
            let _ = fs::remove_dir_all(room.path());
        }
    }
    Ok(rooms)
}

impl Drop for Room {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

/// A room's settings: the project's `kept` ones (`git config -z --get-regexp` of
/// `KEPT_SETTINGS`), every hook, the file-system monitor and background upkeep off, no command
/// going into a submodule, and git-lfs keeping what it cleans in the project's own store
/// (`common/lfs`) rather than in the room.
fn settings(kept: &[u8], common: &Path) -> Vec<u8> {
    let mut core =
        b"[core]\n\trepositoryformatversion = 1\n\tbare = false\n\tfsmonitor = false\n\thooksPath = /dev/null\n"
            .to_vec();
    let mut more = Vec::new();
    for entry in kept.split(|&byte| byte == 0) {
        // Only plain words are kept: no value can then be read as more settings.
        let Some(end) = entry.iter().position(|&byte| byte == b'\n') else {
            continue;
        };
        let (key, value) = (&entry[..end], &entry[end + 1..]);
        if value.is_empty() || !value.iter().all(u8::is_ascii_alphanumeric) {
            continue;
        }
        let (section, name) = match key.strip_prefix(b"core.") {
            Some(name) => (&mut core, name),
            None => (&mut more, &b"objectformat"[..]),
        };
        section.extend_from_slice(b"\t");
        section.extend_from_slice(name);
        section.extend_from_slice(b" = ");
        section.extend_from_slice(value);
        section.push(b'\n');
    }
    if !more.is_empty() {
        core.extend_from_slice(b"[extensions]\n");
        core.append(&mut more);
    }
    core.extend_from_slice(b"[gc]\n\tauto = 0\n[maintenance]\n\tauto = false\n");
    core.extend_from_slice(b"[diff]\n\tsubmodule = short\n[submodule]\n\trecurse = false\n[lfs]\n\tstorage = \"");
    for &byte in common.join("lfs").as_os_str().as_bytes() {
        match byte {
            b'\\' | b'"' => core.extend_from_slice(&[b'\\', byte]),
            b'\n' => core.extend_from_slice(b"\\n"),
            _ => core.push(byte),
        }
    }
    core.extend_from_slice(b"\"\n");
    for event in HOOK_EVENTS {
        core.extend_from_slice(format!("[hook \"{event}\"]\n\tenabled = false\n").as_bytes());
    }
    core
}

/// `bytes` without the line end git writes after a name.
fn line(mut bytes: &[u8]) -> &[u8] {
    while let [rest @ .., b'\n' | b'\r'] = bytes {
        bytes = rest;
    }
    bytes
}

/// The plain file at `path`, when it holds at most `MAX_SMALL` bytes; read without waiting on
/// a pipe planted at its name.
fn read_small(path: &Path) -> Option<Vec<u8>> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_SMALL + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= MAX_SMALL).then_some(bytes)
}

/// The index file at `path`, when it is a plain file of at most `MAX_INDEX_COPY` bytes.
/// Opened without following a link, and without waiting on a pipe planted at its name.
fn plain_index(path: &Path) -> Option<Vec<u8>> {
    let mut file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_INDEX_COPY {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    (&mut file).take(MAX_INDEX_COPY).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

/// The file name of the shared index (`sharedindex.<id>`) an index split in two names in its
/// `link` extension: `Some(None)` for an index that is whole, and `None` for one that cannot be
/// read so (gitformat-index(5)). `hash` is how many bytes name an object.
fn shared_index(index: &[u8], hash: usize) -> Option<Option<String>> {
    let number = |at: usize| Some(u32::from_be_bytes(index.get(at..at + 4)?.try_into().ok()?));
    if index.get(..4)? != b"DIRC" {
        return None;
    }
    let version = number(4)?;
    let mut at = 12;
    for _ in 0..number(8)? {
        let flags_at = at + 40 + hash;
        let flags = u16::from_be_bytes(index.get(flags_at..flags_at + 2)?.try_into().ok()?);
        let mut name = flags_at + 2;
        if version >= 3 && flags & 0x4000 != 0 {
            name += 2;
        }
        if version >= 4 {
            // How much of the previous entry's name is kept, as a number of 7 bits a byte.
            while *index.get(name)? & 0x80 != 0 {
                name += 1;
            }
            name += 1;
        }
        let end = name + index.get(name..)?.iter().position(|&byte| byte == 0)?;
        // Before version 4, each entry is padded with NULs to a multiple of eight bytes.
        at = if version >= 4 {
            end + 1
        } else {
            at + (end - at + 8) / 8 * 8
        };
    }
    let body = index.len().checked_sub(hash)?;
    while at + 8 <= body {
        let size = number(at + 4)? as usize;
        let data = index.get(at + 8..at + 8 + size)?;
        if &index[at..at + 4] == b"link" {
            let id = data.get(..hash)?;
            if id.iter().all(|&byte| byte == 0) {
                return Some(None);
            }
            let id: String = id.iter().map(|byte| format!("{byte:02x}")).collect();
            return Some(Some(format!("sharedindex.{id}")));
        }
        at += 8 + size;
    }
    Some(None)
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

    /// A room on `repo` whose index holds its work tree.
    fn work_of(repo: &Path) -> Room {
        Room::work(&Project::find(repo).unwrap()).unwrap()
    }

    #[test]
    fn temp_index_sees_untracked_files_without_touching_real_status() {
        let repo = init_repo("temp-index");
        fs::write(repo.join("fresh.txt"), "brand new\n").unwrap();
        let before = text(&repo, &["status", "--porcelain"]).unwrap();
        let room = work_of(&repo);
        let diff = room.text(&["diff", "--cached", "--name-status", "HEAD"]).unwrap();
        assert!(diff.contains("A\tfresh.txt"), "{diff}");
        drop(room);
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

    /// The room and its index are made in a folder of its own that only the user may enter,
    /// under a name no one can guess, outside the shared temporary folder an agent in a sandbox
    /// writes to, and go with it: a link planted at the name the index once had there leads
    /// nowhere.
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
        let room = work_of(&repo);
        let own = room.folder.clone();
        let mode = fs::metadata(&own).unwrap().permissions().mode() & 0o7777;
        assert!(own.join("index").is_file());
        drop(room);
        for name in &planted {
            let _ = fs::remove_file(name);
        }
        assert_eq!(fs::read_to_string(&victim).unwrap(), "the user's file\n");
        assert_eq!(mode, 0o700, "{}", own.display());
        assert!(!own.starts_with(std::env::temp_dir()), "{}", own.display());
        assert!(!own.exists(), "the room was left behind");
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
            let project = Project::find(&repo).unwrap();
            let room = Room::work(&project).unwrap_or_else(|error| panic!("{planted}: {error:#}"));
            let diff = room.run(&["diff", "--cached", "--name-status", "HEAD"]).unwrap();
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
        let room = Room::open(&Project::find(&repo).unwrap()).unwrap();
        let out = room.run_capped(&["-c", &flood, "flood"], 1 << 20).unwrap();
        assert_eq!(out.len(), 1 << 20);
        assert!(!done.exists(), "git ran to its end");
        let _ = fs::remove_dir_all(&repo);
    }

    /// A submodule is left out of what is read by its exact name: one called `lib[1]` does not
    /// hide the folder `lib1` beside it, as a pattern would.
    #[test]
    fn a_submodule_with_a_pattern_for_a_name_hides_only_itself() {
        let repo = init_repo("odd-submodule");
        let head = text(&repo, &["rev-parse", "HEAD"]).unwrap();
        let link = format!("160000,{head},lib[1]");
        run(&repo, &["update-index", "--add", "--cacheinfo", &link]).unwrap();
        fs::create_dir_all(repo.join("lib[1]")).unwrap();
        fs::create_dir_all(repo.join("lib1")).unwrap();
        fs::write(repo.join("lib1/new.txt"), "new\n").unwrap();
        let room = work_of(&repo);
        let diff = room.text(&["diff", "--cached", "--name-status", "HEAD"]).unwrap();
        assert_eq!(diff, "A\tlib1/new.txt\nA\tlib[1]");
        let _ = fs::remove_dir_all(&repo);
    }

    /// A project whose `.git`, folders or git folders another user owns is not taken for one
    /// of the user's: git refuses it too, as its settings would run as the user.
    #[test]
    fn a_project_another_user_owns_is_none_of_the_users() {
        let repo = init_repo("owner");
        // SAFETY: geteuid always succeeds.
        let user = unsafe { libc::geteuid() };
        assert!(Project::find_as(&repo, user, &[]).is_some());
        assert_eq!(Project::find_as(&repo, user + 1, &[]), None);
        assert_eq!(Project::find_as(&repo.join(".git/info"), user + 1, &[]), None);
        let _ = fs::remove_dir_all(&repo);
    }

    /// A project another user owns is read when the user's own git settings list it in
    /// `safe.directory` as git reads that: `*`, its folder, or a folder above it ending in `/*`;
    /// an empty value forgets those before it.
    #[test]
    fn a_project_another_user_owns_is_read_where_safe_directory_lists_it() {
        let repo = init_repo("listed");
        // SAFETY: geteuid always succeeds.
        let other = unsafe { libc::geteuid() } + 1;
        let top = fs::canonicalize(&repo).unwrap();
        let above = format!("{}/*", top.parent().unwrap().display());
        let listed =
            |values: &[&str]| -> Vec<Vec<u8>> { values.iter().map(|value| value.as_bytes().to_vec()).collect() };
        let mut read = Vec::new();
        for values in [
            vec!["*"],
            vec![top.to_str().unwrap()],
            vec![above.as_str()],
            vec!["/elsewhere"],
            vec!["*", ""],
        ] {
            read.push(Project::find_as(&repo, other, &listed(&values)).is_some());
        }
        assert_eq!(read, [true, true, true, false, false]);
        let _ = fs::remove_dir_all(&repo);
    }

    /// Git stopped at its limit while it holds the project's index lock (a filter of the user's
    /// runs as files are added) is asked to end first, so it removes its lock: later git writes
    /// there still work.
    #[test]
    fn git_stopped_at_its_limit_leaves_no_lock_behind() {
        let repo = init_repo("lock");
        run(&repo, &["config", "filter.slow.clean", "sleep 3; cat"]).unwrap();
        fs::write(repo.join(".gitattributes"), "*.slow filter=slow\n").unwrap();
        fs::write(repo.join("a.slow"), "slow\n").unwrap();
        let add = command(&repo, &["add", "a.slow"]);
        let error = output(add, None, Duration::from_millis(500)).unwrap_err();
        assert!(format!("{error:#}").contains("took longer"), "{error:#}");
        assert!(!repo.join(".git/index.lock").exists(), "the index lock was left");
        let _ = fs::remove_dir_all(&repo);
    }

    /// A project that holds git (a pipe planted as an included settings file) costs one time
    /// limit, not one for each git run a look makes there.
    #[test]
    fn a_project_that_holds_git_is_given_up_at_the_first_time_out() {
        use std::{os::unix::ffi::OsStrExt, time::Instant};

        let repo = init_repo("held-look");
        let pipe = repo.join(".git/pipe");
        let name = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
        // SAFETY: the name is a live C string for the whole call.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let mut config = fs::OpenOptions::new()
            .append(true)
            .open(repo.join(".git/config"))
            .unwrap();
        writeln!(config, "[include]\n\tpath = {}", pipe.display()).unwrap();
        let project = Project::find(&repo).unwrap();
        let begun = Instant::now();
        let room = Room::work(&project);
        let (head, branch) = (project.head(), project.branch());
        let again = Room::indexed(&project);
        let took = begun.elapsed();
        let _ = fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&pipe);
        assert!(
            room.is_err() && again.is_err(),
            "a room was made on a project that holds git"
        );
        assert_eq!((head, branch), (None, None));
        assert!(took < LOOK_LIMIT * 2, "{took:?}");
        let _ = fs::remove_dir_all(&repo);
    }

    /// Git held for ever by a pipe planted where it reads a file of the project (an included
    /// settings file) is stopped at its limit, and says so.
    #[test]
    fn git_held_by_a_planted_pipe_is_stopped_at_its_limit() {
        use std::os::unix::ffi::OsStrExt;

        let repo = init_repo("held");
        let pipe = repo.join(".git/pipe");
        let name = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
        // SAFETY: the name is a live C string for the whole call.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        let mut config = fs::OpenOptions::new()
            .append(true)
            .open(repo.join(".git/config"))
            .unwrap();
        writeln!(config, "[include]\n\tpath = {}", pipe.display()).unwrap();
        let (said, heard) = mpsc::channel();
        let held = repo.clone();
        thread::spawn(move || {
            let run = output(command(&held, &["rev-parse", "HEAD"]), None, Duration::from_millis(300));
            let _ = said.send(run);
        });
        let heard = heard.recv_timeout(Duration::from_secs(20));
        // Whatever happened, the pipe is opened once from this side, so a git still held ends.
        let _ = fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&pipe);
        let error = heard.expect("git was not stopped").unwrap_err();
        assert!(format!("{error:#}").contains("took longer"), "{error:#}");
        let _ = fs::remove_dir_all(&repo);
    }

    /// A project whose index is split in two (`git update-index --split-index`) is read with
    /// the shared index it names.
    #[test]
    fn an_index_split_in_two_is_read_whole() {
        let repo = init_repo("split");
        run(&repo, &["config", "core.splitIndex", "true"]).unwrap();
        run(&repo, &["update-index", "--split-index"]).unwrap();
        fs::write(repo.join("staged.txt"), "staged\n").unwrap();
        run(&repo, &["add", "staged.txt"]).unwrap();
        let project = Project::find(&repo).unwrap();
        let room = Room::indexed(&project).unwrap();
        let staged = room.text(&["diff", "--cached", "--name-status", "HEAD"]).unwrap();
        assert_eq!(staged, "A\tstaged.txt");
        let _ = fs::remove_dir_all(&repo);
    }
}
