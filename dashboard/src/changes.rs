//! Reading, diffing, undoing and commenting on the files an agent changed.
//!
//! Reads a project through a `git::Room`, whose temporary index holds its work tree, so
//! untracked files show as added, the user's own index and `git status` are never touched, and
//! no program the project's git settings name runs.

use std::{
    collections::HashSet,
    ffi::{CString, OsStr},
    fs, io,
    ops::Range,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::ffi::OsStrExt,
    },
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;

use crate::{git, sources::omp};

/// Default line cap per open file diff before "Show the other N lines".
pub const DEFAULT_CAP: usize = 400;
/// Most bytes of one file's diff read from git: git is stopped past them.
const MAX_DIFF_BYTES: usize = 8 * 1024 * 1024;

/// Since when changes are counted, and in which folder.
#[derive(Clone, PartialEq, Eq, Hash, Debug, Serialize)]
pub enum Since {
    /// A Heron agent: its copy's base commit, or the snapshot ref made when it started.
    Start { folder: PathBuf, commit: String },
    /// Any other agent: the folder's last commit (`HEAD`).
    LastCommit { folder: PathBuf },
    /// One commit an agent made: what that commit changed.
    Commit { folder: PathBuf, sha: String },
}

impl Since {
    pub fn folder(&self) -> &Path {
        match self {
            Self::Start { folder, .. } | Self::LastCommit { folder } | Self::Commit { folder, .. } => folder,
        }
    }
}

/// How one file changed.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    Added,
    Changed,
    Deleted,
    Renamed,
}

/// Summary of one changed file.
#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
pub struct FileSum {
    pub path: String,
    pub old_path: Option<String>,
    pub status: Status,
    /// `None` for binary files.
    pub added: Option<u32>,
    pub removed: Option<u32>,
    /// True when this session's `changes.jsonl` named this file (always true in a copy).
    pub its_own: bool,
}

impl FileSum {
    /// Lock files and generated artifacts folded by default in the files list.
    pub fn is_generated(&self) -> bool {
        let name = self.path.rsplit('/').next().unwrap_or(&self.path);
        matches!(
            name,
            "Cargo.lock" | "package-lock.json" | "pnpm-lock.yaml" | "yarn.lock"
        ) || name.ends_with(".lock")
    }
}

/// One commit recorded by an OMP session in `changes.jsonl`.
#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
pub struct AgentCommit {
    pub sha: String,
    pub files: usize,
}

/// All files changed, plus any files an agent in a copy touched in the main repo and its commits.
#[derive(Clone, PartialEq, Eq, Default, Debug, Serialize)]
pub struct Summary {
    pub files: Vec<FileSum>,
    /// Files outside the agent's copy (in the main repo) touched in `changes.jsonl`.
    pub escaped: Vec<String>,
    /// Commits recorded by this session in `changes.jsonl`.
    pub commits: Vec<AgentCommit>,
    /// Names of files changed when the folder is not a git repo (from `changes.jsonl` only).
    pub plain_names: Vec<String>,
    /// The id git gives the files as they were read, since the start of a copy or snapshot:
    /// a choice made on what was shown is carried out only while they are still so.
    pub tree: Option<String>,
    /// New files of an agent's copy that a file of the same name in the user's own folder, one
    /// git does not keep there (as `.env`), stands in the way of.
    pub in_the_way: Vec<String>,
    /// Changed files of an agent's copy that are git projects of their own in it (submodules):
    /// what was committed inside them is kept in its copy, and goes with it.
    pub submodules: Vec<String>,
}

impl Summary {
    pub fn totals(&self) -> (u32, u32) {
        self.files.iter().fold((0, 0), |(a, r), f| {
            (a + f.added.unwrap_or(0), r + f.removed.unwrap_or(0))
        })
    }
}

/// Parsed unified diff for one file.
#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
pub struct Diff {
    pub path: String,
    pub status: Status,
    pub binary: bool,
    pub hunks: Vec<Hunk>,
    /// Number of lines omitted past the cap, if any.
    pub cut: Option<u32>,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
pub struct Hunk {
    pub old_start: u32,
    pub new_start: u32,
    pub old_count: u32,
    pub new_count: u32,
    pub lines: Vec<Line>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LineKind {
    Same,
    Added,
    Removed,
    NoNewline,
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
pub struct Line {
    pub kind: LineKind,
    pub old: Option<u32>,
    pub new: Option<u32>,
    pub text: String,
    /// Byte ranges within `text` of words that changed compared to the paired line.
    pub marks: Vec<Range<usize>>,
}

/// A review comment attached to one line of a diff.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Comment {
    pub path: String,
    pub line: u32,
    pub removed: bool,
    pub quote: String,
    pub note: String,
}

/// What Undo puts a file back to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Back {
    /// How it was before the agent started: its copy's start, or the snapshot taken then.
    Start,
    /// How it is on the user's branch, as last merged into the agent's copy.
    Merged,
    /// How it was at the folder's last commit: the user's own uncommitted edits go too.
    LastCommit,
}

impl Back {
    /// What `since` puts a file back to, for an agent whose copy started at `copy_base` (if
    /// it has one).
    pub fn of(since: &Since, copy_base: Option<&str>) -> Self {
        match since {
            Since::Start { commit, .. } if copy_base.is_some_and(|base| base != commit) => Self::Merged,
            Since::Start { .. } => Self::Start,
            Since::LastCommit { .. } | Since::Commit { .. } => Self::LastCommit,
        }
    }
}

/// A file put back with Undo, and to what.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PutBack {
    pub path: String,
    pub to: Back,
}

/// The git project of the user's holding `folder`.
fn project(folder: &Path) -> Result<git::Project> {
    git::Project::find(folder).ok_or_else(|| match git::Project::others(folder) {
        true => others(folder),
        false => anyhow::anyhow!("{} is not in a git project", folder.display()),
    })
}

/// Why a folder in a git project another user owns is not read.
fn others(folder: &Path) -> anyhow::Error {
    anyhow::anyhow!(
        "{} is in a git project that belongs to another user: Heron does not read it, as git does not, unless your safe.directory setting lists it",
        folder.display()
    )
}

/// Takes a snapshot commit of `folder` at `refs/heron/<id>` without touching the user's index
/// or `git status`, so changes made by an agent running without a copy can be diffed from start.
pub fn snapshot(folder: &Path, id: &str) -> Result<String> {
    let project = project(folder)?;
    // Its objects go into the project's own store: the snapshot must outlive the room.
    let room = git::Room::work_kept(&project)?;
    let tree = room.text(&["write-tree"])?;
    let head = project.head();
    let mut msg = format!("Heron: before agent {id}\n\n").into_bytes();
    msg.extend(ignored_then(&room)?);
    let mut args = vec!["commit-tree", "--no-gpg-sign"];
    if let Some(parent) = &head {
        args.extend(["-p", parent.as_str()]);
    }
    // The message comes on stdin: it may be longer than one argument may be.
    args.push(&tree);
    let identity = [
        ("GIT_AUTHOR_NAME", "Heron"),
        ("GIT_AUTHOR_EMAIL", "heron@localhost"),
        ("GIT_COMMITTER_NAME", "Heron"),
        ("GIT_COMMITTER_EMAIL", "heron@localhost"),
    ];
    let sha = String::from_utf8_lossy(&room.run_env(&args, &identity, Some(&msg))?)
        .trim()
        .to_owned();
    let refname = format!("refs/heron/{id}");
    project.run(&["update-ref", &refname, &sha])?;
    Ok(sha)
}

/// Most bytes of names of ignored files a start snapshot notes: past them it notes only that
/// there were too many, and Undo then deletes no file new since.
const MAX_IGNORED: usize = 256 * 1024;

/// The line of a start snapshot's message that its notes on ignored files follow: `listed`,
/// then one name a line in hex, or `too many`.
const IGNORED: &str = "Heron-ignored:";

/// The lines of a start snapshot's message that name the files and folders git ignored then,
/// read in `room`: its tree lacks them, so they would look new to Undo.
fn ignored_then(room: &git::Room) -> Result<Vec<u8>> {
    let listed = room.run_capped(
        &[
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
        ],
        MAX_IGNORED,
    )?;
    if listed.len() >= MAX_IGNORED {
        return Ok(format!("{IGNORED} too many\n").into_bytes());
    }
    let mut names: Vec<&[u8]> = listed
        .split(|&byte| byte == 0)
        .filter(|name| !name.is_empty())
        .collect();
    names.sort_unstable();
    let mut lines = format!("{IGNORED} listed\n").into_bytes();
    for (at, name) in names.iter().enumerate() {
        // `--directory` also names a folder that is not ignored but holds only ignored files,
        // and then lists those files too: only a folder ignored whole stands for all in it.
        if name.ends_with(b"/") && names.get(at + 1).is_some_and(|next| next.starts_with(name)) {
            continue;
        }
        for &byte in *name {
            lines.extend_from_slice(&[HEX[usize::from(byte >> 4)], HEX[usize::from(byte & 15)]]);
        }
        lines.push(b'\n');
    }
    Ok(lines)
}

const HEX: &[u8; 16] = b"0123456789abcdef";

/// What a start commit says about files that were there then but are not in it.
enum Before {
    /// It is where an agent's copy started: the copy was made then, with no file of the user's.
    Copy,
    /// A snapshot that names the files git ignored then.
    Ignored(Vec<Vec<u8>>),
    /// A snapshot that does not: made by an older Heron, or with too many to name.
    Unknown,
}

/// What `commit`, the start of an agent that runs in `project`, says about the files git
/// ignored when it started.
fn ignored_before(project: &git::Project, commit: &str) -> Result<Before> {
    let raw = project.run(&["cat-file", "commit", commit])?;
    let Some(end) = raw.windows(2).position(|pair| pair == b"\n\n") else {
        return Ok(Before::Unknown);
    };
    let (head, message) = (&raw[..end], &raw[end + 2..]);
    let by_heron = head
        .split(|&byte| byte == b'\n')
        .any(|line| line.starts_with(b"committer Heron <heron@localhost> "));
    if !by_heron || !message.starts_with(b"Heron: before agent ") {
        return Ok(Before::Copy);
    }
    let mut lines = message.split(|&byte| byte == b'\n');
    if !lines.any(|line| line == format!("{IGNORED} listed").as_bytes()) {
        return Ok(Before::Unknown);
    }
    let mut names = Vec::new();
    for line in lines.filter(|line| !line.is_empty()) {
        let digit = |byte: &u8| HEX.iter().position(|hex| hex == byte);
        let name: Option<Vec<u8>> = line
            .chunks(2)
            .map(|pair| match pair {
                [high, low] => Some(((digit(high)? << 4) | digit(low)?) as u8),
                _ => None,
            })
            .collect();
        let Some(name) = name else {
            return Ok(Before::Unknown);
        };
        names.push(name);
    }
    Ok(Before::Ignored(names))
}

/// Removes the start snapshot ref for agent `id`, if present.
pub fn drop_snapshot(folder: &Path, id: &str) {
    if let Some(project) = git::Project::find(folder) {
        drop_in(&project, id);
    }
}

fn drop_in(project: &git::Project, id: &str) {
    let refname = format!("refs/heron/{id}");
    let _ = project.run(&["update-ref", "-d", &refname]);
}

/// A start snapshot is never dropped as stale this many seconds after it was taken: it is made
/// before its agent's report is written.
const SNAPSHOT_GRACE: u64 = 5 * 60;

/// Drops the start snapshots in `folder`'s project whose agent is gone (`live` says no) and that
/// were taken more than a few minutes before `now` (seconds since 1970): each holds on to the
/// project as it was, untracked files too.
pub fn drop_stale_snapshots(folder: &Path, now: u64, live: impl Fn(&str) -> bool) {
    let Some(project) = git::Project::find(folder) else {
        return;
    };
    let Ok(listed) = project.text(&[
        "for-each-ref",
        "--format=%(refname:lstrip=2) %(creatordate:unix)",
        "refs/heron",
    ]) else {
        return;
    };
    for line in listed.lines() {
        let Some((id, at)) = line.split_once(' ') else { continue };
        let taken = at.parse::<u64>().unwrap_or(u64::MAX);
        if now.saturating_sub(taken) > SNAPSHOT_GRACE && !live(id) {
            drop_in(&project, id);
        }
    }
}

/// Checks whether a start snapshot ref exists for agent `id` in `folder`.
pub fn has_snapshot(folder: &Path, id: &str) -> Option<String> {
    let refname = format!("refs/heron/{id}");
    git::Project::find(folder)?
        .text(&["rev-parse", "--verify", "-q", &refname])
        .ok()
}

/// What changed in the work tree `room` holds since `base`: `git diff --numstat` and
/// `--name-status`, each `-z`.
fn work_changes(room: &git::Room, base: &str) -> Result<(Vec<u8>, Vec<u8>)> {
    let diff = |format| {
        room.run(&[
            "diff",
            "--cached",
            "-z",
            format,
            "--no-ext-diff",
            "--no-textconv",
            "-M",
            base,
        ])
    };
    Ok((diff("--numstat")?, diff("--name-status")?))
}

/// Reads the summary of changed files for `since` (plus `changes.jsonl` facts if known).
/// `main_repo` is the user's own folder when `since` is in an agent's copy of it.
pub fn summary(since: &Since, session_file: Option<&str>, main_repo: Option<&Path>) -> Result<Summary> {
    let folder = since.folder();
    let project = git::Project::find(folder);
    let session_facts = session_file
        .map(|file| read_session_changes(file, project.as_ref().map(|found| found.top.as_path()), main_repo))
        .unwrap_or_default();

    let Some(project) = project else {
        if git::Project::others(folder) {
            return Err(others(folder));
        }
        return Ok(Summary {
            plain_names: session_facts.own_paths.into_iter().collect(),
            ..Summary::default()
        });
    };

    let mut tree = None;
    let (numstat_bytes, status_bytes) = match since {
        Since::Start { commit, .. } => {
            let room = git::Room::work(&project)?;
            tree = Some(room.text(&["write-tree"])?);
            work_changes(&room, commit)?
        }
        Since::LastCommit { .. } => work_changes(&git::Room::work(&project)?, "HEAD")?,
        Since::Commit { sha, .. } => {
            let room = git::Room::open(&project)?;
            let show = |format| {
                room.run(&[
                    "show",
                    "--format=",
                    "-m",
                    "--first-parent",
                    "-z",
                    format,
                    "--no-ext-diff",
                    "--no-textconv",
                    "-M",
                    "--end-of-options",
                    sha,
                ])
            };
            (show("--numstat")?, show("--name-status")?)
        }
    };

    let all_own = matches!(since, Since::Start { .. } | Since::Commit { .. });
    let mut files = parse_numstat_and_status(&numstat_bytes, &status_bytes, &session_facts.own_paths, all_own);
    files.sort_by(|a, b| (!a.its_own, a.is_generated(), &a.path).cmp(&(!b.its_own, b.is_generated(), &b.path)));
    // Bringing the copy in stops at a file of the user's of the same name that git does not
    // keep; what was committed inside a project of its own in the copy stays with the copy.
    let (mut in_the_way, mut submodules) = (Vec::new(), Vec::new());
    if let Some(repo) = main_repo {
        for file in &files {
            if file.status == Status::Added && fs::symlink_metadata(repo.join(&file.path)).is_ok() {
                in_the_way.push(file.path.clone());
            }
            let own = project.top.join(&file.path).join(".git");
            if file.status != Status::Deleted && fs::symlink_metadata(own).is_ok() {
                submodules.push(file.path.clone());
            }
        }
    }
    Ok(Summary {
        files,
        escaped: session_facts.escaped,
        commits: session_facts.commits,
        plain_names: Vec::new(),
        tree,
        in_the_way,
        submodules,
    })
}

/// Reads and parses the unified diff for one file, capped at `max_lines` lines.
pub fn diff(since: &Since, path: &str, old_path: Option<&str>, max_lines: usize) -> Result<Diff> {
    let project = project(since.folder())?;
    let mut paths = vec!["--", path];
    if let Some(old) = old_path {
        paths.push(old);
    }
    let raw = match since {
        Since::Start { .. } | Since::LastCommit { .. } => {
            let base = match since {
                Since::Start { commit, .. } => commit.as_str(),
                _ => "HEAD",
            };
            let mut args = vec![
                "diff",
                "--cached",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "-M",
                "-U3",
                base,
            ];
            args.extend(paths);
            git::Room::work(&project)?.run_capped(&args, MAX_DIFF_BYTES)?
        }
        Since::Commit { sha, .. } => {
            let mut args = vec![
                "show",
                "--format=",
                "-m",
                "--first-parent",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "-M",
                "-U3",
                "--end-of-options",
                sha.as_str(),
            ];
            args.extend(paths);
            git::Room::open(&project)?.run_capped(&args, MAX_DIFF_BYTES)?
        }
    };
    Ok(parse_unified(&String::from_utf8_lossy(&raw), path, max_lines))
}

/// What `beneath` finds on the way to a name.
enum Way {
    /// The folder that holds it.
    Open(OwnedFd),
    /// A folder on the way is not there.
    Missing,
    /// A folder on the way is a file now.
    Blocked,
}

/// The folder that holds `path` in the project at `top`, and the name in it. Opened without
/// following a link on the way: an agent can swap a folder of its project for a link to one of
/// the user's after the page was read.
fn beneath<'a>(top: &Path, path: &'a str) -> Result<(Way, &'a OsStr)> {
    let rel = Path::new(path);
    // Git lists plain names; one with `..` in it or a `/` first would lead out of the project.
    let plain = rel.components().all(|part| matches!(part, Component::Normal(_)));
    let Some(name) = rel.file_name().filter(|_| plain) else {
        bail!("{path} is not a name inside the project, so Heron will not undo it.");
    };
    let top = OwnedFd::from(fs::File::open(top).with_context(|| format!("could not open {}", top.display()))?);
    let Some(parent) = rel.parent().filter(|parent| !parent.as_os_str().is_empty()) else {
        return Ok((Way::Open(top), name));
    };
    let parent = CString::new(parent.as_os_str().as_bytes())?;
    // SAFETY: an all-zero `open_how` is a valid value of a plain C struct.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC) as u64;
    how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS;
    // SAFETY: the folder, the name and `how` live for the whole call, and `how`'s size is given.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            top.as_raw_fd(),
            parent.as_ptr(),
            &how,
            size_of::<libc::open_how>(),
        )
    };
    if fd < 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENOENT) => Ok((Way::Missing, name)),
            Some(libc::ENOTDIR) => Ok((Way::Blocked, name)),
            Some(libc::ELOOP) => {
                bail!(
                    "A folder on the way to {path} is a link, so Heron will not undo it: it could lead out of the project."
                )
            }
            _ => Err(error).with_context(|| format!("could not open the folder of {path}")),
        };
    }
    // SAFETY: openat2 has just returned this descriptor, and nothing else owns it.
    Ok((Way::Open(unsafe { OwnedFd::from_raw_fd(fd as RawFd) }), name))
}

/// What is at a name in the project now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum There {
    Nothing,
    Folder,
    /// A file or a link.
    File,
    /// A folder on the way to it is a file now.
    UnderFile,
}

/// What is at `path` in the project at `top`, looked at through no link on the way.
fn what_is_at(top: &Path, path: &str) -> Result<There> {
    let (folder, name) = match beneath(top, path)? {
        (Way::Open(folder), name) => (folder, name),
        (Way::Missing, _) => return Ok(There::Nothing),
        (Way::Blocked, _) => return Ok(There::UnderFile),
    };
    let name = CString::new(name.as_bytes())?;
    // SAFETY: an all-zero `stat` is a valid value of a plain C struct.
    let mut about: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: the folder, the name and `about` live for the whole call.
    if unsafe { libc::fstatat(folder.as_raw_fd(), name.as_ptr(), &mut about, libc::AT_SYMLINK_NOFOLLOW) } == -1 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::NotFound {
            return Ok(There::Nothing);
        }
        return Err(error).with_context(|| format!("could not look at {path}"));
    }
    Ok(match about.st_mode & libc::S_IFMT {
        libc::S_IFDIR => There::Folder,
        _ => There::File,
    })
}

/// Deletes `path` in the project at `top` when it is there, through no link on the way: a file
/// or a link, or with `libc::AT_REMOVEDIR` an empty folder.
fn remove_beneath(top: &Path, path: &str, flags: libc::c_int) -> Result<()> {
    let (Way::Open(folder), name) = beneath(top, path)? else {
        return Ok(());
    };
    let name = CString::new(name.as_bytes())?;
    // SAFETY: the folder and the name live for the whole call.
    if unsafe { libc::unlinkat(folder.as_raw_fd(), name.as_ptr(), flags) } == -1 {
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::ENOENT) => {}
            Some(libc::ENOTEMPTY | libc::EEXIST) => bail!(
                "{path} is a folder now, with files in it, so Heron will not put the file back over them: undo or move them first."
            ),
            _ => return Err(error).with_context(|| format!("could not delete {path}")),
        }
    }
    Ok(())
}

/// Refuses unless the file at `path`, which Undo would delete, is known to be new since `since`
/// began: one that was there before cannot be got back.
fn may_delete(project: &git::Project, since: &Since, path: &str) -> Result<()> {
    match what_is_at(&project.top, path)? {
        There::Nothing | There::UnderFile => return Ok(()),
        There::Folder => bail!("{path} is a folder now, so Heron will not delete it."),
        There::File => {}
    }
    let Since::Start { commit, .. } = since else {
        bail!(
            "{path} is not in the last commit, and Heron cannot tell whether you or the agent made it, so it will not delete it: delete it yourself if it is the agent's."
        );
    };
    match ignored_before(project, commit)? {
        Before::Copy => Ok(()),
        Before::Unknown => bail!(
            "Heron did not note which files git ignored when the agent started, so it cannot tell whether {path} was there before, and will not delete it: delete it yourself if it is the agent's."
        ),
        Before::Ignored(names) => {
            ensure!(
                !names.iter().any(|name| name == path.as_bytes()),
                "{path} was there before the agent started, as a file git ignored, so Heron will not delete it: it could not be got back."
            );
            // Only the folder was noted then, not what was in it.
            if let Some(folder) = names
                .iter()
                .find(|name| name.ends_with(b"/") && path.as_bytes().starts_with(name))
            {
                bail!(
                    "{path} is in {}, a folder git ignored when the agent started, so Heron cannot tell whether it was there before, and will not delete it: delete it yourself if it is the agent's.",
                    String::from_utf8_lossy(folder)
                );
            }
            Ok(())
        }
    }
}

/// Refuses to undo `file` in an agent's copy when that would delete something `copied` into it
/// from the user's folder before the agent started: ignored files, and whole build folders.
pub fn came_with_the_copy(copied: &[String], file: &FileSum) -> Result<()> {
    if !matches!(file.status, Status::Added | Status::Renamed) {
        return Ok(());
    }
    let path = Path::new(&file.path);
    if let Some(came) = copied.iter().find(|came| path.starts_with(came)) {
        ensure!(
            path != Path::new(came),
            "{} was copied in from your folder before the agent started, so Heron will not delete it.",
            file.path
        );
        bail!(
            "{} is in {came}, which was copied in from your folder before the agent started, so Heron cannot tell whether it came with it, and will not delete it: delete it yourself if it is the agent's.",
            file.path
        );
    }
    Ok(())
}

/// Refuses when the filter `path` goes through is one Undo would run otherwise than git itself
/// does: the room it puts files back in runs only the filters of the user's own settings, so
/// one this project's settings set up (git-crypt, git-annex, `git lfs install --local`) would
/// leave the stored form in the file. A filter no settings define runs nowhere, as in git.
fn filtered_as_git_does(project: &git::Project, room: &git::Room, path: &str) -> Result<()> {
    // `<path>\0filter\0<value>\0`
    let said = room.run(&["check-attr", "-z", "filter", "--", path])?;
    let value = said.split(|&byte| byte == 0).nth(2).unwrap_or_default();
    if matches!(value, b"" | b"unspecified" | b"unset" | b"set") {
        return Ok(());
    }
    let name = String::from_utf8_lossy(value);
    for program in ["smudge", "process"] {
        let key = format!("filter.{name}.{program}");
        let get = ["config", "--default=", "--get", key.as_str()];
        ensure!(
            project.run(&get)? == room.run(&get)?,
            "{path} goes through the filter {name} that this project's own git settings set up, which Heron does not run, so it will not put it back: put it back with git yourself."
        );
    }
    Ok(())
}

/// Undoes one file back to `since`'s base commit (or deletes it when it was newly created).
pub fn undo(since: &Since, file: &FileSum) -> Result<String> {
    let (folder, base) = match since {
        Since::Start { folder, commit } => (folder.as_path(), commit.as_str()),
        Since::LastCommit { folder } => (folder.as_path(), "HEAD"),
        Since::Commit { .. } => bail!("cannot undo a file inside a past commit"),
    };
    let project = project(folder)?;
    let repo_top = &project.top;
    // Every name Undo writes or deletes is checked before any is touched, so a refused one
    // leaves the others as they were.
    for path in [Some(file.path.as_str()), file.old_path.as_deref()]
        .into_iter()
        .flatten()
    {
        // Git named it with bytes that are not UTF-8, read with stand-ins: it could name
        // another file.
        ensure!(
            !path.contains(char::REPLACEMENT_CHARACTER),
            "{path} has a name Heron cannot read exactly, so it will not undo it: undo it with git yourself."
        );
        beneath(repo_top, path)?;
    }
    // The name Undo deletes, and the one it writes from `base`.
    let (gone, back) = match file.status {
        Status::Added => (Some(file.path.as_str()), None),
        Status::Changed | Status::Deleted => (None, Some(file.path.as_str())),
        Status::Renamed => {
            let old = file.old_path.as_deref().unwrap_or(&file.path);
            ((file.path != old).then_some(file.path.as_str()), Some(old))
        }
    };
    if let Some(gone) = gone {
        may_delete(&project, since, gone)?;
    }
    // Put back with the user's own filters only. Unstaged from the project's own index with
    // `-f`: no file is read then, so none of the project's filters runs.
    let room = git::Room::indexed(&project)?;
    let mut folder_there = false;
    if let Some(back) = back {
        // Git would delete whatever stands where the file goes, a whole folder too.
        match what_is_at(repo_top, back)? {
            There::UnderFile => bail!(
                "A folder on the way to {back} is a file now, so Heron will not put it back: that file would be lost. Undo that file first."
            ),
            There::File if file.status == Status::Renamed => bail!(
                "{back} is there again as another file, so Heron will not put {} back over it: move that file away first.",
                file.path
            ),
            There::Folder => folder_there = true,
            There::Nothing | There::File => {}
        }
        filtered_as_git_does(&project, &room, back)?;
    }
    if let Some(back) = back {
        // Only an empty folder goes: one with files in it is refused there.
        if folder_there {
            remove_beneath(repo_top, back, libc::AT_REMOVEDIR)?;
        }
        room.run(&["restore", &format!("--source={base}"), "--worktree", "--", back])
            .with_context(|| format!("could not put back {back}"))?;
    }
    if let Some(gone) = gone {
        remove_beneath(repo_top, gone, 0)?;
    }
    if matches!(file.status, Status::Added | Status::Renamed) {
        let unstage = ["rm", "-q", "--cached", "-f", "--ignore-unmatch", "--", &file.path];
        let _ = project.run(&unstage);
    }
    Ok(format!("Put back {}.", file.path))
}

/// Formats collected review comments, a general note, and any undone files into one message
/// for the agent.
pub fn comments_text(comments: &[Comment], general: &str, undone: &[PutBack]) -> String {
    let mut out = String::new();
    if !comments.is_empty() {
        out.push_str("I looked at your changes. My comments:\n\n");
        for (idx, comment) in comments.iter().enumerate() {
            let side = if comment.removed { " (line you took away)" } else { "" };
            out.push_str(&format!(
                "{}. {}, line {}{side}:\n",
                idx + 1,
                comment.path,
                comment.line
            ));
            if !comment.quote.trim().is_empty() {
                out.push_str(&format!("   > {}\n", comment.quote.trim()));
            }
            out.push_str(&format!("   {}\n\n", comment.note.trim()));
        }
    }
    let general = general.trim();
    if !general.is_empty() {
        out.push_str(&format!("About all of it: {general}\n\n"));
    }
    for put in undone {
        let when = match put.to {
            Back::Start => "as it was before you started",
            Back::Merged => "as it is on my branch, last merged into yours",
            Back::LastCommit => "as it was at the last commit",
        };
        out.push_str(&format!(
            "I put back {} {when}. Do not change it again unless I ask.\n",
            put.path
        ));
    }
    out.trim_end().to_owned()
}

/// Parses `git diff -z --numstat` + `git diff -z --name-status`.
fn parse_numstat_and_status(numstat: &[u8], status: &[u8], own_paths: &HashSet<String>, all_own: bool) -> Vec<FileSum> {
    let mut statuses = std::collections::HashMap::<String, (Status, Option<String>)>::new();
    let mut parts = status.split(|&b| b == 0).filter(|s| !s.is_empty());
    while let Some(code_bytes) = parts.next() {
        let code = String::from_utf8_lossy(code_bytes);
        let first = code.chars().next().unwrap_or('M');
        match first {
            'R' | 'C' => {
                if let (Some(old), Some(new)) = (parts.next(), parts.next()) {
                    let old = String::from_utf8_lossy(old).into_owned();
                    let new = String::from_utf8_lossy(new).into_owned();
                    statuses.insert(new, (Status::Renamed, Some(old)));
                }
            }
            'A' => {
                if let Some(p) = parts.next() {
                    statuses.insert(String::from_utf8_lossy(p).into_owned(), (Status::Added, None));
                }
            }
            'D' => {
                if let Some(p) = parts.next() {
                    statuses.insert(String::from_utf8_lossy(p).into_owned(), (Status::Deleted, None));
                }
            }
            _ => {
                if let Some(p) = parts.next() {
                    statuses.insert(String::from_utf8_lossy(p).into_owned(), (Status::Changed, None));
                }
            }
        }
    }

    let mut out = Vec::new();
    let mut records = numstat.split(|&b| b == 0);
    while let Some(rec) = records.next() {
        if rec.is_empty() {
            continue;
        }
        let rec_str = String::from_utf8_lossy(rec);
        let mut cols = rec_str.splitn(3, '\t');
        let (Some(add_s), Some(rem_s), Some(path_s)) = (cols.next(), cols.next(), cols.next()) else {
            continue;
        };
        let added = add_s.parse::<u32>().ok();
        let removed = rem_s.parse::<u32>().ok();
        let (path, old_path) = if path_s.is_empty() {
            let (Some(old), Some(new)) = (records.next(), records.next()) else {
                break;
            };
            (
                String::from_utf8_lossy(new).into_owned(),
                Some(String::from_utf8_lossy(old).into_owned()),
            )
        } else {
            (path_s.to_owned(), None)
        };
        let (status, st_old) = statuses.remove(&path).unwrap_or((Status::Changed, None));
        let its_own = all_own || own_paths.contains(&path);
        out.push(FileSum {
            path,
            old_path: old_path.or(st_old),
            status,
            added,
            removed,
            its_own,
        });
    }
    out
}

/// Parses unified diff output into `Diff` with word-level `marks` and a `max_lines` cap.
pub fn parse_unified(text: &str, fallback_path: &str, max_lines: usize) -> Diff {
    let mut status = Status::Changed;
    let mut binary = false;
    let mut hunks = Vec::new();
    let mut current: Option<Hunk> = None;
    let mut old_line = 0u32;
    let mut new_line = 0u32;
    let mut shown = 0usize;
    let mut omitted = 0u32;
    // Past the cap, a hunk's lines are only counted, and a new hunk is not begun.
    let mut past_cap = false;

    for raw in text.lines() {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        if raw.starts_with("new file mode") {
            status = Status::Added;
        } else if raw.starts_with("deleted file mode") {
            status = Status::Deleted;
        } else if raw.starts_with("rename from ") {
            status = Status::Renamed;
        } else if raw.starts_with("Binary files ") || raw == "GIT binary patch" {
            binary = true;
        } else if raw.starts_with("diff ") {
            // Another file's part begins: its headers are not lines of the hunk before.
            if let Some(mut hunk) = current.take() {
                mark_words(&mut hunk.lines);
                hunks.push(hunk);
            }
            past_cap = false;
        } else if let Some(header) = raw.strip_prefix("@@ ") {
            if let Some(mut hunk) = current.take() {
                mark_words(&mut hunk.lines);
                hunks.push(hunk);
            }
            past_cap = shown >= max_lines;
            if past_cap {
                continue;
            }
            if let Some((os, oc, ns, nc)) = parse_hunk_header(header) {
                old_line = os;
                new_line = ns;
                current = Some(Hunk {
                    old_start: os,
                    new_start: ns,
                    old_count: oc,
                    new_count: nc,
                    lines: Vec::new(),
                });
            }
        } else if past_cap {
            if raw.starts_with([' ', '+', '-']) {
                omitted += 1;
            }
        } else if let Some(hunk) = current.as_mut() {
            if shown >= max_lines {
                if raw.starts_with([' ', '+', '-']) {
                    omitted += 1;
                }
                continue;
            }
            if let Some(body) = raw.strip_prefix('+') {
                hunk.lines.push(Line {
                    kind: LineKind::Added,
                    old: None,
                    new: Some(new_line),
                    text: body.replace('\t', "    "),
                    marks: Vec::new(),
                });
                new_line += 1;
                shown += 1;
            } else if let Some(body) = raw.strip_prefix('-') {
                hunk.lines.push(Line {
                    kind: LineKind::Removed,
                    old: Some(old_line),
                    new: None,
                    text: body.replace('\t', "    "),
                    marks: Vec::new(),
                });
                old_line += 1;
                shown += 1;
            } else if let Some(body) = raw.strip_prefix(' ') {
                hunk.lines.push(Line {
                    kind: LineKind::Same,
                    old: Some(old_line),
                    new: Some(new_line),
                    text: body.replace('\t', "    "),
                    marks: Vec::new(),
                });
                old_line += 1;
                new_line += 1;
                shown += 1;
            } else if raw.starts_with("\\ No newline") {
                hunk.lines.push(Line {
                    kind: LineKind::NoNewline,
                    old: None,
                    new: None,
                    text: "No newline at end of file".to_owned(),
                    marks: Vec::new(),
                });
            }
        }
    }
    if let Some(mut hunk) = current.take() {
        mark_words(&mut hunk.lines);
        hunks.push(hunk);
    }
    Diff {
        path: fallback_path.to_owned(),
        status,
        binary,
        hunks,
        cut: (omitted > 0).then_some(omitted),
    }
}

fn parse_hunk_header(after_at: &str) -> Option<(u32, u32, u32, u32)> {
    let range_part = after_at.split(" @@").next()?;
    let mut parts = range_part.split_whitespace();
    let old = parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    let parse_pair = |s: &str| -> Option<(u32, u32)> {
        match s.split_once(',') {
            Some((a, b)) => Some((a.parse().ok()?, b.parse().ok()?)),
            None => Some((s.parse().ok()?, 1)),
        }
    };
    let (os, oc) = parse_pair(old)?;
    let (ns, nc) = parse_pair(new)?;
    Some((os, oc, ns, nc))
}

/// Pairs equal-length runs of removed + added lines and highlights changed words when the two
/// lines share at least half their words (so whole-line rewrites are not noisily marked).
fn mark_words(lines: &mut [Line]) {
    let mut i = 0;
    while i < lines.len() {
        if lines[i].kind != LineKind::Removed {
            i += 1;
            continue;
        }
        let rem_start = i;
        while i < lines.len() && lines[i].kind == LineKind::Removed {
            i += 1;
        }
        let rem_end = i;
        let add_start = i;
        while i < lines.len() && lines[i].kind == LineKind::Added {
            i += 1;
        }
        let add_end = i;
        if rem_end - rem_start == add_end - add_start {
            for k in 0..(rem_end - rem_start) {
                let (old_marks, new_marks) = word_marks(&lines[rem_start + k].text, &lines[add_start + k].text);
                lines[rem_start + k].marks = old_marks;
                lines[add_start + k].marks = new_marks;
            }
        }
    }
}

/// Splits `s` into non-overlapping word/punctuation/space tokens with their byte ranges.
fn tokenize(s: &str) -> Vec<(&str, Range<usize>)> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut kind = 0u8; // 1 = alnum/_, 2 = space, 3 = punct
    for (idx, ch) in s.char_indices() {
        let k = if ch.is_alphanumeric() || ch == '_' {
            1
        } else if ch.is_whitespace() {
            2
        } else {
            3
        };
        if idx > start && (k != kind || k == 3) {
            out.push((&s[start..idx], start..idx));
            start = idx;
        }
        kind = k;
    }
    if start < s.len() {
        out.push((&s[start..], start..s.len()));
    }
    out
}

/// Word-level LCS diff between two lines; returns byte ranges of changed tokens on each line
/// when similarity is >= 0.5, else empty.
fn word_marks(old: &str, new: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    let a = tokenize(old);
    let b = tokenize(new);
    if a.is_empty() || b.is_empty() || a.len() > 200 || b.len() > 200 {
        return (Vec::new(), Vec::new());
    }
    let (n, m) = (a.len(), b.len());
    let mut dp = vec![vec![0u16; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i][j] = if a[i].0 == b[j].0 {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let shared = dp[0][0] as usize;
    // Ratio check: 2 * shared / (n + m) >= 0.5  <=>  4 * shared >= n + m.
    if 4 * shared < n + m {
        return (Vec::new(), Vec::new());
    }
    let (mut i, mut j) = (0, 0);
    let (mut old_m, mut new_m) = (Vec::new(), Vec::new());
    while i < n && j < m {
        if a[i].0 == b[j].0 {
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            push_range(&mut old_m, a[i].1.clone());
            i += 1;
        } else {
            push_range(&mut new_m, b[j].1.clone());
            j += 1;
        }
    }
    while i < n {
        push_range(&mut old_m, a[i].1.clone());
        i += 1;
    }
    while j < m {
        push_range(&mut new_m, b[j].1.clone());
        j += 1;
    }
    (old_m, new_m)
}

fn push_range(list: &mut Vec<Range<usize>>, range: Range<usize>) {
    if let Some(last) = list.last_mut()
        && last.end == range.start
    {
        last.end = range.end;
        return;
    }
    list.push(range);
}

#[derive(Default)]
struct SessionChanges {
    own_paths: HashSet<String>,
    escaped: Vec<String>,
    commits: Vec<AgentCommit>,
}

/// Records one session-changed path into `result.own_paths` (or `result.escaped` if it landed
/// in `main_repo` instead of the worktree copy).
fn record_session_path(
    raw: &str,
    repo_top: Option<&Path>,
    main_repo: Option<&Path>,
    escaped_set: &mut HashSet<String>,
    result: &mut SessionChanges,
) {
    // Strip OMP isolated helper worktree prefix `~/.omp/wt/<id>/m/` if present.
    let stripped = strip_omp_wt(raw);
    if let Some(top) = repo_top {
        if let Ok(rel) = Path::new(stripped).strip_prefix(top) {
            result.own_paths.insert(rel.to_string_lossy().into_owned());
        } else if let Some(main) = main_repo
            && main != top
            && let Ok(rel) = Path::new(stripped).strip_prefix(main)
        {
            let rel = rel.to_string_lossy().into_owned();
            if escaped_set.insert(rel.clone()) {
                result.escaped.push(rel);
            }
        } else if !Path::new(stripped).is_absolute() {
            result.own_paths.insert(stripped.to_owned());
        }
    } else {
        result.own_paths.insert(stripped.to_owned());
    }
}

/// Reads an agent session's change log (`changes.jsonl` for OMP, or edit/write tool calls in
/// `transcript.jsonl` for Antigravity) for the paths it touched, commits it made, and any edits
/// that landed in `main_repo` instead of the agent's copy.
fn read_session_changes(session_file: &str, repo_top: Option<&Path>, main_repo: Option<&Path>) -> SessionChanges {
    let mut result = SessionChanges::default();
    let mut escaped_set = HashSet::new();
    if crate::sources::antigravity::is_transcript(session_file) {
        for raw in crate::sources::antigravity::changed_files(session_file) {
            record_session_path(&raw, repo_top, main_repo, &mut escaped_set, &mut result);
        }
        return result;
    }
    let Ok(text) = fs::read_to_string(omp::deeds_file(session_file)) else {
        return result;
    };
    for line in text.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match value.get("type").and_then(serde_json::Value::as_str) {
            Some("change") => {
                let Some(raw) = value.get("path").and_then(serde_json::Value::as_str) else {
                    continue;
                };
                record_session_path(raw, repo_top, main_repo, &mut escaped_set, &mut result);
            }
            Some("commit") => {
                // The log is the agent's to write: only a commit id is taken, never an option for git.
                if let Some(sha) = value
                    .get("sha")
                    .and_then(serde_json::Value::as_str)
                    .filter(|sha| is_commit_id(sha))
                {
                    let files = value
                        .get("paths")
                        .and_then(serde_json::Value::as_array)
                        .map_or(0, Vec::len);
                    result.commits.push(AgentCommit {
                        sha: sha.to_owned(),
                        files,
                    });
                }
            }
            _ => {}
        }
    }
    result
}

fn strip_omp_wt(path: &str) -> &str {
    if let Some(pos) = path.find("/.omp/wt/") {
        let after = &path[pos + "/.omp/wt/".len()..];
        if let Some((_, rest)) = after.split_once("/m/") {
            return rest;
        }
    }
    path
}

/// A commit id as git writes it: 40 hexadecimal digits, or 64 in a SHA-256 project.
fn is_commit_id(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn init_repo(tag: &str) -> PathBuf {
        let dir = heron_core::test_tmp().join(format!("heron-changes-{tag}-{}", std::process::id()));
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
        git::run_env(&dir, &["init", "-q", "-b", "main"], &env, None).unwrap();
        git::run_env(&dir, &["config", "user.name", "Heron Test"], &env, None).unwrap();
        git::run_env(&dir, &["config", "user.email", "test@localhost"], &env, None).unwrap();
        git::run_env(&dir, &["config", "commit.gpgsign", "false"], &env, None).unwrap();
        fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        git::run_env(&dir, &["add", "a.txt"], &env, None).unwrap();
        git::run_env(&dir, &["commit", "-q", "-m", "init"], &env, None).unwrap();
        dir
    }

    /// A project whose index is split in two (`git update-index --split-index`) is read, and
    /// Undo and a start snapshot work in it.
    #[test]
    fn a_project_with_a_split_index_is_read_and_undone() {
        let repo = init_repo("split");
        git::run(&repo, &["config", "core.splitIndex", "true"]).unwrap();
        git::run(&repo, &["update-index", "--split-index"]).unwrap();
        fs::write(repo.join("a.txt"), "one\ntwo edited\nthree\n").unwrap();
        fs::write(repo.join("new.txt"), "new\n").unwrap();
        let base = snapshot(&repo, "split1").unwrap();
        fs::write(repo.join("b.txt"), "b\n").unwrap();
        let since = Since::LastCommit { folder: repo.clone() };
        let sum = summary(&since, None, None).unwrap();
        let paths: Vec<&str> = sum.files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, ["a.txt", "b.txt", "new.txt"]);
        undo(&since, &sum.files[0]).unwrap();
        assert_eq!(fs::read_to_string(repo.join("a.txt")).unwrap(), "one\ntwo\nthree\n");
        let since = Since::Start {
            folder: repo.clone(),
            commit: base,
        };
        let sum = summary(&since, None, None).unwrap();
        let paths: Vec<&str> = sum.files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, ["a.txt", "b.txt"]);
        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn snapshot_summary_diff_and_undo_work_on_real_git() {
        let repo = init_repo("full");
        let base = snapshot(&repo, "test1234").unwrap();
        assert_eq!(has_snapshot(&repo, "test1234").as_deref(), Some(base.as_str()));
        fs::write(repo.join("a.txt"), "one\ntwo edited\nthree\n").unwrap();
        fs::write(repo.join("new.txt"), "brand new\n").unwrap();

        let since = Since::Start {
            folder: repo.clone(),
            commit: base,
        };
        let sum = summary(&since, None, None).unwrap();
        assert_eq!(sum.files.len(), 2);
        let a = sum.files.iter().find(|f| f.path == "a.txt").unwrap();
        let n = sum.files.iter().find(|f| f.path == "new.txt").unwrap();
        assert_eq!(a.status, Status::Changed);
        assert_eq!(n.status, Status::Added);

        let d = diff(&since, "a.txt", None, DEFAULT_CAP).unwrap();
        assert_eq!(d.hunks.len(), 1);
        let added = d.hunks[0].lines.iter().find(|l| l.kind == LineKind::Added).unwrap();
        assert_eq!(added.text, "two edited");
        assert!(!added.marks.is_empty(), "changed word should be marked");

        undo(&since, a).unwrap();
        assert_eq!(fs::read_to_string(repo.join("a.txt")).unwrap(), "one\ntwo\nthree\n");
        undo(&since, n).unwrap();
        assert!(!repo.join("new.txt").exists());

        drop_snapshot(&repo, "test1234");
        assert!(has_snapshot(&repo, "test1234").is_none());
        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn comments_text_formats_lines_general_and_undone() {
        let text = comments_text(
            &[Comment {
                path: "src/app.rs".to_owned(),
                line: 42,
                removed: false,
                quote: "let x = 1;".to_owned(),
                note: "Make it 2.".to_owned(),
            }],
            "Run cargo test.",
            &[
                PutBack {
                    path: "src/look.rs".to_owned(),
                    to: Back::Start,
                },
                PutBack {
                    path: "src/view.rs".to_owned(),
                    to: Back::LastCommit,
                },
                PutBack {
                    path: "src/git.rs".to_owned(),
                    to: Back::Merged,
                },
            ],
        );
        assert!(text.contains("1. src/app.rs, line 42:"));
        assert!(text.contains("> let x = 1;"));
        assert!(text.contains("Make it 2."));
        assert!(text.contains("About all of it: Run cargo test."));
        assert!(text.contains("I put back src/look.rs as it was before you started."));
        assert!(text.contains("I put back src/view.rs as it was at the last commit."));
        assert!(text.contains("I put back src/git.rs as it is on my branch, last merged into yours."));
        // What Undo puts back follows what the changes are counted since.
        let start = |commit: &str| Since::Start {
            folder: "/p".into(),
            commit: commit.to_owned(),
        };
        assert_eq!(Back::of(&start("a1"), Some("a1")), Back::Start);
        assert_eq!(Back::of(&start("b2"), Some("a1")), Back::Merged);
        assert_eq!(Back::of(&start("b2"), None), Back::Start);
        let last = Since::LastCommit { folder: "/p".into() };
        assert_eq!(Back::of(&last, None), Back::LastCommit);
    }

    /// A path is that one file, also with `[`, `*` or `?` in it: putting back `app/[id]/page.tsx`
    /// leaves `app/i/page.tsx` alone, as its diff does, and a new file's undo unstages no other.
    #[test]
    fn a_path_with_glob_characters_names_only_itself() {
        let repo = init_repo("literal");
        for folder in ["app/[id]", "app/i"] {
            fs::create_dir_all(repo.join(folder)).unwrap();
            fs::write(repo.join(folder).join("page.tsx"), "first\n").unwrap();
        }
        git::run(&repo, &["add", "-A"]).unwrap();
        git::run(&repo, &["commit", "-q", "-m", "pages"]).unwrap();
        let base = snapshot(&repo, "literal1").unwrap();
        fs::write(repo.join("app/[id]/page.tsx"), "agent\n").unwrap();
        fs::write(repo.join("app/i/page.tsx"), "yours\n").unwrap();
        fs::write(repo.join("app/[id]/extra.tsx"), "agent's new file\n").unwrap();
        fs::write(repo.join("app/i/extra.tsx"), "your new file\n").unwrap();
        git::run(&repo, &["add", "app/i/extra.tsx"]).unwrap();

        let since = Since::Start {
            folder: repo.clone(),
            commit: base,
        };
        let sum = summary(&since, None, None).unwrap();
        let file = |path: &str| sum.files.iter().find(|f| f.path == path).unwrap().clone();
        let d = diff(&since, "app/[id]/page.tsx", None, DEFAULT_CAP).unwrap();
        let lines: Vec<&str> = d.hunks.iter().flat_map(|h| &h.lines).map(|l| l.text.as_str()).collect();
        assert_eq!(lines, ["first", "agent"]);

        undo(&since, &file("app/[id]/page.tsx")).unwrap();
        undo(&since, &file("app/[id]/extra.tsx")).unwrap();
        assert_eq!(fs::read_to_string(repo.join("app/[id]/page.tsx")).unwrap(), "first\n");
        assert!(!repo.join("app/[id]/extra.tsx").exists());
        assert_eq!(fs::read_to_string(repo.join("app/i/page.tsx")).unwrap(), "yours\n");
        let staged = git::text(&repo, &["diff", "--cached", "--name-only"]).unwrap();
        assert_eq!(staged, "app/i/extra.tsx");
        let _ = fs::remove_dir_all(&repo);
    }

    /// A start snapshot whose agent is gone is dropped, but not one just taken: its agent's
    /// report is written after it.
    #[test]
    fn stale_start_snapshots_are_dropped_and_fresh_or_live_ones_kept() {
        let repo = init_repo("stale");
        for id in ["gone1", "live1"] {
            snapshot(&repo, id).unwrap();
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        drop_stale_snapshots(&repo, now, |_| false);
        assert!(
            has_snapshot(&repo, "gone1").is_some(),
            "a snapshot just taken was dropped"
        );
        drop_stale_snapshots(&repo, now + 3600, |id| id == "live1");
        assert!(has_snapshot(&repo, "gone1").is_none());
        assert!(has_snapshot(&repo, "live1").is_some());
        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn unified_parser_caps_lines_and_handles_binary() {
        let big = format!(
            "@@ -1,5 +1,5 @@\n{}",
            (0..20).map(|i| format!("+line {i}\n")).collect::<String>()
        );
        let parsed = parse_unified(&big, "big.txt", 5);
        assert_eq!(parsed.hunks[0].lines.len(), 5);
        assert_eq!(parsed.cut, Some(15));
        // A hunk that begins past the cap is counted, not shown as an empty box.
        let two = "@@ -1,3 +1,3 @@\n+a\n+b\n+c\n@@ -10,2 +10,2 @@\n+d\n+e\n";
        let parsed = parse_unified(two, "two.txt", 3);
        assert_eq!(parsed.hunks.len(), 1);
        assert_eq!(parsed.cut, Some(2));

        let bin = parse_unified("Binary files a/x.png and b/x.png differ\n", "x.png", 10);
        assert!(bin.binary);
    }

    #[test]
    fn undo_deletes_dangling_symlinks_for_added_and_renamed() {
        use std::os::unix::fs::symlink;

        let repo = init_repo("dangling-symlink");
        let base = snapshot(&repo, "dangling1").unwrap();
        // 1. Added dangling symlink
        let added_link = repo.join("dangling.lnk");
        symlink("nonexistent-target", &added_link).unwrap();
        let since = Since::Start {
            folder: repo.clone(),
            commit: base,
        };
        let sum = summary(&since, None, None).unwrap();
        let added = sum.files.iter().find(|f| f.path == "dangling.lnk").unwrap();
        assert_eq!(added.status, Status::Added);
        undo(&since, added).unwrap();
        assert!(fs::symlink_metadata(&added_link).is_err());

        // 2. Renamed to a dangling symlink
        fs::remove_file(repo.join("a.txt")).unwrap();
        let renamed_link = repo.join("moved.lnk");
        symlink("nonexistent-target-2", &renamed_link).unwrap();
        let renamed = FileSum {
            path: "moved.lnk".to_owned(),
            old_path: Some("a.txt".to_owned()),
            status: Status::Renamed,
            added: None,
            removed: None,
            its_own: true,
        };
        undo(&since, &renamed).unwrap();
        assert!(fs::symlink_metadata(&renamed_link).is_err());
        assert_eq!(fs::read_to_string(repo.join("a.txt")).unwrap(), "one\ntwo\nthree\n");

        let _ = fs::remove_dir_all(&repo);
    }

    /// The listed names and statuses of `since`'s changes.
    fn listed(since: &Since) -> Vec<(String, Status)> {
        let sum = summary(since, None, None).unwrap();
        sum.files.into_iter().map(|file| (file.path, file.status)).collect()
    }

    /// The one listed change at `path`.
    fn listed_file(since: &Since, path: &str) -> FileSum {
        let sum = summary(since, None, None).unwrap();
        sum.files.into_iter().find(|file| file.path == path).unwrap()
    }

    /// A file git ignored when the agent started was there before it: once the agent stops
    /// ignoring it, it looks new, yet Undo does not delete it. Neither does it delete a new file
    /// when it cannot tell: under a snapshot that did not note what git ignored, or since the
    /// last commit, where your own new files are listed too.
    #[test]
    fn undo_keeps_a_file_that_was_there_ignored_before_the_agent_started() {
        let repo = init_repo("ignored-before");
        fs::write(repo.join(".gitignore"), ".env\nnode_modules/\n").unwrap();
        git::run(&repo, &["add", ".gitignore"]).unwrap();
        git::run(&repo, &["commit", "-q", "-m", "ignore"]).unwrap();
        fs::write(repo.join(".env"), "SECRET=mine\n").unwrap();
        fs::create_dir_all(repo.join("node_modules/pkg")).unwrap();
        fs::write(repo.join("node_modules/pkg/index.js"), "yours\n").unwrap();
        let base = snapshot(&repo, "ignored1").unwrap();
        // The agent stops ignoring them, and makes a file of its own.
        fs::write(repo.join(".gitignore"), "").unwrap();
        fs::write(repo.join("made.txt"), "the agent's\n").unwrap();

        let since = Since::Start {
            folder: repo.clone(),
            commit: base,
        };
        let env = listed_file(&since, ".env");
        assert_eq!((env.status, env.its_own), (Status::Added, true));
        let error = format!("{:#}", undo(&since, &env).unwrap_err());
        assert!(error.contains("was there before the agent started"), "{error}");
        assert_eq!(fs::read_to_string(repo.join(".env")).unwrap(), "SECRET=mine\n");
        let module = listed_file(&since, "node_modules/pkg/index.js");
        let error = format!("{:#}", undo(&since, &module).unwrap_err());
        assert!(
            error.contains("is in node_modules/, a folder git ignored when the agent started"),
            "{error}"
        );
        assert!(repo.join("node_modules/pkg/index.js").exists());
        undo(&since, &listed_file(&since, "made.txt")).unwrap();
        assert!(!repo.join("made.txt").exists());

        // A snapshot an older Heron took, with no note of what git ignored.
        let tree = git::text(&repo, &["rev-parse", &format!("{}^{{tree}}", since_commit(&since))]).unwrap();
        let identity = [
            ("GIT_COMMITTER_NAME", "Heron"),
            ("GIT_COMMITTER_EMAIL", "heron@localhost"),
        ];
        let old = git::run_env(
            &repo,
            &["commit-tree", "-m", "Heron: before agent old1", &tree],
            &identity,
            None,
        )
        .unwrap();
        let old = Since::Start {
            folder: repo.clone(),
            commit: String::from_utf8(old).unwrap().trim().to_owned(),
        };
        fs::write(repo.join("made.txt"), "the agent's\n").unwrap();
        let error = format!("{:#}", undo(&old, &listed_file(&old, "made.txt")).unwrap_err());
        assert!(error.contains("did not note"), "{error}");
        assert!(repo.join("made.txt").exists());

        let last = Since::LastCommit { folder: repo.clone() };
        let error = format!("{:#}", undo(&last, &listed_file(&last, "made.txt")).unwrap_err());
        assert!(error.contains("not in the last commit"), "{error}");
        assert!(repo.join("made.txt").exists());
        let _ = fs::remove_dir_all(&repo);
    }

    fn since_commit(since: &Since) -> &str {
        match since {
            Since::Start { commit, .. } => commit,
            _ => unreachable!(),
        }
    }

    /// Putting back a file where a folder stands now would delete the folder and all in it, and
    /// putting one back under a folder that is a file now would delete that file: Undo refuses
    /// both, and a renamed file put back over another file at its old name. An empty folder
    /// goes, and a link where the file was is replaced, its target left alone.
    #[test]
    fn undo_puts_no_file_back_over_a_folder_or_another_file() {
        use std::os::unix::fs::symlink;

        let repo = init_repo("in-the-way");
        fs::create_dir_all(repo.join("d")).unwrap();
        for (name, text) in [
            ("foo", "foo\n"),
            ("d/x.txt", "x\n"),
            ("c.txt", "c\n"),
            (".gitignore", "*.log\n"),
        ] {
            fs::write(repo.join(name), text).unwrap();
        }
        git::run(&repo, &["add", "-A"]).unwrap();
        git::run(&repo, &["commit", "-q", "-m", "files"]).unwrap();
        fs::write(repo.join("r.txt"), "renamed\n").unwrap();
        let base = snapshot(&repo, "inway1").unwrap();
        let since = Since::Start {
            folder: repo.clone(),
            commit: base,
        };
        // `foo` becomes a folder, with an ignored file in it; `d` becomes a file.
        fs::remove_file(repo.join("foo")).unwrap();
        fs::create_dir(repo.join("foo")).unwrap();
        fs::write(repo.join("foo/a.txt"), "a\n").unwrap();
        fs::write(repo.join("foo/notes.log"), "notes\n").unwrap();
        fs::remove_dir_all(repo.join("d")).unwrap();
        fs::write(repo.join("d"), "now a file\n").unwrap();
        let shown = listed(&since);
        assert!(shown.contains(&("foo".to_owned(), Status::Deleted)), "{shown:?}");
        assert!(shown.contains(&("foo/a.txt".to_owned(), Status::Added)), "{shown:?}");

        let error = format!("{:#}", undo(&since, &listed_file(&since, "foo")).unwrap_err());
        assert!(error.contains("is a folder now"), "{error}");
        assert_eq!(fs::read_to_string(repo.join("foo/notes.log")).unwrap(), "notes\n");
        let error = format!("{:#}", undo(&since, &listed_file(&since, "d/x.txt")).unwrap_err());
        assert!(error.contains("is a file now"), "{error}");
        assert_eq!(fs::read_to_string(repo.join("d")).unwrap(), "now a file\n");

        // `r.txt` was moved to `s.txt`, and another file is at `r.txt` now.
        fs::rename(repo.join("r.txt"), repo.join("s.txt")).unwrap();
        fs::write(repo.join("r.txt"), "another\n").unwrap();
        let renamed = FileSum {
            path: "s.txt".to_owned(),
            old_path: Some("r.txt".to_owned()),
            status: Status::Renamed,
            added: None,
            removed: None,
            its_own: true,
        };
        let error = format!("{:#}", undo(&since, &renamed).unwrap_err());
        assert!(error.contains("is there again as another file"), "{error}");
        assert_eq!(fs::read_to_string(repo.join("r.txt")).unwrap(), "another\n");
        assert!(repo.join("s.txt").exists());

        // Once the folder is empty, it goes and the file comes back.
        undo(&since, &listed_file(&since, "foo/a.txt")).unwrap();
        fs::remove_file(repo.join("foo/notes.log")).unwrap();
        undo(&since, &listed_file(&since, "foo")).unwrap();
        assert_eq!(fs::read_to_string(repo.join("foo")).unwrap(), "foo\n");

        // A link where the file was is replaced; what it pointed to is left alone.
        let outside = PathBuf::from(format!("{}-target", repo.display()));
        fs::write(&outside, "the user's\n").unwrap();
        fs::remove_file(repo.join("c.txt")).unwrap();
        symlink(&outside, repo.join("c.txt")).unwrap();
        undo(&since, &listed_file(&since, "c.txt")).unwrap();
        assert!(!fs::symlink_metadata(repo.join("c.txt")).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(repo.join("c.txt")).unwrap(), "c\n");
        assert_eq!(fs::read_to_string(&outside).unwrap(), "the user's\n");
        let _ = fs::remove_file(&outside);
        let _ = fs::remove_dir_all(&repo);
    }

    /// A filter this project's own settings set up is not run by Undo, which would then leave
    /// the stored form in the file: it refuses instead. A filter no settings define writes the
    /// stored form, as git does.
    #[test]
    fn undo_refuses_a_file_the_projects_own_filter_stores_otherwise() {
        let repo = init_repo("own-filter");
        git::run(&repo, &["config", "filter.rot.clean", "tr a-zA-Z n-za-mN-ZA-M"]).unwrap();
        git::run(&repo, &["config", "filter.rot.smudge", "tr a-zA-Z n-za-mN-ZA-M"]).unwrap();
        fs::write(
            repo.join(".gitattributes"),
            "*.secret filter=rot\n*.raw filter=nowhere\n",
        )
        .unwrap();
        fs::write(repo.join("k.secret"), "hello\n").unwrap();
        fs::write(repo.join("x.raw"), "raw\n").unwrap();
        git::run(&repo, &["add", "-A"]).unwrap();
        git::run(&repo, &["commit", "-q", "-m", "filtered"]).unwrap();
        assert_eq!(git::text(&repo, &["cat-file", "-p", "HEAD:k.secret"]).unwrap(), "uryyb");
        fs::write(repo.join("k.secret"), "agent\n").unwrap();
        fs::write(repo.join("x.raw"), "agent\n").unwrap();

        let since = Since::LastCommit { folder: repo.clone() };
        let error = format!("{:#}", undo(&since, &listed_file(&since, "k.secret")).unwrap_err());
        assert!(error.contains("filter rot"), "{error}");
        assert_eq!(fs::read_to_string(repo.join("k.secret")).unwrap(), "agent\n");
        undo(&since, &listed_file(&since, "x.raw")).unwrap();
        assert_eq!(fs::read_to_string(repo.join("x.raw")).unwrap(), "raw\n");
        let _ = fs::remove_dir_all(&repo);
    }

    /// A name that is not UTF-8 is listed with a stand-in character: Undo refuses it rather than
    /// act on that name, which may be another file's.
    #[test]
    fn undo_refuses_a_name_that_is_not_utf8() {
        let repo = init_repo("not-utf8");
        fs::write(repo.join("b\u{FFFD}.txt"), "yours\n").unwrap();
        git::run(&repo, &["add", "-A"]).unwrap();
        git::run(&repo, &["commit", "-q", "-m", "stand-in"]).unwrap();
        let base = snapshot(&repo, "utf1").unwrap();
        let raw = repo.join(OsStr::from_bytes(b"b\xff.txt"));
        fs::write(&raw, "the agent's\n").unwrap();

        let since = Since::Start {
            folder: repo.clone(),
            commit: base,
        };
        let file = listed_file(&since, "b\u{FFFD}.txt");
        assert_eq!(file.status, Status::Added);
        let error = format!("{:#}", undo(&since, &file).unwrap_err());
        assert!(error.contains("cannot read exactly"), "{error}");
        assert!(raw.exists());
        assert_eq!(fs::read_to_string(repo.join("b\u{FFFD}.txt")).unwrap(), "yours\n");
        let _ = fs::remove_dir_all(&repo);
    }

    /// The names and sizes of every file in `folder`, its folders' too.
    fn sizes(folder: &Path) -> Vec<(PathBuf, u64)> {
        let mut found = Vec::new();
        for entry in fs::read_dir(folder).unwrap().flatten() {
            let about = entry.metadata().unwrap();
            if about.is_dir() {
                found.extend(sizes(&entry.path()));
            } else {
                found.push((entry.path(), about.len()));
            }
        }
        found.sort();
        found
    }

    /// Looking at changes writes nothing into the project's own store, however often an
    /// untracked file changes: what git writes as it reads goes with the room it read in.
    #[test]
    fn looking_at_changes_leaves_the_projects_objects_as_they_were() {
        let repo = init_repo("objects");
        let base = snapshot(&repo, "objects1").unwrap();
        let since = Since::Start {
            folder: repo.clone(),
            commit: base,
        };
        let before = sizes(&repo.join(".git/objects"));
        for look in 0..4u8 {
            let text: String = (0..2000).map(|line| format!("look {look} line {line}\n")).collect();
            fs::write(repo.join("dev.db"), text).unwrap();
            let sum = summary(&since, None, None).unwrap();
            assert!(sum.tree.is_some());
            assert_eq!(sum.files[0].path, "dev.db");
            let shown = diff(&since, "dev.db", None, 3).unwrap();
            assert_eq!(shown.hunks[0].lines[0].text, format!("look {look} line 0"));
        }
        assert_eq!(sizes(&repo.join(".git/objects")), before);
        let _ = fs::remove_dir_all(&repo);
    }

    /// A room reads a project that names objects by SHA-256, keeps them in another project's
    /// store (`git clone --shared`), and sits at a path with a quote, a colon and a line end:
    /// its changes are read, diffed and undone, and its own store is left as it was.
    #[test]
    fn a_room_reads_a_sha256_project_whose_objects_are_elsewhere_at_an_odd_path() {
        let parent = heron_core::test_tmp().join(format!("heron-changes-odd-{}", std::process::id()));
        let _ = fs::remove_dir_all(&parent);
        fs::create_dir_all(&parent).unwrap();
        let env = [
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_SYSTEM", "/dev/null"),
            ("GIT_AUTHOR_NAME", "Heron Test"),
            ("GIT_AUTHOR_EMAIL", "test@localhost"),
            ("GIT_COMMITTER_NAME", "Heron Test"),
            ("GIT_COMMITTER_EMAIL", "test@localhost"),
        ];
        let src = parent.join("src");
        let init = ["init", "-q", "--object-format=sha256", "-b", "main", "src"];
        git::run_env(&parent, &init, &env, None).unwrap();
        fs::write(src.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        git::run_env(&src, &["add", "a.txt"], &env, None).unwrap();
        git::run_env(&src, &["commit", "-q", "-m", "init"], &env, None).unwrap();
        let repo = parent.join("odd \"name\":\nhere");
        let clone = ["clone", "-q", "--shared", "src", repo.to_str().unwrap()];
        git::run_env(&parent, &clone, &env, None).unwrap();

        let base = snapshot(&repo, "odd1").unwrap();
        assert_eq!(base.len(), 64);
        let before = sizes(&repo.join(".git/objects"));
        fs::write(repo.join("a.txt"), "one\ntwo edited\nthree\n").unwrap();
        fs::write(repo.join("new.txt"), "new\n").unwrap();
        let since = Since::Start {
            folder: repo.clone(),
            commit: base,
        };
        assert_eq!(
            listed(&since),
            [
                ("a.txt".to_owned(), Status::Changed),
                ("new.txt".to_owned(), Status::Added)
            ]
        );
        let shown = diff(&since, "a.txt", None, DEFAULT_CAP).unwrap();
        let lines: Vec<&str> = shown.hunks[0].lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(lines, ["one", "two", "two edited", "three"]);
        assert_eq!(sizes(&repo.join(".git/objects")), before);
        undo(&since, &listed_file(&since, "a.txt")).unwrap();
        assert_eq!(fs::read_to_string(repo.join("a.txt")).unwrap(), "one\ntwo\nthree\n");
        let _ = fs::remove_dir_all(&parent);
    }

    #[test]
    fn merge_commit_summary_and_diff_use_first_parent() {
        let repo = init_repo("merge-commit");
        git::run(&repo, &["checkout", "-q", "-b", "feature"]).unwrap();
        fs::write(repo.join("feat.txt"), "feature line\n").unwrap();
        git::run(&repo, &["add", "feat.txt"]).unwrap();
        git::run(&repo, &["commit", "-q", "-m", "feature commit"]).unwrap();

        git::run(&repo, &["checkout", "-q", "main"]).unwrap();
        git::run(&repo, &["merge", "--no-ff", "-q", "-m", "merge feature", "feature"]).unwrap();
        let merge_sha = git::text(&repo, &["rev-parse", "HEAD"]).unwrap();

        let since = Since::Commit {
            folder: repo.clone(),
            sha: merge_sha,
        };
        let sum = summary(&since, None, None).unwrap();
        assert_eq!(sum.files.len(), 1);
        assert_eq!(sum.files[0].path, "feat.txt");
        assert_eq!(sum.files[0].status, Status::Added);

        let d = diff(&since, "feat.txt", None, DEFAULT_CAP).unwrap();
        let added: Vec<&str> = d
            .hunks
            .iter()
            .flat_map(|h| &h.lines)
            .filter(|l| l.kind == LineKind::Added)
            .map(|l| l.text.as_str())
            .collect();
        assert_eq!(added, ["feature line"]);

        let _ = fs::remove_dir_all(&repo);
    }

    /// A commit an agent's change log names is kept only when its id is one: `--output=<file>`
    /// given to git as the revision has it write that file, and an id cut inside a letter ends
    /// the window. Git refuses such a revision too, should one reach it.
    #[test]
    fn a_change_log_commit_whose_id_is_not_one_is_dropped_and_writes_nothing() {
        let repo = init_repo("odd-commit-ids");
        let side = PathBuf::from(format!("{}-side", repo.display()));
        let _ = fs::remove_dir_all(&side);
        fs::create_dir_all(side.join("session")).unwrap();
        let head = git::text(&repo, &["rev-parse", "HEAD"]).unwrap();
        let sha256 = "ab".repeat(32);
        let victim = side.join("victim.txt");
        let ids = [
            format!("--output={}", victim.display()),
            "abc1234".to_owned(),
            "g".repeat(40),
            format!("aaaaaaé{}", "a".repeat(32)),
            head.clone(),
            sha256.clone(),
        ];
        let log: String = ids
            .iter()
            .map(|sha| {
                format!(
                    "{}\n",
                    serde_json::json!({"type": "commit", "sha": sha, "paths": ["a.txt"]})
                )
            })
            .collect();
        fs::write(side.join("session/changes.jsonl"), log).unwrap();
        let session = side.join("session.jsonl");

        let since = Since::LastCommit { folder: repo.clone() };
        let sum = summary(&since, session.to_str(), None).unwrap();
        let kept: Vec<&str> = sum.commits.iter().map(|commit| commit.sha.as_str()).collect();
        assert_eq!(kept, [head.as_str(), sha256.as_str()]);

        let odd = Since::Commit {
            folder: repo.clone(),
            sha: ids[0].clone(),
        };
        assert!(summary(&odd, None, None).is_err());
        assert!(diff(&odd, "a.txt", None, DEFAULT_CAP).is_err());
        assert!(!victim.exists(), "git wrote the file the change log named");
        let _ = fs::remove_dir_all(&repo);
        let _ = fs::remove_dir_all(&side);
    }

    /// Undo writes and deletes only inside the project: not through a folder the agent swapped
    /// for a link after the page was read, and not for a listed name that leads out of it.
    #[test]
    fn undo_through_a_folder_swapped_for_a_link_touches_nothing_outside_and_says_why() {
        use std::os::unix::fs::symlink;

        let repo = init_repo("undo-link");
        let outside = PathBuf::from(format!("{}-outside", repo.display()));
        let _ = fs::remove_dir_all(&outside);
        fs::create_dir_all(&outside).unwrap();
        for (name, text) in [("notes.md", "the user's notes\n"), ("conf.txt", "the user's config\n")] {
            fs::write(outside.join(name), text).unwrap();
        }
        fs::create_dir_all(repo.join("cfg")).unwrap();
        fs::write(repo.join("cfg/conf.txt"), "conf\n").unwrap();
        git::run(&repo, &["add", "-A"]).unwrap();
        git::run(&repo, &["commit", "-q", "-m", "cfg"]).unwrap();
        fs::write(repo.join("cfg/notes.md"), "agent's notes\n").unwrap();
        fs::write(repo.join("cfg/conf.txt"), "agent's conf\n").unwrap();
        fs::write(repo.join("a.txt"), "agent's a\n").unwrap();

        let since = Since::LastCommit { folder: repo.clone() };
        let sum = summary(&since, None, None).unwrap();
        let file = |path: &str| sum.files.iter().find(|f| f.path == path).unwrap().clone();
        let (notes, conf) = (file("cfg/notes.md"), file("cfg/conf.txt"));
        assert_eq!(notes.status, Status::Added);
        // After the page was read, the agent puts a link to the user's folder where `cfg` was.
        fs::rename(repo.join("cfg"), repo.join("cfg.real")).unwrap();
        symlink(&outside, repo.join("cfg")).unwrap();
        let renamed = FileSum {
            path: "cfg/notes.md".to_owned(),
            old_path: Some("a.txt".to_owned()),
            status: Status::Renamed,
            ..notes.clone()
        };
        for listed in [&notes, &conf, &renamed] {
            let error = format!("{:#}", undo(&since, listed).unwrap_err());
            assert!(error.contains("is a link"), "{error}");
        }
        assert_eq!(
            fs::read_to_string(outside.join("notes.md")).unwrap(),
            "the user's notes\n"
        );
        assert_eq!(
            fs::read_to_string(outside.join("conf.txt")).unwrap(),
            "the user's config\n"
        );
        assert_eq!(fs::read_to_string(repo.join("a.txt")).unwrap(), "agent's a\n");

        let away = format!("../{}/notes.md", outside.file_name().unwrap().to_str().unwrap());
        let absolute = outside.join("notes.md").display().to_string();
        for path in [away.as_str(), absolute.as_str(), "./notes.md"] {
            let named = FileSum {
                path: path.to_owned(),
                ..notes.clone()
            };
            let error = format!("{:#}", undo(&since, &named).unwrap_err());
            assert!(error.contains("not a name inside the project"), "{error}");
        }
        assert!(outside.join("notes.md").exists());
        let _ = fs::remove_dir_all(&repo);
        let _ = fs::remove_dir_all(&outside);
    }
}
