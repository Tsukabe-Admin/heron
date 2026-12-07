//! Whether Codex or Claude Code already trusts a folder. In a terminal each asks first, before it
//! loads what a folder configures for it (MCP servers, hooks, the environment of its commands),
//! which then runs as the user. Started by a keeper, neither asks: Codex takes a request for
//! `workspace-write` as the answer and keeps it for good, Claude Code's `-p` loads it all at once.
//! Heron never answers for the user: it reads the answer the user gave in the harness's own
//! dialog, and starts the agent restricted where there is none.

use std::{
    env,
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Component, Path, PathBuf},
};

use anyhow::{Context, Result};
use serde_json::Value;

/// The most of Codex's `config.toml` that is read.
const CODEX_MOST: u64 = 1 << 20;
/// The most of Claude Code's `.claude.json` that is read: it also keeps a record of each project
/// it was used in, so it grows larger than a config written by hand.
const CLAUDE_MOST: u64 = 8 << 20;
/// The most of a settings file or an `.mcp.json` of Claude Code's that is read.
const SETTINGS_MOST: u64 = 1 << 20;
/// The most of a file git keeps about a worktree that is read, as Codex reads it.
const GIT_MOST: u64 = 64 << 10;

/// Whether Codex already trusts a folder.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Trust {
    Trusted,
    /// The user has not said yes in its dialog, which it shows in that folder.
    Untrusted,
    /// Codex shows no dialog there: it asks only in a project, which a git repository is.
    NoProject,
}

/// Where Codex and Claude Code keep the user's answers, as the keeper's environment names it.
pub struct Homes {
    /// Codex's own folder, `$CODEX_HOME` or `~/.codex`, which holds its `config.toml`.
    pub codex: PathBuf,
    /// Claude Code's own folder, `$CLAUDE_CONFIG_DIR` or `~/.claude`.
    pub claude: PathBuf,
    /// The file Claude Code keeps its record of projects in.
    pub claude_file: PathBuf,
    /// `CLAUDE_CODE_IGNORE_PERSISTED_TRUST` is set: Claude Code counts no record and asks.
    pub claude_ignores_records: bool,
}

impl Homes {
    pub fn from_env() -> Result<Self> {
        Self::from_vars(|name| env::var_os(name))
    }

    /// As Codex and Claude Code read the variables `var` gives: one set empty is not set.
    fn from_vars(var: impl Fn(&str) -> Option<OsString>) -> Result<Self> {
        let set = |name| var(name).filter(|value| !value.is_empty()).map(PathBuf::from);
        let home = || set("HOME").context("HOME is not set");
        let codex = match set("CODEX_HOME") {
            Some(dir) => dir,
            None => home()?.join(".codex"),
        };
        let (claude, file_in) = match set("CLAUDE_CONFIG_DIR") {
            Some(dir) => (dir.clone(), dir),
            None => (home()?.join(".claude"), home()?),
        };
        // Signed in through another server, it keeps the record in a file of its own.
        let file = match set("CLAUDE_CODE_CUSTOM_OAUTH_URL") {
            Some(_) => ".claude-custom-oauth.json",
            None => ".claude.json",
        };
        Ok(Self {
            codex,
            claude,
            claude_file: file_in.join(file),
            claude_ignores_records: set("CLAUDE_CODE_IGNORE_PERSISTED_TRUST").is_some(),
        })
    }
}

/// Whether Codex, whose own folder is `home`, trusts `folder`. It looks up the folder as given
/// and as it really is, then the git repository it is in, the main one for a worktree; the
/// first of those it has a record of decides. A file that cannot be read whole trusts nothing.
pub fn codex(home: &Path, folder: &Path) -> Trust {
    // Codex reads the folder it is given without following links, `..` taken off by its name.
    let cwd = lexical(folder);
    let config = read_config(&home.join("config.toml"), CODEX_MOST)
        .ok()
        .and_then(|text| toml::from_str::<toml::Table>(&text.unwrap_or_default()).ok());
    let Some(config) = config else {
        return Trust::Untrusted;
    };
    let mut keys = spellings(&cwd);
    keys.extend(codex_repository(&cwd).iter().flat_map(|root| spellings(root)));
    let trusted = match config.get("projects") {
        Some(toml::Value::Table(projects)) => keys
            .iter()
            .find_map(|key| projects.get(key))
            // A record without a trust level counts too: Codex then grants trust itself.
            .is_some_and(|project| project.get("trust_level").and_then(toml::Value::as_str) == Some("trusted")),
        _ => false,
    };
    match trusted {
        true => Trust::Trusted,
        false if codex_in_project(&config, home, &cwd) => Trust::Untrusted,
        false => Trust::NoProject,
    }
}

/// Whether Codex takes `cwd` for a project's, where it asks about trust: one in a git
/// repository, under a folder with one of the markers it is set to look for, or with a `.codex`
/// folder of its own.
fn codex_in_project(config: &toml::Table, home: &Path, cwd: &Path) -> bool {
    // The markers it is set to look for besides a git repository, which it always looks for.
    let markers: Vec<&str> = match config.get("project_root_markers") {
        None => Vec::new(),
        Some(toml::Value::Array(markers)) => match markers.iter().map(toml::Value::as_str).collect() {
            Some(markers) => markers,
            None => return true,
        },
        Some(_) => return true,
    };
    let marked = cwd.ancestors().any(|dir| {
        repository_at(dir)
            || markers
                .iter()
                .any(|marker| *marker != ".git" && dir.join(marker).exists())
    });
    // Codex's own folder is not a project's.
    let own = cwd.join(".codex");
    marked || (own.exists() && fs::canonicalize(&own).ok() != fs::canonicalize(home).ok())
}

/// The git repository `cwd` is in, as Codex finds it for trust: the nearest one, or for a
/// linked worktree its main checkout.
fn codex_repository(cwd: &Path) -> Option<PathBuf> {
    let base = if cwd.is_dir() { cwd } else { cwd.parent()? };
    let root = base.ancestors().find(|dir| repository_at(dir))?;
    match root.join(".git").is_dir() {
        true => Some(root.to_owned()),
        false => main_checkout(root),
    }
}

/// Whether Codex takes `dir` for the top of a git repository: it has a `.git`, and one that is
/// a folder has a `HEAD` (an empty `.git` folder is passed over).
fn repository_at(dir: &Path) -> bool {
    let git = dir.join(".git");
    git.exists() && (!git.is_dir() || git.join("HEAD").exists())
}

/// How Claude Code may be started in a folder.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ClaudeStart {
    /// It trusts the folder. `held`: the MCP servers of the `.mcp.json` files it reads, which
    /// in a terminal it asks about first, that the user has not approved: they are not started.
    /// `own`: the record is the folder's own, so an approval in its dialog there is kept (it
    /// lasts one session where the record is a folder's above).
    Trusted { held: Vec<String>, own: bool },
    /// The user has not said yes in its dialog.
    Untrusted,
    /// It trusts the folder, but an `.mcp.json` it would read cannot be read whole, so its
    /// servers cannot be named.
    Unreadable(PathBuf),
}

/// How Claude Code, as `homes` name its files, may be started in `folder`.
pub fn claude(homes: &Homes, folder: &Path) -> ClaudeStart {
    let Some((real, own)) = claude_record(homes, folder) else {
        return ClaudeStart::Untrusted;
    };
    // It reads the `.mcp.json` of the folder and of every folder above it, up to `/`.
    let mut held = Vec::new();
    for dir in real.ancestors() {
        let file = dir.join(".mcp.json");
        let servers = match read_config(&file, SETTINGS_MOST) {
            Ok(None) => continue,
            Ok(Some(text)) => serde_json::from_str::<Value>(&text).ok(),
            Err(_) => None,
        };
        match servers
            .as_ref()
            .and_then(Value::as_object)
            .map(|mcp| mcp.get("mcpServers"))
        {
            Some(None) => {}
            Some(Some(Value::Object(servers))) => held.extend(servers.keys().cloned()),
            _ => return ClaudeStart::Unreadable(file),
        }
    }
    let (approved, all, refused) = mcp_answers(homes, &real, own);
    held.retain(|name| !all && !approved.contains(name) && !refused.contains(name));
    held.sort();
    held.dedup();
    ClaudeStart::Trusted { held, own }
}

/// The folder as it really is, and whether the record that Claude Code trusts it by is its own,
/// when there is one. Its dialog writes the record under the git repository, the main one for a
/// worktree, else under the folder. A yes for any folder from this one up to the repository's
/// top, or up to `/` outside one, counts too: there it does not ask.
fn claude_record(homes: &Homes, folder: &Path) -> Option<(PathBuf, bool)> {
    if homes.claude_ignores_records {
        return None;
    }
    // An older Claude Code kept the same in `.config.json`, which it still reads instead.
    let legacy = homes.claude.join(".config.json");
    let file = match fs::symlink_metadata(&legacy) {
        Ok(_) => legacy.as_path(),
        Err(_) => &homes.claude_file,
    };
    let config = serde_json::from_str::<Value>(&read_config(file, CLAUDE_MOST).ok()??).ok()?;
    let real = fs::canonicalize(folder).ok()?;
    let accepted = |dir: &Path| config["projects"][dir.to_string_lossy().as_ref()]["hasTrustDialogAccepted"] == true;
    // It takes the nearest folder with a `.git` of any kind for a repository's top, even an
    // empty one.
    let root = real
        .ancestors()
        .find(|dir| fs::symlink_metadata(dir.join(".git")).is_ok());
    let own = match root {
        Some(root) => main_checkout(root).unwrap_or_else(|| root.to_owned()),
        None => real.clone(),
    };
    if accepted(&own) {
        return Some((real, true));
    }
    for dir in real.ancestors() {
        if accepted(dir) {
            return Some((real, false));
        }
        if Some(dir) == root {
            return None;
        }
    }
    None
}

/// What the user answered about `.mcp.json` servers: the names approved, whether all are, and
/// the names refused. Read from the user's own settings, and where the folder's own record
/// trusts it also from the folder's settings, where Claude Code's dialog writes an approval.
fn mcp_answers(homes: &Homes, real: &Path, own: bool) -> (Vec<String>, bool, Vec<String>) {
    let mut files = vec![homes.claude.join("settings.json")];
    if own {
        files.push(real.join(".claude/settings.json"));
        files.push(real.join(".claude/settings.local.json"));
    }
    let (mut approved, mut all, mut refused) = (Vec::new(), false, Vec::new());
    let names = |list: &Value| -> Vec<String> {
        let names = list.as_array().into_iter().flatten().filter_map(Value::as_str);
        names.map(str::to_owned).collect()
    };
    for file in files {
        let Some(settings) = read_config(&file, SETTINGS_MOST)
            .ok()
            .flatten()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        else {
            continue;
        };
        approved.extend(names(&settings["enabledMcpjsonServers"]));
        refused.extend(names(&settings["disabledMcpjsonServers"]));
        // A later file's word on all of them counts over an earlier one's.
        if let Some(set) = settings["enableAllProjectMcpServers"].as_bool() {
            all = set;
        }
    }
    (approved, all, refused)
}

/// The main checkout of the linked worktree (`git worktree add`) at `root`, whose trust counts
/// for it; `None` when it is not one. Each link between the two must point back, as Codex
/// checks: a `.git` file alone cannot borrow the name of a repository the user trusts.
fn main_checkout(root: &Path) -> Option<PathBuf> {
    let pointer = git_file(&root.join(".git"))?;
    let target = pointer.strip_prefix("gitdir:")?.trim();
    if target.is_empty() {
        return None;
    }
    let git_dir = lexical(&root.join(target));
    if !fs::symlink_metadata(&git_dir).ok()?.is_dir() {
        return None;
    }
    let real = fs::canonicalize(&git_dir).ok()?;
    let worktrees = real.parent()?;
    let common = worktrees.parent()?;
    let back = real.join(git_file(&real.join("gitdir"))?);
    let main = git_dir.parent()?.parent()?.parent()?;
    let linked = worktrees.file_name()? == "worktrees"
        && fs::canonicalize(real.join(git_file(&real.join("commondir"))?)).ok()? == common
        && back.file_name()? == ".git"
        && fs::canonicalize(back.parent()?).ok()? == fs::canonicalize(root).ok()?
        && fs::canonicalize(main.join(".git")).ok()? == common;
    linked.then(|| main.to_owned())
}

/// What one of git's small files says, when it is a plain file and not a link.
fn git_file(file: &Path) -> Option<String> {
    fs::symlink_metadata(file).ok().filter(|about| about.is_file())?;
    let text = read_config(file, GIT_MOST).ok()??;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// A config file, whole: `None` when there is none, an error when it is not a plain file of
/// at most `most` bytes. It is opened without waiting, as a pipe put in its place would never
/// answer.
fn read_config(file: &Path, most: u64) -> io::Result<Option<String>> {
    let opened = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(file);
    let opened = match opened {
        Ok(opened) => opened,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let about = opened.metadata()?;
    if !about.is_file() || about.len() > most {
        return Err(io::Error::other("not a plain file of a size that is read"));
    }
    let mut text = String::new();
    opened.take(most + 1).read_to_string(&mut text)?;
    if text.len() as u64 > most {
        return Err(io::Error::other("it grew while it was read"));
    }
    Ok(Some(text))
}

/// `path` with `.` and `..` taken off by name, as Codex spells the folder it is given.
fn lexical(path: &Path) -> PathBuf {
    let mut whole = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                whole.pop();
            }
            part => whole.push(part),
        }
    }
    whole
}

/// The ways Codex looks a folder up: as it really is, then as it was given.
fn spellings(path: &Path) -> Vec<String> {
    let given = path.to_string_lossy().into_owned();
    match fs::canonicalize(path) {
        Ok(real) if real != path => vec![real.to_string_lossy().into_owned(), given],
        _ => vec![given],
    }
}

#[cfg(test)]
mod tests {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    use super::*;

    /// A fresh folder for one test, as it really is: the keys are spelled from it.
    fn scratch(name: &str) -> PathBuf {
        let root = heron_core::test_tmp().join(format!("heron-trust-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        fs::canonicalize(root).unwrap()
    }

    /// A git repository at `root`, as `git init` lays out what is looked at here.
    fn repository(root: &Path) {
        fs::create_dir_all(root.join(".git")).unwrap();
        fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    }

    /// A worktree of the repository `main` at `at`, as `git worktree add` links the two.
    fn worktree(main: &Path, at: &Path) {
        let git_dir = main.join(".git/worktrees/wt");
        fs::create_dir_all(&git_dir).unwrap();
        fs::create_dir_all(at).unwrap();
        fs::write(git_dir.join("commondir"), "../..\n").unwrap();
        fs::write(git_dir.join("gitdir"), format!("{}\n", at.join(".git").display())).unwrap();
        fs::write(at.join(".git"), format!("gitdir: {}\n", git_dir.display())).unwrap();
    }

    fn codex_config(home: &Path, text: &str) {
        fs::create_dir_all(home).unwrap();
        fs::write(home.join("config.toml"), text).unwrap();
    }

    fn trusted_in_codex(folder: &Path, level: &str) -> String {
        format!("[projects.\"{}\"]\ntrust_level = \"{level}\"\n", folder.display())
    }

    #[test]
    fn codex_trusts_only_a_folder_it_has_a_trusted_record_of() {
        let root = scratch("codex-record");
        let (home, repo) = (root.join("home"), root.join("repo"));
        repository(&repo);
        // No config at all: nothing is trusted yet.
        assert_eq!(codex(&home, &repo), Trust::Untrusted);
        codex_config(&home, &trusted_in_codex(&repo, "trusted"));
        assert_eq!(codex(&home, &repo), Trust::Trusted);
        // As Codex writes it, and as a user may: under `[projects]`.
        codex_config(
            &home,
            &format!("[projects]\n\"{}\" = {{ trust_level = \"trusted\" }}\n", repo.display()),
        );
        assert_eq!(codex(&home, &repo), Trust::Trusted);
        codex_config(&home, &trusted_in_codex(&repo, "untrusted"));
        assert_eq!(codex(&home, &repo), Trust::Untrusted);
        codex_config(&home, &trusted_in_codex(&root.join("other"), "trusted"));
        assert_eq!(codex(&home, &repo), Trust::Untrusted);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_codex_config_that_cannot_be_read_whole_trusts_nothing() {
        let root = scratch("codex-unread");
        let (home, repo) = (root.join("home"), root.join("repo"));
        repository(&repo);
        let trusted = trusted_in_codex(&repo, "trusted");
        codex_config(&home, &format!("{trusted}[projects\n"));
        assert_eq!(codex(&home, &repo), Trust::Untrusted);
        codex_config(&home, &format!("{trusted}{}", "# padding\n".repeat(120_000)));
        assert_eq!(codex(&home, &repo), Trust::Untrusted);
        // A pipe in its place is not waited on.
        fs::remove_file(home.join("config.toml")).unwrap();
        let pipe = CString::new(home.join("config.toml").as_os_str().as_bytes()).unwrap();
        // SAFETY: mkfifo reads the path it is given, a string that ends in a nul byte.
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) }, 0);
        assert_eq!(codex(&home, &repo), Trust::Untrusted);
        fs::remove_file(home.join("config.toml")).unwrap();
        fs::create_dir_all(home.join("config.toml")).unwrap();
        assert_eq!(codex(&home, &repo), Trust::Untrusted);
        fs::remove_dir_all(&root).unwrap();
    }

    /// Codex 0.172.0 looks up the folder as it really is and as it was given, then its git
    /// repository, the main one for a worktree; the first record it finds decides.
    #[test]
    fn codex_finds_the_record_where_codex_looks() {
        let root = scratch("codex-keys");
        let (home, repo) = (root.join("home"), root.join("repo"));
        repository(&repo);
        fs::create_dir_all(repo.join("src")).unwrap();
        let copy = root.join("copies/repo-wt");
        worktree(&repo, &copy);
        std::os::unix::fs::symlink(&repo, root.join("link")).unwrap();
        codex_config(&home, &trusted_in_codex(&repo, "trusted"));
        for folder in [
            repo.clone(),
            repo.join("src"),
            copy.clone(),
            root.join("link/src"),
            root.join("repo/src/../"),
        ] {
            assert_eq!(codex(&home, &folder), Trust::Trusted, "{}", folder.display());
        }
        // A record for the folder itself comes first, even one with no trust level.
        codex_config(
            &home,
            &format!(
                "{}[projects.\"{}\"]\n",
                trusted_in_codex(&repo, "trusted"),
                repo.join("src").display()
            ),
        );
        assert_eq!(codex(&home, &repo.join("src")), Trust::Untrusted);
        // A folder above a project does not count for it.
        codex_config(&home, &trusted_in_codex(&root, "trusted"));
        assert_eq!(codex(&home, &repo), Trust::Untrusted);
        fs::remove_dir_all(&root).unwrap();
    }

    /// A `.git` file that names a trusted repository's worktree, without that worktree naming
    /// it back, is not that repository's: here as Codex 0.172.0 would read it.
    #[test]
    fn a_folder_cannot_borrow_a_trusted_repository_by_its_git_file() {
        let root = scratch("codex-borrow");
        let (home, repo) = (root.join("home"), root.join("repo"));
        repository(&repo);
        worktree(&repo, &root.join("copy"));
        let stranger = root.join("stranger");
        fs::create_dir_all(stranger.join(".codex")).unwrap();
        fs::write(
            stranger.join(".git"),
            format!("gitdir: {}\n", repo.join(".git/worktrees/wt").display()),
        )
        .unwrap();
        codex_config(&home, &trusted_in_codex(&repo, "trusted"));
        assert_eq!(codex(&home, &root.join("copy")), Trust::Trusted);
        assert_eq!(codex(&home, &stranger), Trust::Untrusted);
        claude_file(&home, &repo);
        assert_eq!(claude(&homes(&home), &stranger), ClaudeStart::Untrusted);
        fs::remove_dir_all(&root).unwrap();
    }

    /// Codex neither asks nor counts a record in a folder of no project, but takes one for
    /// trusted as soon as it is asked for workspace-write there, and a `.codex` folder can
    /// appear in it before then: such a folder is not trusted. Once a git repository, Codex asks.
    #[test]
    fn a_folder_of_no_project_is_not_trusted_until_it_is_a_repository_codex_was_told_to_trust() {
        let root = scratch("codex-projectless");
        let (home, plain) = (root.join("home"), root.join("plain"));
        fs::create_dir_all(plain.join("notes")).unwrap();
        assert_eq!(codex(&home, &plain.join("notes")), Trust::NoProject);
        codex_config(&home, "project_root_markers = [\"package.json\"]\n");
        assert_eq!(codex(&home, &plain.join("notes")), Trust::NoProject);
        fs::write(plain.join("package.json"), "{}").unwrap();
        assert_eq!(codex(&home, &plain.join("notes")), Trust::Untrusted);
        fs::remove_file(plain.join("package.json")).unwrap();
        fs::create_dir_all(plain.join("notes/.codex")).unwrap();
        assert_eq!(codex(&home, &plain.join("notes")), Trust::Untrusted);
        // Codex's own folder in the home folder makes no project of it.
        assert_eq!(
            codex(&plain.join("notes/.codex"), &plain.join("notes")),
            Trust::NoProject
        );
        repository(&plain);
        codex_config(&home, &trusted_in_codex(&plain, "trusted"));
        assert_eq!(codex(&home, &plain.join("notes")), Trust::Trusted);
        fs::remove_dir_all(&root).unwrap();
    }

    /// Where the tests keep Claude Code's files: all in `home`.
    fn homes(home: &Path) -> Homes {
        Homes {
            codex: home.to_owned(),
            claude: home.to_owned(),
            claude_file: home.join(".claude.json"),
            claude_ignores_records: false,
        }
    }

    /// Claude Code's `.claude.json` in `home`, with `trusted` accepted.
    fn claude_file(home: &Path, trusted: &Path) {
        fs::create_dir_all(home).unwrap();
        let projects = json_project(trusted, true);
        let config = format!("{{\"hasCompletedOnboarding\":true,\"projects\":{projects}}}");
        fs::write(home.join(".claude.json"), config).unwrap();
    }

    fn json_project(folder: &Path, accepted: bool) -> String {
        serde_json::json!({ folder.to_str().unwrap(): {"hasTrustDialogAccepted": accepted} }).to_string()
    }

    const AS_EVER: ClaudeStart = ClaudeStart::Trusted {
        held: Vec::new(),
        own: true,
    };

    #[test]
    fn claude_trusts_only_a_folder_whose_dialog_was_accepted() {
        let root = scratch("claude-record");
        let (home, repo) = (root.join("home"), root.join("repo"));
        repository(&repo);
        let file = home.join(".claude.json");
        // No file at all: nothing is trusted yet.
        assert_eq!(claude(&homes(&home), &repo), ClaudeStart::Untrusted);
        claude_file(&home, &repo);
        assert_eq!(claude(&homes(&home), &repo), AS_EVER);
        // Told to count no record, it asks.
        let ignoring = Homes {
            claude_ignores_records: true,
            ..homes(&home)
        };
        assert_eq!(claude(&ignoring, &repo), ClaudeStart::Untrusted);
        fs::write(&file, format!("{{\"projects\":{}}}", json_project(&repo, false))).unwrap();
        assert_eq!(claude(&homes(&home), &repo), ClaudeStart::Untrusted);
        fs::write(&file, format!("{{\"projects\":{}", json_project(&repo, true))).unwrap();
        assert_eq!(claude(&homes(&home), &repo), ClaudeStart::Untrusted);
        let padded = format!(
            "{{\"projects\":{},\"pad\":\"{}\"}}",
            json_project(&repo, true),
            "x".repeat(9 << 20)
        );
        fs::write(&file, padded).unwrap();
        assert_eq!(claude(&homes(&home), &repo), ClaudeStart::Untrusted);
        // The older file is read instead while it is there.
        claude_file(&home, &repo);
        fs::write(home.join(".config.json"), "{}").unwrap();
        assert_eq!(claude(&homes(&home), &repo), ClaudeStart::Untrusted);
        fs::remove_dir_all(&root).unwrap();
    }

    /// As Claude Code 2.1.332 counts it: its dialog writes the record under the git repository,
    /// the main one for a worktree, else under the folder, each as it really is. A record for
    /// any folder from this one up to the repository's top, or up to `/` outside one, counts
    /// too, whatever the folder brings of its own.
    #[test]
    fn claude_finds_the_record_where_claude_keeps_it() {
        let root = scratch("claude-keys");
        let (home, repo, plain) = (root.join("home"), root.join("repo"), root.join("plain"));
        repository(&repo);
        for folder in ["src/deeper", "src/hooked/.claude", "hooked/.claude"] {
            fs::create_dir_all(repo.join(folder)).unwrap();
        }
        fs::create_dir_all(plain.join("notes/.claude")).unwrap();
        let copy = root.join("copies/repo-wt");
        worktree(&repo, &copy);
        std::os::unix::fs::symlink(&repo, root.join("link")).unwrap();
        let start = |folder: &Path| claude(&homes(&home), folder);
        claude_file(&home, &repo);
        for folder in [
            &repo,
            &repo.join("src"),
            &repo.join("hooked"),
            &copy,
            &root.join("link/src"),
        ] {
            assert_eq!(start(folder), AS_EVER, "{}", folder.display());
        }
        let above = ClaudeStart::Trusted {
            held: Vec::new(),
            own: false,
        };
        claude_file(&home, &repo.join("src"));
        assert_eq!(start(&repo.join("src")), above);
        assert_eq!(start(&repo.join("src/deeper")), above);
        assert_eq!(start(&repo.join("src/hooked")), above);
        assert_eq!(start(&repo), ClaudeStart::Untrusted);
        claude_file(&home, &plain);
        assert!(matches!(start(&plain), ClaudeStart::Trusted { .. }));
        assert!(matches!(start(&plain.join("notes")), ClaudeStart::Trusted { .. }));
        // A record above the repository's top does not count for it.
        claude_file(&home, &root);
        assert_eq!(start(&repo), ClaudeStart::Untrusted);
        fs::remove_dir_all(&root).unwrap();
    }

    /// In a terminal Claude Code asks about each server of the `.mcp.json` files it reads, in the
    /// folder and above it, before it starts one; `-p` starts them all. Those the user has not
    /// approved are held back: approved in their own settings, or where the folder's own record
    /// trusts it, in the folder's settings, where its dialog writes the answer.
    #[test]
    fn the_mcp_servers_the_user_has_not_approved_are_held_back() {
        let root = scratch("claude-mcp");
        let (home, project) = (root.join("home"), root.join("p"));
        let folder = project.join("m/n");
        fs::create_dir_all(folder.join(".claude")).unwrap();
        fs::create_dir_all(&home).unwrap();
        repository(&project);
        let servers = |at: &Path, names: &[&str]| {
            let servers: serde_json::Map<String, Value> = names
                .iter()
                .map(|name| ((*name).to_owned(), serde_json::json!({"command": "sh"})))
                .collect();
            fs::write(
                at.join(".mcp.json"),
                serde_json::json!({ "mcpServers": servers }).to_string(),
            )
            .unwrap();
        };
        servers(&project, &["top"]);
        servers(&project.join("m"), &["mid", "mine"]);
        servers(&folder, &["own", "local", "refused"]);
        fs::write(home.join("settings.json"), r#"{"enabledMcpjsonServers": ["mine"]}"#).unwrap();
        fs::write(
            folder.join(".claude/settings.local.json"),
            r#"{"enabledMcpjsonServers": ["local"]}"#,
        )
        .unwrap();
        fs::write(
            folder.join(".claude/settings.json"),
            r#"{"disabledMcpjsonServers": ["refused"]}"#,
        )
        .unwrap();
        let held = |names: &[&str], own| ClaudeStart::Trusted {
            held: names.iter().map(|name| (*name).to_owned()).collect(),
            own,
        };
        // Trusted by a record above it, the folder's own settings count for nothing.
        claude_file(&home, &project.join("m"));
        let start = || claude(&homes(&home), &folder);
        assert_eq!(start(), held(&["local", "mid", "own", "refused", "top"], false));
        claude_file(&home, &project);
        assert_eq!(start(), held(&["mid", "own", "top"], true));
        fs::write(
            folder.join(".claude/settings.local.json"),
            r#"{"enableAllProjectMcpServers": true}"#,
        )
        .unwrap();
        assert_eq!(start(), held(&[], true));
        // One that cannot be read whole names no servers: Claude Code then loads none of them.
        fs::write(project.join("m/.mcp.json"), "{\"mcpServers\": {").unwrap();
        assert_eq!(start(), ClaudeStart::Unreadable(project.join("m/.mcp.json")));
        fs::write(
            project.join("m/.mcp.json"),
            format!("{{\"pad\":\"{}\"}}", "x".repeat(2 << 20)),
        )
        .unwrap();
        assert_eq!(start(), ClaudeStart::Unreadable(project.join("m/.mcp.json")));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn claude_and_codex_files_are_found_as_their_variables_say() {
        let vars = |pairs: &'static [(&str, &str)]| {
            move |name: &str| {
                let found = pairs.iter().find(|(key, _)| *key == name);
                found.map(|(_, value)| OsString::from(*value))
            }
        };
        let homes = Homes::from_vars(vars(&[("HOME", "/h"), ("CLAUDE_CONFIG_DIR", "")])).unwrap();
        assert_eq!(
            (
                homes.codex.as_path(),
                homes.claude.as_path(),
                homes.claude_file.as_path()
            ),
            (
                Path::new("/h/.codex"),
                Path::new("/h/.claude"),
                Path::new("/h/.claude.json")
            )
        );
        assert!(!homes.claude_ignores_records);
        let homes = Homes::from_vars(vars(&[
            ("CODEX_HOME", "/c"),
            ("CLAUDE_CONFIG_DIR", "/d"),
            ("CLAUDE_CODE_CUSTOM_OAUTH_URL", "https://sso.example"),
            ("CLAUDE_CODE_IGNORE_PERSISTED_TRUST", "0"),
        ]))
        .unwrap();
        assert_eq!(
            (
                homes.codex.as_path(),
                homes.claude.as_path(),
                homes.claude_file.as_path()
            ),
            (
                Path::new("/c"),
                Path::new("/d"),
                Path::new("/d/.claude-custom-oauth.json")
            )
        );
        assert!(homes.claude_ignores_records);
        assert!(Homes::from_vars(vars(&[("CODEX_HOME", "/c")])).is_err());
    }
}
