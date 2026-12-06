//! An agent's own copy of a git project: a git worktree on a branch of its own under
//! `~/.local/share/heron/copies/`, with a small record under `~/.local/state/heron/copies/`.
//!
//! Your own project folder stays untouched while the agent works. When it is done, you choose
//! whether to bring its commits in (keeping each commit it made), keep its branch, or throw it
//! away. Build folders (like `target/` or `node_modules/`) are copied instantly via reflink on
//! disks that support it, so the agent's first build takes seconds instead of minutes.

use std::{
    fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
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
        let yours = git::text(&self.repo, &["symbolic-ref", "--short", "-q", "HEAD"])
            .ok()
            .or_else(|| self.base_branch.clone())?;
        let met = git::text(&self.path, &["merge-base", "HEAD", &format!("refs/heads/{yours}")]).ok()?;
        let later =
            met != self.base && git::run(&self.path, &["merge-base", "--is-ancestor", &self.base, &met]).is_ok();
        later.then_some(met)
    }
}

/// A copy no agent works in, and how many files it changed.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Orphan {
    pub copy: Copy,
    pub files: usize,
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

/// What the user chooses when finishing an agent's copy.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Finish {
    BringIn,
    KeepBranch,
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
    let rev = git::text(folder, &["rev-parse", "--show-toplevel", "--show-prefix"]).ok()?;
    let mut lines = rev.lines();
    let repo = PathBuf::from(lines.next()?);
    let sub = PathBuf::from(lines.next().unwrap_or("").trim_end_matches('/'));
    let head = git::text(&repo, &["rev-parse", "--verify", "-q", "HEAD"]).ok();
    let branch = git::text(&repo, &["symbolic-ref", "--short", "-q", "HEAD"]).ok();
    let dirty_files = git::run(&repo, &["status", "--porcelain=v1", "-z", "--untracked-files=normal"])
        .map(|out| out.split(|&b| b == 0).filter(|entry| !entry.is_empty()).count())
        .unwrap_or(0);
    let will_copy = list_copy_candidates(&repo);
    Some(GitFacts {
        repo,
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
    let info = facts(folder).context("that folder is not a git project")?;
    let base = info
        .head
        .context("this git project has no commits yet, so it cannot be copied")?;
    // The agent works in the picked subfolder of its copy, which holds only what git holds.
    if let Some(sub) = info.sub.to_str().filter(|sub| !sub.is_empty()) {
        ensure!(
            git::run(&info.repo, &["cat-file", "-e", &format!("{base}:{sub}")]).is_ok(),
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

    copy.copied = copy_ignored_and_builds(&copy.repo, &copy.path);
    save_in(rec_dir, &copy)?;
    Ok(copy)
}

/// Lists gitignored files matching `.worktreeinclude` (or `.env*`) plus top-level build dirs.
fn list_copy_candidates(repo: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let include_file = repo.join(".worktreeinclude");
    // The default pattern goes to git as it is: no file is written for it.
    let patterns = if include_file.is_file() {
        include_file.to_str().map(|file| format!("--exclude-from={file}"))
    } else {
        Some(format!("--exclude={DEFAULT_INCLUDE}"))
    };
    if let Some(patterns) = patterns
        && let Ok(others) = git::run(
            repo,
            &["ls-files", "-z", "--others", "--ignored", &patterns, "--directory"],
        )
        && !others.is_empty()
        // `check-ignore` refuses literal pathspecs; the names it is given are exact anyway.
        && let Ok(ignored) = git::run_env(
            repo,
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

/// Copies gitignored files (`--reflink=auto`) and build directories (`--reflink=always` only,
/// deleting any partial folder on failure so a slow disk never wastes gigabytes).
fn copy_ignored_and_builds(repo: &Path, dest: &Path) -> Vec<String> {
    let mut copied = Vec::new();
    for rel in list_copy_candidates(repo) {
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
/// the running agent once the git steps in the copy have succeeded.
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
        Finish::BringIn => bring_in(copy, task, rec_dir, end_agent),
        Finish::KeepBranch => keep_branch(copy, task, rec_dir, end_agent),
        Finish::ThrowAway => throw_away(copy, rec_dir, end_agent),
    };
    let _ = fs::remove_file(&lock_path);
    result
}

/// Ensures the copy's worktree is still on its own `copy.branch` (not detached or switched).
fn ensure_on_copy_branch(copy: &Copy) -> Result<()> {
    match git::text(&copy.path, &["symbolic-ref", "--short", "-q", "HEAD"]) {
        Ok(branch) if branch == copy.branch => Ok(()),
        Ok(other) => bail!(
            "The copy is on branch {other} instead of {}; switch it back to {} before finishing.",
            copy.branch,
            copy.branch
        ),
        Err(_) => bail!(
            "The copy has a detached HEAD instead of being on branch {}; switch it back to {} before finishing.",
            copy.branch,
            copy.branch
        ),
    }
}

/// Commits any uncommitted work in `copy.path` using the task's first line.
fn commit_leftovers(copy: &Copy, task: &str) -> Result<()> {
    let status = git::text(&copy.path, &["status", "--porcelain"])?;
    if status.is_empty() {
        return Ok(());
    }
    git::run(&copy.path, &["add", "-A"]).context("could not stage the agent's uncommitted files")?;
    let first = task
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("Work from Heron agent");
    let subject: String = first.chars().take(72).collect();
    git::run(
        &copy.path,
        &["commit", "-q", "-m", &subject, "-m", "Made by an agent Heron started."],
    )
    .context("could not commit the agent's uncommitted work")?;
    Ok(())
}

fn bring_in(copy: &Copy, task: &str, rec_dir: &Path, end_agent: impl FnOnce() -> Result<()>) -> Result<Outcome> {
    ensure_on_copy_branch(copy)?;
    commit_leftovers(copy, task)?;
    let target = git::text(&copy.repo, &["symbolic-ref", "--short", "-q", "HEAD"])
        .context("Your folder is not on a branch; switch to one first.")?;
    // If target moved since the copy started, merge target into the copy first so conflicts stay
    // in the copy where the agent can resolve them.
    let is_ancestor = git::run(&copy.path, &["merge-base", "--is-ancestor", &target, "HEAD"]).is_ok();
    if !is_ancestor && let Err(error) = git::run(&copy.path, &["merge", "--no-edit", &target]) {
        let conflicted: Vec<String> = git::text(&copy.path, &["diff", "--name-only", "--diff-filter=U"])
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect();
        let _ = git::run(&copy.path, &["merge", "--abort"]);
        // A merge that failed with no file in conflict is not one the agent can fix.
        if conflicted.is_empty() {
            bail!("Could not merge {target} into its copy: {error:#}");
        }
        return Ok(Outcome::Conflict {
            target,
            files: conflicted,
        });
    }
    let commits: u32 = git::text(
        &copy.repo,
        &["rev-list", "--count", &format!("{target}..{}", copy.branch)],
    )
    .ok()
    .and_then(|n| n.parse().ok())
    .unwrap_or(0);
    let files: usize = git::text(
        &copy.repo,
        &["diff", "--name-only", &format!("{target}..{}", copy.branch)],
    )
    .map(|s| s.lines().filter(|l| !l.is_empty()).count())
    .unwrap_or(0);
    if commits > 0 {
        git::run(&copy.repo, &["merge", "--ff-only", "-q", &copy.branch]).map_err(|error| {
            anyhow::anyhow!(
                "Could not bring it into {target}: {error:#}. If your own changes are in the way, commit or stash them first."
            )
        })?;
    }
    // The agent is ended before the copy is written down as brought in: if it cannot be ended,
    // the copy stays as it is, and choosing this again ends the agent and clears the copy away.
    end_agent().map_err(|error| match commits {
        0 => error,
        _ => anyhow::anyhow!(
            "Its work is in {target} now, but its copy is still there: {error:#} Choose this again to clear the copy away."
        ),
    })?;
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
        let _ = git::run(&copy.repo, &["branch", "-d", &copy.branch]);
    }
    Ok(Outcome::Done(message))
}

fn keep_branch(copy: &Copy, task: &str, rec_dir: &Path, end_agent: impl FnOnce() -> Result<()>) -> Result<Outcome> {
    ensure_on_copy_branch(copy)?;
    commit_leftovers(copy, task)?;
    end_agent()?;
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
    if copy.path.exists() {
        remove_worktree(&copy.repo, &copy.path)?;
    } else {
        let _ = git::run(&copy.repo, &["worktree", "prune"]);
    }
    let _ = git::run(&copy.repo, &["branch", "-D", &copy.branch]);
    let mut done = copy.clone();
    done.finished = Some(Finished::ThrownAway);
    save_in(rec_dir, &done)?;
    Ok(Outcome::Done(format!(
        "Thrown away: its copy and the branch {} are gone.",
        copy.branch
    )))
}

fn remove_worktree(repo: &Path, path: &Path) -> Result<()> {
    let path_str = path.to_str().context("copy path is not UTF-8")?;
    let _ = git::run(repo, &["worktree", "unlock", path_str]);
    if let Err(error) = git::run(repo, &["worktree", "remove", "--force", path_str]) {
        // If git still refuses (e.g. already removed), prune if the folder is gone.
        if path.exists() {
            return Err(error.context("could not remove the agent's copy folder"));
        }
        let _ = git::run(repo, &["worktree", "prune"]);
    }
    Ok(())
}

/// Finds unfinished copies no agent works in (orphans), newest first, each with how many files
/// it changed, and marks copies whose folder was deleted by hand as `Gone` after pruning them in
/// git. An agent works in a copy while its report is there or its keeper runs.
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
            if let Some(p) = copy.path.to_str() {
                let _ = git::run(&copy.repo, &["worktree", "unlock", p]);
            }
            let _ = git::run(&copy.repo, &["worktree", "prune"]);
            copy.finished = Some(Finished::Gone);
            let _ = save_in(rec_dir, &copy);
            continue;
        }
        if !live(&copy.id) {
            let files = changes::summary(&copy.since(), None, None).map_or(0, |summary| summary.files.len());
            orphans.push(Orphan { copy, files });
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
        let found = list_copy_candidates(&repo);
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

        let outcome = finish_in(&copy, Finish::BringIn, "Add greeting", &rec, || Ok(())).unwrap();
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

        let outcome = finish_in(&copy2, Finish::BringIn, "Edit hello", &rec, || Ok(())).unwrap();
        assert!(
            matches!(&outcome, Outcome::Conflict { files, .. } if files == &["hello.txt"]),
            "{outcome:?}"
        );
        assert!(copy2.path.exists(), "copy was deleted on conflict");
        assert_eq!(fs::read_to_string(repo.join("hello.txt")).unwrap(), "from user\n");

        // 3. Keep its branch removes worktree but preserves the branch.
        let outcome = finish_in(&copy2, Finish::KeepBranch, "Edit hello", &rec, || Ok(())).unwrap();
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
        assert_eq!(orphans, [Orphan { copy, files: 2 }]);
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
        let outcome = finish_in(&copy, Finish::BringIn, "Greet", &rec, || Ok(()));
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
        for how in [Finish::BringIn, Finish::KeepBranch] {
            let err = finish_in(&copy, how, "Guard", &rec, || Ok(())).unwrap_err();
            assert!(format!("{err:#}").contains("detached HEAD"), "{err:#}");
            assert!(copy.path.exists());
            assert!(!git::text(&copy.path, &["status", "--porcelain"]).unwrap().is_empty());
        }

        // 2. Switched branch in copy.path: both BringIn and KeepBranch bail before committing or removing.
        git::run(&copy.path, &["switch", "-q", "-c", "other-branch"]).unwrap();
        for how in [Finish::BringIn, Finish::KeepBranch] {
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
        let outcome = finish_in(&copy, Finish::BringIn, "Warn", &rec, || Ok(()));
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

        let stuck = finish_in(&copy, Finish::BringIn, "Stuck", &rec, || {
            bail!("The agent did not stop.")
        })
        .unwrap_err();
        // The work is in, and the message says so; the copy is not written down as finished.
        assert!(repo.join("greet.txt").is_file());
        let said = format!("{stuck:#}");
        assert!(
            said.contains("Its work is in") && said.contains("The agent did not stop."),
            "{said}"
        );
        let saved = records_in(&rec).into_iter().find(|r| r.id == copy.id).unwrap();
        assert_eq!(saved.finished, None);
        assert!(copy.path.is_dir());

        // So choosing it again ends the agent, and clears the copy and its branch away.
        let outcome = finish_in(&copy, Finish::BringIn, "Stuck", &rec, || Ok(())).unwrap();
        assert!(
            matches!(&outcome, Outcome::Done(msg) if msg.contains("Brought in:")),
            "{outcome:?}"
        );
        assert!(!copy.path.exists());
        let saved = records_in(&rec).into_iter().find(|r| r.id == copy.id).unwrap();
        assert!(matches!(saved.finished, Some(Finished::BroughtIn { .. })));

        let _ = fs::remove_dir_all(&base);
    }
}
