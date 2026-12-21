//! The index of past sessions: a SQLite file, `~/.cache/heron/history.db`, only the user can
//! read (prompts are in it). It holds a row per session (`session`), what each spent per
//! model and hour (`spend`), the words of prompts, replies, tool calls, errors and the start of
//! each tool's output for search (`words`), which file counts each Claude Code request
//! (`request`), and how far each file has been read (`source`).
//!
//! A refresh looks at every session file (a `stat` each). One that did not change is passed
//! over; one that grew is read from where the last refresh stopped, up to its last whole
//! line; one that shrank, was replaced or has another header is read again from the start;
//! one that is gone takes its rows with it. What a reader has to remember between two reads
//! of a file (`Facts`) is kept with it, so a window started later goes on from there.
//!
//! Copied history is counted once. Files are read oldest first, and a Claude Code request is
//! counted by the first file read with it: a session continued in a new file starts that file
//! with a copy of its requests, which the new file only notes. When the file that counted a
//! request goes, the files with a copy of it are read again. An OMP fork starts with a copy of
//! its origin's entries, older than its header: they are passed over.
//!
//! One `Index` writes (`refresh`); others may read the same file at the same time.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{BufRead, BufReader, Read, Seek, SeekFrom},
    os::fd::AsRawFd,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Transaction, params, types::Value as Sql};
use serde::{Deserialize, Serialize};

use super::{
    Call, Ending, Event, Harness, MOST_FILE, MOST_LINE, Places, Priced, Session, Snippet, Spend, StartedBy, Usage,
    WordKind, antigravity, argument_words, claude, cut, first_line, local_date, month_start, ms_of, omp, open_plain,
    plans::Plan, plans::Plans, stable_hash, time_of, timeline, whole_lines,
};

/// The shape of the tables. A file with another number was made by another version of
/// Heron: it is emptied and filled again.
const SCHEMA: i64 = 2;

const TABLES: &str = "
CREATE TABLE source (
    path TEXT PRIMARY KEY,
    harness TEXT NOT NULL,
    inode INTEGER NOT NULL,
    size INTEGER NOT NULL,
    mtime_ns INTEGER NOT NULL,
    offset INTEGER NOT NULL,
    head_hash INTEGER NOT NULL,
    session INTEGER,
    state TEXT
);
CREATE TABLE session (
    key INTEGER PRIMARY KEY,
    source TEXT NOT NULL UNIQUE,
    harness TEXT NOT NULL,
    id TEXT NOT NULL,
    parent_source TEXT,
    forked_from TEXT,
    agent_name TEXT,
    title TEXT,
    asked TEXT NOT NULL,
    recap TEXT,
    folder TEXT NOT NULL,
    started INTEGER NOT NULL,
    last INTEGER NOT NULL,
    ended TEXT NOT NULL,
    ended_why TEXT,
    models TEXT NOT NULL,
    steps INTEGER NOT NULL,
    tool_calls INTEGER NOT NULL,
    failed INTEGER NOT NULL,
    context INTEGER,
    started_by TEXT NOT NULL,
    recorded_cost REAL
);
CREATE INDEX session_parent ON session (parent_source);
CREATE INDEX session_last ON session (last);
CREATE TABLE spend (
    session INTEGER NOT NULL,
    hour INTEGER NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    call INTEGER NOT NULL,
    priced INTEGER NOT NULL,
    requests INTEGER NOT NULL,
    input INTEGER NOT NULL,
    output INTEGER NOT NULL,
    reasoning INTEGER NOT NULL,
    cache_read INTEGER NOT NULL,
    cache_write INTEGER NOT NULL,
    cost REAL,
    PRIMARY KEY (session, hour, provider, model, call, priced)
) WITHOUT ROWID;
CREATE INDEX spend_hour ON spend (hour);
CREATE TABLE request (
    id INTEGER NOT NULL,
    session INTEGER NOT NULL,
    counted INTEGER NOT NULL,
    PRIMARY KEY (id, session)
) WITHOUT ROWID;
CREATE INDEX request_session ON request (session);
CREATE VIRTUAL TABLE words USING fts5 (
    body, offset UNINDEXED, kind UNINDEXED, at UNINDEXED,
    content = '', contentless_delete = 1, contentless_unindexed = 1
);
";

/// A word row's id is its session's key in the upper half and a number in the lower, so a
/// session's words go in one range. Number 0 is the title, 1 the recap, which are replaced
/// when they change; the words of the lines start at 2.
const TITLE_WORD: i64 = 0;
const RECAP_WORD: i64 = 1;
const FIRST_WORD: u32 = 2;
/// How much of a prompt or a reply is indexed.
const TEXT_BYTES: usize = 32 * 1024;
/// How much of a tool call's arguments and of its output.
const TOOL_BYTES: usize = 2 * 1024;
/// How much of the first prompt a session row keeps.
const ASKED_BYTES: usize = 4 * 1024;
/// How many of its newest requests a Claude Code file's reader remembers, to count a request
/// written again with more complete usage only once. Its lines come one after the other.
const REQUESTS_KEPT: usize = 64;
/// How much of a file's start is read to see its header.
const HEAD_BYTES: u64 = 64 * 1024;
/// How many sessions a search returns, and how many of the newest hits in each it reads a
/// snippet of from their files.
const FOUND_SESSIONS: usize = 100;
const HITS_KEPT: usize = 50;
const SNIPPETS: usize = 3;
/// How long a read of one of OMP's stores waits while OMP holds it.
const STORE_WAIT: Duration = Duration::from_secs(2);
/// How long anything done to the index waits while another connection holds it.
const INDEX_WAIT: Duration = Duration::from_secs(10);
/// How many times a refresh reads again the files with copies of requests no file counts.
const RECOUNTS: usize = 4;

/// The index, open.
pub struct Index {
    /// In a cell: a search that finds the file damaged makes it anew (`mending`).
    db: RefCell<Connection>,
    lock: PathBuf,
    path: PathBuf,
    /// The file `db` was opened on, as device and inode: another at `path` was made anew since.
    file: Cell<(u64, u64)>,
    /// How it was opened, and is opened again when another made the file anew.
    reopen: fn(&Path) -> Result<Index>,
}

/// How far a refresh is, for a progress line on the first one.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Progress {
    pub files: usize,
    pub of_files: usize,
    pub bytes: u64,
    pub of_bytes: u64,
}

/// What a refresh changed.
#[derive(Clone, PartialEq, Eq, Default, Debug)]
pub struct Changed {
    /// Sessions that are new, were read further, or got another title or recap, by key.
    pub sessions: Vec<i64>,
    /// Sessions whose file is gone, by key.
    pub gone: Vec<i64>,
    /// How much was read.
    pub bytes: u64,
    pub took: Duration,
}

impl Changed {
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty() && self.gone.is_empty()
    }
}

/// Which sessions a list shows. An empty filter lets every session through.
#[derive(Clone, PartialEq, Eq, Default, Debug)]
pub struct Filter {
    pub harness: Option<Harness>,
    pub folder: Option<String>,
    /// Sessions active at or after this time.
    pub since: Option<SystemTime>,
    /// Sessions started before this time.
    pub until: Option<SystemTime>,
}

/// A session with steps that match a search.
#[derive(Clone, PartialEq, Debug)]
pub struct Found {
    pub session: Session,
    /// The matching steps, newest first, then a match in the title or the recap; at most 50.
    pub hits: Vec<Hit>,
}

/// A step that matches a search.
#[derive(Clone, PartialEq, Debug)]
pub struct Hit {
    pub kind: WordKind,
    /// Where its line starts in the session's file: `Step::offset` of the step to open at.
    pub offset: u64,
    pub at: SystemTime,
    /// The words around the match, read from the file; on the newest three hits of a session
    /// (`snippet` reads it for any other).
    pub snippet: Option<Snippet>,
}

/// What the usage is added up by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Group {
    /// Local day and program: a row per program a day, oldest first.
    Day,
    /// `provider/model`.
    Model,
    Folder,
    Provider,
    /// Session, each with its helpers.
    Session,
}

/// What was used in one group, most money first (by day: in the order of the days).
#[derive(Clone, PartialEq, Debug)]
pub struct Spent {
    /// The day (`2026-11-23`, local), `provider/model`, the folder, the provider, or the
    /// session's title.
    pub name: String,
    /// By day: the program.
    pub harness: Option<Harness>,
    /// By session: its key.
    pub session: Option<i64>,
    pub requests: u64,
    pub usage: Usage,
}

/// What a provider's models cost this month, at API prices, and how the provider is paid.
#[derive(Clone, PartialEq, Debug)]
pub struct Bill {
    pub provider: String,
    /// `None` when the plans file does not name the provider.
    pub plan: Option<Plan>,
    pub requests: u64,
    pub usage: Usage,
    /// The first of the month, local midnight.
    pub since: SystemTime,
}

impl Index {
    /// Where the index is kept: `$XDG_CACHE_HOME/heron/history.db`, else `~/.cache/heron/`.
    pub fn default_path() -> Option<PathBuf> {
        let cache = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|folder| folder.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))?;
        Some(cache.join("heron/history.db"))
    }

    /// The index at `path`, made when there is none and made again when it has another shape
    /// or is corrupted.
    pub fn open(path: &Path) -> Result<Index> {
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder).with_context(|| format!("could not make {}", folder.display()))?;
        }
        match Self::open_inner(path) {
            Ok(index) => Ok(index),
            Err(err) if is_corrupt_chain(&err) => {
                // One at a time: a window's reader and its writer open the index at the same
                // moment, and both find it damaged. One that deleted it after the other had
                // made it anew would delete the new one. So whoever comes second finds a
                // whole index here, and deletes nothing.
                let _one = acquire_refresh_lock(&lock_path(path))?;
                if let Ok(index) = Self::open_inner(path) {
                    return Ok(index);
                }
                let _ = fs::remove_file(path);
                let _ = fs::remove_file(sidecar(path, "-wal"));
                let _ = fs::remove_file(sidecar(path, "-shm"));
                Self::open_inner(path)
            }
            Err(err) => Err(err),
        }
    }

    /// Opens an existing index read-only without taking a write lock. Falls back to `Index::open`
    /// if the file does not exist yet, has a different schema version, or is corrupted.
    pub fn open_read_only(path: &Path) -> Result<Self> {
        let mut index = Self::open_reading(path)?;
        index.reopen = Self::open_read_only;
        Ok(index)
    }

    fn open_reading(path: &Path) -> Result<Self> {
        // Known before SQLite opens it: a file made anew in between is then taken for another.
        let Some(file) = identity(path) else {
            return Self::open(path);
        };
        let Ok(db) = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
            return Self::open(path);
        };
        if db.busy_timeout(INDEX_WAIT).is_err() {
            drop(db);
            return Self::open(path);
        }
        match db.pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0)) {
            Ok(version) if version == SCHEMA => Ok(Index {
                db: RefCell::new(db),
                lock: lock_path(path),
                path: path.to_owned(),
                file: Cell::new(file),
                reopen: Self::open_read_only,
            }),
            _ => {
                drop(db);
                Self::open(path)
            }
        }
    }

    /// Whether the file at the index's path is no longer the one it has open: another made it
    /// anew, or it is gone.
    fn moved(&self) -> bool {
        identity(&self.path) != Some(self.file.get())
    }

    /// Takes the connection of `fresh`, opened on the same path.
    fn take(&self, fresh: Index) {
        self.db.replace(fresh.db.into_inner());
        self.file.set(fresh.file.get());
    }

    /// Makes the index anew, once a search or a refresh found it damaged past what `open`
    /// reads. Under the lock and by the rules of `open`: of two that found it so, the second
    /// deletes nothing, as the file at the path is no longer the one it found damaged, but
    /// opens what the first made.
    fn remake(&self) -> Result<()> {
        // Made anew already: opened without the lock, which the other holds for as long as it
        // reads every session again.
        if self.moved() && self.path.exists() {
            self.take((self.reopen)(&self.path)?);
            return Ok(());
        }
        let _one = acquire_refresh_lock(&self.lock)?;
        if !self.moved() {
            let _ = fs::remove_file(&self.path);
            let _ = fs::remove_file(sidecar(&self.path, "-wal"));
            let _ = fs::remove_file(sidecar(&self.path, "-shm"));
        }
        self.take(Self::open_inner(&self.path)?);
        Ok(())
    }

    /// `read` on the index: opened again first when another made it anew, and made anew once
    /// when it is found damaged, then read again.
    fn mending<T>(&self, read: impl Fn() -> Result<T>) -> Result<T> {
        if self.moved() {
            self.take((self.reopen)(&self.path)?);
        }
        match read() {
            Err(err) if is_corrupt_chain(&err) => {
                self.remake()?;
                read()
            }
            done => done,
        }
    }

    fn open_inner(path: &Path) -> Result<Index> {
        // Only the user may read it. SQLite gives its -wal and -shm files the same mode.
        let opened = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(path)
            .with_context(|| format!("could not open {}", path.display()))?;
        // Known before SQLite opens it: a file made anew in between is then taken for another.
        let file = opened.metadata()?;
        drop(opened);
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        let mut db = Connection::open(path).with_context(|| format!("could not open {}", path.display()))?;
        db.busy_timeout(INDEX_WAIT)?;
        db.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get::<_, String>(0))?;
        db.pragma_update(None, "synchronous", "NORMAL")?;
        // A refresh takes the write lock when its transaction begins, where SQLite waits for
        // it. One that began by reading would ask for the lock at its first write, and there
        // SQLite does not wait: it says "database is locked" at once when another connection
        // holds the lock, as one that is being opened does for a moment, just below.
        db.set_transaction_behavior(rusqlite::TransactionBehavior::Immediate);
        let tx = db.transaction()?;
        let version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version != SCHEMA {
            let names = |virtual_tables: bool| -> rusqlite::Result<Vec<String>> {
                let mut tables = tx.prepare(
                    "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'
                     AND (sql LIKE 'CREATE VIRTUAL TABLE%') = ?1",
                )?;
                tables.query_map([virtual_tables], |row| row.get(0))?.collect()
            };
            // A virtual table first: it takes its own tables with it.
            for name in names(true)?.into_iter().chain(names(false)?) {
                tx.execute(&format!("DROP TABLE IF EXISTS \"{}\"", name.replace('"', "\"\"")), [])?;
            }
            tx.execute_batch(TABLES)?;
            tx.pragma_update(None, "user_version", SCHEMA)?;
        }
        tx.commit()?;
        Ok(Index {
            db: RefCell::new(db),
            lock: lock_path(path),
            path: path.to_owned(),
            file: Cell::new((file.dev(), file.ino())),
            reopen: Self::open,
        })
    }

    /// Reads what is new in the session files at `places`. `progress` hears of each file read.
    /// The first refresh reads everything and takes seconds; later ones take milliseconds. An
    /// index found damaged is made anew and read again in full.
    pub fn refresh(&mut self, places: &Places, progress: &mut dyn FnMut(Progress)) -> Result<Changed> {
        match self.refresh_once(places, progress) {
            // After the lock of the refresh is let go: `remake` takes it.
            Err(err) if is_corrupt_chain(&err) => {
                self.remake()?;
                self.refresh_once(places, progress)
            }
            read => read,
        }
    }

    fn refresh_once(&mut self, places: &Places, progress: &mut dyn FnMut(Progress)) -> Result<Changed> {
        let _lock = acquire_refresh_lock(&self.lock)?;
        // Under the lock, so that it is not made anew while this refresh writes.
        if self.moved() {
            self.take(Self::open_inner(&self.path)?);
        }
        let begun = Instant::now();
        let mut changed = Changed::default();
        let mut files = Vec::new();
        let mut walked = Vec::new();
        if let Some(root) = &places.omp_sessions
            && walk_omp(root, &mut files).is_ok()
        {
            walked.push(Harness::Omp.key());
        }
        if let Some(root) = &places.claude_projects
            && walk_claude(root, &mut files).is_ok()
        {
            walked.push(Harness::Claude.key());
        }
        if !places.antigravity_dirs.is_empty() {
            let mut seen_ids = HashSet::new();
            let mut all_ok = true;
            for base in &places.antigravity_dirs {
                let brain = base.join("brain");
                if brain.exists() && walk_antigravity(&brain, &mut seen_ids, &mut files).is_err() {
                    all_ok = false;
                }
            }
            if all_ok {
                walked.push(Harness::Antigravity.key());
            }
        }
        let known = self.known()?;
        let mut seen = HashSet::new();
        let mut work = Vec::new();
        for (path, harness) in files {
            let (Some(text), Ok(about)) = (path.to_str(), fs::metadata(&path)) else {
                continue;
            };
            seen.insert(text.to_owned());
            let old = known.get(text);
            if old.is_some_and(|old| old.size == about.len() as i64 && old.mtime_ns == mtime_ns(&about)) {
                continue;
            }
            work.push((path, harness, about, old.cloned()));
        }
        // Oldest first: a request copied into a later file is counted in the file it was made in.
        work.sort_by_key(|(_, _, about, _)| mtime_ns(about));
        let mut at = Progress {
            of_files: work.len(),
            ..Progress::default()
        };
        at.of_bytes = work
            .iter()
            .map(|(_, _, about, old)| {
                about
                    .len()
                    .saturating_sub(old.as_ref().map_or(0, |old| old.offset as u64))
            })
            .sum();
        let mut new_omp = false;
        let mut ag_touched = false;
        let mut claude_touched = HashSet::new();
        // Whether a file that counted requests was read again or is gone: a copy of one of them
        // may count nowhere now.
        let mut recount = false;
        for (path, harness, about, old) in work {
            let read = self.read_file(&path, harness, &about, old.as_ref())?;
            at.files += 1;
            at.bytes += read.bytes;
            changed.bytes += read.bytes;
            if let Some(key) = read.session {
                changed.sessions.push(key);
                new_omp |= harness == Harness::Omp && read.new;
                ag_touched |= harness == Harness::Antigravity;
                if harness == Harness::Claude {
                    claude_touched.insert(key);
                }
            }
            recount |= !read.kin.is_empty();
            claude_touched.extend(read.kin);
            progress(at);
        }
        let tx = self.db.get_mut().transaction()?;
        for (path, old) in &known {
            if walked.contains(&old.harness.as_str()) && !seen.contains(path) {
                if let Some(key) = old.session {
                    let kin = kin_of(&tx, key)?;
                    recount |= !kin.is_empty();
                    claude_touched.extend(kin);
                }
                if let Some(parent) = forget(&tx, path, old.session)?
                    && let Some(parent) = key_of(&tx, &parent)?
                {
                    claude_touched.insert(parent);
                }
                changed.gone.extend(old.session);
            }
        }
        tx.commit()?;
        if recount {
            self.count_lost_copies(&mut changed, &mut claude_touched)?;
        }
        claude_touched.retain(|key| !changed.gone.contains(key));
        let tx = self.db.get_mut().transaction()?;
        book_other_calls(&tx, &claude_touched)?;
        tx.commit()?;
        let new = !changed.sessions.is_empty();
        if let Some(history) = &places.omp_history {
            self.read_recaps(history, new_omp, &mut changed)?;
        }
        if let Some(workers) = &places.heron_workers {
            self.mark_started_by_heron(workers, new, &mut changed)?;
        }
        for base in &places.antigravity_dirs {
            self.sync_antigravity_metadata(base, ag_touched, &mut changed)?;
        }
        changed.sessions.sort_unstable();
        changed.sessions.dedup();
        changed.took = begun.elapsed();
        Ok(changed)
    }

    /// The sessions `filter` lets through, newest first. Helpers are not among them: they are
    /// listed with their parent (`helpers`), and found by a search.
    pub fn sessions(&self, filter: &Filter) -> Result<Vec<Session>> {
        let (mut conditions, values) = conditions_of(filter);
        conditions.push("p.key IS NULL".to_owned());
        self.mending(|| self.select(&conditions, &values))
    }

    /// One session.
    pub fn session(&self, key: i64) -> Result<Option<Session>> {
        self.mending(|| Ok(self.select(&["s.key = ?".to_owned()], &[Sql::Integer(key)])?.pop()))
    }

    /// The session read from `source`: for an agent on the wall, whose session file Tern names.
    pub fn session_at(&self, source: &Path) -> Result<Option<Session>> {
        let source = [Sql::Text(source.to_string_lossy().into_owned())];
        self.mending(|| Ok(self.select(&["s.source = ?".to_owned()], &source)?.pop()))
    }

    /// The helpers `key` started itself, oldest first.
    pub fn helpers(&self, key: i64) -> Result<Vec<Session>> {
        let mut helpers = self.mending(|| self.select(&["p.key = ?".to_owned()], &[Sql::Integer(key)]))?;
        helpers.sort_by_key(|helper| (helper.started, helper.key));
        Ok(helpers)
    }

    /// Every folder sessions were held in, with how many, the latest used first.
    pub fn folders(&self) -> Result<Vec<(String, u32)>> {
        self.mending(|| {
            let db = self.db.borrow();
            let mut folders = db.prepare_cached(
                "SELECT s.folder, count(*) FROM session s LEFT JOIN session p ON p.source = s.parent_source
                 WHERE p.key IS NULL GROUP BY s.folder ORDER BY max(s.last) DESC",
            )?;
            let folders = folders.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            Ok(folders.collect::<rusqlite::Result<_>>()?)
        })
    }

    /// The sessions with steps whose words match `query`, newest hit first. Words are matched
    /// whole and in any order; one ending in `*` matches words that start with it.
    pub fn search(&self, query: &str, filter: &Filter) -> Result<Vec<Found>> {
        self.mending(|| self.found(query, filter))
    }

    fn found(&self, query: &str, filter: &Filter) -> Result<Vec<Found>> {
        let Some(matching) = fts_query(query) else {
            return Ok(Vec::new());
        };
        // The sessions `filter` lets through, by their newest match, before any are cut. A title
        // or a recap has no time of its own: a match in it is as new as its session.
        let (conditions, mut values) = conditions_of(filter);
        let mut sql = "SELECT s.key FROM (
                 SELECT rowid >> 32 AS key, max(at) AS newest, min(at) = 0 AS untimed FROM words
                 WHERE words MATCH ? GROUP BY rowid >> 32
             ) hit JOIN session s ON s.key = hit.key"
            .to_owned();
        if !conditions.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&conditions.join(" AND "));
        }
        sql.push_str(" ORDER BY CASE WHEN hit.untimed THEN s.last ELSE hit.newest END DESC, s.key DESC LIMIT ?");
        values.insert(0, Sql::Text(matching.clone()));
        values.push(Sql::Integer(FOUND_SESSIONS as i64));
        let db = self.db.borrow();
        let keys: Vec<i64> = db
            .prepare(&sql)?
            .query_map(rusqlite::params_from_iter(values), |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let list = keys.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        let mut sessions: HashMap<i64, Session> = self
            .select(&[format!("s.key IN ({list})")], &[])?
            .into_iter()
            .map(|session| (session.key, session))
            .collect();
        let mut words = db.prepare_cached(
            "SELECT offset, kind, at FROM words WHERE words MATCH ?1 AND rowid BETWEEN ?2 AND ?3
             ORDER BY at DESC LIMIT ?4",
        )?;
        let hit = |row: &rusqlite::Row| -> rusqlite::Result<Hit> {
            Ok(Hit {
                offset: row.get::<_, i64>(0)? as u64,
                kind: WordKind::from_number(row.get(1)?),
                at: time_of(row.get(2)?),
                snippet: None,
            })
        };
        let mut found = Vec::with_capacity(keys.len());
        for key in keys {
            let Some(session) = sessions.remove(&key) else { continue };
            // A match in the title or the recap is kept whatever the number of steps, and comes
            // after them.
            let untimed: Vec<Hit> = words
                .query_map(params![matching, key << 32, (key << 32) | RECAP_WORD, 2], hit)?
                .collect::<rusqlite::Result<_>>()?;
            let (first, last) = ((key << 32) | i64::from(FIRST_WORD), (key << 32) | 0xFFFF_FFFF);
            let room = (HITS_KEPT - untimed.len()) as i64;
            let mut hits: Vec<Hit> = words
                .query_map(params![matching, first, last, room], hit)?
                .collect::<rusqlite::Result<_>>()?;
            hits.extend(untimed);
            for hit in hits.iter_mut().take(SNIPPETS) {
                hit.snippet = timeline::snippet(&session, hit, query);
            }
            found.push(Found { session, hits });
        }
        Ok(found)
    }

    /// What was used from `from` to `to`, added up by `group`. Usage is kept by the hour: the
    /// hours `from` and `to` fall in count whole.
    pub fn usage(&self, group: Group, from: SystemTime, to: SystemTime) -> Result<Vec<Spent>> {
        self.mending(|| self.spent(group, from, to))
    }

    fn spent(&self, group: Group, from: SystemTime, to: SystemTime) -> Result<Vec<Spent>> {
        let by = match group {
            Group::Day => "sp.hour, s.harness",
            Group::Model => "sp.provider, sp.model",
            Group::Folder => "s.folder",
            Group::Provider => "sp.provider",
            Group::Session => "sp.session",
        };
        let sql = format!(
            "SELECT {by}, sp.priced, sum(sp.requests), total(sp.input), total(sp.output), total(sp.reasoning),
                    total(sp.cache_read), total(sp.cache_write), sum(sp.cost)
             FROM spend sp JOIN session s ON s.key = sp.session
             WHERE sp.hour >= ?1 AND sp.hour < ?2 GROUP BY {by}, sp.priced"
        );
        let columns = by.split(',').count();
        let hours = (hour_of(from), hour_of(to) + 1);
        let parents = if group == Group::Session {
            self.parents()?
        } else {
            HashMap::new()
        };
        let mut spent: Vec<Spent> = Vec::new();
        let mut places: HashMap<(String, Option<Harness>, Option<i64>), usize> = HashMap::new();
        let db = self.db.borrow();
        let mut statement = db.prepare(&sql)?;
        let mut rows = statement.query(params![hours.0, hours.1])?;
        while let Some(row) = rows.next()? {
            let (name, harness, session) = match group {
                Group::Day => {
                    let (year, month, day) = local_date(row.get::<_, i64>(0)? * 3600);
                    let harness = Harness::from_key(&row.get::<_, String>(1)?);
                    (format!("{year:04}-{month:02}-{day:02}"), harness, None)
                }
                Group::Model => (
                    format!("{}/{}", row.get::<_, String>(0)?, row.get::<_, String>(1)?),
                    None,
                    None,
                ),
                Group::Folder | Group::Provider => (row.get(0)?, None, None),
                Group::Session => (String::new(), None, Some(root_of(&parents, row.get(0)?))),
            };
            let priced = Priced::from_number(row.get(columns)?);
            let requests = row.get::<_, i64>(columns + 1)?.max(0) as u64;
            let usage = usage_of(row, columns + 2, priced)?;
            let place = *places.entry((name.clone(), harness, session)).or_insert_with(|| {
                spent.push(Spent {
                    name,
                    harness,
                    session,
                    requests: 0,
                    usage: Usage::default(),
                });
                spent.len() - 1
            });
            spent[place].requests += requests;
            spent[place].usage.add(&usage);
        }
        if group == Group::Session {
            let titles = self.titles()?;
            for row in &mut spent {
                row.name = row
                    .session
                    .and_then(|key| titles.get(&key).cloned())
                    .unwrap_or_default();
            }
        }
        if group == Group::Day {
            spent.sort_by(|a, b| (&a.name, a.harness.map(Harness::key)).cmp(&(&b.name, b.harness.map(Harness::key))));
        } else {
            spent.sort_by(|a, b| {
                let cost = |row: &Spent| row.usage.cost.unwrap_or(0.0);
                cost(b)
                    .total_cmp(&cost(a))
                    .then(b.usage.tokens().cmp(&a.usage.tokens()))
            });
        }
        Ok(spent)
    }

    /// What each provider's models cost from the first of this month to `now` at API prices,
    /// beside how the provider is paid: "$1 900 at API prices this month on a $100 plan".
    pub fn month(&self, plans: &Plans, now: SystemTime) -> Result<Vec<Bill>> {
        let since = month_start(now);
        let spent = self.usage(Group::Provider, since, now)?;
        Ok(spent
            .into_iter()
            .map(|spent| Bill {
                plan: plans.of(&spent.name).cloned(),
                provider: spent.name,
                requests: spent.requests,
                usage: spent.usage,
                since,
            })
            .collect())
    }

    /// The sessions that meet all `conditions`, newest first, with what they used.
    fn select(&self, conditions: &[String], values: &[Sql]) -> Result<Vec<Session>> {
        let mut sql = "SELECT s.key, s.harness, s.id, s.source, p.key, s.agent_name, s.title, s.asked, s.recap,
                s.folder, s.started, s.last, s.ended, s.ended_why, s.models, s.steps, s.tool_calls, s.failed,
                s.context, s.started_by
             FROM session s LEFT JOIN session p ON p.source = s.parent_source"
            .to_owned();
        if !conditions.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&conditions.join(" AND "));
        }
        sql.push_str(" ORDER BY s.last DESC, s.key DESC");
        let db = self.db.borrow();
        let mut statement = db.prepare(&sql)?;
        let rows = statement.query_map(rusqlite::params_from_iter(values), |row| {
            let harness: String = row.get(1)?;
            let models: String = row.get(14)?;
            Ok(Session {
                key: row.get(0)?,
                harness: Harness::from_key(&harness).unwrap_or(Harness::Omp),
                id: row.get(2)?,
                source: PathBuf::from(row.get::<_, String>(3)?),
                parent: row.get(4)?,
                agent_name: row.get(5)?,
                title: row.get(6)?,
                asked: row.get(7)?,
                recap: row.get(8)?,
                folder: row.get(9)?,
                started: time_of(row.get(10)?),
                last: time_of(row.get(11)?),
                ended: Ending::from_words(&row.get::<_, String>(12)?, row.get(13)?),
                models: models.lines().map(str::to_owned).collect(),
                steps: row.get(15)?,
                tool_calls: row.get(16)?,
                failed: row.get(17)?,
                context: row.get::<_, Option<i64>>(18)?.map(|tokens| tokens.max(0) as u64),
                usage: Usage::default(),
                helpers: 0,
                with_helpers: Usage::default(),
                started_by: StartedBy::from_word(&row.get::<_, String>(19)?),
            })
        })?;
        let mut sessions = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        if sessions.is_empty() {
            return Ok(sessions);
        }
        // What each session used, and what with its helpers: every session's own usage is added
        // to each of the sessions above it.
        let parents = self.parents()?;
        let mut own: HashMap<i64, Usage> = HashMap::new();
        let mut statement = db.prepare_cached(
            "SELECT session, priced, total(input), total(output), total(reasoning), total(cache_read),
                    total(cache_write), sum(cost)
             FROM spend GROUP BY session, priced",
        )?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let usage = usage_of(row, 2, Priced::from_number(row.get(1)?))?;
            own.entry(row.get(0)?).or_default().add(&usage);
        }
        let mut whole: HashMap<i64, (Usage, u32)> = HashMap::new();
        for &key in parents.keys() {
            let usage = own.get(&key).copied().unwrap_or_default();
            whole.entry(key).or_default().0.add(&usage);
            let mut above = parents.get(&key).copied().flatten();
            for _ in 0..16 {
                let Some(parent) = above else { break };
                let (sum, helpers) = whole.entry(parent).or_default();
                sum.add(&usage);
                *helpers += 1;
                above = parents.get(&parent).copied().flatten();
            }
        }
        for session in &mut sessions {
            session.usage = own.get(&session.key).copied().unwrap_or_default();
            (session.with_helpers, session.helpers) = whole.get(&session.key).copied().unwrap_or_default();
        }
        Ok(sessions)
    }

    /// Each session's parent, by key.
    fn parents(&self) -> Result<HashMap<i64, Option<i64>>> {
        let db = self.db.borrow();
        let mut statement =
            db.prepare_cached("SELECT s.key, p.key FROM session s LEFT JOIN session p ON p.source = s.parent_source")?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Each session's title, or the first line of its first prompt.
    fn titles(&self) -> Result<HashMap<i64, String>> {
        let db = self.db.borrow();
        let mut statement = db.prepare_cached("SELECT key, title, asked FROM session")?;
        let rows = statement.query_map([], |row| {
            let title: Option<String> = row.get(1)?;
            let asked: String = row.get(2)?;
            Ok((row.get(0)?, title.unwrap_or_else(|| first_line(&asked, 80))))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// How far each session file was read.
    fn known(&self) -> Result<HashMap<String, Known>> {
        let db = self.db.borrow();
        let mut statement = db.prepare_cached(
            "SELECT path, harness, inode, size, mtime_ns, offset, head_hash, session FROM source
             WHERE harness IN ('omp', 'claude', 'antigravity')",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get(0)?,
                Known {
                    harness: row.get(1)?,
                    inode: row.get(2)?,
                    size: row.get(3)?,
                    mtime_ns: row.get(4)?,
                    offset: row.get(5)?,
                    head_hash: row.get(6)?,
                    session: row.get(7)?,
                },
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Reads what is new in one file, in a transaction of its own.
    fn read_file(
        &mut self,
        path: &Path,
        harness: Harness,
        about: &fs::Metadata,
        old: Option<&Known>,
    ) -> Result<FileRead> {
        let text = path.to_str().context("a path that is not UTF-8")?;
        // A file gone since the folder was read is taken away by the next refresh. One that is
        // not a plain file of a size a session has is passed over, and looked at again each
        // time.
        let Ok((mut file, _)) = open_plain(path, MOST_FILE) else {
            return Ok(FileRead::default());
        };
        let mut head = Vec::new();
        (&mut file).take(HEAD_BYTES).read_to_end(&mut head)?;
        let mut lines = head.split_inclusive(|&byte| byte == b'\n');
        let first = lines.next().unwrap_or_default();
        let is_title = harness == Harness::Omp && omp::is_title(first);
        let header = match harness {
            Harness::Omp if is_title => lines.next().unwrap_or_default(),
            _ => first,
        };
        if !header.ends_with(b"\n") && (head.len() as u64) < HEAD_BYTES {
            // Not one whole line yet: read once there is.
            return Ok(FileRead::default());
        }
        let head_hash = stable_hash(header);
        let (inode, size, mtime_ns) = (about.ino() as i64, about.len() as i64, mtime_ns(about));
        // OMP copies the files in a session's folder (its advisor) into the folder of a fork made
        // of it, as they are: one older than the session it is now filed under is such a copy.
        let copy =
            harness == Harness::Omp && old.is_none_or(|old| old.session.is_none()) && copied_by_a_fork(path, header);
        if harness == Harness::Omp && (copy || !omp::is_session(&head)) {
            // Another kind of file in OMP's folders, or a copy counted where it was written:
            // passed over until it changes.
            let tx = self.db.get_mut().transaction()?;
            write_source(
                &tx,
                text,
                harness.key(),
                (inode, size, mtime_ns),
                size,
                head_hash,
                None,
                None,
            )?;
            tx.commit()?;
            return Ok(FileRead::default());
        }
        let can_append = old.is_some_and(|old| {
            old.session.is_some()
                && old.inode == inode
                && old.head_hash == head_hash
                && size >= old.size
                && size >= old.offset
                && ends_a_line(&mut file, old.offset)
        });
        // What was read of it before, when only what was added is read now.
        let before = match old {
            Some(old) if can_append => {
                let state: Option<String> = self
                    .db
                    .get_mut()
                    .query_row("SELECT state FROM source WHERE path = ?1", [text], |row| row.get(0))
                    .optional()?
                    .flatten();
                state
                    .and_then(|raw| serde_json::from_str::<Facts>(&raw).ok())
                    .map(|facts| (facts, old))
            }
            _ => None,
        };
        let appending = before.is_some();
        // Before the index is held for writing: a helper's facts are read from a file of its
        // own (`.meta.json`).
        let (mut facts, before) = match before {
            Some((facts, old)) => (facts, Some(old)),
            None => (Facts::new(harness, path), None),
        };
        let tx = self.db.get_mut().transaction()?;
        let (key, start, new, kin) = match before {
            Some(old) => (
                old.session.context("a read file without its session")?,
                old.offset as u64,
                false,
                Vec::new(),
            ),
            None => {
                let existing: Option<i64> = tx
                    .query_row("SELECT key FROM session WHERE source = ?1", [text], |row| row.get(0))
                    .optional()?;
                let mut kin = Vec::new();
                let key = match existing {
                    Some(key) => {
                        kin = kin_of(&tx, key)?;
                        clear(&tx, key)?;
                        key
                    }
                    None => write_session(&tx, text, harness, &facts)?,
                };
                (key, 0, existing.is_none(), kin)
            }
        };
        let claims = Claims { tx: &tx, session: key };
        let mut batch = Batch::default();
        if appending && is_title && first.ends_with(b"\n") {
            // OMP rewrites its first line, the title, in place.
            facts.line(harness, first, 0, &mut batch, &claims)?;
        }
        // Line by line, up to the size it had when its folder was read: what is written to it
        // meanwhile is read the next time.
        file.seek(SeekFrom::Start(start))?;
        let offset = whole_lines((&mut file).take(about.len() - start), start, MOST_LINE, |line, at| {
            facts.line(harness, line, at, &mut batch, &claims)
        })?;
        if facts.agent_name.is_none() && facts.parent.is_some() {
            facts.agent_name = helper_name(path, &facts.id);
        }
        if !appending {
            // Read from the start: the title and recap are those of the file as it is now.
            // OMP's recaps come from its own store, and Antigravity's titles come from
            // `conversation_summaries.db`, not from the transcript file.
            batch.title = harness != Harness::Antigravity;
            batch.recap |= harness == Harness::Claude;
        }
        write_batch(&tx, key, &facts, batch)?;
        write_session(&tx, text, harness, &facts)?;
        let state = serde_json::to_string(&facts)?;
        let stamp = (inode, size, mtime_ns);
        write_source(
            &tx,
            text,
            harness.key(),
            stamp,
            offset as i64,
            head_hash,
            Some(key),
            Some(&state),
        )?;
        tx.commit()?;
        Ok(FileRead {
            session: Some(key),
            new,
            bytes: offset - start,
            kin,
        })
    }

    /// Reads again, from the start, the files with a copy of a Claude Code request no file
    /// counts any more, the file that counted it being gone or no longer holding it: one of
    /// them counts it now. The oldest is read first.
    fn count_lost_copies(&mut self, changed: &mut Changed, touched: &mut HashSet<i64>) -> Result<()> {
        for _ in 0..RECOUNTS {
            let lost: Vec<(String, i64)> = self
                .db
                .get_mut()
                .prepare_cached(
                    "SELECT src.path, s.key FROM session s JOIN source src ON src.session = s.key
                     WHERE s.key IN (
                         SELECT copy.session FROM request copy WHERE NOT copy.counted AND NOT EXISTS (
                             SELECT 1 FROM request other WHERE other.id = copy.id AND other.counted))
                     ORDER BY s.last, s.key",
                )?
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            if lost.is_empty() {
                break;
            }
            for (path, key) in lost {
                let path = PathBuf::from(path);
                let Ok(about) = fs::metadata(&path) else { continue };
                let read = self.read_file(&path, Harness::Claude, &about, None)?;
                changed.bytes += read.bytes;
                changed.sessions.extend(read.session);
                touched.insert(key);
                touched.extend(read.kin);
            }
        }
        Ok(())
    }

    /// Puts OMP's recaps (`session_recaps` in its `history.db`) on its sessions, when the
    /// store changed since the last time or new sessions came. Recaps are a nicety: a store
    /// that cannot be read (made by another version of OMP, damaged, held by OMP too long) is
    /// told of and passed over, to be tried again when it changes or new sessions come.
    fn read_recaps(&mut self, file: &Path, new_sessions: bool, changed: &mut Changed) -> Result<()> {
        let Some(stamp) = stamp(&[file.to_owned(), PathBuf::from(format!("{}-wal", file.display()))]) else {
            return Ok(());
        };
        let text = file.to_string_lossy().into_owned();
        if !new_sessions && self.stamp_of(&text)? == Some(stamp) {
            return Ok(());
        }
        let recaps = recaps_in(file).unwrap_or_else(|error| {
            eprintln!("heron: could not read OMP's recaps: {error:#}");
            HashMap::new()
        });
        let tx = self.db.get_mut().transaction()?;
        {
            let mut put = tx.prepare_cached(
                "UPDATE session SET recap = ?2 WHERE harness = 'omp' AND id = ?1 AND recap IS NOT ?2 RETURNING key",
            )?;
            for (id, recap) in &recaps {
                let keys = put.query_map(params![id, recap], |row| row.get::<_, i64>(0))?;
                for key in keys {
                    let key = key?;
                    replace_word(&tx, key, RECAP_WORD, WordKind::Recap, Some(recap))?;
                    changed.sessions.push(key);
                }
            }
        }
        write_source(&tx, &text, "recaps", (0, stamp.0, stamp.1), 0, 0, None, None)?;
        tx.commit()?;
        Ok(())
    }

    /// Marks the sessions of agents Heron started, as their keepers' reports name them.
    fn mark_started_by_heron(&mut self, folder: &Path, new_sessions: bool, changed: &mut Changed) -> Result<()> {
        let Some(stamp) = stamp(&[folder.to_owned()]) else {
            return Ok(());
        };
        let text = folder.to_string_lossy().into_owned();
        if !new_sessions && self.stamp_of(&text)? == Some(stamp) {
            return Ok(());
        }
        #[derive(Deserialize)]
        struct Report {
            session_file: Option<String>,
        }
        let reports = fs::read_dir(folder).into_iter().flatten().flatten();
        let files: Vec<String> = reports
            .filter(|entry| entry.path().extension().is_some_and(|extension| extension == "json"))
            .filter_map(|entry| {
                serde_json::from_slice::<Report>(&fs::read(entry.path()).ok()?)
                    .ok()?
                    .session_file
            })
            .collect();
        let tx = self.db.get_mut().transaction()?;
        {
            let mut mark = tx.prepare_cached(
                "UPDATE session SET started_by = 'heron' WHERE source = ?1 AND started_by = 'you' RETURNING key",
            )?;
            for file in &files {
                for key in mark.query_map([file], |row| row.get::<_, i64>(0))? {
                    changed.sessions.push(key?);
                }
            }
        }
        write_source(&tx, &text, "workers", (0, stamp.0, stamp.1), 0, 0, None, None)?;
        tx.commit()?;
        Ok(())
    }

    /// Syncs titles, workspace folders, subagent parent links, and idle completion status
    /// from an Antigravity directory's `conversation_summaries.db` strictly read-only.
    fn sync_antigravity_metadata(&mut self, base: &Path, touched: bool, changed: &mut Changed) -> Result<()> {
        let db_path = base.join("conversation_summaries.db");
        let Some(stamp) = stamp(&[db_path.clone(), sidecar(&db_path, "-wal")]) else {
            return Ok(());
        };
        let text = db_path.to_string_lossy().into_owned();
        if !touched && self.stamp_of(&text)? == Some(stamp) {
            return Ok(());
        }
        let metadata = match antigravity::read_metadata(base) {
            Ok(meta) => meta,
            Err(error) => {
                eprintln!("heron: could not read Antigravity's summaries: {error:#}");
                return Ok(());
            }
        };
        struct Row {
            key: i64,
            title: Option<String>,
            folder: String,
            parent: Option<String>,
            agent: Option<String>,
            started_by: String,
            ended: String,
        }
        let tx = self.db.get_mut().transaction()?;
        {
            let mut find = tx.prepare_cached(
                "SELECT key, title, folder, parent_source, agent_name, started_by, ended
                 FROM session WHERE harness = 'antigravity' AND source = ?1",
            )?;
            let mut update = tx.prepare_cached(
                "UPDATE session
                 SET title = ?2, folder = ?3, parent_source = ?4, agent_name = ?5,
                     started_by = ?6, ended = ?7
                 WHERE key = ?1",
            )?;
            for (id, meta) in &metadata {
                let source = antigravity::transcript_in(base, id);
                let source_str = source.to_string_lossy();
                let current = find
                    .query_row([source_str.as_ref()], |row| {
                        Ok(Row {
                            key: row.get(0)?,
                            title: row.get(1)?,
                            folder: row.get(2)?,
                            parent: row.get(3)?,
                            agent: row.get(4)?,
                            started_by: row.get(5)?,
                            ended: row.get(6)?,
                        })
                    })
                    .optional()?;
                let Some(cur) = current else {
                    continue;
                };
                let new_title = meta.title.clone().or_else(|| cur.title.clone());
                let new_folder = meta.folder.clone().unwrap_or_else(|| cur.folder.clone());
                let new_parent = meta
                    .parent_id
                    .as_deref()
                    .map(|pid| antigravity::transcript_in(base, pid).to_string_lossy().into_owned())
                    .or_else(|| cur.parent.clone());
                let new_agent = meta.agent_name.clone().or_else(|| cur.agent.clone());
                let new_started_by = if new_parent.is_some() && cur.started_by == "you" {
                    "agent".to_owned()
                } else {
                    cur.started_by.clone()
                };
                let new_ended = if meta.ended_normally && cur.ended == "open" {
                    "normally".to_owned()
                } else {
                    cur.ended.clone()
                };
                if new_title != cur.title
                    || new_folder != cur.folder
                    || new_parent != cur.parent
                    || new_agent != cur.agent
                    || new_started_by != cur.started_by
                    || new_ended != cur.ended
                {
                    update.execute(params![
                        cur.key,
                        new_title,
                        new_folder,
                        new_parent,
                        new_agent,
                        new_started_by,
                        new_ended
                    ])?;
                    if new_title != cur.title {
                        replace_word(&tx, cur.key, TITLE_WORD, WordKind::Title, new_title.as_deref())?;
                    }
                    changed.sessions.push(cur.key);
                }
            }
        }
        write_source(&tx, &text, "antigravity_meta", (0, stamp.0, stamp.1), 0, 0, None, None)?;
        tx.commit()?;
        Ok(())
    }

    /// The size and change time last seen of a store that is not a session file.
    fn stamp_of(&self, path: &str) -> Result<Option<(i64, i64)>> {
        Ok(self
            .db
            .borrow()
            .query_row("SELECT size, mtime_ns FROM source WHERE path = ?1", [path], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()?)
    }
}

/// What the index knows of a session file.
#[derive(Clone, Debug)]
struct Known {
    harness: String,
    inode: i64,
    size: i64,
    mtime_ns: i64,
    offset: i64,
    head_hash: i64,
    session: Option<i64>,
}

/// What reading a file did.
#[derive(Default)]
struct FileRead {
    session: Option<i64>,
    new: bool,
    bytes: u64,
    /// Read again from the start: the sessions that share a Claude Code request with it.
    kin: Vec<i64>,
}

/// What the index knows of a session while reading its file, kept with the file between reads.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Facts {
    id: String,
    /// The parent session's file.
    parent: Option<String>,
    /// A fork's origin, by id.
    forked_from: Option<String>,
    /// A fork's lines older than this are its origin's, copied (Unix milliseconds).
    copied_before: Option<i64>,
    agent_name: Option<String>,
    title: Option<String>,
    title_strong: bool,
    asked: String,
    recap: Option<String>,
    folder: String,
    started: Option<i64>,
    last: Option<i64>,
    ended: Ending,
    /// Requests per model.
    models: Vec<(String, u32)>,
    steps: u32,
    tool_calls: u32,
    failed: u32,
    context: Option<u64>,
    started_by: StartedBy,
    recorded_cost: Option<f64>,
    /// The number of the next word row.
    words: u32,
    /// Claude Code: the newest requests as they were booked.
    requests: Vec<Booked>,
}

#[derive(Serialize, Deserialize)]
struct Booked {
    request: String,
    spend: Spend,
    /// Whether it counts here, not in the file it was copied from.
    counted: bool,
}

/// Which file counts each Claude Code request: the first that was read with it. A session
/// continued in a new file starts that file with a copy of its requests; the copies are noted
/// in `request`, not counted.
struct Claims<'a> {
    tx: &'a Transaction<'a>,
    session: i64,
}

impl Claims<'_> {
    /// Whether `request` counts in this session's file: no file counts it yet.
    fn claim(&self, request: &str) -> Result<bool> {
        let id = stable_hash(request.as_bytes());
        let counted = self
            .tx
            .prepare_cached("SELECT 1 FROM request WHERE id = ?1 AND counted")?
            .query_row([id], |_| Ok(()))
            .optional()?
            .is_none();
        self.tx
            .prepare_cached("INSERT OR IGNORE INTO request (id, session, counted) VALUES (?1, ?2, ?3)")?
            .execute(params![id, self.session, counted])?;
        Ok(counted)
    }
}

/// What a run of lines adds to the index.
#[derive(Default)]
struct Batch {
    spend: HashMap<(i64, String, String, Call, Priced), Sum>,
    words: Vec<(u32, WordKind, u64, i64, String)>,
    title: bool,
    recap: bool,
}

#[derive(Default)]
struct Sum {
    requests: i64,
    tokens: super::Tokens,
    cost: Option<f64>,
}

impl Batch {
    fn add(&mut self, spend: &Spend, requests: i64) {
        let hour = spend.at.div_euclid(3_600_000);
        let key = (
            hour,
            spend.provider.clone(),
            spend.model.clone(),
            spend.call,
            spend.priced,
        );
        let sum = self.spend.entry(key).or_default();
        sum.requests += requests;
        // A file can claim any count: a sum stops at the most an integer holds, not past it.
        let tokens = &mut sum.tokens;
        tokens.input = tokens.input.saturating_add(spend.tokens.input);
        tokens.output = tokens.output.saturating_add(spend.tokens.output);
        tokens.reasoning = tokens.reasoning.saturating_add(spend.tokens.reasoning);
        tokens.cache_read = tokens.cache_read.saturating_add(spend.tokens.cache_read);
        tokens.cache_write = tokens.cache_write.saturating_add(spend.tokens.cache_write);
        sum.cost = add_cost(sum.cost, spend.cost);
    }
}

impl Facts {
    fn new(harness: Harness, path: &Path) -> Facts {
        let mut facts = Facts {
            words: FIRST_WORD,
            ..Facts::default()
        };
        if harness == Harness::Claude {
            facts.id = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default();
            if let Some(parent) = claude::parent_of(path) {
                facts.parent = Some(parent.to_string_lossy().into_owned());
                facts.started_by = StartedBy::Agent;
                let meta = claude::meta_of(path);
                facts.agent_name = meta.agent_type;
                if let Some(description) = meta.description {
                    facts.title = Some(description);
                    facts.title_strong = true;
                }
            }
        } else if harness == Harness::Antigravity {
            facts.id = antigravity::id_of(path).unwrap_or_default();
        } else if let Some(session) = omp::folder_session(path) {
            // A file in a session's folder is its helper or its advisor, whether or not its
            // header names the session.
            facts.parent = Some(session.to_string_lossy().into_owned());
            facts.started_by = StartedBy::Agent;
        }
        facts
    }

    /// Takes in one line of the file, which starts at `offset`.
    fn line(&mut self, harness: Harness, line: &[u8], offset: u64, batch: &mut Batch, claims: &Claims) -> Result<()> {
        let mut events = Vec::new();
        let at = harness.events(line, &mut events);
        let at = at.filter(|&at| at > 0);
        if let (Some(at), Some(copied)) = (at, self.copied_before)
            && at < copied
        {
            // Its origin's, copied into a fork: counted in the origin.
            return Ok(());
        }
        if let Some(at) = at {
            self.started = Some(self.started.map_or(at, |started| started.min(at)));
            self.last = Some(self.last.map_or(at, |last| last.max(at)));
        }
        let at = at.or(self.last).unwrap_or(0);
        for event in events {
            self.take(event, at, offset, batch, claims)?;
        }
        Ok(())
    }

    fn take(&mut self, event: Event, at: i64, offset: u64, batch: &mut Batch, claims: &Claims) -> Result<()> {
        if event.is_step() && !matches!(event, Event::Exit(_)) {
            self.steps += 1;
            self.ended = Ending::Open;
        }
        match event {
            Event::Header { id, folder, parent } => {
                self.id = id.into_owned();
                self.folder = folder.into_owned();
                match parent {
                    Some(origin) if omp::is_session_id(&origin) => {
                        // A fork: you made it, and it begins at its header.
                        self.forked_from = Some(origin.into_owned());
                        self.copied_before = Some(at).filter(|&at| at > 0);
                    }
                    Some(parent) => {
                        self.parent = Some(parent.into_owned());
                        self.started_by = StartedBy::Agent;
                    }
                    None => {}
                }
            }
            Event::Folder(folder) => {
                if self.folder.is_empty() {
                    self.folder = folder.into_owned();
                }
            }
            Event::Title { text, strong } => {
                if strong || !self.title_strong {
                    batch.title |= self.title.as_ref() != Some(&text);
                    self.title = Some(text);
                    self.title_strong |= strong;
                }
            }
            Event::Asked { by, text } => {
                if self.asked.is_empty() {
                    self.asked = cut(&text, ASKED_BYTES).to_owned();
                    if by == super::Asker::Agent && self.started_by == StartedBy::You {
                        self.started_by = StartedBy::Agent;
                    }
                }
                self.word(batch, WordKind::Asked, offset, at, cut(&text, TEXT_BYTES));
            }
            Event::Thought(_) | Event::Started { .. } | Event::Model(_) | Event::Compacted => {}
            Event::Said(text) => self.word(batch, WordKind::Said, offset, at, cut(&text, TEXT_BYTES)),
            Event::Call { arguments, .. } => {
                self.tool_calls += 1;
                self.word(
                    batch,
                    WordKind::Tool,
                    offset,
                    at,
                    &argument_words(&arguments, TOOL_BYTES),
                );
            }
            Event::Result { ok, output, .. } => {
                if !ok {
                    self.failed += 1;
                }
                let mut text = String::new();
                for part in &output {
                    if text.len() >= TOOL_BYTES {
                        break;
                    }
                    text.push_str(cut(part, TOOL_BYTES - text.len()));
                    text.push('\n');
                }
                let kind = if ok { WordKind::Output } else { WordKind::Failed };
                self.word(batch, kind, offset, at, &text);
            }
            Event::Spend(mut spend) => {
                if spend.at == 0 {
                    spend.at = at;
                }
                self.spend(spend, batch, claims)?;
            }
            Event::Context(tokens) => self.context = Some(tokens),
            Event::Exit(ending) => {
                if self.ended != ending {
                    self.steps += 1;
                }
                self.ended = ending;
            }
            Event::Failed(error) => {
                self.failed += 1;
                self.word(batch, WordKind::Failed, offset, at, &error);
                self.ended = Ending::Error(error);
            }
            Event::Recap(text) => {
                batch.recap |= self.recap.as_ref() != Some(&text);
                self.recap = Some(text);
            }
            Event::CostTotal(total) => self.recorded_cost = Some(total),
        }
        Ok(())
    }

    fn word(&mut self, batch: &mut Batch, kind: WordKind, offset: u64, at: i64, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        batch.words.push((self.words, kind, offset, at, text.to_owned()));
        self.words += 1;
    }

    /// Books a request's spend. A Claude Code request written again with more complete usage
    /// books only the difference; one written again with the same or less books nothing; one
    /// another file counts (it was copied from there) books nothing.
    fn spend(&mut self, spend: Spend, batch: &mut Batch, claims: &Claims) -> Result<()> {
        if let Some(request) = &spend.request {
            if let Some(booked) = self.requests.iter_mut().find(|booked| &booked.request == request) {
                if booked.counted && spend.tokens.total() > booked.spend.tokens.total() {
                    let difference = Spend {
                        at: booked.spend.at,
                        tokens: spend.tokens.minus(&booked.spend.tokens),
                        cost: add_cost(spend.cost, booked.spend.cost.map(|cost| -cost)),
                        ..spend.clone()
                    };
                    batch.add(&difference, 0);
                    booked.spend = spend;
                }
                return Ok(());
            }
            let counted = claims.claim(request)?;
            self.requests.push(Booked {
                request: request.clone(),
                spend: spend.clone(),
                counted,
            });
            if self.requests.len() > REQUESTS_KEPT {
                self.requests.remove(0);
            }
            if !counted {
                return Ok(());
            }
        }
        if spend.call == Call::Message {
            match self.models.iter_mut().find(|(model, _)| *model == spend.model) {
                Some((_, count)) => *count += 1,
                None => self.models.push((spend.model.clone(), 1)),
            }
        }
        batch.add(&spend, 1);
        Ok(())
    }
}

fn add_cost(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (None, None) => None,
        (a, b) => Some(a.unwrap_or(0.0) + b.unwrap_or(0.0)),
    }
}

/// Adds a session's spend and words, and its new title and recap.
fn write_batch(tx: &Transaction, key: i64, facts: &Facts, batch: Batch) -> Result<()> {
    let mut spend = tx.prepare_cached(
        "INSERT INTO spend (session, hour, provider, model, call, priced, requests, input, output, reasoning,
                            cache_read, cache_write, cost)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
         ON CONFLICT (session, hour, provider, model, call, priced) DO UPDATE SET
            requests = requests + excluded.requests, input = input + excluded.input,
            output = output + excluded.output, reasoning = reasoning + excluded.reasoning,
            cache_read = cache_read + excluded.cache_read, cache_write = cache_write + excluded.cache_write,
            cost = CASE WHEN cost IS NULL AND excluded.cost IS NULL THEN NULL
                        ELSE ifnull(cost, 0) + ifnull(excluded.cost, 0) END",
    )?;
    for ((hour, provider, model, call, priced), sum) in batch.spend {
        let tokens = sum.tokens;
        spend.execute(params![
            key,
            hour,
            provider,
            model,
            call.number(),
            priced.number(),
            sum.requests,
            tokens.input,
            tokens.output,
            tokens.reasoning,
            tokens.cache_read,
            tokens.cache_write,
            sum.cost
        ])?;
    }
    let mut word =
        tx.prepare_cached("INSERT INTO words (rowid, body, offset, kind, at) VALUES (?1, ?2, ?3, ?4, ?5)")?;
    for (number, kind, offset, at, body) in batch.words {
        word.execute(params![
            (key << 32) | i64::from(number),
            body,
            offset as i64,
            kind.number(),
            at
        ])?;
    }
    if batch.title {
        replace_word(tx, key, TITLE_WORD, WordKind::Title, facts.title.as_deref())?;
    }
    if batch.recap {
        replace_word(tx, key, RECAP_WORD, WordKind::Recap, facts.recap.as_deref())?;
    }
    Ok(())
}

fn replace_word(tx: &Transaction, key: i64, number: i64, kind: WordKind, body: Option<&str>) -> Result<()> {
    let rowid = (key << 32) | number;
    tx.prepare_cached("DELETE FROM words WHERE rowid = ?1")?
        .execute([rowid])?;
    if let Some(body) = body {
        tx.prepare_cached("INSERT INTO words (rowid, body, offset, kind, at) VALUES (?1, ?2, 0, ?3, 0)")?
            .execute(params![rowid, body, kind.number()])?;
    }
    Ok(())
}

/// Writes a session's row, made or brought up to date, and returns its key. A recap from
/// OMP's store and "started by Heron" stay as they are: they do not come from the file.
fn write_session(tx: &Transaction, source: &str, harness: Harness, facts: &Facts) -> Result<i64> {
    let mut models: Vec<&(String, u32)> = facts.models.iter().collect();
    models.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    let models: Vec<&str> = models.iter().map(|(model, _)| model.as_str()).collect();
    let (ended, why) = facts.ended.words();
    let started = facts.started.or(facts.last).unwrap_or(0);
    let mut statement = tx.prepare_cached(
        "INSERT INTO session (source, harness, id, parent_source, agent_name, title, asked, recap, folder, started,
                              last, ended, ended_why, models, steps, tool_calls, failed, context, started_by,
                              recorded_cost, forked_from)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21)
         ON CONFLICT (source) DO UPDATE SET
            harness = excluded.harness, id = excluded.id,
            parent_source = CASE WHEN excluded.harness = 'antigravity' THEN coalesce(excluded.parent_source, parent_source)
                                 ELSE excluded.parent_source END,
            agent_name = CASE WHEN excluded.harness = 'antigravity' THEN coalesce(excluded.agent_name, agent_name)
                              ELSE excluded.agent_name END,
            title = CASE WHEN excluded.harness = 'antigravity' THEN coalesce(excluded.title, title)
                         ELSE excluded.title END,
            asked = excluded.asked,
            recap = CASE WHEN excluded.harness = 'claude' THEN excluded.recap ELSE recap END,
            folder = CASE WHEN excluded.harness = 'antigravity' AND excluded.folder = '' THEN folder
                          ELSE excluded.folder END,
            started = excluded.started,
            last = excluded.last, ended = excluded.ended, ended_why = excluded.ended_why, models = excluded.models,
            steps = excluded.steps, tool_calls = excluded.tool_calls, failed = excluded.failed,
            context = excluded.context,
            started_by = CASE WHEN started_by = 'heron' THEN started_by
                              WHEN excluded.harness = 'antigravity' AND started_by = 'agent' THEN started_by
                              ELSE excluded.started_by END,
            recorded_cost = excluded.recorded_cost, forked_from = excluded.forked_from
         RETURNING key",
    )?;
    let key = statement.query_row(
        params![
            source,
            harness.key(),
            facts.id,
            facts.parent,
            facts.agent_name,
            facts.title,
            facts.asked,
            facts.recap,
            facts.folder,
            started,
            facts.last.unwrap_or(started),
            ended,
            why,
            models.join("\n"),
            facts.steps,
            facts.tool_calls,
            facts.failed,
            facts.context.map(|tokens| tokens as i64),
            facts.started_by.word(),
            facts.recorded_cost,
            facts.forked_from
        ],
        |row| row.get(0),
    )?;
    Ok(key)
}

#[allow(clippy::too_many_arguments)]
fn write_source(
    tx: &Transaction,
    path: &str,
    harness: &str,
    (inode, size, mtime_ns): (i64, i64, i64),
    offset: i64,
    head_hash: i64,
    session: Option<i64>,
    state: Option<&str>,
) -> Result<()> {
    tx.prepare_cached(
        "INSERT OR REPLACE INTO source (path, harness, inode, size, mtime_ns, offset, head_hash, session, state)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
    )?
    .execute(params![
        path, harness, inode, size, mtime_ns, offset, head_hash, session, state
    ])?;
    Ok(())
}

/// Takes away what was read of a session before its file is read again from the start; its
/// title and recap stay until they change.
fn clear(tx: &Transaction, key: i64) -> Result<()> {
    tx.prepare_cached("DELETE FROM spend WHERE session = ?1")?
        .execute([key])?;
    tx.prepare_cached("DELETE FROM request WHERE session = ?1")?
        .execute([key])?;
    tx.prepare_cached("DELETE FROM words WHERE rowid BETWEEN ?1 AND ?2")?
        .execute([(key << 32) + i64::from(FIRST_WORD), (key << 32) | 0xFFFF_FFFF])?;
    Ok(())
}

/// Takes away a file that is gone, and its session. Returns the file of the session's parent.
fn forget(tx: &Transaction, path: &str, session: Option<i64>) -> Result<Option<String>> {
    let mut parent = None;
    if let Some(key) = session {
        parent = tx
            .query_row("SELECT parent_source FROM session WHERE key = ?1", [key], |row| {
                row.get(0)
            })
            .optional()?
            .flatten();
        clear(tx, key)?;
        tx.execute(
            "DELETE FROM words WHERE rowid BETWEEN ?1 AND ?2",
            [key << 32, (key << 32) + 1],
        )?;
        tx.execute("DELETE FROM session WHERE key = ?1", [key])?;
    }
    tx.execute("DELETE FROM source WHERE path = ?1", [path])?;
    Ok(parent)
}

fn key_of(tx: &Transaction, source: &str) -> Result<Option<i64>> {
    Ok(tx
        .query_row("SELECT key FROM session WHERE source = ?1", [source], |row| row.get(0))
        .optional()?)
}

/// The sessions that share a Claude Code request with `key`: the one it was continued from,
/// and the one it was continued in.
fn kin_of(tx: &Transaction, key: i64) -> Result<Vec<i64>> {
    let mut kin = tx.prepare_cached(
        "SELECT DISTINCT other.session FROM request own
         JOIN request other ON other.id = own.id AND other.session != own.session
         WHERE own.session = ?1",
    )?;
    let kin = kin.query_map([key], |row| row.get(0))?;
    Ok(kin.collect::<rusqlite::Result<_>>()?)
}

fn top_of(tx: &Transaction, key: i64) -> Result<Option<i64>> {
    Ok(tx
        .query_row(
            "SELECT ifnull(p.key, s.key) FROM session s LEFT JOIN session p ON p.source = s.parent_source
             WHERE s.key = ?1",
            [key],
            |row| row.get(0),
        )
        .optional()?)
}

/// Books the gap between Claude Code's own total of a session (its helpers' included) and
/// what its transcripts add up to as "other calls" on its main model and last hour, so sums
/// agree with the total. A session continued from another file carries that file's total in
/// its own, which is taken off: the earlier file books it. `touched` are sessions whose files
/// were read; their top sessions, and the sessions those continue or are continued in, are
/// booked again.
fn book_other_calls(tx: &Transaction, touched: &HashSet<i64>) -> Result<()> {
    let mut tops = HashSet::new();
    for &key in touched {
        tops.extend(top_of(tx, key)?);
    }
    for top in tops.clone() {
        for kin in kin_of(tx, top)? {
            tops.extend(top_of(tx, kin)?);
        }
    }
    for top in tops {
        tx.prepare_cached("DELETE FROM spend WHERE session = ?1 AND call = ?2")?
            .execute(params![top, Call::Other.number()])?;
        let (total, last, models): (Option<f64>, i64, String) = tx.query_row(
            "SELECT recorded_cost, last, models FROM session WHERE key = ?1",
            [top],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let Some(total) = total else { continue };
        // The session it was continued from: of those it shares a request with, the last one
        // to end before it.
        let carried: f64 = tx
            .prepare_cached(
                "SELECT s.recorded_cost FROM request own
                 JOIN request other ON other.id = own.id AND other.session != own.session
                 JOIN session s ON s.key = other.session
                 WHERE own.session = ?1 AND s.last < ?2 ORDER BY s.last DESC LIMIT 1",
            )?
            .query_row(params![top, last], |row| row.get::<_, Option<f64>>(0))
            .optional()?
            .flatten()
            .unwrap_or(0.0);
        let transcripts: f64 = tx
            .prepare_cached(&format!(
                "{TREE} SELECT total(cost) FROM spend WHERE call != ?2 AND session IN (SELECT key FROM tree)"
            ))?
            .query_row(params![top, Call::Other.number()], |row| row.get(0))?;
        let gap = total - carried - transcripts;
        if gap.abs() < 0.0005 {
            continue;
        }
        // A session whose helpers did all the work has no model of its own: theirs, then.
        let model = match models.lines().next() {
            Some(model) => model.to_owned(),
            None => tx
                .prepare_cached(&format!(
                    "{TREE} SELECT model FROM spend WHERE call = ?2 AND session IN (SELECT key FROM tree)
                     GROUP BY model ORDER BY sum(requests) DESC LIMIT 1"
                ))?
                .query_row(params![top, Call::Message.number()], |row| row.get(0))
                .optional()?
                .unwrap_or_else(|| "other calls".to_owned()),
        };
        tx.prepare_cached(
            "INSERT INTO spend (session, hour, provider, model, call, priced, requests, input, output, reasoning,
                                cache_read, cache_write, cost)
             VALUES (?1, ?2, 'anthropic', ?3, ?4, ?5, 0, 0, 0, 0, 0, 0, ?6)",
        )?
        .execute(params![
            top,
            last.div_euclid(3_600_000),
            model,
            Call::Other.number(),
            Priced::Recorded.number(),
            gap
        ])?;
    }
    Ok(())
}

/// The session `?1` and every session below it, as `tree (key, source)`.
const TREE: &str = "WITH RECURSIVE tree (key, source) AS (
    SELECT key, source FROM session WHERE key = ?1
    UNION SELECT s.key, s.source FROM session s JOIN tree ON s.parent_source = tree.source)";

/// The session files under OMP's `sessions` folder: `<folder>/<time>_<id>.jsonl`, and the
/// files of its helpers and its advisor in the folder of the same name beside each, nested.
/// Its `local` (spilled output) and `blobs` folders and the files of deeds (`changes.jsonl`)
/// are not sessions.
fn walk_omp(folder: &Path, files: &mut Vec<(PathBuf, Harness)>) -> std::io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let Ok(entry) = entry else { continue };
        let Ok(kind) = entry.file_type() else { continue };
        let name = entry.file_name();
        if kind.is_dir() {
            if name != "local" && name != "blobs" {
                let _ = walk_omp(&entry.path(), files);
            }
        } else if kind.is_file() && name != "changes.jsonl" && name.to_string_lossy().ends_with(".jsonl") {
            files.push((entry.path(), Harness::Omp));
        }
    }
    Ok(())
}

/// Whether an OMP file in a session's folder is older than that session. OMP copies the files
/// in a session's folder (its advisor) into the folder of a fork made of it, as they are.
fn copied_by_a_fork(path: &Path, header: &[u8]) -> bool {
    let Some(session) = omp::folder_session(path) else {
        return false;
    };
    let Ok((file, _)) = open_plain(&session, MOST_FILE) else {
        return false;
    };
    let mut head = Vec::new();
    let mut reader = BufReader::new(file.take(HEAD_BYTES));
    for _ in 0..2 {
        if reader.read_until(b'\n', &mut head).is_err() {
            return false;
        }
    }
    match (omp::header_time(header), omp::header_time(&head)) {
        (Some(own), Some(session)) => own < session,
        _ => false,
    }
}

/// A helper's name, from its file's: OMP's `AuditApp.jsonl` is AuditApp, its advisor's
/// `__advisor.jsonl` is advisor. A file named like a session's own (`<time>_<id>.jsonl`: a
/// fork filed in a session's folder) gives none.
fn helper_name(path: &Path, id: &str) -> Option<String> {
    let name = path.file_stem()?.to_str()?.trim_start_matches('_');
    let own = !id.is_empty() && name.strip_suffix(id).is_some_and(|time| time.ends_with('_'));
    (!name.is_empty() && !own).then(|| name.to_owned())
}

/// Claude Code's session files: `<folder>/<id>.jsonl`, and its helpers'
/// `<folder>/<id>/subagents/**/agent-*.jsonl`.
fn walk_claude(root: &Path, files: &mut Vec<(PathBuf, Harness)>) -> std::io::Result<()> {
    fn helpers(folder: &Path, files: &mut Vec<(PathBuf, Harness)>) {
        for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
            let Ok(kind) = entry.file_type() else { continue };
            let name = entry.file_name().to_string_lossy().into_owned();
            if kind.is_dir() {
                helpers(&entry.path(), files);
            } else if kind.is_file() && name.starts_with("agent-") && name.ends_with(".jsonl") {
                files.push((entry.path(), Harness::Claude));
            }
        }
    }
    for project in fs::read_dir(root)? {
        let Ok(project) = project else { continue };
        for entry in fs::read_dir(project.path()).into_iter().flatten().flatten() {
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_file() && entry.file_name().to_string_lossy().ends_with(".jsonl") {
                files.push((entry.path(), Harness::Claude));
            } else if kind.is_dir() {
                helpers(&entry.path().join("subagents"), files);
            }
        }
    }
    Ok(())
}

/// Antigravity's session transcripts: `<base>/brain/<id>/.system_generated/logs/transcript.jsonl`.
/// Deduplicates by conversation ID across multiple roots (Desktop and CLI).
fn walk_antigravity(
    brain: &Path,
    seen_ids: &mut HashSet<String>,
    files: &mut Vec<(PathBuf, Harness)>,
) -> std::io::Result<()> {
    for entry in fs::read_dir(brain)? {
        let Ok(entry) = entry else { continue };
        let Ok(kind) = entry.file_type() else { continue };
        if !kind.is_dir() {
            continue;
        }
        let id = entry.file_name().to_string_lossy().into_owned();
        if id.is_empty() || id.starts_with('.') {
            continue;
        }
        let transcript = entry
            .path()
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        // Its own kind, not the kind of what a link there leads to.
        let plain = fs::symlink_metadata(&transcript).is_ok_and(|about| about.is_file());
        if plain && seen_ids.insert(id) {
            files.push((transcript, Harness::Antigravity));
        }
    }
    Ok(())
}

fn lock_path(db_path: &Path) -> PathBuf {
    db_path.with_file_name("history.lock")
}

/// The file at `path`, as device and inode: none when it is gone.
fn identity(path: &Path) -> Option<(u64, u64)> {
    fs::metadata(path).ok().map(|file| (file.dev(), file.ino()))
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

fn is_corrupt_chain(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause.downcast_ref::<rusqlite::Error>().is_some_and(|sqlite| {
            matches!(
                sqlite.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase)
            )
        })
    })
}

fn acquire_refresh_lock(lock: &Path) -> Result<File> {
    if let Some(folder) = lock.parent() {
        fs::create_dir_all(folder).with_context(|| format!("could not make {}", folder.display()))?;
    }
    let file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .open(lock)
        .with_context(|| format!("could not open {}", lock.display()))?;
    loop {
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
        if rc == 0 {
            return Ok(file);
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err(err).with_context(|| format!("could not lock {}", lock.display()));
        }
    }
}

/// One of OMP's stores, opened to read, waiting a while when OMP holds it. A reader of a store
/// in WAL mode needs its `-wal` and `-shm` files: when OMP has closed the store, SQLite makes
/// them and leaves them there. Only `immutable` would do without them, which is wrong while
/// OMP may write.
pub(super) fn open_store(file: &Path) -> Result<Connection> {
    let store = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
        .with_context(|| format!("could not open {}", file.display()))?;
    store.busy_timeout(STORE_WAIT)?;
    Ok(store)
}

/// The newest recap of each OMP session, by id, in OMP's `history.db`.
fn recaps_in(file: &Path) -> Result<HashMap<String, String>> {
    let store = open_store(file)?;
    let read = || -> rusqlite::Result<HashMap<String, String>> {
        let mut statement = store.prepare("SELECT session_id, recap FROM session_recaps ORDER BY created_at, id")?;
        // A later recap of a session replaces an earlier one.
        let recaps = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        recaps.collect()
    };
    read().with_context(|| format!("could not read {}", file.display()))
}

/// Whether the byte before `offset` ends a line: a file that only grew still has its old
/// lines where they were.
fn ends_a_line(file: &mut File, offset: i64) -> bool {
    if offset == 0 {
        return true;
    }
    let mut byte = [0];
    file.seek(SeekFrom::Start(offset as u64 - 1)).is_ok() && file.read_exact(&mut byte).is_ok() && byte[0] == b'\n'
}

fn mtime_ns(about: &fs::Metadata) -> i64 {
    about.mtime() * 1_000_000_000 + about.mtime_nsec()
}

/// The size and newest change time of a store's files together; `None` when the first is missing.
fn stamp(files: &[PathBuf]) -> Option<(i64, i64)> {
    let first = fs::metadata(files.first()?).ok()?;
    let mut stamp = (first.len() as i64, mtime_ns(&first));
    for about in files[1..].iter().filter_map(|file| fs::metadata(file).ok()) {
        stamp = (stamp.0 + about.len() as i64, stamp.1.max(mtime_ns(&about)));
    }
    Some(stamp)
}

fn hour_of(time: SystemTime) -> i64 {
    ms_of(time).unwrap_or(0).div_euclid(3_600_000)
}

/// A filter as conditions on the session rows and the values they take.
fn conditions_of(filter: &Filter) -> (Vec<String>, Vec<Sql>) {
    let mut conditions = Vec::new();
    let mut values = Vec::new();
    if let Some(harness) = filter.harness {
        conditions.push("s.harness = ?".to_owned());
        values.push(Sql::Text(harness.key().to_owned()));
    }
    if let Some(folder) = &filter.folder {
        conditions.push("s.folder = ?".to_owned());
        values.push(Sql::Text(folder.clone()));
    }
    if let Some(since) = filter.since.and_then(ms_of) {
        conditions.push("s.last >= ?".to_owned());
        values.push(Sql::Integer(since));
    }
    if let Some(until) = filter.until.and_then(ms_of) {
        conditions.push("s.started < ?".to_owned());
        values.push(Sql::Integer(until));
    }
    (conditions, values)
}

/// The usage in the columns from `first` on: input, output, reasoning, cache read and write, cost.
/// Tokens are added up by `total()`, in real numbers: an integer `sum()` that overflows fails
/// the whole query, and with it the list of every session.
fn usage_of(row: &rusqlite::Row, first: usize, priced: Priced) -> rusqlite::Result<Usage> {
    let count = |column: usize| -> rusqlite::Result<u64> { Ok(row.get::<_, f64>(column)? as u64) };
    Ok(Usage {
        input: count(first)?,
        output: count(first + 1)?,
        reasoning: count(first + 2)?,
        cache_read: count(first + 3)?,
        cache_write: count(first + 4)?,
        cost: row.get(first + 5)?,
        priced,
    })
}

/// The session at the top of `key`'s line of parents.
fn root_of(parents: &HashMap<i64, Option<i64>>, key: i64) -> i64 {
    let mut root = key;
    for _ in 0..16 {
        match parents.get(&root).copied().flatten() {
            Some(parent) => root = parent,
            None => break,
        }
    }
    root
}

/// What was typed into the search field, as a full-text query: each word quoted, so nothing
/// in it is taken as an operator, and a word ending in `*` as the start of words.
fn fts_query(text: &str) -> Option<String> {
    let words: Vec<String> = text
        .split_whitespace()
        .filter_map(|word| {
            let (word, start) = match word.strip_suffix('*') {
                Some(word) => (word, "*"),
                None => (word, ""),
            };
            let word = word.replace(['"', '\0'], "");
            (!word.is_empty()).then(|| format!("\"{word}\"{start}"))
        })
        .collect();
    (!words.is_empty()).then(|| words.join(" "))
}

/// The terms of a query, as a snippet looks for them.
pub(super) fn terms(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .map(|word| word.trim_end_matches('*').replace(['"', '\0'], ""))
        .filter(|word| !word.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use rusqlite::Connection;

    use super::*;
    use crate::past::{
        Ending, Index, MOST_TOKENS, Priced, StartedBy, WordKind,
        fixtures::{self, Fixture},
    };

    fn refreshed(fixture: &Fixture) -> (Index, Changed) {
        let mut index = Index::open(&fixture.index).unwrap();
        let changed = index.refresh(&fixture.places, &mut |_| {}).unwrap();
        (index, changed)
    }

    fn close(a: Option<f64>, b: f64) -> bool {
        a.is_some_and(|a| (a - b).abs() < 1e-9)
    }

    #[test]
    fn sessions_are_listed_with_their_helpers_inside() {
        let fixture = Fixture::new();
        let (index, changed) = refreshed(&fixture);
        assert_eq!(changed.sessions.len(), 4);
        let sessions = index.sessions(&Filter::default()).unwrap();
        let titles: Vec<_> = sessions
            .iter()
            .map(|session| session.title.clone().unwrap_or_default())
            .collect();
        // Newest first; the helpers are not in the list.
        assert_eq!(titles, ["My snapshot", "FIX: First title"]);
        let omp = &sessions[1];
        assert_eq!((omp.id.as_str(), omp.folder.as_str()), ("s1", "/w"));
        assert_eq!(omp.asked, "Please measure the gpu dial");
        assert_eq!(omp.models, ["claude-opus-5-5"]);
        // You asked, it thought, called two tools, and was on a model.
        assert_eq!((omp.steps, omp.tool_calls, omp.failed), (5, 2, 1));
        assert_eq!(
            (omp.ended.clone(), omp.started_by, omp.context),
            (Ending::Open, StartedBy::You, Some(1010))
        );
        assert!(close(omp.usage.cost, 0.75), "{:?}", omp.usage);
        assert_eq!(
            (omp.usage.priced, omp.usage.input, omp.usage.cache_read),
            (Priced::Recorded, 14, 1000)
        );
        assert_eq!(omp.helpers, 1);
        assert!(close(omp.with_helpers.cost, 0.76));
        let helper = &index.helpers(omp.key).unwrap()[0];
        assert_eq!(
            (helper.agent_name.as_deref(), helper.started_by),
            (Some("Helper"), StartedBy::Agent)
        );
        assert_eq!(
            (helper.parent, helper.asked.as_str()),
            (Some(omp.key), "Look at the dial")
        );
        assert_eq!(index.session_at(&fixture.omp_helper).unwrap().unwrap().key, helper.key);
    }

    #[test]
    fn claude_code_requests_count_once_and_its_own_total_holds() {
        let fixture = Fixture::new();
        let (index, _) = refreshed(&fixture);
        let filter = Filter {
            harness: Some(Harness::Claude),
            ..Filter::default()
        };
        let claude = index.sessions(&filter).unwrap().remove(0);
        assert_eq!((claude.id.as_str(), claude.folder.as_str()), ("c1", "/w/c"));
        assert_eq!(claude.title.as_deref(), Some("My snapshot"));
        assert_eq!(claude.ended, Ending::Normally);
        // The request is counted once, with its most complete usage: 1 M in and 1 M out of
        // Opus, $24; the helper's 1 M in of Haiku, $1; Claude Code's total is $40, so $15
        // were calls its files do not show.
        assert_eq!((claude.usage.input, claude.usage.output), (1_000_000, 1_000_000));
        assert!(close(claude.usage.cost, 39.0), "{:?}", claude.usage);
        assert_eq!(claude.usage.priced, Priced::Table);
        assert!(close(claude.with_helpers.cost, 40.0));
        let helper = index.helpers(claude.key).unwrap().remove(0);
        assert_eq!(helper.agent_name.as_deref(), Some("Explore"));
        assert_eq!(
            (helper.title.as_deref(), &helper.ended),
            (Some("Look"), &Ending::Normally)
        );
        assert_eq!(helper.resume(), None);
        let models = index.usage(Group::Model, UNIX_EPOCH, SystemTime::now()).unwrap();
        let opus = models
            .iter()
            .find(|row| row.name == "anthropic/claude-opus-5-5")
            .unwrap();
        assert!(close(opus.usage.cost, 24.0 + 15.0 + 0.5), "{opus:?}");
        assert_eq!(opus.requests, 2);
    }

    #[test]
    fn what_is_added_to_a_file_is_read_and_a_half_line_waits() {
        let fixture = Fixture::new();
        let (mut index, _) = refreshed(&fixture);
        let unchanged = index.refresh(&fixture.places, &mut |_| {}).unwrap();
        assert!(unchanged.is_empty());
        assert_eq!(unchanged.bytes, 0);
        let more = fixtures::omp_main_more();
        let half = &more[1][..20];
        fixtures::append(&fixture.omp_main, &format!("{}\n{half}", more[0]));
        let grown = index.refresh(&fixture.places, &mut |_| {}).unwrap();
        let key = index.session_at(&fixture.omp_main).unwrap().unwrap().key;
        assert_eq!(grown.sessions, [key]);
        assert_eq!(grown.bytes, more[0].len() as u64 + 1);
        let session = index.session(key).unwrap().unwrap();
        assert_eq!((session.steps, session.ended.clone()), (6, Ending::Open));
        assert!(close(session.usage.cost, 1.0));
        fixtures::append(&fixture.omp_main, &format!("{}\n", &more[1][20..]));
        index.refresh(&fixture.places, &mut |_| {}).unwrap();
        let session = index.session(key).unwrap().unwrap();
        assert_eq!((session.steps, &session.ended), (7, &Ending::Normally));
        assert_eq!(session.resume().unwrap()[1], "--resume");
        // Read from the start, it comes to the same.
        drop(index);
        fs::remove_file(&fixture.index).unwrap();
        let (again, _) = refreshed(&fixture);
        let whole = again.session_at(&fixture.omp_main).unwrap().unwrap();
        assert_eq!((whole.steps, whole.usage), (session.steps, session.usage));
    }

    #[test]
    fn a_title_rewritten_in_place_is_read_again() {
        let fixture = Fixture::new();
        let (mut index, _) = refreshed(&fixture);
        let mut lines = fixtures::omp_main_lines();
        lines[0] = fixtures::omp_title("\u{f02e9} FIX: Better title");
        let before = fs::metadata(&fixture.omp_main).unwrap().len();
        fixtures::write(&fixture.omp_main, &lines);
        assert_eq!(fs::metadata(&fixture.omp_main).unwrap().len(), before);
        // A new mtime, even when the clock did not move on.
        File::options()
            .write(true)
            .open(&fixture.omp_main)
            .unwrap()
            .set_modified(SystemTime::now() + Duration::from_secs(5))
            .unwrap();
        index.refresh(&fixture.places, &mut |_| {}).unwrap();
        let session = index.session_at(&fixture.omp_main).unwrap().unwrap();
        assert_eq!(session.title.as_deref(), Some("FIX: Better title"));
        assert_eq!(session.steps, 5);
        assert_eq!(index.search("better", &Filter::default()).unwrap().len(), 1);
        assert!(index.search("first", &Filter::default()).unwrap().is_empty());
    }

    #[test]
    fn a_replaced_file_is_read_again_and_a_gone_one_takes_its_rows() {
        let fixture = Fixture::new();
        let (mut index, _) = refreshed(&fixture);
        let key = index.session_at(&fixture.claude_main).unwrap().unwrap().key;
        // Shorter, with another first line: read again from the start, under the same key.
        let mut lines = fixtures::claude_main_lines();
        lines.remove(0);
        lines.truncate(2);
        fixtures::write(&fixture.claude_main, &lines);
        let changed = index.refresh(&fixture.places, &mut |_| {}).unwrap();
        assert!(changed.sessions.contains(&key));
        let session = index.session(key).unwrap().unwrap();
        assert_eq!(
            (session.steps, session.title.clone(), session.ended.clone()),
            (2, None, Ending::Open)
        );
        assert!(close(session.usage.cost, 4.0), "{:?}", session.usage);
        assert!(
            index
                .search("snapshot", &Filter::default())
                .unwrap()
                .iter()
                .all(|found| found.hits.len() == 1)
        );
        assert!(index.search("sent", &Filter::default()).unwrap().is_empty());
        // The helper goes; so do its rows and its usage in its parent.
        let helper = index.session_at(&fixture.claude_helper).unwrap().unwrap().key;
        fs::remove_file(&fixture.claude_helper).unwrap();
        let changed = index.refresh(&fixture.places, &mut |_| {}).unwrap();
        assert_eq!(changed.gone, [helper]);
        assert_eq!(index.session(helper).unwrap(), None);
        assert!(index.search("around", &Filter::default()).unwrap().is_empty());
        assert_eq!(index.session(key).unwrap().unwrap().helpers, 0);
    }

    #[test]
    fn a_search_finds_sessions_by_their_steps_helpers_too() {
        let fixture = Fixture::new();
        let (index, _) = refreshed(&fixture);
        let found = index.search("snapshot", &Filter::default()).unwrap();
        let ids: Vec<_> = found.iter().map(|found| found.session.id.as_str()).collect();
        assert_eq!(ids, ["c1", "s1"]);
        let failed = &found[1].hits[0];
        assert_eq!(failed.kind, WordKind::Failed);
        let snippet = failed.snippet.as_ref().unwrap();
        assert_eq!(snippet.text, "error: snapshot incus failed");
        assert_eq!(&snippet.text[snippet.marks[0].clone()], "snapshot");
        let both = index.search("INCUS snap*", &Filter::default()).unwrap();
        assert_eq!(both.len(), 1);
        let only_claude = Filter {
            harness: Some(Harness::Claude),
            ..Filter::default()
        };
        assert_eq!(index.search("snapshot", &only_claude).unwrap().len(), 1);
        // A helper is found on its own, with its parent named.
        let helper = index.search("around", &Filter::default()).unwrap().remove(0);
        assert_eq!(helper.session.agent_name.as_deref(), Some("Explore"));
        assert!(helper.session.parent.is_some());
        assert_eq!(helper.hits[0].kind, WordKind::Asked);
        let command = index.search("cargo test", &Filter::default()).unwrap().remove(0);
        assert_eq!(command.hits[0].kind, WordKind::Tool);
        assert!(index.search("\"", &Filter::default()).unwrap().is_empty());
        assert!(
            index
                .search("nothing-like-this", &Filter::default())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn usage_adds_up_the_same_whichever_way_it_is_split() {
        let fixture = Fixture::new();
        let (index, _) = refreshed(&fixture);
        let total = |group| -> f64 {
            let rows = index.usage(group, UNIX_EPOCH, SystemTime::now()).unwrap();
            rows.iter().filter_map(|row| row.usage.cost).sum()
        };
        let all = 0.75 + 0.01 + 40.0;
        for group in [Group::Day, Group::Model, Group::Folder, Group::Provider, Group::Session] {
            assert!((total(group) - all).abs() < 1e-9, "{group:?}: {}", total(group));
        }
        let sessions = index.usage(Group::Session, UNIX_EPOCH, SystemTime::now()).unwrap();
        assert_eq!(
            sessions.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(),
            ["My snapshot", "FIX: First title"]
        );
        let providers = index.usage(Group::Provider, UNIX_EPOCH, SystemTime::now()).unwrap();
        assert_eq!(
            providers.iter().map(|row| row.name.as_str()).collect::<Vec<_>>(),
            ["anthropic", "deepseek"]
        );
        let days = index.usage(Group::Day, UNIX_EPOCH, SystemTime::now()).unwrap();
        assert!(
            days.iter()
                .all(|row| row.harness.is_some() && row.name.starts_with("2026-11-2"))
        );
        // Nothing before the sessions.
        let early = time_of(iso_ms_of("2026-11-22T00:00:00Z"));
        assert!(index.usage(Group::Provider, UNIX_EPOCH, early).unwrap().is_empty());
        let plans = Plans::parse("anthropic plan 100 Claude Max\ndeepseek per-use\n");
        let bills = index.month(&plans, time_of(iso_ms_of("2026-11-30T12:00:00Z"))).unwrap();
        assert_eq!(bills.len(), 2);
        assert!(matches!(bills[0].plan, Some(Plan::Monthly { dollars: 100.0, .. })));
        assert!(close(bills[1].usage.cost, 0.01));
    }

    fn iso_ms_of(text: &str) -> i64 {
        super::super::iso_ms(text).unwrap()
    }

    #[test]
    fn recaps_and_agents_heron_started_are_put_on_their_sessions() {
        let mut fixture = Fixture::new();
        let history = fixture.root.join("history.db");
        let store = Connection::open(&history).unwrap();
        store
            .execute_batch(
                "CREATE TABLE session_recaps (id INTEGER PRIMARY KEY, session_id TEXT NOT NULL, cwd TEXT NOT NULL,
                    recap TEXT NOT NULL, created_at INTEGER NOT NULL);
                 INSERT INTO session_recaps VALUES (1, 's1', '/w', 'Old recap.', 1), (2, 's1', '/w', 'It measured the dial.', 2);",
            )
            .unwrap();
        drop(store);
        let workers = fixture.root.join("workers");
        fs::create_dir_all(&workers).unwrap();
        let report = serde_json::json!({"id": "w1", "session_file": fixture.omp_main});
        fs::write(workers.join("w1.json"), report.to_string()).unwrap();
        fixture.places.omp_history = Some(history);
        fixture.places.heron_workers = Some(workers);
        let (mut index, _) = refreshed(&fixture);
        let session = index.session_at(&fixture.omp_main).unwrap().unwrap();
        assert_eq!(session.recap.as_deref(), Some("It measured the dial."));
        assert_eq!(session.started_by, StartedBy::Heron);
        assert_eq!(
            index.search("measured", &Filter::default()).unwrap()[0].hits[0].kind,
            WordKind::Recap
        );
        // Read again, the file does not take them away.
        fixtures::append(&fixture.omp_main, &format!("{}\n", fixtures::omp_main_more()[0]));
        index.refresh(&fixture.places, &mut |_| {}).unwrap();
        let session = index.session_at(&fixture.omp_main).unwrap().unwrap();
        assert_eq!(
            (session.recap.as_deref(), session.started_by),
            (Some("It measured the dial."), StartedBy::Heron)
        );
    }

    #[test]
    fn an_index_of_another_shape_is_made_again_and_only_its_user_reads_it() {
        let fixture = Fixture::new();
        let (index, _) = refreshed(&fixture);
        assert_eq!(
            fs::metadata(&fixture.index).unwrap().permissions().mode() & 0o777,
            0o600
        );
        index.db.borrow().pragma_update(None, "user_version", 99).unwrap();
        drop(index);
        // The writer can work on a thread of its own; another `Index` on the file reads.
        let path = fixture.index.clone();
        let places = fixture.places.clone();
        let writer = std::thread::spawn(move || {
            let mut index = Index::open(&path).unwrap();
            index.refresh(&places, &mut |_| {}).unwrap()
        });
        let changed = writer.join().unwrap();
        assert_eq!(changed.sessions.len(), 4);
        let index = Index::open(&fixture.index).unwrap();
        assert_eq!(index.sessions(&Filter::default()).unwrap().len(), 2);
        assert_eq!(index.folders().unwrap(), [("/w/c".to_owned(), 1), ("/w".to_owned(), 1)]);
    }

    #[test]
    fn a_query_is_made_safe_for_full_text_search() {
        assert_eq!(fts_query("gpu dial").as_deref(), Some(r#""gpu" "dial""#));
        assert_eq!(fts_query("measure* \"x").as_deref(), Some(r#""measure"* "x""#));
        assert_eq!(fts_query("  "), None);
        assert_eq!(terms("snap* \"a\""), ["snap", "a"]);
    }

    /// What the fixture's own sessions cost: OMP's $0.76, Claude Code's $40.
    const FIXTURE_COST: f64 = 0.75 + 0.01 + 40.0;

    fn total(index: &Index, group: Group) -> f64 {
        let rows = index.usage(group, UNIX_EPOCH, SystemTime::now()).unwrap();
        rows.iter().filter_map(|row| row.usage.cost).sum()
    }

    fn set_age(file: &Path, seconds: u64) {
        File::options()
            .write(true)
            .open(file)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(seconds))
            .unwrap();
    }

    /// A Claude Code session `p1` continued in `p2`, whose file starts with a copy of `p1`'s
    /// requests and whose total holds `p1`'s: $8 of requests and $1 of other calls in `p1`, then
    /// $4 of requests and $2 of other calls in `p2`, $15 in all.
    fn continued(fixture: &Fixture) -> (PathBuf, PathBuf) {
        let folder = fixture.root.join("claude/-w-d");
        fs::create_dir_all(&folder).unwrap();
        let prompt = |id: &str, at: &str, text: &str| -> String {
            format!(
                r#"{{"type":"user","origin":{{"kind":"human"}},"cwd":"/w/d","sessionId":"{id}","timestamp":"{at}","message":{{"role":"user","content":"{text}"}}}}"#
            )
        };
        // A million tokens in to Opus: $4.
        let request = |id: &str, number: u32, at: &str| -> String {
            format!(
                r#"{{"type":"assistant","cwd":"/w/d","sessionId":"{id}","timestamp":"{at}","requestId":"q{number}","message":{{"model":"claude-opus-5-5","id":"n{number}","content":[{{"type":"text","text":"Step {number}"}}],"usage":{{"input_tokens":1000000,"output_tokens":0}}}}}}"#
            )
        };
        let total =
            |id: &str, dollars: f64| format!(r#"{{"type":"cost-state","sessionId":"{id}","totalCostUSD":{dollars}}}"#);
        let first = |id: &str| {
            vec![
                prompt(id, "2026-11-23T10:00:00.000Z", "Plan the move"),
                request(id, 1, "2026-11-23T10:00:05.000Z"),
                request(id, 2, "2026-11-23T10:00:10.000Z"),
            ]
        };
        let old = folder.join("p1.jsonl");
        let mut lines = first("p1");
        lines.push(total("p1", 9.0));
        lines.push(
            r#"{"type":"continued-in","timestamp":"2026-11-23T10:01:00.000Z","sessionId":"p1","continuedInSessionId":"p2"}"#
                .into(),
        );
        fixtures::write(&old, &lines);
        let new = folder.join("p2.jsonl");
        let mut lines = first("p2");
        lines.extend([
            prompt("p2", "2026-11-23T11:00:00.000Z", "Go on"),
            request("p2", 3, "2026-11-23T11:00:05.000Z"),
            total("p2", 15.0),
        ]);
        fixtures::write(&new, &lines);
        (old, new)
    }

    #[test]
    fn a_session_continued_in_a_new_file_counts_what_it_copied_once() {
        let fixture = Fixture::new();
        let (old, new) = continued(&fixture);
        set_age(&old, 120);
        set_age(&new, 60);
        let (mut index, _) = refreshed(&fixture);
        let cost = |index: &Index, file: &Path| index.session_at(file).unwrap().unwrap().usage.cost;
        // Each file shows what was spent in it; together, what Claude Code says of the second.
        assert!(close(cost(&index, &old), 9.0), "{:?}", cost(&index, &old));
        assert!(close(cost(&index, &new), 6.0), "{:?}", cost(&index, &new));
        for group in [Group::Day, Group::Model, Group::Folder, Group::Provider, Group::Session] {
            let total = total(&index, group);
            assert!((total - (FIXTURE_COST + 15.0)).abs() < 1e-9, "{group:?}: {total}");
        }
        let folders = index.usage(Group::Folder, UNIX_EPOCH, SystemTime::now()).unwrap();
        let folder = folders.iter().find(|row| row.name == "/w/d").unwrap();
        assert_eq!(folder.requests, 3);
        // Read the other way round, the files share the cost the same way.
        set_age(&old, 60);
        set_age(&new, 120);
        let mut reversed = Index::open(&fixture.root.join("cache/reversed.db")).unwrap();
        reversed.refresh(&fixture.places, &mut |_| {}).unwrap();
        assert!(close(cost(&reversed, &old), 9.0), "{:?}", cost(&reversed, &old));
        assert!(close(cost(&reversed, &new), 6.0), "{:?}", cost(&reversed, &new));
        // The first file gone, the second counts the copies, and the total holds.
        fs::remove_file(&old).unwrap();
        index.refresh(&fixture.places, &mut |_| {}).unwrap();
        assert!(close(cost(&index, &new), 15.0), "{:?}", cost(&index, &new));
        assert!((total(&index, Group::Day) - (FIXTURE_COST + 15.0)).abs() < 1e-9);
    }

    /// The advisor OMP keeps beside a session (`s1`) in its folder, which spent $0.125.
    fn advisor_lines() -> Vec<String> {
        vec![
            fixtures::omp_title(""),
            r#"{"type":"session","version":3,"id":"a1","timestamp":"2026-11-23T07:00:02.000Z","cwd":"/w"}"#.into(),
            r#"{"type":"message","timestamp":"2026-11-23T07:00:03.000Z","message":{"role":"user","content":"Watch the work"}}"#.into(),
            r#"{"type":"message","timestamp":"2026-11-23T07:00:04.000Z","message":{"role":"assistant","content":[{"type":"text","text":"Looks fine"}],"provider":"anthropic","model":"claude-opus-5-5","stopReason":"stop","usage":{"input":1,"output":1,"cost":{"total":0.125}}}}"#.into(),
        ]
    }

    #[test]
    fn a_fork_counts_only_what_came_after_it() {
        let fixture = Fixture::new();
        // A fork of s1 made at 09:00: a copy of its entries, then its own.
        let fork = fixture.omp_main.with_file_name("2026-11-23T09-00-00-000Z_f1.jsonl");
        let mut lines = vec![
            fixtures::omp_title("Forked"),
            r#"{"type":"session","version":3,"id":"f1","timestamp":"2026-11-23T09:00:00.000Z","cwd":"/w","parentSession":"s1"}"#.into(),
        ];
        lines.extend(fixtures::omp_main_lines().into_iter().skip(2));
        lines.extend([
            r#"{"type":"message","timestamp":"2026-11-23T09:00:01.000Z","message":{"role":"user","content":"Go on from here","attribution":"user"}}"#.into(),
            r#"{"type":"message","timestamp":"2026-11-23T09:00:05.000Z","message":{"role":"assistant","content":[{"type":"text","text":"Carried on"}],"provider":"anthropic","model":"claude-opus-5-5","stopReason":"stop","usage":{"input":1,"output":1,"cost":{"total":0.0625}}}}"#.into(),
        ]);
        fixtures::write(&fork, &lines);
        // OMP copies the advisor of s1 into the fork's folder as it is.
        let copy = fork.with_extension("").join("__advisor.jsonl");
        fs::create_dir_all(copy.parent().unwrap()).unwrap();
        fixtures::write(&copy, &advisor_lines());
        let (index, _) = refreshed(&fixture);
        let forked = index.session_at(&fork).unwrap().unwrap();
        assert_eq!(
            (forked.started_by, forked.agent_name.as_deref(), forked.parent),
            (StartedBy::You, None, None)
        );
        assert_eq!(forked.started, time_of(iso_ms_of("2026-11-23T09:00:00.000Z")));
        assert_eq!(
            (
                forked.title.as_deref(),
                forked.asked.as_str(),
                forked.steps,
                forked.tool_calls
            ),
            (Some("Forked"), "Go on from here", 2, 0)
        );
        assert!(close(forked.usage.cost, 0.0625), "{:?}", forked.usage);
        let origin: String = index
            .db
            .borrow()
            .query_row("SELECT forked_from FROM session WHERE key = ?1", [forked.key], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(origin, "s1");
        // The copy in the fork's folder is counted where it was written.
        assert_eq!(index.session_at(&copy).unwrap(), None);
        let only_omp = Filter {
            harness: Some(Harness::Omp),
            ..Filter::default()
        };
        let sessions = index.sessions(&only_omp).unwrap();
        let ids: Vec<_> = sessions.iter().map(|session| session.id.as_str()).collect();
        assert_eq!(ids, ["f1", "s1"]);
        let all = FIXTURE_COST + 0.0625;
        assert!(
            (total(&index, Group::Day) - all).abs() < 1e-9,
            "{}",
            total(&index, Group::Day)
        );
    }

    #[test]
    fn an_advisor_is_listed_under_its_session_and_adds_to_its_cost() {
        let fixture = Fixture::new();
        let file = fixture.omp_main.with_extension("").join("__advisor.jsonl");
        fixtures::write(&file, &advisor_lines());
        let (index, _) = refreshed(&fixture);
        let only_omp = Filter {
            harness: Some(Harness::Omp),
            ..Filter::default()
        };
        let sessions = index.sessions(&only_omp).unwrap();
        let ids: Vec<_> = sessions.iter().map(|session| session.id.as_str()).collect();
        assert_eq!(ids, ["s1"]);
        let main = &sessions[0];
        assert_eq!(main.helpers, 2);
        assert!(
            close(main.with_helpers.cost, 0.75 + 0.01 + 0.125),
            "{:?}",
            main.with_helpers
        );
        let advisor = index.session_at(&file).unwrap().unwrap();
        assert_eq!(
            (advisor.parent, advisor.agent_name.as_deref(), advisor.started_by),
            (Some(main.key), Some("advisor"), StartedBy::Agent)
        );
        let by_session = index.usage(Group::Session, UNIX_EPOCH, SystemTime::now()).unwrap();
        let row = by_session.iter().find(|row| row.session == Some(main.key)).unwrap();
        assert!(close(row.usage.cost, 0.75 + 0.01 + 0.125), "{row:?}");
        assert!((total(&index, Group::Day) - (FIXTURE_COST + 0.125)).abs() < 1e-9);
    }

    #[test]
    fn a_search_filters_before_it_cuts_and_keeps_matches_in_titles() {
        let fixture = Fixture::new();
        // OMP's newest session says "test" 5 001 times.
        let mut lines = vec![
            fixtures::omp_title(""),
            r#"{"type":"session","version":3,"id":"busy","timestamp":"2026-11-23T12:00:00.000Z","cwd":"/w"}"#.into(),
        ];
        for second in 0..5001 {
            let at = format!(
                "2026-11-23T{:02}:{:02}:{:02}.000Z",
                12 + second / 3600,
                second / 60 % 60,
                second % 60
            );
            lines.push(format!(
                r#"{{"type":"message","timestamp":"{at}","message":{{"role":"assistant","content":[{{"type":"text","text":"test {second}"}}]}}}}"#
            ));
        }
        fixtures::write(
            &fixture.omp_main.with_file_name("2026-11-23T12-00-00-000Z_busy.jsonl"),
            &lines,
        );
        // Two older sessions of Claude Code: one says it, one has it in its title only.
        let folder = fixture.root.join("claude/-w-t");
        fs::create_dir_all(&folder).unwrap();
        let asked = |at: &str, text: &str| -> String {
            format!(
                r#"{{"type":"user","origin":{{"kind":"human"}},"cwd":"/w/t","timestamp":"{at}","message":{{"role":"user","content":"{text}"}}}}"#
            )
        };
        fixtures::write(
            &folder.join("t1.jsonl"),
            &[asked("2026-11-20T09:00:00.000Z", "Run the test suite")],
        );
        fixtures::write(
            &folder.join("t2.jsonl"),
            &[
                asked("2026-11-19T09:00:00.000Z", "Plan the week"),
                r#"{"type":"custom-title","customTitle":"Test plan","sessionId":"t2"}"#.into(),
            ],
        );
        let (index, _) = refreshed(&fixture);
        let ids = |found: &[Found]| found.iter().map(|found| found.session.id.clone()).collect::<Vec<_>>();
        let only_claude = Filter {
            harness: Some(Harness::Claude),
            ..Filter::default()
        };
        assert_eq!(ids(&index.search("test", &only_claude).unwrap()), ["t1", "t2"]);
        let all = index.search("test", &Filter::default()).unwrap();
        assert_eq!(ids(&all), ["busy", "s1", "t1", "t2"]);
        assert_eq!(all[0].hits.len(), HITS_KEPT);
        assert_eq!(all[3].hits[0].kind, WordKind::Title);
    }

    #[test]
    fn a_recap_store_that_cannot_be_read_is_passed_over() {
        let mut fixture = Fixture::new();
        // Another version of OMP, without `session_recaps`.
        let history = fixture.root.join("history.db");
        Connection::open(&history)
            .unwrap()
            .execute_batch("CREATE TABLE session_titles (session_id TEXT NOT NULL, title TEXT NOT NULL);")
            .unwrap();
        let workers = fixture.root.join("workers");
        fs::create_dir_all(&workers).unwrap();
        let report = serde_json::json!({"id": "w1", "session_file": fixture.omp_main});
        fs::write(workers.join("w1.json"), report.to_string()).unwrap();
        fixture.places.omp_history = Some(history);
        fixture.places.heron_workers = Some(workers);
        let (index, changed) = refreshed(&fixture);
        assert_eq!(changed.sessions.len(), 4);
        let session = index.session_at(&fixture.omp_main).unwrap().unwrap();
        assert_eq!((session.recap, session.started_by), (None, StartedBy::Heron));
    }

    #[test]
    fn corrupt_history_db_is_deleted_and_recreated_on_open() {
        let fixture = Fixture::new();
        fs::create_dir_all(fixture.index.parent().unwrap()).unwrap();
        fs::write(&fixture.index, b"not a sqlite database at all").unwrap();
        fs::write(sidecar(&fixture.index, "-wal"), b"garbage wal").unwrap();
        fs::write(sidecar(&fixture.index, "-shm"), b"garbage shm").unwrap();
        let mut index = Index::open(&fixture.index).unwrap();
        let changed = index.refresh(&fixture.places, &mut |_| {}).unwrap();
        assert_eq!(changed.sessions.len(), 4);
        assert_eq!(index.sessions(&Filter::default()).unwrap().len(), 2);
    }

    /// Writes over the first page of `table` in the index at `path`, past the file's header.
    fn damage(path: &Path, table: &str) {
        let db = Connection::open(path).unwrap();
        let page: i64 = db.pragma_query_value(None, "page_size", |row| row.get(0)).unwrap();
        let root: i64 = db
            .query_row("SELECT rootpage FROM sqlite_master WHERE name = ?1", [table], |row| {
                row.get(0)
            })
            .unwrap();
        // The last connection: what the WAL held is in the file now.
        drop(db);
        let mut file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.seek(SeekFrom::Start(((root - 1) * page) as u64)).unwrap();
        std::io::Write::write_all(&mut file, &vec![0xA5; page as usize]).unwrap();
    }

    #[test]
    fn an_index_damaged_past_its_header_is_made_anew_by_the_next_refresh() {
        let fixture = Fixture::new();
        drop(refreshed(&fixture));
        damage(&fixture.index, "source");
        let mut index = Index::open(&fixture.index).unwrap();
        let changed = index.refresh(&fixture.places, &mut |_| {}).unwrap();
        assert_eq!(changed.sessions.len(), 4, "read again in full");
        assert_eq!(index.sessions(&Filter::default()).unwrap().len(), 2);
        drop(index);
        let again = Index::open(&fixture.index).unwrap();
        assert_eq!(
            again.sessions(&Filter::default()).unwrap().len(),
            2,
            "the new index is kept"
        );
    }

    #[test]
    fn a_reader_that_finds_the_index_damaged_makes_it_anew_and_the_writer_follows() {
        let fixture = Fixture::new();
        drop(refreshed(&fixture));
        damage(&fixture.index, "session");
        let mut writer = Index::open(&fixture.index).unwrap();
        let reader = Index::open_read_only(&fixture.index).unwrap();
        assert!(
            reader.sessions(&Filter::default()).unwrap().is_empty(),
            "made anew, not read yet"
        );
        // The writer had the damaged file open: it writes into the new one.
        let changed = writer.refresh(&fixture.places, &mut |_| {}).unwrap();
        assert_eq!(changed.sessions.len(), 4);
        assert_eq!(reader.sessions(&Filter::default()).unwrap().len(), 2);
        // One that found the damaged file too, after the reader made it anew, deletes nothing:
        // it opens the new one, and does not wait for the refresh that fills it.
        let late = Index::open_read_only(&fixture.index).unwrap();
        late.file.set((0, 0));
        let refreshing = acquire_refresh_lock(&lock_path(&fixture.index)).unwrap();
        let listed = crate::past::fixtures::soon(move || {
            late.remake().unwrap();
            late.sessions(&Filter::default()).unwrap().len()
        });
        drop(refreshing);
        assert_eq!(listed, 2);
    }

    #[test]
    fn open_read_only_reads_existing_schema_and_falls_back_when_missing_or_mismatched() {
        let fixture = Fixture::new();
        // Missing DB falls back to Index::open and initializes it.
        let mut ro = Index::open_read_only(&fixture.index).unwrap();
        ro.refresh(&fixture.places, &mut |_| {}).unwrap();
        drop(ro);

        // Existing DB with matching schema opens read-only without taking a write lock.
        let ro = Index::open_read_only(&fixture.index).unwrap();
        assert!(ro.db.borrow().execute("DELETE FROM source", []).is_err());
        assert_eq!(ro.sessions(&Filter::default()).unwrap().len(), 2);
        drop(ro);

        // Schema mismatch falls back to Index::open and rebuilds.
        let rw = Index::open(&fixture.index).unwrap();
        rw.db.borrow().pragma_update(None, "user_version", 99).unwrap();
        drop(rw);
        let ro = Index::open_read_only(&fixture.index).unwrap();
        let version: i64 = ro
            .db
            .borrow()
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA);
    }

    #[test]
    fn concurrent_refreshes_are_serialized_by_flock() {
        let fixture = Fixture::new();
        drop(Index::open(&fixture.index).unwrap());
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let path = fixture.index.clone();
                let places = fixture.places.clone();
                std::thread::spawn(move || {
                    let mut index = Index::open(&path).unwrap();
                    index.refresh(&places, &mut |_| {}).unwrap()
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        let ro = Index::open_read_only(&fixture.index).unwrap();
        assert_eq!(ro.sessions(&Filter::default()).unwrap().len(), 2);
    }

    #[test]
    fn corrupt_source_state_falls_back_to_full_reread_without_errors_or_wiped_metadata() {
        let fixture = Fixture::new();
        let (mut index, _) = refreshed(&fixture);
        let before = index.session_at(&fixture.omp_main).unwrap().unwrap();
        let path = fixture.omp_main.to_str().unwrap().to_owned();
        index
            .db
            .borrow()
            .execute("UPDATE source SET state = '{corrupt json' WHERE path = ?1", [&path])
            .unwrap();
        fixtures::append(&fixture.omp_main, &format!("{}\n", fixtures::omp_main_more()[0]));
        index.refresh(&fixture.places, &mut |_| {}).unwrap();
        let after = index.session_at(&fixture.omp_main).unwrap().unwrap();
        assert_eq!(after.key, before.key);
        assert_eq!(after.id, before.id);
        assert_eq!(after.asked, before.asked);
        assert_eq!(after.steps, 6);
        assert!(close(after.usage.cost, 1.0), "{:?}", after.usage);
    }

    #[test]
    fn usage_includes_the_hour_of_to_even_right_on_the_hour_and_search_strips_nul() {
        let fixture = Fixture::new();
        let (index, _) = refreshed(&fixture);
        // `omp_main` spend is in hour 2026-11-23T07:00Z; `to` at 07:00:00.500Z must still include hour 7.
        let from = time_of(iso_ms_of("2026-11-23T07:00:00.000Z"));
        let to = time_of(iso_ms_of("2026-11-23T07:00:00.500Z"));
        let rows = index.usage(Group::Session, from, to).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(close(rows[0].usage.cost, 0.76), "{rows:?}");

        assert_eq!(fts_query("gpu\0 dial\0").as_deref(), Some(r#""gpu" "dial""#));
        assert_eq!(fts_query("\0"), None);
        assert!(!index.search("dial\0", &Filter::default()).unwrap().is_empty());
        assert!(index.search("\0", &Filter::default()).unwrap().is_empty());
    }

    #[test]
    fn antigravity_transcripts_and_summaries_index_with_helpers_without_creating_wal() {
        let mut fixture = Fixture::new();
        let ag_base = fixture.root.join(".gemini/antigravity");
        let main_logs = ag_base.join("brain/conv-main/.system_generated/logs");
        let sub_logs = ag_base.join("brain/conv-sub/.system_generated/logs");
        fs::create_dir_all(&main_logs).unwrap();
        fs::create_dir_all(&sub_logs).unwrap();

        let main_transcript = main_logs.join("transcript.jsonl");
        let sub_transcript = sub_logs.join("transcript.jsonl");
        fixtures::write(
            &main_transcript,
            &[
                r#"{"step_index":0,"type":"USER_INPUT","status":"DONE","created_at":"2026-12-01T14:00:00Z","content":"<USER_REQUEST>\nAudit the renderer\n</USER_REQUEST>\n<ADDITIONAL_METADATA>ignored</ADDITIONAL_METADATA>"}"#.into(),
                r#"{"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T14:00:05Z","model":"gemini-4-neon-xhigh","input_tokens":100000,"cache_read_tokens":200000,"output_tokens":2000,"thinking":"Inspecting canvas layers.","content":"Checking layers now.","tool_calls":[{"name":"read_file","args":{"Path":"\"/home/me/heron/src/scene.rs\""}}]}"#.into(),
                r#"{"step_index":2,"type":"GENERIC","status":"DONE","created_at":"2026-12-01T14:00:06Z","content":"scene contents"}"#.into(),
            ],
        );
        fixtures::write(
            &sub_transcript,
            &[
                r#"{"step_index":0,"type":"USER_INPUT","status":"DONE","created_at":"2026-12-01T14:00:10Z","content":"Find all clips"}"#.into(),
                r#"{"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","created_at":"2026-12-01T14:00:12Z","model":"gemini-3.8-flash-low","input_tokens":40000,"cache_read_tokens":10000,"output_tokens":1000,"content":"Found two clips."}"#.into(),
            ],
        );

        // Create a closed WAL-mode `conversation_summaries.db` (no -wal/-shm left on disk).
        let db_path = ag_base.join("conversation_summaries.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.pragma_update(None, "journal_mode", "WAL").unwrap();
            conn.execute_batch(
                "CREATE TABLE conversation_summaries (
                    conversation_id TEXT PRIMARY KEY,
                    title TEXT NOT NULL,
                    workspace_uris TEXT NOT NULL,
                    parent_conversation_id TEXT NOT NULL,
                    agent_name TEXT NOT NULL,
                    status TEXT NOT NULL,
                    not_fully_idle INTEGER NOT NULL,
                    killed INTEGER NOT NULL
                );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    "conv-main",
                    "Renderer Clip Audit",
                    r#"["file:///home/me/heron"]"#,
                    "",
                    "",
                    "CASCADE_RUN_STATUS_IDLE",
                    0,
                    0
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    "conv-sub",
                    "Clip Search",
                    r#"["file:///home/me/heron"]"#,
                    "conv-main",
                    "Codebase Researcher",
                    "CASCADE_RUN_STATUS_IDLE",
                    0,
                    0
                ],
            )
            .unwrap();
        }
        assert!(!sidecar(&db_path, "-wal").exists());

        fixture.places.antigravity_dirs.push(ag_base.clone());
        let (mut index, _) = refreshed(&fixture);

        // Must never create orphan `-wal` / `-shm` beside a closed Antigravity summary DB.
        assert!(!sidecar(&db_path, "-wal").exists());
        assert!(!sidecar(&db_path, "-shm").exists());

        let ag_sessions = index
            .sessions(&Filter {
                harness: Some(Harness::Antigravity),
                ..Filter::default()
            })
            .unwrap();
        assert_eq!(
            ag_sessions.len(),
            1,
            "helper must roll up under parent: {ag_sessions:?}"
        );
        let main = &ag_sessions[0];
        assert_eq!(main.id, "conv-main");
        assert_eq!(main.title.as_deref(), Some("Renderer Clip Audit"));
        assert_eq!(main.folder, "/home/me/heron");
        assert_eq!(main.asked, "Audit the renderer");
        assert_eq!(main.ended, Ending::Normally);
        assert_eq!(main.models, ["gemini-4-neon-xhigh"]);
        assert_eq!(main.helpers, 1);
        assert_eq!(main.context, Some(300_000));
        // Main: 100k in ($0.30) + 2k out ($0.03) + 200k cache ($0.03) = $0.36.
        // Helper: 40k in ($0.03) + 1k out ($0.00375) + 10k cache ($0.00075) = $0.0345.
        assert!(close(main.usage.cost, 0.36), "{:?}", main.usage);
        assert!(close(main.with_helpers.cost, 0.3945), "{:?}", main.with_helpers);
        assert_eq!(main.with_helpers.input, 140_000);
        assert_eq!(main.with_helpers.output, 3_000);

        let helpers = index.helpers(main.key).unwrap();
        assert_eq!(helpers.len(), 1);
        assert_eq!(helpers[0].agent_name.as_deref(), Some("Codebase Researcher"));
        assert_eq!(helpers[0].started_by, StartedBy::Agent);

        // Provider is separated as "antigravity" and Day grouping includes Harness::Antigravity.
        let from = time_of(iso_ms_of("2026-12-01T00:00:00Z"));
        let to = time_of(iso_ms_of("2026-12-02T00:00:00Z"));
        let providers = index.usage(Group::Provider, from, to).unwrap();
        assert!(
            providers
                .iter()
                .any(|p| p.name == "antigravity" && close(p.usage.cost, 0.3945))
        );
        let days = index.usage(Group::Day, from, to).unwrap();
        assert!(days.iter().any(|d| d.harness == Some(Harness::Antigravity)));

        // Incremental append to the transcript must preserve DB-synced title and folder.
        fixtures::append(
            &main_transcript,
            "{\"step_index\":3,\"type\":\"PLANNER_RESPONSE\",\"status\":\"DONE\",\"created_at\":\"2026-12-01T14:01:00Z\",\"model\":\"gemini-4-neon-xhigh\",\"input_tokens\":10000,\"cache_read_tokens\":0,\"output_tokens\":500,\"content\":\"All done.\"}\n",
        );
        index.refresh(&fixture.places, &mut |_| {}).unwrap();
        let after = index.session_at(&main_transcript).unwrap().unwrap();
        assert_eq!(after.title.as_deref(), Some("Renderer Clip Audit"));
        assert_eq!(after.folder, "/home/me/heron");
        assert_eq!(after.usage.input, 110_000);

        // Timeline attaches turn usage to the first real step and unfolds tool args cleanly.
        let timeline = crate::past::Timeline::read(Harness::Antigravity, &main_transcript).unwrap();
        assert_eq!(timeline.steps[1].kind, crate::past::Kind::Thought);
        assert!(timeline.steps[1].usage.is_some());
        let tool_step = timeline
            .steps
            .iter()
            .find(|s| matches!(s.kind, crate::past::Kind::Tool(_)))
            .unwrap();
        let unfolded = crate::past::unfold(Harness::Antigravity, &main_transcript, tool_step).unwrap();
        assert!(unfolded.text.contains("/home/me/heron/src/scene.rs"), "{unfolded:?}");
        assert_eq!(unfolded.output.as_deref(), Some("scene contents"));
    }

    /// Requests no one could make, of 5e18 tokens each, in one file: the sums of every
    /// session are still read. SQLite stopped them all with "integer overflow".
    #[test]
    fn token_counts_no_request_could_have_leave_every_sum_readable() {
        let fixture = Fixture::new();
        let request = |hour: &str, id: &str| {
            format!(
                r#"{{"type":"assistant","cwd":"/w/h","timestamp":"2026-11-23T{hour}:00:00.000Z","requestId":"{id}","message":{{"model":"claude-opus-5-5","id":"{id}","content":[],"usage":{{"input_tokens":5e18}}}}}}"#
            )
        };
        let file = fixture
            .root
            .join("claude/-w-h/0b7e8c1a-5d2f-4c3e-9a61-2f4d8e6b1c07.jsonl");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fixtures::write(&file, &[request("10", "h1"), request("11", "h2")]);
        let (mut index, _) = refreshed(&fixture);
        // One more in an hour already booked, read on its own: added to it in the index.
        fixtures::append(&file, &format!("{}\n", request("10", "h3")));
        index.refresh(&fixture.places, &mut |_| {}).unwrap();
        let sessions = index.sessions(&Filter::default()).unwrap();
        assert_eq!(sessions.len(), 3);
        let huge = sessions.iter().find(|session| session.folder == "/w/h").unwrap();
        // Each count is taken as the most a request can use.
        assert_eq!(huge.usage.input, 3 * MOST_TOKENS as u64);
        for group in [Group::Day, Group::Model, Group::Folder, Group::Provider, Group::Session] {
            index.usage(group, UNIX_EPOCH, SystemTime::now()).unwrap();
        }
    }

    /// An index made before counts were cut still holds what its files said, and a session
    /// may hold more requests than a sum of the most each can use fits: its sums are still read.
    #[test]
    fn sums_are_read_whatever_counts_the_index_holds() {
        let fixture = Fixture::new();
        let (index, _) = refreshed(&fixture);
        let key = index.session_at(&fixture.claude_main).unwrap().unwrap().key;
        for hour in [100, 101] {
            index
                .db
                .borrow()
                .execute(
                    "INSERT INTO spend (session, hour, provider, model, call, priced, requests, input, output,
                                        reasoning, cache_read, cache_write, cost)
                     VALUES (?1, ?2, 'anthropic', 'claude-opus-5-5', 0, ?3, 1, 5000000000000000000, 0, 0, 0, 0,
                             NULL)",
                    params![key, hour, Priced::Table.number()],
                )
                .unwrap();
        }
        let session = index.session(key).unwrap().unwrap();
        assert!(session.usage.input >= 10_000_000_000_000_000_000, "{:?}", session.usage);
        index.usage(Group::Provider, UNIX_EPOCH, SystemTime::now()).unwrap();
    }

    /// A pipe where a helper's `.meta.json` is, and a link where an Antigravity transcript is,
    /// are not opened: the pipe held the index and its lock for good, and a link to
    /// `/dev/zero` was read until the memory ran out.
    #[test]
    fn a_pipe_or_a_link_in_the_session_folders_is_not_opened() {
        let fixture = Fixture::new();
        let meta = fixture.claude_helper.with_extension("meta.json");
        fs::remove_file(&meta).unwrap();
        fixtures::pipe(&meta);
        let antigravity = fixture.root.join(".gemini/antigravity");
        let logs = antigravity.join("brain/0b7e8c1a-5d2f-4c3e-9a61-2f4d8e6b1c07/.system_generated/logs");
        fs::create_dir_all(&logs).unwrap();
        let elsewhere = fixture.root.join("transcript.jsonl");
        fixtures::write(
            &elsewhere,
            &[r#"{"step_index":0,"type":"USER_INPUT","status":"DONE","created_at":"2026-12-01T14:00:00Z","content":"Linked in"}"#.into()],
        );
        std::os::unix::fs::symlink(&elsewhere, logs.join("transcript.jsonl")).unwrap();
        let places = Places {
            antigravity_dirs: vec![antigravity],
            ..fixture.places.clone()
        };
        let path = fixture.index.clone();
        let index = fixtures::soon(move || {
            let mut index = Index::open(&path).unwrap();
            index.refresh(&places, &mut |_| {}).unwrap();
            index
        });
        // The helper is read, named by its file as one without a `.meta.json` is.
        let helper = index.session_at(&fixture.claude_helper).unwrap().unwrap();
        assert_eq!(helper.agent_name.as_deref(), Some("agent-a1"));
        let linked = Filter {
            harness: Some(Harness::Antigravity),
            ..Filter::default()
        };
        assert_eq!(index.sessions(&linked).unwrap(), []);
    }

    /// A file bigger than any session (a sparse one costs nothing on disk) is not read: read
    /// whole, it took as much memory as it said it held.
    #[test]
    fn a_session_file_bigger_than_any_session_is_not_read() {
        let fixture = Fixture::new();
        let file = fixture
            .root
            .join("claude/-w-big/0b7e8c1a-5d2f-4c3e-9a61-2f4d8e6b1c07.jsonl");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fixtures::write(
            &file,
            &[r#"{"type":"user","origin":{"kind":"human"},"cwd":"/w/big","timestamp":"2026-11-23T09:00:00.000Z","message":{"role":"user","content":"Big"}}"#.into()],
        );
        File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_len(MOST_FILE + 1)
            .unwrap();
        let (index, _) = refreshed(&fixture);
        assert_eq!(index.session_at(&file).unwrap(), None);
        assert_eq!(index.sessions(&Filter::default()).unwrap().len(), 2);
    }
}
