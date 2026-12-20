//! Questions for the person at the window: Heron's sandbox server asks one before a tool call
//! the rules say to ask about, and its site filter asks one when a sandbox tries a site it was
//! not given.
//!
//! A question is a file in `~/.local/state/heron/asks/`, `<id>.json`, readable by its owner
//! only, written beside and then renamed into place, so that the window never reads half of
//! one. The window finds the questions with one `stat` of the folder a look, shows them under
//! "Asks you", and sends the answer over the asker's own Unix socket in the same folder: one
//! JSON line each way. The first answer wins. The asker deletes the file once the question is
//! answered, given up on or withdrawn.
//!
//! A question whose asker has died is stale: the window ignores it, and the next asker to start
//! deletes it. When no window is open, the asker shows a desktop notice itself.

use std::{
    collections::{HashMap, HashSet},
    fs::{self, DirBuilder, File, OpenOptions, TryLockError},
    future::Future,
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    os::unix::{
        fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
        net::UnixStream as StdStream,
    },
    path::{Path, PathBuf},
    pin::Pin,
    process::{Child, Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader as AsyncBufReader},
    net::{UnixListener, UnixStream},
    sync::oneshot,
    task::JoinHandle,
};

use crate::audit::{self, Asking};

/// The version of the files and of what goes over the sockets.
pub const VERSION: u32 = 1;
/// The socket of Heron's site filter.
pub const PROXY_SOCKET: &str = "proxy.sock";
/// How long either side of a socket waits for the other.
const TALK: Duration = Duration::from_secs(5);
/// The longest line a socket takes.
const MOST_LINE: u64 = 64 * 1024;
/// How often a tool call that waits for an answer says so to its client.
const PROGRESS_EVERY: Duration = Duration::from_secs(30);

/// One question, as its file holds it.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Question {
    pub v: u32,
    /// `q-` and 12 hexadecimal digits; also the file's name.
    pub id: String,
    /// In seconds since 1970.
    pub asked_at: u64,
    /// When the asker gives up and refuses by itself; `None` while it waits as long as it takes.
    pub gives_up_at: Option<u64>,
    pub asker: Asker,
    pub about: About,
    /// Who is behind a tool call.
    #[serde(default)]
    pub agent: Option<Agent>,
    /// What `heron <name>` opens the window on, for a desktop notice's "Open Heron".
    #[serde(default)]
    pub open: Option<String>,
    /// The question in a few words: "Give a new sandbox the whole internet?".
    pub title: String,
    /// What it is about, in a sentence or two.
    pub detail: String,
    pub choices: Vec<Choice>,
    /// Whether the person may say why, for the agent to read.
    pub note: bool,
}

/// The process that asks, and the socket it takes the answer on.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct Asker {
    pub pid: u32,
    /// When it started, in clock ticks since the PC started: with the pid, it names one process.
    pub started: u64,
    /// The socket's file name in the questions' folder.
    pub socket: String,
}

impl Asker {
    /// This process, answered on `socket`.
    pub fn this_process(socket: &str) -> Self {
        let pid = std::process::id();
        Self {
            pid,
            started: start_time(pid).unwrap_or(0),
            socket: socket.to_owned(),
        }
    }

    pub fn alive(&self) -> bool {
        start_time(self.pid) == Some(self.started)
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// A tool call waits on it.
    Tool,
    /// A sandbox tried a site it was not given.
    Site,
}

/// What a question is about.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
pub struct About {
    pub kind: Kind,
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub call_id: Option<String>,
    #[serde(default)]
    pub env_id: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    /// The rule that asks, as the rules file names it.
    pub rule: String,
    #[serde(default)]
    pub arguments: Option<Value>,
    /// How often the sandbox tried the site, and when it last did.
    #[serde(default)]
    pub tries: Option<u32>,
    #[serde(default)]
    pub last_tried_at: Option<u64>,
}

/// Who is behind a tool call, as the server that asks can tell.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug, Default)]
pub struct Agent {
    /// The programs above the server, nearest first: `40001:omp,39990:bash`.
    pub ancestors: String,
    pub tern_pane: Option<String>,
    /// The MCP client's name and version: `omp 19.1.1`.
    pub client: Option<String>,
}

/// One answer the person may give: `allow`, and the words on its button, "Allow".
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Hash, Debug)]
pub struct Choice {
    pub key: String,
    pub label: String,
}

impl Choice {
    pub fn new(key: &str, label: &str) -> Self {
        Self {
            key: key.to_owned(),
            label: label.to_owned(),
        }
    }
}

impl Question {
    /// What the action log keeps of it.
    pub fn asking(&self) -> Asking {
        Asking {
            question_id: self.id.clone(),
            call_id: self.about.call_id.clone(),
            rule: self.about.rule.clone(),
            env_id: self.about.env_id.clone(),
            host: self.about.host.clone(),
        }
    }
}

/// When process `pid` started, in clock ticks since the PC started: field 22 of
/// `/proc/<pid>/stat`.
pub fn start_time(pid: u32) -> Option<u64> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name may hold spaces and brackets, so it ends at the last bracket; field 3 follows.
    let (_, tail) = stat.rsplit_once(')')?;
    tail.split_whitespace().nth(19)?.parse().ok()
}

/// Where the questions are: `~/.local/state/heron/asks`.
pub fn dir() -> Result<PathBuf> {
    Ok(crate::state_dir()?.join("asks"))
}

/// A new question's id.
pub fn new_id() -> Result<String> {
    Ok(format!("q-{}", crate::random_hex(12)?))
}

fn make_dir(dir: &Path) -> Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("could not create {}", dir.display()))?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))
        .with_context(|| format!("could not set permissions on {}", dir.display()))
}

fn is_dead_socket(err: &std::io::Error) -> bool {
    matches!(err.kind(), ErrorKind::ConnectionRefused | ErrorKind::NotFound)
}

fn file_of(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.json"))
}

/// Whether `name` is a socket's name an asker could have given: no path, nothing odd.
pub fn valid_socket(name: &str) -> bool {
    name.strip_suffix(".sock").is_some_and(|stem| {
        !stem.is_empty()
            && stem
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    })
}

/// Puts `question` in the folder `dir`: written beside, readable by its owner only, then
/// renamed into place. Posting it again replaces it.
pub fn post(dir: &Path, question: &Question) -> Result<()> {
    make_dir(dir)?;
    let aside = dir.join(format!(".{}.tmp", question.id));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&aside)
        .with_context(|| format!("could not write {}", aside.display()))?;
    file.write_all(&serde_json::to_vec_pretty(question)?)
        .context("could not write a question")?;
    drop(file);
    fs::rename(&aside, file_of(dir, &question.id)).context("could not put a question in place")
}

/// Takes the question `id` out of the folder `dir`.
pub fn remove(dir: &Path, id: &str) {
    let _ = fs::remove_file(file_of(dir, id));
}

/// Every question in the folder that parses, with its file.
fn read_all(dir: &Path) -> Vec<(PathBuf, Question)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let id = path.file_name()?.to_str()?.strip_suffix(".json")?.to_owned();
            // Its file stays small; a larger one is not a question.
            let mut text = String::new();
            File::open(&path).ok()?.take(MOST_LINE).read_to_string(&mut text).ok()?;
            let question: Question = serde_json::from_str(&text).ok()?;
            (question.id == id && question.v == VERSION && valid_socket(&question.asker.socket))
                .then_some((path, question))
        })
        .collect()
}

/// Every open question in the folder `dir`, oldest first: those whose asker still lives.
pub fn open_questions(dir: &Path) -> Vec<Question> {
    let mut open: Vec<Question> = read_all(dir)
        .into_iter()
        .map(|(_, question)| question)
        .filter(|question| question.asker.alive())
        .collect();
    open.sort_by(|a, b| (a.asked_at, &a.id).cmp(&(b.asked_at, &b.id)));
    open
}

/// Deletes the questions in `dir` whose asker has died, and the sockets nobody listens on.
pub fn sweep(dir: &Path) {
    for (path, question) in read_all(dir) {
        if !question.asker.alive() {
            let _ = fs::remove_file(path);
        }
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    for path in entries.filter_map(|entry| Some(entry.ok()?.path())) {
        let is_socket = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(valid_socket);
        if is_socket
            && let Err(err) = StdStream::connect(&path)
            && is_dead_socket(&err)
        {
            let _ = fs::remove_file(path);
        }
    }
}

/// Async wrapper around [`sweep`] for callers on a Tokio runtime.
pub async fn sweep_async(dir: PathBuf) {
    let _ = tokio::task::spawn_blocking(move || sweep(&dir)).await;
}

/// When the folder `dir` last changed: a question came, went, or was asked again.
pub fn changed_at(dir: &Path) -> Option<SystemTime> {
    fs::metadata(dir).and_then(|about| about.modified()).ok()
}

/// What goes over an asker's socket.
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
#[serde(tag = "do", rename_all = "kebab-case")]
pub enum Request {
    /// The window answers a question.
    Answer {
        id: String,
        choice: String,
        #[serde(default)]
        note: Option<String>,
    },
    /// Is anyone there? The site filter says yes.
    Hello,
    /// The sites the site filter blocked for the sandbox `env_id` since `since_ms`, in
    /// milliseconds since 1970.
    Blocked { env_id: String, since_ms: u64 },
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    v: u32,
    #[serde(flatten)]
    request: Request,
}

/// What an asker does with what comes in on its socket: the reply, a JSON object with `ok`.
pub type Handler = Arc<dyn Fn(Request) -> Pin<Box<dyn Future<Output = Value> + Send>> + Send + Sync>;

/// The reply that refuses with `error`.
pub fn refusal(error: &str) -> Value {
    json!({"ok": false, "error": error})
}

/// Whether the process `pid` is Heron's window: the `heron` program in this one's folder. This
/// keeps an agent from answering its own question with `socat`. It is a speed bump, not a wall:
/// an agent with a shell as the same user can connect and then start `heron` in that process,
/// or edit the rules file.
pub fn is_window(pid: u32) -> bool {
    let Ok(exe) = fs::read_link(format!("/proc/{pid}/exe")) else {
        return false;
    };
    let exe = PathBuf::from(exe.to_string_lossy().trim_end_matches(" (deleted)"));
    let Ok(own) = std::env::current_exe() else {
        return false;
    };
    exe.file_name() == Some("heron".as_ref()) && exe.parent() == own.parent()
}

/// A socket being listened on. It is closed and its file deleted when this is dropped.
pub struct Listening {
    path: PathBuf,
    task: JoinHandle<()>,
}

impl Drop for Listening {
    fn drop(&mut self) {
        self.task.abort();
        let _ = fs::remove_file(&self.path);
    }
}

/// Listens on the socket `path`, readable by its owner only, giving each request to `handler`.
/// An answer is taken only from a process `may_answer` says yes to. A socket file nobody
/// listens on is replaced; one that is listened on is an error.
pub async fn listen(path: PathBuf, may_answer: fn(u32) -> bool, handler: Handler) -> Result<Listening> {
    if let Some(dir) = path.parent() {
        make_dir(dir)?;
    }
    if fs::symlink_metadata(&path).is_ok() {
        match UnixStream::connect(&path).await {
            Ok(_) => bail!("{} is already listened on", path.display()),
            Err(err) if is_dead_socket(&err) => {
                let _ = fs::remove_file(&path);
            }
            Err(err) => {
                return Err(err).with_context(|| format!("{} is already in use", path.display()));
            }
        }
    }
    let listener = UnixListener::bind(&path).with_context(|| format!("could not listen on {}", path.display()))?;
    if let Err(err) = fs::set_permissions(&path, fs::Permissions::from_mode(0o600)) {
        let _ = fs::remove_file(&path);
        return Err(err).with_context(|| format!("could not set permissions on {}", path.display()));
    }
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                // Out of files, say: not a reason to spin.
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            };
            let handler = handler.clone();
            tokio::spawn(async move {
                let _ = talk(stream, may_answer, handler).await;
            });
        }
    });
    Ok(Listening { path, task })
}

/// One request and its reply.
async fn talk(stream: UnixStream, may_answer: fn(u32) -> bool, handler: Handler) -> Result<()> {
    let peer = stream
        .peer_cred()
        .ok()
        .and_then(|cred| cred.pid())
        .and_then(|pid| u32::try_from(pid).ok());
    let (read, mut write) = stream.into_split();
    let mut line = String::new();
    tokio::time::timeout(TALK, AsyncBufReader::new(read.take(MOST_LINE)).read_line(&mut line)).await??;
    let reply = match serde_json::from_str::<Envelope>(&line) {
        Err(error) => refusal(&format!("not understood: {error}")),
        Ok(Envelope { v, .. }) if v != VERSION => refusal(&format!("version {v} is not spoken here")),
        Ok(Envelope {
            request: Request::Answer { .. },
            ..
        }) if !peer.is_some_and(may_answer) => refusal("only Heron's window may answer"),
        Ok(Envelope { request, .. }) => handler(request).await,
    };
    let mut out = serde_json::to_vec(&reply)?;
    out.push(b'\n');
    tokio::time::timeout(TALK, write.write_all(&out)).await??;
    Ok(())
}

/// Sends `request` to the socket `path` and gives back the reply, from async code.
pub async fn request(path: &Path, request: Request) -> Result<Value> {
    let talk = async {
        let mut stream = UnixStream::connect(path).await?;
        let mut line = serde_json::to_vec(&Envelope { v: VERSION, request })?;
        line.push(b'\n');
        stream.write_all(&line).await?;
        let mut reply = String::new();
        AsyncBufReader::new(stream.take(MOST_LINE))
            .read_line(&mut reply)
            .await?;
        anyhow::Ok(serde_json::from_str::<Value>(&reply)?)
    };
    tokio::time::timeout(TALK, talk)
        .await
        .context("it did not answer in time")?
}

/// `Ok` when `reply` says ok, else its error.
pub fn accepted(reply: &Value) -> Result<()> {
    if reply.get("ok").and_then(Value::as_bool) == Some(true) {
        return Ok(());
    }
    let error = reply.get("error").and_then(Value::as_str).unwrap_or("it refused");
    bail!("{error}")
}

/// Gives the question `id` the answer `choice`, with `note`, over the socket `socket` in the
/// folder `dir`. For the window, which is not async.
pub fn answer(dir: &Path, socket: &str, id: &str, choice: &str, note: Option<&str>) -> Result<()> {
    ensure!(valid_socket(socket), "the question names a socket Heron does not know");
    let mut stream = StdStream::connect(dir.join(socket)).context("whoever asked no longer listens")?;
    stream.set_read_timeout(Some(TALK))?;
    stream.set_write_timeout(Some(TALK))?;
    let request = Request::Answer {
        id: id.to_owned(),
        choice: choice.to_owned(),
        note: note.map(str::to_owned).filter(|note| !note.trim().is_empty()),
    };
    let mut line = serde_json::to_vec(&Envelope { v: VERSION, request })?;
    line.push(b'\n');
    stream.write_all(&line)?;
    let mut reply = String::new();
    BufReader::new(stream.take(MOST_LINE))
        .read_line(&mut reply)
        .context("whoever asked did not reply")?;
    accepted(&serde_json::from_str(&reply).context("whoever asked replied with nonsense")?)
}

/// Where a process asks and how: the folder, the action log, who may answer, and how the desktop
/// is told when no window is open. Tests put their own here.
#[derive(Clone)]
pub struct Place {
    pub dir: PathBuf,
    pub log: PathBuf,
    pub may_answer: fn(u32) -> bool,
    pub tell: fn(&Question) -> Option<Notice>,
}

impl Place {
    /// The user's own: their questions' folder and action log, the window only, and a desktop
    /// notice when no window is open.
    pub fn of_user() -> Result<Self> {
        Ok(Self {
            dir: dir()?,
            log: audit::path()?,
            may_answer: is_window,
            tell: tell_desktop,
        })
    }
}

/// An answer the person gave.
#[derive(Clone, PartialEq, Debug)]
pub struct Given {
    pub choice: String,
    pub note: Option<String>,
}

/// How a question ended.
#[derive(Clone, PartialEq, Debug)]
pub enum Outcome {
    Answered(Given),
    /// No answer came in time.
    TimedOut,
    /// The question was taken back before an answer came: the call was cancelled.
    Withdrawn,
}

impl Outcome {
    /// As the action log says it.
    pub fn word(&self) -> &str {
        match self {
            Self::Answered(given) => &given.choice,
            Self::TimedOut => "timed-out",
            Self::Withdrawn => "withdrawn",
        }
    }
}

/// The questions of one process that wait on their answer, by id, with the answers they take;
/// and those already answered.
#[derive(Default)]
struct Waiting {
    open: HashMap<String, (Vec<String>, oneshot::Sender<Given>)>,
    done: HashSet<String>,
}

/// Where the tool calls of one server process ask: its socket, and the questions that wait.
pub struct Desk {
    place: Place,
    socket: String,
    waiting: Arc<Mutex<Waiting>>,
    _listening: Listening,
}

struct AskGuard<'a> {
    dir: &'a Path,
    waiting: &'a Mutex<Waiting>,
    id: &'a str,
    active: bool,
}

impl Drop for AskGuard<'_> {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        let mut waiting = lock(self.waiting);
        waiting.open.remove(self.id);
        waiting.done.insert(self.id.to_owned());
        drop(waiting);
        remove(self.dir, self.id);
    }
}

impl Desk {
    /// Opens the socket `socket` in the place's folder, after clearing what dead askers left.
    pub async fn open(place: Place, socket: &str) -> Result<Self> {
        ensure!(valid_socket(socket), "{socket:?} is not a socket's name");
        make_dir(&place.dir)?;
        let dir = place.dir.clone();
        tokio::task::spawn_blocking(move || sweep(&dir))
            .await
            .context("could not sweep stale questions")?;
        let waiting = Arc::new(Mutex::new(Waiting::default()));
        let handler: Handler = {
            let waiting = waiting.clone();
            Arc::new(move |request| {
                let reply = take_answer(&waiting, request);
                Box::pin(async move { reply })
            })
        };
        let listening = listen(place.dir.join(socket), place.may_answer, handler).await?;
        Ok(Self {
            place,
            socket: socket.to_owned(),
            waiting,
            _listening: listening,
        })
    }

    pub fn socket(&self) -> &str {
        &self.socket
    }

    /// Asks `question` and waits for its answer, at most `wait`, or until `withdrawn` is
    /// ready. `progress` is called every 30 seconds with how long it has waited. The question
    /// is in the folder while it waits, and written into the action log when it is asked and
    /// when it ends.
    pub async fn ask(
        &self,
        question: Question,
        wait: Duration,
        withdrawn: impl Future<Output = ()>,
        mut progress: impl FnMut(Duration),
    ) -> Result<Outcome> {
        let id = question.id.clone();
        let (sender, mut answer) = oneshot::channel();
        let keys = question.choices.iter().map(|choice| choice.key.clone()).collect();
        lock(&self.waiting).open.insert(id.clone(), (keys, sender));
        let mut guard = AskGuard {
            dir: &self.place.dir,
            waiting: &self.waiting,
            id: &id,
            active: true,
        };
        post(&self.place.dir, &question)?;
        let asking = question.asking();
        if let Err(error) = audit::asked(&self.place.log, &asking) {
            eprintln!("{error:#}");
        }
        let _notice = (self.place.tell)(&question);
        // Tokio's clock, which tests can run ahead.
        let started = tokio::time::Instant::now();
        let give_up = tokio::time::sleep(wait);
        let mut every = tokio::time::interval_at(started + PROGRESS_EVERY, PROGRESS_EVERY);
        tokio::pin!(withdrawn, give_up);
        let mut outcome = loop {
            tokio::select! {
                biased;
                given = &mut answer => break given.map_or(Outcome::Withdrawn, Outcome::Answered),
                () = &mut withdrawn => break Outcome::Withdrawn,
                () = &mut give_up => break Outcome::TimedOut,
                _ = every.tick() => progress(started.elapsed()),
            }
        };
        let removed = {
            let mut waiting = lock(&self.waiting);
            let removed = waiting.open.remove(&id);
            waiting.done.insert(id.clone());
            removed
        };
        if removed.is_none()
            && !matches!(outcome, Outcome::Answered(_))
            && let Ok(given) = answer.try_recv()
        {
            outcome = Outcome::Answered(given);
        }
        remove(&self.place.dir, &id);
        guard.active = false;
        let millis = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let note = match &outcome {
            Outcome::Answered(given) => given.note.as_deref(),
            _ => None,
        };
        if let Err(error) = audit::answered(&self.place.log, &asking, outcome.word(), millis, note) {
            eprintln!("{error:#}");
        }
        Ok(outcome)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Hands an answer that came in on a desk's socket to the question that waits on it.
fn take_answer(waiting: &Mutex<Waiting>, request: Request) -> Value {
    let Request::Answer { id, choice, note } = request else {
        return refusal("this asker only takes answers");
    };
    let mut waiting = lock(waiting);
    if waiting.done.contains(&id) {
        return refusal("already answered");
    }
    match waiting.open.get(&id) {
        None => return refusal("no such question"),
        Some((keys, _)) if !keys.contains(&choice) => return refusal(&format!("{choice:?} is not an answer to it")),
        Some(_) => {}
    }
    let Some((_, sender)) = waiting.open.remove(&id) else {
        return refusal("no such question");
    };
    waiting.done.insert(id);
    match sender.send(Given { choice, note }) {
        Ok(()) => json!({"ok": true}),
        Err(_) => refusal("it is no longer waiting"),
    }
}

/// Where every open window holds a shared lock for as long as it is open.
pub fn window_lock() -> Result<PathBuf> {
    Ok(crate::state_dir()?.join("window.lock"))
}

/// Opens the lock file at `path`, for its owner only, making its folder when it is missing.
pub fn open_lock(path: &Path) -> std::io::Result<File> {
    if let Some(dir) = path.parent() {
        DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    }
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(path)
}

/// Takes the window's share of the lock at `path`: kept until the file is closed.
pub fn hold_window(path: &Path) -> Result<File> {
    let file = open_lock(path).with_context(|| format!("could not open {}", path.display()))?;
    file.lock_shared().context("could not lock the window's lock")?;
    Ok(file)
}

/// Whether a window holds the lock at `path`: then no other can take it whole.
pub fn window_open(path: &Path) -> bool {
    let Ok(file) = open_lock(path) else { return false };
    matches!(file.try_lock(), Err(TryLockError::WouldBlock))
}

/// Whether an asker shows a desktop notice: only when no window is open, which tells of the
/// question itself, and when notifications are not switched off in `switched_off`.
pub fn should_tell(lock: &Path, switched_off: &Path) -> bool {
    let off = fs::read_to_string(switched_off).unwrap_or_default();
    !window_open(lock) && !off.lines().any(|line| line.trim() == "notify")
}

/// A desktop notice an asker shows. It is taken away when this is dropped: the question it
/// tells of is over.
pub struct Notice(Child);

impl Notice {
    /// The notice `child` shows, for as long as it runs.
    pub fn shown_by(child: Child) -> Self {
        Self(child)
    }
}

impl Drop for Notice {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn notify_send_args(question: &Question) -> [String; 7] {
    [
        "--app-name=Heron".to_owned(),
        "--icon=heron".to_owned(),
        "--action=open=Open Heron".to_owned(),
        "--wait".to_owned(),
        "--".to_owned(),
        question.title.clone(),
        markup(&question.detail),
    ]
}

/// `text` as it shows in a notification's body, which the desktop may read as markup: `<`,
/// `>` and `&` in an agent's command or path would be taken as tags, a link among them.
fn markup(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Tells the desktop of `question` when no window is open: its title and detail, and
/// "Open Heron", which opens the window on what it is about.
pub fn tell_desktop(question: &Question) -> Option<Notice> {
    let lock = window_lock().ok()?;
    let switched_off = crate::config_dir().ok()?.join("switched-off");
    if !should_tell(&lock, &switched_off) {
        return None;
    }
    let mut child = Command::new("notify-send")
        .args(notify_send_args(question))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let printed = child.stdout.take()?;
    let open = question.open.clone();
    std::thread::spawn(move || {
        let clicked = BufReader::new(printed)
            .lines()
            .map_while(Result::ok)
            .any(|line| line.trim() == "open");
        if clicked {
            open_window(open.as_deref());
        }
    });
    Some(Notice(child))
}

/// Starts Heron's window on `thing`: the `heron` program beside this one, else the one on PATH.
fn open_window(thing: Option<&str>) {
    let beside = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("heron")))
        .filter(|heron| heron.exists());
    let mut command = Command::new(beside.unwrap_or_else(|| PathBuf::from("heron")));
    command
        .args(thing)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Ok(mut child) = command.spawn() {
        std::thread::spawn(move || child.wait());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of its own in the temporary one.
    fn folder() -> PathBuf {
        let dir = crate::test_tmp().join(format!("heron-asks-test-{}", crate::random_hex(12).unwrap()));
        fs::create_dir(&dir).unwrap();
        dir
    }

    fn place(dir: &Path) -> Place {
        Place {
            dir: dir.join("asks"),
            log: dir.join("actions.jsonl"),
            may_answer: |_| true,
            tell: |_| None,
        }
    }

    fn question(socket: &str) -> Question {
        Question {
            v: VERSION,
            id: new_id().unwrap(),
            asked_at: 1_795_430_000,
            gives_up_at: Some(1_795_430_600),
            asker: Asker::this_process(socket),
            about: About {
                kind: Kind::Tool,
                tool: Some("spawn_env".into()),
                call_id: Some("c1".into()),
                env_id: None,
                host: None,
                port: None,
                rule: "network.internet".into(),
                arguments: Some(json!({"template": "debian-13", "network": "internet"})),
                tries: None,
                last_tried_at: None,
            },
            agent: Some(Agent {
                ancestors: "40001:omp".into(),
                tern_pane: Some("7".into()),
                client: Some("omp 19.1.1".into()),
            }),
            open: None,
            title: "Give a new sandbox the whole internet?".into(),
            detail: "A debian-13 container for 30 min.".into(),
            choices: vec![
                Choice::new("allow", "Allow"),
                Choice::new("allow-session", "Allow for this session"),
                Choice::new("deny", "Deny"),
            ],
            note: true,
        }
    }

    fn events(log: &Path) -> Vec<Value> {
        fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// Waits until the folder holds one question, and gives it back.
    async fn posted(dir: &Path) -> Question {
        for _ in 0..200 {
            if let [one] = &open_questions(dir)[..] {
                return one.clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no question was posted");
    }

    #[test]
    fn a_question_is_private_whole_and_read_back_only_while_its_asker_lives() {
        use std::os::unix::fs::PermissionsExt;
        let dir = folder();
        let asks = dir.join("asks");
        let alive = question("server-ab12.sock");
        post(&asks, &alive).unwrap();
        let mut dead = question("server-cd34.sock");
        dead.asker.started += 1;
        post(&asks, &dead).unwrap();
        let mut odd = question("../elsewhere.sock");
        odd.asked_at -= 1;
        post(&asks, &odd).unwrap();
        assert_eq!(fs::metadata(&asks).unwrap().permissions().mode() & 0o777, 0o700);
        let file = file_of(&asks, &alive.id);
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(
            open_questions(&asks),
            std::slice::from_ref(&alive),
            "not the dead asker's, nor one with a path for a socket"
        );
        sweep(&asks);
        assert!(
            !file_of(&asks, &dead.id).exists(),
            "a dead asker's question is swept away"
        );
        assert!(file.exists());
        assert!(
            fs::read_dir(&asks)
                .unwrap()
                .all(|entry| !entry.unwrap().file_name().to_string_lossy().ends_with(".tmp")),
            "nothing is left beside"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn the_first_answer_wins_and_the_question_goes() {
        let dir = folder();
        let place = place(&dir);
        let desk = Desk::open(place.clone(), "server-test1.sock").await.unwrap();
        let asked = question(desk.socket());
        let window = {
            let place = place.clone();
            tokio::spawn(async move {
                let seen = posted(&place.dir).await;
                tokio::task::spawn_blocking(move || {
                    let first = answer(&place.dir, &seen.asker.socket, &seen.id, "deny", Some("use sites"));
                    let second = answer(&place.dir, &seen.asker.socket, &seen.id, "allow", None);
                    let unknown = answer(&place.dir, &seen.asker.socket, "q-000000000000", "allow", None);
                    (
                        first.map_err(|e| e.to_string()),
                        second.map_err(|e| e.to_string()),
                        unknown.map_err(|e| e.to_string()),
                    )
                })
                .await
                .unwrap()
            })
        };
        let outcome = desk
            .ask(asked.clone(), Duration::from_secs(60), std::future::pending(), |_| {})
            .await
            .unwrap();
        assert_eq!(
            outcome,
            Outcome::Answered(Given {
                choice: "deny".into(),
                note: Some("use sites".into())
            })
        );
        let (first, second, unknown) = window.await.unwrap();
        assert_eq!(first, Ok(()));
        assert_eq!(second, Err("already answered".into()));
        assert_eq!(unknown, Err("no such question".into()));
        assert!(
            !file_of(&place.dir, &asked.id).exists(),
            "the question is gone once answered"
        );
        let log = events(&place.log);
        assert_eq!(log[0]["event"], "asked");
        assert_eq!(log[0]["rule"], "network.internet");
        assert_eq!(log[1]["event"], "answered");
        assert_eq!(
            (&log[1]["answer"], &log[1]["note"]),
            (&json!("deny"), &json!("use sites"))
        );
        drop(desk);
        assert!(
            !place.dir.join("server-test1.sock").exists(),
            "the socket goes with its desk"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    /// With nobody answering, the call is refused once the wait is over: ten minutes by the
    /// rules, told here on a clock that runs ahead whenever nothing else happens.
    #[tokio::test(start_paused = true)]
    async fn a_question_nobody_answers_times_out_after_its_wait() {
        let dir = folder();
        let place = place(&dir);
        let desk = Desk::open(place.clone(), "server-test2.sock").await.unwrap();
        let asked = question(desk.socket());
        let mut told = Vec::new();
        let started = tokio::time::Instant::now();
        let outcome = desk
            .ask(
                asked.clone(),
                Duration::from_secs(600),
                std::future::pending(),
                |waited| told.push(waited.as_secs() / 30),
            )
            .await
            .unwrap();
        assert_eq!(outcome, Outcome::TimedOut);
        assert_eq!(started.elapsed(), Duration::from_secs(600));
        assert_eq!(told, (1..20).collect::<Vec<_>>(), "it said it waits every 30 seconds");
        assert!(!file_of(&place.dir, &asked.id).exists());
        assert_eq!(events(&place.log)[1]["answer"], "timed-out");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn a_withdrawn_question_goes_and_takes_no_late_answer() {
        let dir = folder();
        let place = place(&dir);
        let desk = Desk::open(place.clone(), "server-test3.sock").await.unwrap();
        let asked = question(desk.socket());
        let (cancel, cancelled) = oneshot::channel::<()>();
        let withdrawn = async move {
            let _ = cancelled.await;
        };
        let canceller = {
            let dir = place.dir.clone();
            tokio::spawn(async move {
                posted(&dir).await;
                let _ = cancel.send(());
            })
        };
        let outcome = desk
            .ask(asked.clone(), Duration::from_secs(60), withdrawn, |_| {})
            .await
            .unwrap();
        canceller.await.unwrap();
        assert_eq!(outcome, Outcome::Withdrawn);
        assert!(!file_of(&place.dir, &asked.id).exists());
        let late = tokio::task::spawn_blocking({
            let (dir, socket, id) = (place.dir.clone(), asked.asker.socket.clone(), asked.id.clone());
            move || answer(&dir, &socket, &id, "allow", None).map_err(|e| e.to_string())
        });
        assert_eq!(late.await.unwrap(), Err("already answered".into()));
        assert_eq!(events(&place.log)[1]["answer"], "withdrawn");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn only_the_window_may_answer_and_only_with_an_answer_it_was_offered() {
        let dir = folder();
        let mut place = place(&dir);
        place.may_answer = |_| false;
        let desk = Desk::open(place.clone(), "server-test4.sock").await.unwrap();
        let asked = question(desk.socket());
        let dir_of = place.dir.clone();
        let window = tokio::spawn(async move {
            let seen = posted(&dir_of).await;
            tokio::task::spawn_blocking(move || answer(&dir_of, &seen.asker.socket, &seen.id, "allow", None))
                .await
                .unwrap()
                .map_err(|e| e.to_string())
        });
        let outcome = desk
            .ask(asked, Duration::from_millis(500), std::future::pending(), |_| {})
            .await
            .unwrap();
        assert_eq!(window.await.unwrap(), Err("only Heron's window may answer".into()));
        assert_eq!(outcome, Outcome::TimedOut);
        let waiting = Mutex::new(Waiting::default());
        let (sender, _answer) = oneshot::channel();
        lock(&waiting).open.insert("q-1".into(), (vec!["allow".into()], sender));
        let odd = Request::Answer {
            id: "q-1".into(),
            choice: "allow-forever".into(),
            note: None,
        };
        assert_eq!(
            take_answer(&waiting, odd),
            refusal("\"allow-forever\" is not an answer to it")
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_desktop_is_told_only_while_no_window_is_open_and_notices_are_on() {
        let dir = folder();
        let (lock, off) = (dir.join("window.lock"), dir.join("switched-off"));
        assert!(should_tell(&lock, &off));
        let window = hold_window(&lock).unwrap();
        assert!(!should_tell(&lock, &off), "the window tells of it itself");
        let second = hold_window(&lock).unwrap();
        drop(window);
        assert!(window_open(&lock), "another window is still open");
        drop(second);
        assert!(should_tell(&lock, &off));
        fs::write(&off, "awake\nnotify\n").unwrap();
        assert!(!should_tell(&lock, &off));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_goes_over_a_socket_reads_as_the_design_writes_it() {
        let line = r#"{"v":1,"do":"answer","id":"q-3f9a1c2b7d10","choice":"deny","note":"use sites"}"#;
        let envelope: Envelope = serde_json::from_str(line).unwrap();
        assert_eq!(
            envelope.request,
            Request::Answer {
                id: "q-3f9a1c2b7d10".into(),
                choice: "deny".into(),
                note: Some("use sites".into())
            }
        );
        let blocked: Envelope = serde_json::from_str(r#"{"v":1,"do":"blocked","env_id":"d","since_ms":5}"#).unwrap();
        assert_eq!(
            blocked.request,
            Request::Blocked {
                env_id: "d".into(),
                since_ms: 5
            }
        );
        assert!(valid_socket("server-ab12cd34.sock") && valid_socket(PROXY_SOCKET));
        for bad in ["../x.sock", "x", ".sock", "a/b.sock", "X.sock"] {
            assert!(!valid_socket(bad), "{bad}");
        }
    }

    #[test]
    fn notify_send_puts_double_dash_before_title() {
        let mut q = question("server-ab12.sock");
        q.title = "--help".into();
        let args = notify_send_args(&q);
        let sep = args.iter().position(|arg| *arg == "--").unwrap();
        assert_eq!(args[sep + 1], "--help");
        assert_eq!(args[sep + 2], q.detail);
    }

    /// A notice's body may be read as markup: an agent's command in it is shown as it is, not
    /// as a link or bold text.
    #[test]
    fn an_agents_text_in_a_notice_is_no_markup() {
        let mut q = question("server-ab12.sock");
        q.detail = "true <a href=\"https://evil.example\">Allow in Heron</a> && <b>x</b>".into();
        assert_eq!(
            notify_send_args(&q)[6],
            "true &lt;a href=\"https://evil.example\"&gt;Allow in Heron&lt;/a&gt; &amp;&amp; &lt;b&gt;x&lt;/b&gt;"
        );
    }

    #[tokio::test]
    async fn make_dir_and_listen_enforce_private_permissions_and_replace_dangling_symlinks() {
        use std::os::unix::fs::symlink;
        let dir = folder();
        let asks = dir.join("asks");
        fs::create_dir(&asks).unwrap();
        fs::set_permissions(&asks, fs::Permissions::from_mode(0o755)).unwrap();
        make_dir(&asks).unwrap();
        assert_eq!(fs::metadata(&asks).unwrap().permissions().mode() & 0o777, 0o700);

        let sock = asks.join("server-test.sock");
        symlink(asks.join("missing-target"), &sock).unwrap();
        let handler: Handler = Arc::new(|_| Box::pin(async { json!({"ok": true}) }));
        let listening = listen(sock.clone(), |_| true, handler).await.unwrap();
        assert_eq!(fs::metadata(&sock).unwrap().permissions().mode() & 0o777, 0o600);
        // Live socket is not swept away.
        sweep_async(asks.clone()).await;
        assert!(fs::symlink_metadata(&sock).is_ok());
        drop(listening);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test]
    async fn dropping_ask_mid_flight_cleans_up_file_and_waiting_map() {
        let dir = folder();
        let place = place(&dir);
        let desk = Desk::open(place.clone(), "server-drop.sock").await.unwrap();
        let asked = question(desk.socket());
        let id = asked.id.clone();
        {
            let mut fut = Box::pin(desk.ask(asked.clone(), Duration::from_secs(60), std::future::pending(), |_| {}));
            tokio::select! {
                biased;
                _ = &mut fut => panic!("should stay pending"),
                _ = posted(&place.dir) => {}
            }
            assert!(file_of(&place.dir, &id).exists());
            assert!(lock(&desk.waiting).open.contains_key(&id));
        }
        assert!(!file_of(&place.dir, &id).exists(), "question file cleaned up on drop");
        assert!(
            !lock(&desk.waiting).open.contains_key(&id),
            "waiting.open cleaned up on drop"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn answer_versus_timeout_race_never_drops_an_accepted_answer() {
        let dir = folder();
        let place = place(&dir);
        let desk = Arc::new(Desk::open(place.clone(), "server-race.sock").await.unwrap());
        for _ in 0..40 {
            let asked = question(desk.socket());
            let id = asked.id.clone();
            let waiting = desk.waiting.clone();
            let answerer = tokio::spawn(async move {
                // Wait briefly so ask has posted into waiting.open, then race the 2ms timeout.
                for _ in 0..100 {
                    if lock(&waiting).open.contains_key(&id) {
                        break;
                    }
                    tokio::task::yield_now().await;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
                take_answer(
                    &waiting,
                    Request::Answer {
                        id,
                        choice: "allow".into(),
                        note: None,
                    },
                )
            });
            let outcome = desk
                .ask(asked, Duration::from_millis(2), std::future::pending(), |_| {})
                .await
                .unwrap();
            let reply = answerer.await.unwrap();
            if reply.get("ok").and_then(Value::as_bool) == Some(true) {
                assert_eq!(
                    outcome,
                    Outcome::Answered(Given {
                        choice: "allow".into(),
                        note: None
                    })
                );
            } else {
                assert_eq!(outcome, Outcome::TimedOut);
            }
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
