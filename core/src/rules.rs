//! The user's rules for what agents may do with Heron's sandboxes: each tool, and the network a
//! new sandbox gets, is allowed, asked about or denied; and which sites a "sites" sandbox may
//! reach through Heron's site filter.
//!
//! The rules live in `~/.config/heron/rules.toml` and are read at run time, unlike
//! `config.toml`: an answer in the window ("Allow for every sandbox") changes them, and the user
//! changes them without reinstalling. While the file is missing, the defaults compiled in from
//! `rules.default.toml` apply. A file with a mistake fails closed: every tool call is refused
//! and every site is blocked, with the mistake named.

use std::{
    collections::BTreeMap,
    fmt, fs,
    io::ErrorKind,
    net::IpAddr,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::{Map, Value};

/// The rules that apply while the user has not written any, with their comments: the window
/// writes this text out on the first change.
pub const DEFAULTS: &str = include_str!("rules.default.toml");
/// The longest a tool call waits for an answer: it must stay well under its client's own limit.
const MOST_WAIT_MINUTES: u32 = 30;
/// The longest a blocked connection is held open.
const MOST_HOLD_SECONDS: u32 = 60;
/// Heron's tools: the names `[tools]` may give a rule. Any other is a mistake, since a misspelled
/// tool would set nothing and leave the real one allowed.
pub const TOOLS: [&str; 9] = [
    "list_templates",
    "spawn_env",
    "exec",
    "read_file",
    "write_file",
    "snapshot",
    "restore",
    "destroy",
    "list_envs",
];

/// What happens to something an agent wants: done at once, asked about first, or refused.
/// Ordered from the mildest to the strictest.
#[derive(Deserialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Rule {
    Allow,
    Ask,
    Deny,
}

/// The rules file, read back.
#[derive(Deserialize, Clone, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
pub struct Rules {
    /// By tool name, of those in `TOOLS`. A tool not named here is allowed.
    #[serde(default)]
    pub tools: BTreeMap<String, Rule>,
    pub network: Network,
    pub ask: Waits,
    pub sites: Sites,
    /// A list name stands for all of its sites.
    #[serde(default)]
    pub lists: BTreeMap<String, Vec<String>>,
    /// Calls on a sandbox another agent made. The defaults carry it in a comment only: an older
    /// heron-server still running refuses a file with a table it does not know.
    #[serde(default)]
    pub sandboxes: Sandboxes,
}

#[derive(Deserialize, Clone, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
pub struct Sandboxes {
    /// A tool call on a sandbox another agent made: asked about while the file does not say.
    #[serde(default = "asked")]
    pub made_by_another: Rule,
}

impl Default for Sandboxes {
    fn default() -> Self {
        Self {
            made_by_another: asked(),
        }
    }
}

fn asked() -> Rule {
    Rule::Ask
}

#[derive(Deserialize, Clone, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
pub struct Network {
    /// A new sandbox with the whole internet.
    pub internet: Rule,
    /// A new "sites" sandbox that names only sites already allowed.
    pub sites: Rule,
    /// A new "sites" sandbox that names a site that is not.
    pub new_sites: Rule,
    /// A sandbox tries a site it was not given: asked about, or not. It is blocked either way.
    pub blocked: Rule,
}

#[derive(Deserialize, Clone, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
pub struct Waits {
    wait_minutes: u32,
    hold_seconds: u32,
}

impl Waits {
    /// How long a tool call waits for an answer before it is refused.
    pub fn wait(&self) -> Duration {
        Duration::from_secs(60 * u64::from(self.wait_minutes.clamp(1, MOST_WAIT_MINUTES)))
    }

    /// How long a connection to a site that is asked about is held open.
    pub fn hold(&self) -> Duration {
        Duration::from_secs(self.hold_seconds.min(MOST_HOLD_SECONDS).into())
    }
}

/// Each entry is a list name or a site.
#[derive(Deserialize, Clone, PartialEq, Debug)]
#[serde(deny_unknown_fields)]
pub struct Sites {
    /// Reachable by every "sites" sandbox.
    #[serde(default)]
    pub every_sandbox: Vec<String>,
    /// An agent may name these for a new sandbox without asking.
    #[serde(default)]
    pub allowed: Vec<String>,
    /// Never reachable, whatever else says.
    #[serde(default)]
    pub never: Vec<String>,
    /// Blocked without a question.
    #[serde(default)]
    pub quiet: Vec<String>,
    /// Let through on plain HTTP only, never inside TLS: there the filter cannot see which site
    /// a request is for, and a server that many sites share answers for any of them.
    #[serde(default)]
    pub http_only: Vec<String>,
    /// Whether a "sites" sandbox made from now on has its HTTPS read: it is made to trust
    /// Heron's own certificate authority, and the filter checks that each request inside is for
    /// the site its connection was opened for. Off, its HTTPS passes unread. A file from before
    /// the key was known reads it.
    #[serde(default = "reads_tls")]
    pub read_tls: bool,
}

fn reads_tls() -> bool {
    true
}

/// One site, as a rules file names it: a host, or every host under a domain.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub enum Site {
    /// `pypi.org`: that host only.
    Host(String),
    /// `*.githubusercontent.com`: any host under it, but not the domain itself.
    Under(String),
}

impl Site {
    /// `pypi.org` or `*.githubusercontent.com`. A site's name is a [`site_name`].
    pub fn parse(entry: &str) -> Option<Self> {
        let (wild, name) = match entry.strip_prefix("*.") {
            Some(domain) => (true, domain),
            None => (false, entry),
        };
        let name = site_name(name)?;
        Some(if wild { Self::Under(name) } else { Self::Host(name) })
    }

    /// Whether `host`, a name as [`host_name`] gives it, is this site.
    pub fn matches(&self, host: &str) -> bool {
        match self {
            Self::Host(name) => host == name,
            Self::Under(domain) => host
                .strip_suffix(domain.as_str())
                .is_some_and(|start| start.len() > 1 && start.ends_with('.')),
        }
    }
}

impl fmt::Display for Site {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Host(name) => f.write_str(name),
            Self::Under(domain) => write!(f, "*.{domain}"),
        }
    }
}

/// `text` as the name of a site: a [`host_name`] of at least two labels, which tells it from a
/// list's name. A sandbox's sites hold both: a name of one label given to it would give it the
/// list of that name.
pub fn site_name(text: &str) -> Option<String> {
    host_name(text).filter(|name| name.contains('.'))
}

/// `text` as a host name: lowercase ASCII without a trailing dot, in labels of letters, digits
/// and hyphens of at most 63 characters, at most 253 in all. `None` for anything else, an IP
/// address among them.
pub fn host_name(text: &str) -> Option<String> {
    let name = text.strip_suffix('.').unwrap_or(text).to_ascii_lowercase();
    if name.is_empty() || name.len() > 253 || name.parse::<IpAddr>().is_ok() {
        return None;
    }
    let label_ok = |label: &str| {
        (1..=63).contains(&label.len())
            && label
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    };
    // A name whose last label is a number, in decimal or in hex (`0x` alone is zero), is an
    // address written some other way: `127.1`, `1.0x1`. The resolver reads them so.
    let numeric = name.rsplit('.').next().is_some_and(|last| {
        last.bytes().all(|byte| byte.is_ascii_digit())
            || last
                .strip_prefix("0x")
                .is_some_and(|hex| hex.bytes().all(|byte| byte.is_ascii_hexdigit()))
    });
    (name.split('.').all(label_ok) && !numeric).then_some(name)
}

/// What the rules say about a tool call.
#[derive(Clone, PartialEq, Debug)]
pub struct Verdict {
    pub rule: Rule,
    /// The rule that decided, as the file names it: `tools.exec`, `network.internet`.
    pub by: String,
    /// For a spawn_env with sites: what it names that is not allowed without asking.
    pub new_sites: Vec<String>,
}

/// What the rules say about a sandbox's connection to a site.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reach {
    /// It was given the site, or every sandbox is.
    Allowed,
    /// `[sites].never` names it.
    Never,
    /// `[sites].quiet` names it: blocked without a question.
    Quiet,
    /// Nothing gives it the site: `network.blocked` says whether the user is asked.
    Unlisted(Rule),
}

/// Why a rules file cannot be used.
#[derive(Clone, PartialEq, Debug)]
pub struct Mistake {
    /// The file, as the user knows it: `~/.config/heron/rules.toml`.
    pub file: String,
    pub line: Option<usize>,
    pub what: String,
}

impl fmt::Display for Mistake {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(
                f,
                "Heron's rules file {} has a mistake on line {line}: {}",
                self.file, self.what
            ),
            None => write!(f, "Heron's rules file {} has a mistake: {}", self.file, self.what),
        }
    }
}

impl Rules {
    /// The rules that apply while the user has not written any.
    pub fn defaults() -> Self {
        parse(DEFAULTS, "the defaults").expect("rules.default.toml is valid")
    }

    /// The sites `entry` stands for: a list's sites for a list's name, else the site it is.
    fn sites_of(&self, entry: &str) -> Option<Vec<Site>> {
        match self.lists.get(entry) {
            Some(list) => Some(list.iter().filter_map(|site| Site::parse(site)).collect()),
            None => Site::parse(entry).map(|site| vec![site]),
        }
    }

    /// The list names an agent may give a "sites" sandbox without asking, with those every
    /// sandbox gets first, and which of them pass on plain HTTP only: "debian (every sandbox,
    /// http:// only), python, rust".
    pub fn lists_offered(&self) -> String {
        let plain = |entry: &String| self.sites.http_only.contains(entry);
        let every = self.sites.every_sandbox.iter().map(|entry| match plain(entry) {
            true => format!("{entry} (every sandbox, http:// only)"),
            false => format!("{entry} (every sandbox)"),
        });
        let allowed = self.sites.allowed.iter().map(|entry| match plain(entry) {
            true => format!("{entry} (http:// only)"),
            false => entry.clone(),
        });
        every.chain(allowed).collect::<Vec<_>>().join(", ")
    }

    /// Whether an agent may name `entry` for a new "sites" sandbox without asking: a list that
    /// is allowed, or a site inside what is. What is neither a list nor a site counts as
    /// allowed: the tool refuses it before anything is made.
    fn may_name(&self, entry: &str) -> bool {
        let given: Vec<&String> = self.sites.allowed.iter().chain(&self.sites.every_sandbox).collect();
        if self.lists.contains_key(entry) {
            return given.iter().any(|name| *name == entry);
        }
        let Some(site) = Site::parse(entry) else { return true };
        let open: Vec<Site> = given
            .iter()
            .filter_map(|entry| self.sites_of(entry))
            .flatten()
            .collect();
        match &site {
            Site::Host(host) => open.iter().any(|open| open.matches(host)),
            Site::Under(_) => open.contains(&site),
        }
    }

    /// What the rules say about a call of `tool` with `arguments`: the strictest of the tool's
    /// own rule and, for spawn_env, the rule for the network it asks for.
    pub fn tool(&self, tool: &str, arguments: Option<&Map<String, Value>>) -> Verdict {
        let own = self.tools.get(tool).copied().unwrap_or(Rule::Allow);
        let argument = |name: &str| arguments.and_then(|arguments| arguments.get(name));
        let mut new_sites = Vec::new();
        let network = match (tool, argument("network").and_then(Value::as_str)) {
            ("spawn_env", Some("internet")) => Some((self.network.internet, "network.internet")),
            ("spawn_env", Some("sites")) => {
                let named = argument("sites").and_then(Value::as_array).into_iter().flatten();
                new_sites = named
                    .filter_map(Value::as_str)
                    .filter(|entry| !self.may_name(entry))
                    .map(str::to_owned)
                    .collect();
                Some(match new_sites.is_empty() {
                    true => (self.network.sites, "network.sites"),
                    false => (self.network.new_sites, "network.new_sites"),
                })
            }
            _ => None,
        };
        let (rule, by) = match network {
            // The network's rule says more than the tool's when they agree.
            Some((rule, by)) if rule >= own => (rule, by.to_owned()),
            _ => (own, format!("tools.{tool}")),
        };
        Verdict { rule, by, new_sites }
    }

    /// What the rules say about a sandbox that was given `granted` reaching `host`.
    pub fn reach<S: AsRef<str>>(&self, granted: &[S], host: &str) -> Reach {
        let names = |entries: &[String]| {
            entries
                .iter()
                .filter_map(|entry| self.sites_of(entry))
                .flatten()
                .any(|site| site.matches(host))
        };
        if names(&self.sites.never) {
            return Reach::Never;
        }
        let given = granted
            .iter()
            .filter_map(|entry| self.sites_of(entry.as_ref()))
            .flatten()
            .any(|site| site.matches(host));
        if given || names(&self.sites.every_sandbox) {
            return Reach::Allowed;
        }
        if names(&self.sites.quiet) {
            return Reach::Quiet;
        }
        Reach::Unlisted(self.network.blocked)
    }

    /// Whether `host` passes on plain HTTP only: `[sites].http_only` names it.
    pub fn http_only(&self, host: &str) -> bool {
        let named = self.sites.http_only.iter().filter_map(|entry| self.sites_of(entry));
        named.flatten().any(|site| site.matches(host))
    }

    /// What the file says that serde cannot check, with the line it says it on.
    fn check(&self, text: &str, file: &str) -> Result<(), Mistake> {
        let mistake = |needle: &str, what: String| Mistake {
            file: file.to_owned(),
            line: line_of(text, needle),
            what,
        };
        if self.network.blocked == Rule::Allow {
            return Err(mistake(
                "blocked",
                "network.blocked must be \"ask\" or \"deny\": a site a sandbox was not given is always blocked"
                    .to_owned(),
            ));
        }
        if let Some(unknown) = self.tools.keys().find(|tool| !TOOLS.contains(&tool.as_str())) {
            return Err(Mistake {
                file: file.to_owned(),
                line: line_of_key(text, "tools", unknown),
                what: format!(
                    "{unknown:?} in [tools] is not one of Heron's tools, which are {}",
                    TOOLS.join(", ")
                ),
            });
        }
        for (name, sites) in &self.lists {
            let plain = !name.is_empty()
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
            if !plain {
                return Err(mistake(
                    name,
                    format!("the list name {name:?} must be lowercase letters, digits and hyphens"),
                ));
            }
            if let Some(bad) = sites.iter().find(|site| Site::parse(site).is_none()) {
                return Err(mistake(
                    &format!("\"{bad}\""),
                    format!("{bad:?} in list {name} is not a host name like pypi.org or *.github.com"),
                ));
            }
        }
        let sites = &self.sites;
        for (key, entries) in [
            ("every_sandbox", &sites.every_sandbox),
            ("allowed", &sites.allowed),
            ("never", &sites.never),
            ("quiet", &sites.quiet),
            ("http_only", &sites.http_only),
        ] {
            if let Some(bad) = entries.iter().find(|entry| self.sites_of(entry).is_none()) {
                return Err(mistake(
                    &format!("\"{bad}\""),
                    format!("{bad:?} in [sites] {key} is neither a list in [lists] nor a host name like pypi.org"),
                ));
            }
        }
        Ok(())
    }
}

/// Reads the rules in `text`, the file shown as `file` in what a mistake says.
pub fn parse(text: &str, file: &str) -> Result<Rules, Mistake> {
    let rules: Rules = toml::from_str(text).map_err(|error| Mistake {
        file: file.to_owned(),
        line: error.span().map(|span| line_at(text, span.start)),
        what: error.message().trim().to_owned(),
    })?;
    rules.check(text, file)?;
    Ok(rules)
}

/// The line, from 1, the byte `at` of `text` is on.
fn line_at(text: &str, at: usize) -> usize {
    text.as_bytes()[..at.min(text.len())]
        .iter()
        .filter(|&&byte| byte == b'\n')
        .count()
        + 1
}

/// The first line, from 1, that holds `needle` outside a comment.
fn line_of(text: &str, needle: &str) -> Option<usize> {
    text.lines()
        .position(|line| line.split('#').next().unwrap_or("").contains(needle))
        .map(|at| at + 1)
}

/// The line, from 1, where the table `[table]` sets `key`.
fn line_of_key(text: &str, table: &str, key: &str) -> Option<usize> {
    let mut inside = false;
    for (at, line) in text.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if let Some(header) = line.strip_prefix('[') {
            inside = header.trim_end_matches(']').trim() == table;
        } else if inside
            && let Some((name, _)) = line.split_once('=')
            && name.trim().trim_matches('"') == key
        {
            return Some(at + 1);
        }
    }
    None
}

/// Where the user's rules live: `~/.config/heron/rules.toml`.
pub fn path() -> Result<PathBuf> {
    Ok(crate::config_dir()?.join("rules.toml"))
}

/// `path` the way the user knows it, under `~` when it is in their home.
pub fn shown(path: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match home.as_deref().and_then(|home| path.strip_prefix(home).ok()) {
        Some(inside) => format!("~/{}", inside.display()),
        None => path.display().to_string(),
    }
}

/// The rules in the file at `path`, or the defaults while it does not exist.
pub fn load(path: &Path) -> Result<Rules, Mistake> {
    match fs::read_to_string(path) {
        Ok(text) => parse(&text, &shown(path)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(Rules::defaults()),
        Err(error) => Err(Mistake {
            file: shown(path),
            line: None,
            what: format!("it could not be read ({error})"),
        }),
    }
}

/// How a rules file looked when last checked.
#[derive(PartialEq, Eq, Clone, Debug)]
enum Stamp {
    Missing,
    Present {
        dev: u64,
        ino: u64,
        mtime: SystemTime,
        ctime: i64,
        ctime_nsec: i64,
        len: u64,
    },
}

impl Stamp {
    fn of(path: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        match fs::metadata(path) {
            Ok(m) => Some(Self::Present {
                dev: m.dev(),
                ino: m.ino(),
                mtime: m.modified().ok()?,
                ctime: m.ctime(),
                ctime_nsec: m.ctime_nsec(),
                len: m.len(),
            }),
            Err(e) if e.kind() == ErrorKind::NotFound => Some(Self::Missing),
            Err(_) => None,
        }
    }
}

/// The rules file, read again whenever it changes: one `stat` a look.
pub struct Watched {
    path: PathBuf,
    /// The file's stamp as last read, and what it said then.
    read: Option<(Stamp, Result<Rules, Mistake>)>,
}

impl Watched {
    pub fn at(path: PathBuf) -> Self {
        Self { path, read: None }
    }

    /// The user's own rules file.
    pub fn of_user() -> Result<Self> {
        Ok(Self::at(path()?))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The rules as the file says them now.
    pub fn current(&mut self) -> Result<Rules, Mistake> {
        let stamp = Stamp::of(&self.path);
        if let (Some(stamp), Some((seen, rules))) = (&stamp, &self.read)
            && seen == stamp
        {
            return rules.clone();
        }
        let rules = load(&self.path);
        self.read = stamp.map(|stamp| (stamp, rules.clone()));
        rules
    }
}

/// Adds `host` to `[sites].every_sandbox` in the rules file at `path`, keeping what else it
/// says and its comments. A file that does not exist yet is written out from the defaults first.
/// A rules file that is a link to one kept elsewhere stays a link: the file it points at changes,
/// and keeps who may read it.
pub fn allow_everywhere(path: &Path, host: &str) -> Result<()> {
    let canonical = Site::parse(host)
        .with_context(|| format!("{host:?} is not a site"))?
        .to_string();
    let file = real_file(path);
    let folder = file.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(folder).with_context(|| format!("could not create {}", folder.display()))?;
    // Heron's other writers wait for this one; an edit by hand saved meanwhile is read again.
    let _locked = lock_folder(folder)?;
    for _ in 0..3 {
        let read = fs::metadata(&file).ok();
        let text = match fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => DEFAULTS.to_owned(),
            Err(error) => return Err(error).with_context(|| format!("could not read {}", shown(path))),
        };
        let mut document: toml_edit::DocumentMut = text
            .parse()
            .with_context(|| format!("{} has a mistake, so it was not changed", shown(path)))?;
        let sites = document["sites"]
            .or_insert(toml_edit::table())
            .as_table_like_mut()
            .context("[sites] in the rules file is not a table")?;
        let every = sites
            .entry("every_sandbox")
            .or_insert(toml_edit::value(toml_edit::Array::new()));
        let list = every
            .as_array_mut()
            .context("[sites] every_sandbox in the rules file is not a list")?;
        if !list.iter().any(|entry| entry.as_str() == Some(canonical.as_str())) {
            list.push(&canonical);
        }
        if write_whole(&file, &document.to_string(), read.as_ref())? {
            return Ok(());
        }
    }
    bail!("{} kept changing while Heron wrote to it; try again", shown(path))
}

/// The file `path` names, past any symbolic links.
fn real_file(path: &Path) -> PathBuf {
    let mut file = path.to_owned();
    // As many links as the kernel follows.
    for _ in 0..40 {
        let Ok(target) = fs::read_link(&file) else { break };
        file = file
            .parent()
            .map_or_else(|| target.clone(), |folder| folder.join(&target));
    }
    file
}

/// Holds the folder `folder` for one writer of Heron's at a time, until the result is dropped.
fn lock_folder(folder: &Path) -> Result<fs::File> {
    let held = fs::File::open(folder).with_context(|| format!("could not open {}", folder.display()))?;
    held.lock()
        .with_context(|| format!("could not lock {}", folder.display()))?;
    Ok(held)
}

struct TempCleanup<'a>(Option<&'a Path>);

impl Drop for TempCleanup<'_> {
    fn drop(&mut self) {
        if let Some(path) = self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

/// Writes `text` beside `file`, then puts it in its place, with the permissions of the file it
/// replaces: a reader never sees half of it. `false`, and nothing changed, when `file` is no
/// longer as it was when it was read (`read`).
fn write_whole(file: &Path, text: &str, read: Option<&fs::Metadata>) -> Result<bool> {
    let fresh = file.with_extension(format!("toml.{}.new", std::process::id()));
    let mut cleanup = TempCleanup(Some(&fresh));
    fs::write(&fresh, text).with_context(|| format!("could not write {}", fresh.display()))?;
    let now = fs::metadata(file).ok();
    let stamp = |about: Option<&fs::Metadata>| about.map(|about| (about.modified().ok(), about.len()));
    if stamp(now.as_ref()) != stamp(read) {
        return Ok(false);
    }
    if let Some(read) = read {
        fs::set_permissions(&fresh, read.permissions())
            .with_context(|| format!("could not set who may read {}", fresh.display()))?;
    }
    fs::rename(&fresh, file).with_context(|| format!("could not replace {}", shown(file)))?;
    cleanup.0 = None;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn arguments(value: Value) -> Map<String, Value> {
        value.as_object().unwrap().clone()
    }

    fn with(edit: impl FnOnce(&mut Rules)) -> Rules {
        let mut rules = Rules::defaults();
        edit(&mut rules);
        rules
    }

    #[test]
    fn the_defaults_allow_every_tool_and_ask_for_the_whole_internet_and_new_sites() {
        let rules = Rules::defaults();
        for tool in ["exec", "spawn_env", "destroy", "a_tool_from_later"] {
            assert_eq!(rules.tool(tool, None).rule, Rule::Allow, "{tool}");
        }
        let spawn = |value| rules.tool("spawn_env", Some(&arguments(value)));
        let internet = spawn(json!({"template": "debian-13", "network": "internet"}));
        assert_eq!((internet.rule, internet.by.as_str()), (Rule::Ask, "network.internet"));
        let listed = spawn(json!({"network": "sites", "sites": ["python", "github", "pypi.org", "debian"]}));
        assert_eq!((listed.rule, listed.by.as_str()), (Rule::Allow, "network.sites"));
        let new = spawn(
            json!({"network": "sites", "sites": ["python", "example.org", "*.githubusercontent.com", "*.example.com"]}),
        );
        assert_eq!((new.rule, new.by.as_str()), (Rule::Ask, "network.new_sites"));
        assert_eq!(
            new.new_sites,
            ["example.org", "*.example.com"],
            "only the new ones are asked about"
        );
        assert_eq!(spawn(json!({"network": "none"})).rule, Rule::Allow);
        assert_eq!(rules.ask.wait(), Duration::from_secs(600));
        assert_eq!(rules.ask.hold(), Duration::from_secs(20));
    }

    /// The strictest rule wins: deny over ask over allow, whichever of the tool's and the
    /// network's says it.
    #[test]
    fn deny_beats_ask_beats_allow() {
        let internet = arguments(json!({"network": "internet"}));
        let verdict = |tool_rule: Rule, internet_rule: Rule| {
            let rules = with(|rules| {
                rules.tools.insert("spawn_env".into(), tool_rule);
                rules.network.internet = internet_rule;
            });
            let verdict = rules.tool("spawn_env", Some(&internet));
            (verdict.rule, verdict.by)
        };
        let (allow, ask, deny) = (Rule::Allow, Rule::Ask, Rule::Deny);
        assert_eq!(verdict(deny, ask), (deny, "tools.spawn_env".into()));
        assert_eq!(verdict(ask, deny), (deny, "network.internet".into()));
        assert_eq!(verdict(allow, ask), (ask, "network.internet".into()));
        assert_eq!(verdict(ask, allow), (ask, "tools.spawn_env".into()));
        assert_eq!(verdict(ask, ask), (ask, "network.internet".into()));
        assert_eq!(verdict(allow, allow).0, allow);
        let exec = with(|rules| {
            rules.tools.insert("exec".into(), Rule::Deny);
        });
        assert_eq!(exec.tool("exec", None).rule, Rule::Deny);
        assert_eq!(exec.tool("read_file", None).rule, Rule::Allow);
    }

    #[test]
    fn a_site_is_a_host_name_or_everything_under_a_domain() {
        assert_eq!(host_name("PyPI.org."), Some("pypi.org".to_owned()));
        for good in ["0x.org", "x0.com", "0x1.example", "a.0xg", "a.x0"] {
            assert_eq!(host_name(good).as_deref(), Some(good), "{good:?}");
        }
        for bad in [
            "1.2.3.4",
            "::1",
            "127.1",
            "1.0x1",
            "0x5d.0xb8d822",
            "0300.0250.1.0x1",
            "0x7f000001",
            "a.0x",
            "a.0xff.",
            "",
            "a..b",
            "-a.org",
            "a-.org",
            "ex ample.org",
            "bücher.de",
        ] {
            assert_eq!(host_name(bad), None, "{bad:?}");
        }
        assert_eq!(
            host_name(&format!("{}.org", "a".repeat(64))),
            None,
            "a label is at most 63"
        );
        assert_eq!(
            host_name(&vec!["a".repeat(60); 5].join(".")),
            None,
            "a name is at most 253"
        );
        let under = Site::parse("*.githubusercontent.com").unwrap();
        assert!(under.matches("raw.githubusercontent.com"));
        assert!(under.matches("a.b.githubusercontent.com"));
        assert!(!under.matches("githubusercontent.com"), "not the domain itself");
        assert!(!under.matches("evilgithubusercontent.com"));
        assert_eq!(Site::parse("python"), None, "one label is a list's name");
        assert_eq!(Site::parse("*.1.2.3.4"), None);
        assert_eq!(under.to_string(), "*.githubusercontent.com");
    }

    #[test]
    fn a_connection_is_never_then_given_then_quiet_then_asked() {
        let rules = with(|rules| {
            rules.sites.never.push("evil.example.org".into());
            rules.sites.allowed.push("evil.example.org".into());
        });
        assert_eq!(rules.reach(&["python"], "pypi.org"), Reach::Allowed);
        assert_eq!(rules.reach(&["example.org"], "example.org"), Reach::Allowed);
        assert_eq!(rules.reach(&["*.example.org"], "evil.example.org"), Reach::Never);
        assert_eq!(
            rules.reach::<&str>(&[], "deb.debian.org"),
            Reach::Allowed,
            "every sandbox"
        );
        assert_eq!(rules.reach(&["python"], "x.msftconnecttest.com"), Reach::Quiet);
        assert_eq!(rules.reach(&["python"], "example.org"), Reach::Unlisted(Rule::Ask));
        let deny = with(|rules| rules.network.blocked = Rule::Deny);
        assert_eq!(deny.reach(&["python"], "example.org"), Reach::Unlisted(Rule::Deny));
        // A list changed in the file applies to sandboxes that were given its name.
        let longer = with(|rules| rules.lists.get_mut("python").unwrap().push("example.org".into()));
        assert_eq!(longer.reach(&["python"], "example.org"), Reach::Allowed);
    }

    #[test]
    fn a_site_can_be_kept_to_plain_http() {
        let rules = Rules::defaults();
        assert!(
            rules.http_only("deb.debian.org"),
            "the defaults keep Debian's mirrors to it"
        );
        assert!(rules.http_only("security.debian.org"));
        assert!(!rules.http_only("pypi.org"));
        let wider = with(|rules| rules.sites.http_only.push("*.example.org".into()));
        assert!(wider.http_only("cdn.example.org") && !wider.http_only("example.org"));
        // A file from before the key was known keeps no site to plain HTTP.
        let older = parse(&DEFAULTS.replace("http_only", "# http_only"), "a file").unwrap();
        assert!(!older.http_only("deb.debian.org"));
        let wrong = parse(
            &DEFAULTS.replace("http_only     = [\"debian\"]", "http_only = [\"nolist\"]"),
            "a file",
        );
        assert!(wrong.unwrap_err().what.contains("\"nolist\" in [sites] http_only"));
    }

    /// A file from before the key was known must load, and the defaults must not carry it: an
    /// older heron-server still running refuses a file with a key it does not know.
    #[test]
    fn https_is_read_unless_the_rules_turn_it_off() {
        assert!(Rules::defaults().sites.read_tls);
        assert!(
            !DEFAULTS.lines().any(|line| line.trim_start().starts_with("read_tls")),
            "the defaults carry the key in a comment only"
        );
        let off = parse(&DEFAULTS.replace("# read_tls    = false", "read_tls = false"), "a file").unwrap();
        assert!(!off.sites.read_tls, "the commented line, taken in, turns it off");
        let on = parse(&DEFAULTS.replace("# read_tls    = false", "read_tls = true"), "a file").unwrap();
        assert!(on.sites.read_tls);
        let wrong = parse(
            &DEFAULTS.replace("# read_tls    = false", "read_tls = \"no\""),
            "a file",
        );
        assert!(wrong.is_err());
    }

    /// A file without `[sandboxes]` asks about a call on another agent's sandbox, and the defaults
    /// name the table in a comment only: a heron-server from before it was known refuses a key it
    /// does not know, and may still be running when the window writes the defaults out.
    #[test]
    fn another_agents_sandbox_is_asked_about_and_the_defaults_suit_an_older_server() {
        /// The rules as a server from before `[sandboxes]` reads them.
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Older {
            #[serde(default)]
            tools: BTreeMap<String, Rule>,
            network: Network,
            ask: Waits,
            sites: Sites,
            #[serde(default)]
            lists: BTreeMap<String, Vec<String>>,
        }
        let defaults = Rules::defaults();
        assert_eq!(defaults.sandboxes.made_by_another, Rule::Ask);
        let Older {
            tools,
            network,
            ask,
            sites,
            lists,
        } = toml::from_str(DEFAULTS).expect("an older server reads the defaults");
        assert_eq!(
            (tools, network, ask, sites, lists),
            (
                defaults.tools,
                defaults.network,
                defaults.ask,
                defaults.sites,
                defaults.lists
            )
        );
        let taken_in = DEFAULTS
            .replace("# [sandboxes]", "[sandboxes]")
            .replace("# made_by_another = \"ask\"", "made_by_another = \"deny\"");
        let deny = parse(&taken_in, "a file").unwrap();
        assert_eq!(
            deny.sandboxes.made_by_another,
            Rule::Deny,
            "the commented lines, taken in"
        );
        let empty = parse(&format!("{DEFAULTS}\n[sandboxes]\n"), "a file").unwrap();
        assert_eq!(empty.sandboxes.made_by_another, Rule::Ask);
        let misspelled = format!("{DEFAULTS}\n[sandboxes]\nmade_by_other = \"allow\"\n");
        assert!(parse(&misspelled, "a file").is_err());
    }

    #[test]
    fn a_file_with_a_mistake_says_which_line() {
        let file = "~/.config/heron/rules.toml";
        let bad_rule = DEFAULTS.replace("exec           = \"allow\"", "exec           = \"maybe\"");
        let mistake = parse(&bad_rule, file).unwrap_err();
        assert_eq!(mistake.line, Some(8));
        assert!(mistake.to_string().starts_with(
            "Heron's rules file ~/.config/heron/rules.toml has a mistake on line 8: unknown variant `maybe`"
        ));
        let bad_site = DEFAULTS.replace("\"registry.npmjs.org\"", "\"1.2.3.4\"");
        let mistake = parse(&bad_site, file).unwrap_err();
        assert_eq!(mistake.line, Some(47));
        assert_eq!(
            mistake.what,
            "\"1.2.3.4\" in list node is not a host name like pypi.org or *.github.com"
        );
        let unknown_list = DEFAULTS.replace("\"rust\", \"node\"", "\"rust\", \"nodejs\"");
        let mistake = parse(&unknown_list, file).unwrap_err();
        assert_eq!(mistake.line, Some(28));
        assert!(mistake.what.contains("\"nodejs\" in [sites] allowed is neither a list"));
        let open = DEFAULTS.replace("blocked   = \"ask\"", "blocked   = \"allow\"");
        assert_eq!(parse(&open, file).unwrap_err().line, Some(20));
        let unknown_key = format!("{DEFAULTS}\n[extra]\nx = 1\n");
        assert!(parse(&unknown_key, file).is_err());
        // A misspelled tool would set nothing and leave the tool allowed.
        let misspelled = DEFAULTS.replace("exec           = \"allow\"", "exce           = \"deny\"");
        let mistake = parse(&misspelled, file).unwrap_err();
        assert_eq!(mistake.line, Some(8));
        assert_eq!(
            mistake.what,
            "\"exce\" in [tools] is not one of Heron's tools, which are list_templates, spawn_env, exec, \
             read_file, write_file, snapshot, restore, destroy, list_envs"
        );
    }

    /// A folder of its own in the temporary one.
    fn folder() -> PathBuf {
        let dir = crate::test_tmp().join(format!("heron-rules-test-{}", crate::random_hex(12).unwrap()));
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn the_file_is_read_again_when_it_changes_and_the_defaults_apply_without_it() {
        let dir = folder();
        let path = dir.join("rules.toml");
        let mut watched = Watched::at(path.clone());
        assert_eq!(watched.current().unwrap(), Rules::defaults());
        fs::write(&path, DEFAULTS.replace("internet  = \"ask\"", "internet  = \"deny\"")).unwrap();
        assert_eq!(watched.current().unwrap().network.internet, Rule::Deny);
        fs::write(&path, "[tools\n").unwrap();
        assert!(watched.current().is_err(), "fails closed");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn allowing_a_site_everywhere_keeps_the_comments() {
        let dir = folder();
        let path = dir.join("rules.toml");
        allow_everywhere(&path, "example.org").unwrap();
        allow_everywhere(&path, "example.org").unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("# What agents may do with Heron's sandboxes."));
        assert!(text.contains("# reachable by every \"sites\" sandbox"));
        let rules = load(&path).unwrap();
        assert_eq!(rules.sites.every_sandbox, ["debian", "example.org"], "once");
        assert_eq!(rules.reach::<&str>(&[], "example.org"), Reach::Allowed);
        assert!(allow_everywhere(&path, "10.0.0.1").is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A rules file kept elsewhere, say with the user's other settings, and linked in.
    #[test]
    fn allowing_a_site_everywhere_changes_the_file_a_link_points_at() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = folder();
        let kept = dir.join("dotfiles");
        fs::create_dir(&kept).unwrap();
        let real = kept.join("heron-rules.toml");
        fs::write(&real, format!("# Mine.\n{DEFAULTS}")).unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
        let config = dir.join("config");
        fs::create_dir(&config).unwrap();
        let link = config.join("rules.toml");
        symlink("../dotfiles/heron-rules.toml", &link).unwrap();
        allow_everywhere(&link, "example.org").unwrap();
        assert!(
            fs::symlink_metadata(&link).unwrap().file_type().is_symlink(),
            "still a link"
        );
        let text = fs::read_to_string(&real).unwrap();
        assert!(text.starts_with("# Mine.\n"), "{text}");
        assert_eq!(load(&link).unwrap().sites.every_sandbox, ["debian", "example.org"]);
        assert_eq!(fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);
        assert_eq!(
            fs::read_dir(&config).unwrap().count(),
            1,
            "nothing left beside the link"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Two of Heron's writers at once, such as the site filter and the window: the second waits.
    #[test]
    fn allowing_a_site_everywhere_waits_for_another_writer() {
        let dir = folder();
        let path = dir.join("rules.toml");
        fs::write(&path, DEFAULTS).unwrap();
        let other = lock_folder(&dir).unwrap();
        let writer = std::thread::spawn({
            let path = path.clone();
            move || allow_everywhere(&path, "example.org")
        });
        std::thread::sleep(Duration::from_millis(300));
        assert!(!writer.is_finished(), "it waits");
        assert_eq!(fs::read_to_string(&path).unwrap(), DEFAULTS);
        drop(other);
        writer.join().unwrap().unwrap();
        assert_eq!(load(&path).unwrap().sites.every_sandbox, ["debian", "example.org"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn watched_fails_closed_on_stat_errors_like_eloop_and_recovers_after_removal() {
        use std::os::unix::fs::symlink;
        let dir = folder();
        let path = dir.join("rules.toml");
        let mut watched = Watched::at(path.clone());
        // Missing file caches Stamp::Missing and returns defaults.
        assert_eq!(watched.current().unwrap(), Rules::defaults());
        // Replace missing path with a symlink loop (ELOOP).
        let other = dir.join("other.toml");
        symlink(&other, &path).unwrap();
        symlink(&path, &other).unwrap();
        // Must NOT match cached Stamp::Missing and must fail closed.
        assert!(watched.current().is_err(), "ELOOP fails closed");
        // Removing the symlink loop recovers defaults without keeping a stale None cache.
        fs::remove_file(&path).unwrap();
        assert_eq!(watched.current().unwrap(), Rules::defaults());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn allow_everywhere_handles_non_table_sites_canonicalizes_hosts_and_cleans_up_temp_files() {
        let dir = folder();
        let path = dir.join("rules.toml");
        // Valid TOML where [sites] is a string or array instead of a table must not panic.
        for bad in ["sites = \"foo\"\n", "sites = []\n"] {
            fs::write(&path, bad).unwrap();
            let err = allow_everywhere(&path, "example.org").unwrap_err();
            assert!(
                err.to_string().contains("[sites] in the rules file is not a table"),
                "{err}"
            );
            assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "no temp file leaked");
        }
        // Canonicalizes case and trailing dot, and deduplicates against canonical form.
        fs::remove_file(&path).unwrap();
        allow_everywhere(&path, "Example.ORG.").unwrap();
        allow_everywhere(&path, "example.org").unwrap();
        let rules = load(&path).unwrap();
        assert_eq!(rules.sites.every_sandbox, ["debian", "example.org"]);

        // Error during rename cleans up the .new temp file.
        let as_dir = dir.join("dir.toml");
        fs::create_dir(&as_dir).unwrap();
        let meta = fs::metadata(&as_dir).unwrap();
        assert!(write_whole(&as_dir, "x", Some(&meta)).is_err());
        assert!(
            fs::read_dir(&dir)
                .unwrap()
                .all(|entry| !entry.unwrap().file_name().to_string_lossy().ends_with(".new")),
            "temp file cleaned up on rename failure"
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
