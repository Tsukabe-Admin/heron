//! Heron's site filter: the only way out of a "sites" sandbox.
//!
//! Such a sandbox sits on the bridge `heronbr1`, whose DNS answers every name with the bridge's
//! own address, and whose ports 443 and 80 the host redirects here (`setup-incus.sh`). The filter
//! knows the sandbox by its address, reads the site it wants from the TLS ClientHello's server
//! name or the HTTP `Host` header, and decides by the user's rules: a site it was given goes
//! through to the real site; any other is blocked, and the user is asked about it once per
//! sandbox and site (tries fold into the one question). A blocked connection is held open a
//! little while the user might answer. Every decision is written to the action log once per
//! sandbox, site, port and verdict, so that a sandbox's story lists the sites it reached.
//!
//! What a site's name resolves to is checked before it is dialled: a name that points at this
//! PC, a network it is on, or another private address is blocked, or an allowed name could reach
//! what the sandbox's network walls keep it from.
//!
//! A sandbox has at most `MOST_QUESTIONS` questions open at once; a site it tries beyond them is
//! blocked without one, and the newest question counts it. Only one of its questions at a time
//! shows a desktop notice. A connection that passes nothing either way for `IDLE_TIME` is closed.
//!
//! A server that many sites share (a content network: Fastly, Cloudflare) answers for whichever
//! of them the request inside names, whatever name the connection opened with: on 2026-12-05
//! `curl https://deb.debian.org -H 'Host: www.python.org'` got python.org's page. So the filter
//! reads the HTTPS of a sandbox marked for it (`incus::Https::Read`: made since Heron did, it
//! trusts Heron's own certificate authority, see `authority`). Once the name is allowed, the
//! filter answers the TLS connection itself with a certificate for that name, reads each request
//! inside, refuses it (`other-site`) unless it is for that same site on port 443, and only then
//! passes it on over a TLS connection of its own to the site, checking the site's certificate
//! against this PC's own list of authorities (`bad-certificate` when it fails). Both connections
//! speak the same protocol, never one translated into the other: HTTP/2 when the sandbox offers
//! it and the site takes it, offered the sandbox's own choices (`http2`: each stream is checked
//! as a request is), else HTTP/1.1, read as plain HTTP is. Over HTTP/1.1 both connections are
//! kept for the sandbox's next request, one at a time, while it is certain where each request
//! and each answer ends: a request with a body, or anything doubtful about either, is passed on
//! as the last, as over plain HTTP, where every connection carries one request. While a new
//! sandbox is being made to trust the authority (`Https::Pending`) its HTTPS waits for the filter
//! to see that done, a little while, and is refused (`not-ready`) if it is not.
//!
//! Limits it accepts: the HTTPS of a sandbox not marked so passes unread, the filter deciding by
//! the first name it opens with and seeing nothing after it, so such a sandbox that may use TLS
//! with one site on a shared network reaches the others there. That is any made while
//! `[sites].read_tls` is false, and one made before the filter read HTTPS (or restored to a
//! snapshot of then) until the server has it trust the authority, at its next call: a connection
//! it opened before then goes on unread until it ends. A site
//! named in `[sites].http_only` gets no TLS at all, in every sandbox: the defaults keep Debian's
//! mirrors, which every sandbox gets, to plain HTTP. A site the sandbox may reach that itself
//! passes requests on elsewhere (a proxy, a service that fetches what it is told) reaches what it
//! reaches, read or not. A tool that trusts only certificates it carries itself (it pins them)
//! fails in a read sandbox. Questions are answered from the window, which `asks::is_window` tells
//! by its program; an agent with a shell as the same user can get past that, and can edit the
//! rules file too, or take Heron's authority's key.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    future::Future,
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    pin::Pin,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
    },
    task::Poll,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use heron_core::{
    asks::{self, About, Asker, Choice, Kind, Notice, Place, Question, Request},
    audit,
    incus::{self, Https, Network},
    rules::{self, Reach, Rule},
};
use rustls::{ClientConfig, RootCertStore, ServerConfig, pki_types::ServerName};
use serde::Serialize;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf},
    net::{TcpListener, TcpSocket, TcpStream},
    sync::watch,
};
use tokio_rustls::{LazyConfigAcceptor, StartHandshake, TlsConnector, client, server};

use crate::authority::{self, Authority};

mod http2;

/// Where the host sends a sandbox's HTTPS and HTTP.
pub const TLS_PORT: u16 = 8143;
pub const HTTP_PORT: u16 = 8180;
/// How long a sandbox has to say which site it wants.
const NAME_TIME: Duration = Duration::from_secs(5);
/// The most read before the name must be known: a ClientHello with post-quantum key shares is
/// well over a kilobyte, but never this much.
const MOST_HELLO: usize = 16 * 1024;
const CONNECT_TIME: Duration = Duration::from_secs(10);
/// The most connections one sandbox may hold open through the filter at once.
const MOST_PER_SANDBOX: usize = 256;
/// The most questions about sites one sandbox may have open at once.
const MOST_QUESTIONS: usize = 8;
/// How long a connection that was let through may pass nothing either way before it is closed.
const IDLE_TIME: Duration = Duration::from_secs(10 * 60);
/// How often the sandboxes are looked up anyway, and how often at most for an unknown address.
const LOOK_EVERY: Duration = Duration::from_secs(30);
const LOOK_AT_MOST: Duration = Duration::from_secs(1);
/// How many fresh looks an HTTPS connection from a sandbox the filter has as `pending` waits for,
/// and how long one found still so after them has its HTTPS refused with no look.
const PENDING_LOOKS: usize = 2;
const PENDING_MEMORY: Duration = Duration::from_secs(5);
/// How often a question's tries are written to its file at most.
const RETELL: Duration = Duration::from_secs(1);
/// How many blocked attempts are kept for `exec`'s note.
const KEPT_ATTEMPTS: usize = 1000;
/// Per-sandbox caps on logged and folded hosts, and total cap on remembered answered IDs.
/// Sites let through and sites blocked are each logged up to the cap: tries at made-up names
/// must not use up the room of the sites a sandbox really reached.
const MOST_LOGGED_PER_SANDBOX: usize = 500;
const MOST_FOLDED_PER_SANDBOX: usize = 500;
const MOST_ANSWERED: usize = 1000;
/// Bounds on concurrent DNS lookups, tried dial addresses, and chunked framing lines.
const MAX_RESOLVE_CONCURRENCY: usize = 64;
const MAX_DIAL_ADDRESSES: usize = 8;
const MAX_CHUNK_LINE: usize = 8 * 1024;
/// The TLS alert `access_denied`: what a TLS client is told when its site is blocked.
const TLS_ACCESS_DENIED: [u8; 7] = [0x15, 0x03, 0x03, 0x00, 0x02, 0x02, 0x31];
/// How long a connection read inside TLS is kept for the sandbox's next request: a few seconds,
/// shorter than sites keep theirs, so that the filter is the one to end it. And the most
/// requests one connection carries.
const KEEP_IDLE: Duration = Duration::from_secs(4);
const MOST_KEPT_REQUESTS: usize = 1000;
/// The longest head of a site's answer that is read to find where the answer ends; a longer one
/// is passed on as it comes, and ends the connection. And the most interim answers (`1xx`)
/// before the one to a request.
const MOST_ANSWER_HEAD: usize = 64 * 1024;
const MOST_INTERIM: usize = 8;

/// How long the protocol a site took when offered HTTP/2 is remembered, and for how many sites
/// at most; and how many connections of one sandbox may reach a site before their own handshake
/// is done, to learn it, at once.
const PROTOCOL_MEMORY: Duration = Duration::from_secs(5 * 60);
const MOST_PROTOCOLS: usize = 256;
const MOST_EARLY_REACHES: usize = 4;

/// HTTP/1.1's name in TLS.
const HTTP1: &[u8] = b"http/1.1";

/// A "sites" sandbox, as the filter knows it.
#[derive(Clone, PartialEq, Debug)]
pub struct Guest {
    pub name: String,
    /// Its address on the bridge, by which its connections are known; `None` while it has none:
    /// stopped, starting or being restored.
    pub address: Option<IpAddr>,
    /// What it was given: list names and sites.
    pub sites: Vec<String>,
    /// Whether its HTTPS is read.
    pub https: Https,
}

/// What the filter needs from the PC. Tests put their own here.
pub trait World: Send + Sync + 'static {
    /// Every "sites" sandbox, with an address or not.
    fn guests(&self) -> impl Future<Output = Result<Vec<Guest>>> + Send;
    /// The addresses `host` has.
    fn resolve(&self, host: &str, port: u16) -> impl Future<Output = io::Result<Vec<SocketAddr>>> + Send;
    /// Whether `address` may be dialled: it is not private, not this PC's own, and not on a
    /// network this PC is on.
    fn may_dial(&self, address: IpAddr) -> bool;
    /// Gives the sandbox `name` the sites `sites` for good.
    fn grant(&self, name: &str, sites: &[String]) -> impl Future<Output = Result<()>> + Send;
}

/// Which of the two ports a connection came in on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Web {
    Tls,
    Http,
}

impl Web {
    /// The port the sandbox meant.
    fn port(self) -> u16 {
        match self {
            Self::Tls => 443,
            Self::Http => 80,
        }
    }
}

/// Why a connection was blocked, as the action log and the `X-Heron-Blocked` header say it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Why {
    NotListed,
    Rule,
    RefusedByUser,
    NoName,
    PrivateAddress,
    Quiet,
    HttpOnly,
    /// A request, plain or read inside TLS, is for another site, or port, than its connection
    /// was opened for, or asks to be passed on (`CONNECT`).
    OtherSite,
    /// The site's own certificate did not pass the check.
    BadCertificate,
    /// The sandbox is still being made to trust Heron's authority (`Https::Pending`).
    NotReady,
}

impl Why {
    fn word(self) -> &'static str {
        match self {
            Self::NotListed => "not-listed",
            Self::Rule => "rule",
            Self::RefusedByUser => "refused-by-user",
            Self::NoName => "no-name",
            Self::PrivateAddress => "private-address",
            Self::Quiet => "quiet",
            Self::HttpOnly => "http-only",
            Self::OtherSite => "other-site",
            Self::BadCertificate => "bad-certificate",
            Self::NotReady => "not-ready",
        }
    }

    /// What a blocked HTTP request reads, about `host`; `asked` when the user was asked.
    fn page(self, host: &str, asked: bool) -> String {
        match (self, asked) {
            (Self::NotListed, true) => format!(
                "Heron blocked {host}: it is not on this sandbox's list of sites. The user has been asked in \
                 Heron's window; once they allow it, try again.\n"
            ),
            (Self::NotListed | Self::Quiet, _) => {
                format!("Heron blocked {host}: it is not on this sandbox's list of sites.\n")
            }
            (Self::Rule, _) => format!("Heron blocked {host}: the user's rules never allow it.\n"),
            (Self::RefusedByUser, _) => format!("Heron blocked {host}: the user said no to it for this sandbox.\n"),
            (Self::NoName, _) => "Heron blocked this request: only web addresses by their full name pass, like \
                                  example.org: not bare IP addresses or one-word names.\n"
                .to_owned(),
            (Self::PrivateAddress, _) => {
                format!("Heron blocked {host}: it points at this PC or the local network.\n")
            }
            (Self::HttpOnly, _) => {
                format!("Heron blocked {host} over https://: this site passes over http:// only.\n")
            }
            (Self::OtherSite, _) => format!(
                "Heron blocked {host}: a connection reaches only the site it was opened for, on port 443 for \
                 https:// and 80 for http://. Open a connection to {host} by its own name.\n"
            ),
            (Self::NotReady, _) => format!(
                "Heron blocked {host}: this sandbox is not yet set up to have its https:// read. Try \
                 again in a few seconds; if it stays so, make the sandbox again.\n"
            ),
            (Self::BadCertificate, _) => format!(
                "Heron blocked {host}: its certificate did not pass Heron's check (it has expired, is for \
                 another name, or is not from an authority this PC trusts).\n"
            ),
        }
    }

    /// The HTTP status of the answer that tells a sandbox why its request was blocked: `502` when
    /// the site itself failed the check, `403` for the rest.
    fn status(self) -> (u16, &'static str) {
        match self {
            Self::BadCertificate => (502, "Bad Gateway"),
            _ => (403, "Forbidden"),
        }
    }

    /// The whole HTTP/1.1 answer that tells a sandbox why its request was blocked.
    fn answer(self, host: &str, asked: bool) -> Vec<u8> {
        let page = self.page(host, asked);
        let (code, reason) = self.status();
        format!(
            "HTTP/1.1 {code} {reason}\r\nX-Heron-Blocked: {}\r\nContent-Type: text/plain; charset=utf-8\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{page}",
            self.word(),
            page.len()
        )
        .into_bytes()
    }

    /// The same for `exec`'s note, in a few words.
    fn note(self, asked: bool) -> &'static str {
        match (self, asked) {
            (Self::NotListed, true) => {
                "not on this sandbox's list; the user has been asked in Heron — run the command again once they allow it"
            }
            (Self::NotListed | Self::Quiet, _) => "not on this sandbox's list",
            (Self::Rule, _) => "the user's rules never allow it",
            (Self::RefusedByUser, _) => "the user said no",
            (Self::NoName, _) => "no name: only web addresses by their full name pass, like example.org",
            (Self::PrivateAddress, _) => "it points at a private address",
            (Self::HttpOnly, _) => "it passes over http:// only: use http://, not https://",
            (Self::OtherSite, _) => {
                "asked for over a connection opened for another site or port: connect to it by its own name"
            }
            (Self::BadCertificate, _) => "its certificate did not pass Heron's check",
            (Self::NotReady, _) => {
                "the sandbox is not yet set up to have its https:// read: try again in a few seconds"
            }
        }
    }
}

/// A blocked attempt, kept for `exec`'s note.
#[derive(Clone, Debug)]
struct Attempt {
    env_id: String,
    host: String,
    port: u16,
    why: Why,
    asked: bool,
    at_ms: u64,
}

/// The one open question about a sandbox and a site.
struct Open {
    question: Question,
    /// Which question of the filter's it is, counted from 1: the higher, the newer.
    number: u64,
    /// Told `Some(true)` when the site is allowed, `Some(false)` when it stays blocked.
    decided: watch::Sender<Option<bool>>,
    told_at: Instant,
    /// Being answered right now: a second answer is too late.
    answering: bool,
    notice: Option<Notice>,
    /// True while a desktop notice is being spawned outside the state lock.
    noticing: bool,
}

impl Open {
    /// Returns a clone of the question if enough time (`RETELL`) has passed to write it again.
    fn take_retell(&mut self) -> Option<Question> {
        if self.told_at.elapsed() < RETELL {
            return None;
        }
        self.told_at = Instant::now();
        Some(self.question.clone())
    }
}

#[derive(Default)]
struct LoggedSandbox {
    entries: HashSet<(String, u16, bool)>,
    /// How many of `entries` were blocked (first) and let through (second), and whether the
    /// log says that more of that kind came than it holds.
    count: [usize; 2],
    overflowed: [bool; 2],
}

#[derive(Default)]
struct Answered {
    guests: HashMap<String, String>,
    order: VecDeque<String>,
}

impl Answered {
    fn contains(&self, id: &str) -> bool {
        self.guests.contains_key(id)
    }

    fn insert(&mut self, id: String, guest: String) {
        if self.guests.contains_key(&id) {
            return;
        }
        self.guests.insert(id.clone(), guest);
        self.order.push_back(id);
        while self.order.len() > MOST_ANSWERED {
            if let Some(old) = self.order.pop_front() {
                self.guests.remove(&old);
            }
        }
    }

    fn retain_guests(&mut self, live: &HashSet<String>) {
        self.guests.retain(|_, guest| live.contains(guest));
        self.order.retain(|id| self.guests.contains_key(id));
    }
}

#[derive(Default)]
struct State {
    /// By sandbox and site.
    open: HashMap<(String, String), Open>,
    /// How many questions were opened, ever.
    opened: u64,
    /// The sites each sandbox tried while it had `MOST_QUESTIONS` open, which got none.
    folded: HashMap<String, HashSet<String>>,
    /// "Keep it blocked", for as long as the sandbox lives.
    refused: HashSet<(String, String)>,
    /// What is in the action log already, per sandbox: site, port, allowed.
    logged: HashMap<String, LoggedSandbox>,
    attempts: VecDeque<Attempt>,
    /// Open connections, by sandbox.
    connections: HashMap<String, usize>,
    answered: Answered,
    /// What lets a connection of each sandbox reach a site before its own handshake is done
    /// (`MOST_EARLY_REACHES`).
    early: HashMap<String, Arc<tokio::sync::Semaphore>>,
    /// When each sandbox still marked `pending` was last found so after waiting for it (`ready`).
    unready: HashMap<String, Instant>,
}

/// The site filter.
pub struct Filter<W: World> {
    world: W,
    rules: Mutex<rules::Watched>,
    place: Place,
    guests: Mutex<Vec<Guest>>,
    /// When the sandboxes were last looked up: set once their list is stored.
    looked_at: Mutex<Option<Instant>>,
    /// Held while they are looked up: a connection that comes meanwhile waits for that list
    /// rather than find none.
    looking: tokio::sync::Mutex<()>,
    state: Mutex<State>,
    /// Held while a sandbox is given a site: one at a time.
    granting: tokio::sync::Mutex<()>,
    reading: Reading,
    keeping: Keeping,
    /// Whether each site took HTTP/2 when last offered it, and when.
    protocols: Mutex<HashMap<String, (Instant, bool)>>,
}

/// How long, and for how many requests, a connection read inside TLS is kept; and how long one
/// request over HTTP/2 may pass nothing either way.
#[derive(Clone, Copy)]
struct Keeping {
    idle: Duration,
    most: usize,
    stream_idle: Duration,
}

/// What the filter reads a sandbox's HTTPS with: the certificates it serves for the sites, made
/// by Heron's authority, and what checks a site's own certificate.
pub struct Reading {
    sites: authority::Sites,
    outside: TlsConnector,
}

impl Reading {
    /// Certificates from `authority`; a site's own must come from one of `roots`.
    pub fn new(authority: Authority, roots: RootCertStore) -> Result<Self> {
        let provider = authority::crypto();
        // The protocols offered to a site are those the sandbox offered (`reach`). rustls keeps
        // sessions with the sites by their name and resumes one only with that name.
        let outside = ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Self {
            sites: authority::Sites::new(authority, provider),
            outside: TlsConnector::from(Arc::new(outside)),
        })
    }

    /// Heron's authority, and this PC's own list of authorities for the sites: the one its own
    /// programs trust, which its system's updates keep current (an authority found untrustworthy
    /// leaves it with an update, not with a new build of Heron), and no list compiled in.
    fn of_user() -> Result<Self> {
        let found = rustls_native_certs::load_native_certs();
        let mut roots = RootCertStore::empty();
        let (added, _) = roots.add_parsable_certificates(found.certs);
        ensure!(
            added > 0,
            "found no certificate authorities on this PC to check the sites' certificates against: {:?}",
            found.errors
        );
        Self::new(Authority::of_user()?, roots)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
}

/// A connection counted against its sandbox's share while it lives.
struct Slot<'a, W: World> {
    filter: &'a Filter<W>,
    name: String,
}

impl<W: World> Drop for Slot<'_, W> {
    fn drop(&mut self) {
        let mut state = lock(&self.filter.state);
        if let Some(count) = state.connections.get_mut(&self.name) {
            *count = count.saturating_sub(1);
        }
    }
}

impl<W: World> Filter<W> {
    pub fn new(world: W, rules: rules::Watched, place: Place, reading: Reading) -> Self {
        Self {
            world,
            rules: Mutex::new(rules),
            place,
            guests: Mutex::new(Vec::new()),
            looked_at: Mutex::new(None),
            looking: tokio::sync::Mutex::new(()),
            state: Mutex::new(State::default()),
            granting: tokio::sync::Mutex::new(()),
            reading,
            keeping: Keeping {
                idle: KEEP_IDLE,
                most: MOST_KEPT_REQUESTS,
                stream_idle: IDLE_TIME,
            },
            protocols: Mutex::new(HashMap::new()),
        }
    }

    /// The same, keeping connections read inside TLS as `keeping` says.
    #[cfg(test)]
    fn keeping(mut self, keeping: Keeping) -> Self {
        self.keeping = keeping;
        self
    }

    /// Where `host` may be dialled on `port`: what it resolves to, but for this PC, a network it
    /// is on and other private addresses.
    async fn dialable(&self, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        let found = self.world.resolve(host, port).await?;
        Ok(found
            .into_iter()
            .filter(|found| self.world.may_dial(found.ip()))
            .collect())
    }

    /// Looks the sandboxes up again. Questions about one that is gone are withdrawn, and what
    /// was refused for it is forgotten. One without an address is not gone: it may be stopped,
    /// starting or being restored, and keeps both until it is deleted.
    pub async fn look(&self) -> Result<()> {
        let _one = self.looking.lock().await;
        self.look_now().await
    }

    /// The same, while `looking` is held.
    async fn look_now(&self) -> Result<()> {
        let found = self.world.guests().await;
        // A failed lookup counts too: one is tried at most once a second, failing or not.
        *lock(&self.looked_at) = Some(Instant::now());
        let guests = found?;
        let names: HashSet<String> = guests.iter().map(|guest| guest.name.clone()).collect();
        *lock(&self.guests) = guests;
        let gone: Vec<Open> = {
            let mut state = lock(&self.state);
            state.refused.retain(|(name, _)| names.contains(name));
            state.logged.retain(|name, _| names.contains(name));
            state.folded.retain(|name, _| names.contains(name));
            state.answered.retain_guests(&names);
            state.early.retain(|name, _| names.contains(name));
            state.unready.retain(|name, _| names.contains(name));
            state
                .connections
                .retain(|name, count| *count > 0 || names.contains(name));
            let keys: Vec<_> = state
                .open
                .keys()
                .filter(|(name, _)| !names.contains(name))
                .cloned()
                .collect();
            keys.iter().filter_map(|key| state.open.remove(key)).collect()
        };
        for open in gone {
            self.close(open, "withdrawn", false, false).await;
        }
        Ok(())
    }

    /// The sandbox at `address`, if one is known there now.
    fn known_at(&self, address: IpAddr) -> Option<Guest> {
        lock(&self.guests)
            .iter()
            .find(|guest| guest.address == Some(address))
            .cloned()
    }

    /// The sandbox at `address`, looking again when it is not known, at most once a second.
    async fn guest(&self, address: IpAddr) -> Option<Guest> {
        match self.known_at(address) {
            Some(guest) => Some(guest),
            None => self.again(address).await,
        }
    }

    /// The sandbox at `address` as Incus has it now, looked up again at most once a second. A
    /// lookup under way is waited for, and is as good as a new one.
    async fn again(&self, address: IpAddr) -> Option<Guest> {
        let _one = self.looking.lock().await;
        let due = lock(&self.looked_at).is_none_or(|at| at.elapsed() >= LOOK_AT_MOST);
        if due && let Err(error) = self.look_now().await {
            eprintln!("could not look up the sandboxes: {error:#}");
        }
        self.known_at(address)
    }

    /// The sandbox `name` at `address`, which the filter has as `pending`, once a look of the
    /// sandboxes has it otherwise: after the next look that may be made (`LOOK_AT_MOST`), and the
    /// one after it at most (`PENDING_LOOKS`). Connections that wait meanwhile share each look.
    /// `None` when it is still so, or gone; then its connections get `None` at once, with no
    /// look, for `PENDING_MEMORY`: one whose trust step failed costs no look for each.
    async fn ready(&self, address: IpAddr, name: &str) -> Option<Guest> {
        let checked = lock(&self.state).unready.get(name).copied();
        if checked.is_some_and(|at| at.elapsed() < PENDING_MEMORY) {
            return None;
        }
        for _ in 0..PENDING_LOOKS {
            let since = lock(&self.looked_at).map_or(LOOK_AT_MOST, |at| at.elapsed());
            tokio::time::sleep(LOOK_AT_MOST.saturating_sub(since)).await;
            match self.again(address).await {
                Some(now) if now.https != Https::Pending => return Some(now),
                Some(_) => {}
                None => return None,
            }
        }
        lock(&self.state).unready.insert(name.to_owned(), Instant::now());
        None
    }

    fn take_slot(&self, name: &str) -> Option<Slot<'_, W>> {
        let mut state = lock(&self.state);
        let count = state.connections.entry(name.to_owned()).or_default();
        if *count >= MOST_PER_SANDBOX {
            return None;
        }
        *count += 1;
        Some(Slot {
            filter: self,
            name: name.to_owned(),
        })
    }

    /// Takes the connections that come in on `listener`, all of them on `web`'s port.
    pub async fn serve(self: Arc<Self>, listener: TcpListener, web: Web) {
        loop {
            let Ok((stream, peer)) = listener.accept().await else {
                // Out of files, say: not a reason to spin.
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            };
            // An answer's head and body go out as written: held back for the sandbox's
            // acknowledgement, a kept connection's every answer would wait on it.
            let _ = stream.set_nodelay(true);
            let filter = self.clone();
            tokio::spawn(async move { filter.handle(stream, peer.ip(), web).await });
        }
    }

    /// One connection from `peer`.
    async fn handle(self: &Arc<Self>, mut stream: TcpStream, peer: IpAddr, web: Web) {
        // Nothing that is not a Heron sandbox is told anything.
        let Some(mut guest) = self.guest(peer).await else {
            return;
        };
        let Some(_slot) = self.take_slot(&guest.name) else {
            return;
        };
        // One being made to trust Heron's authority may have just been, and the filter not have
        // looked since: its HTTPS waits for a look or two (`ready`). Else it is refused, so that
        // none passes unread for want of the filter having heard it was done.
        if web == Web::Tls && guest.https == Https::Pending {
            match self.ready(peer, &guest.name).await {
                Some(now) => guest = now,
                None => {
                    let read = tokio::time::timeout(NAME_TIME, read_name(&mut stream, web)).await;
                    let name = read.ok().and_then(Result::ok).and_then(|(_, name)| name);
                    let host = name.as_deref().and_then(rules::site_name);
                    let host = host.as_deref().unwrap_or("(no name)");
                    self.blocked(&guest, host, web.port(), Why::NotReady, false).await;
                    let _ = stream.write_all(&TLS_ACCESS_DENIED).await;
                    let _ = stream.shutdown().await;
                    return;
                }
            }
        }
        let port = web.port();
        enum Initial {
            Tls { head: Vec<u8>, name: Option<String> },
            Http(Option<(HttpHead, Vec<u8>)>),
        }
        let initial = match tokio::time::timeout(NAME_TIME, async {
            match web {
                Web::Tls => read_name(&mut stream, web)
                    .await
                    .map(|(head, name)| Initial::Tls { head, name }),
                Web::Http => read_http(&mut stream, Vec::new()).await.map(Initial::Http),
            }
        })
        .await
        {
            Ok(Ok(read)) => read,
            _ => return,
        };
        let raw_name = match &initial {
            Initial::Tls { name, .. } => name.as_deref(),
            Initial::Http(Some((http, _))) => Some(http.host.as_str()),
            Initial::Http(None) => None,
        };
        // Only a site's name: one of a single label is what a list is called, and what the user
        // allows for this sandbox is added to its sites as it is.
        let Some(host) = raw_name.and_then(rules::site_name) else {
            self.blocked(&guest, "(no name)", port, Why::NoName, false).await;
            refuse(&mut stream, web, "this site", Why::NoName, false).await;
            return;
        };
        // Over http:// the request itself is checked here, as inside read TLS: a `CONNECT`, or
        // one that names another port, may be taken by the site for another than `host` on 80.
        if let Initial::Http(Some((http, _))) = &initial
            && let Some(asked) = other_site(http, &host, port)
        {
            self.blocked(&guest, &asked, port, Why::OtherSite, false).await;
            refuse(&mut stream, web, &asked, Why::OtherSite, false).await;
            return;
        }
        if let Err((why, asked)) = self.decide(&guest, &host, port).await {
            self.blocked(&guest, &host, port, why, asked).await;
            refuse(&mut stream, web, &host, why, asked).await;
            return;
        }
        // A name that does not resolve is the site's trouble, not a decision.
        let Ok(addresses) = self.dialable(&host, port).await else {
            return;
        };
        if addresses.is_empty() {
            self.blocked(&guest, &host, port, Why::PrivateAddress, false).await;
            refuse(&mut stream, web, &host, Why::PrivateAddress, false).await;
            return;
        }
        let initial = match initial {
            Initial::Tls { head, .. } if guest.https == Https::Read => {
                return self.read_tls(stream, head, &guest, &host, &addresses).await;
            }
            initial => initial,
        };
        let Some(mut upstream) = dial(&addresses).await else {
            return;
        };
        self.note(&guest.name, &host, port, true, None).await;
        match initial {
            Initial::Tls { head, .. } => {
                if upstream.write_all(&head).await.is_ok() {
                    splice(&mut stream, &mut upstream, IDLE_TIME).await;
                }
            }
            Initial::Http(Some((http, body_prefix))) => {
                forward_http(&mut stream, &mut upstream, http, &body_prefix).await;
            }
            Initial::Http(None) => unreachable!(),
        }
    }

    /// A TLS connection from `guest`, which trusts Heron's authority, opened for `host`, which
    /// may be dialled at `addresses`; `hello` is what it sent so far. The filter answers it
    /// itself with a certificate for `host`, and passes on only requests for `host` on port 443,
    /// over a TLS connection of its own to the site, whose certificate must be good for `host`.
    ///
    /// Both connections speak the same protocol, never one translated into the other: that is
    /// where two readings of where a request ends part, and one request becomes two. A sandbox
    /// that offers HTTP/2 is answered with the protocol the site takes, offered the sandbox's own
    /// choices in its order (`learn`; `http2::pass`). One that does not is answered with
    /// HTTP/1.1, and the site reached once its first request is read (`pass_http1`).
    async fn read_tls(
        self: &Arc<Self>,
        stream: TcpStream,
        hello: Vec<u8>,
        guest: &Guest,
        host: &str,
        addresses: &[SocketAddr],
    ) {
        let served = match self.reading.sites.serve(host) {
            Ok(served) => served,
            Err(error) => {
                eprintln!("could not make a certificate for {host}: {error:#}");
                return;
            }
        };
        let replayed = Replayed {
            read: hello,
            at: 0,
            stream,
        };
        let read = LazyConfigAcceptor::new(rustls::server::Acceptor::default(), replayed);
        let Ok(Ok(start)) = tokio::time::timeout(NAME_TIME, read).await else {
            return;
        };
        let mut offered: Vec<&'static [u8]> = Vec::new();
        for protocol in start.client_hello().alpn().into_iter().flatten() {
            let known = [http2::H2, HTTP1].into_iter().find(|known| *known == protocol);
            if let Some(known) = known
                && !offered.contains(&known)
            {
                offered.push(known);
            }
        }
        if !offered.contains(&http2::H2) {
            let Some(inside) = accepted(start, served).await else {
                return;
            };
            return self.pass_http1(inside, guest, host, addresses, None).await;
        }
        let (site, h2) = match self.learn(guest, host, addresses, &offered).await {
            Ok(learned) => learned,
            Err(why) => {
                // Told why in the protocol the sandbox speaks.
                match why {
                    Some(why) if offered.contains(&HTTP1) => {
                        if let Some(mut inside) = accepted(start, served).await {
                            refuse_inside(&mut inside, host, why).await;
                        }
                    }
                    Some(why) => {
                        if let Some(inside) = accepted(start, speaking_h2(&served)).await {
                            http2::refuse(inside, host, why).await;
                        }
                    }
                    None => {}
                }
                return;
            }
        };
        if h2 {
            let Some(inside) = accepted(start, speaking_h2(&served)).await else {
                return;
            };
            return http2::pass(self, inside, site, guest, host, addresses).await;
        }
        // The site speaks HTTP/1.1. So does the sandbox; or it offered HTTP/2 alone, has no
        // protocol in common with the site, and its handshake fails here.
        let Some(inside) = accepted(start, served).await else {
            return;
        };
        self.pass_http1(inside, guest, host, addresses, site).await;
    }

    /// Whether `host` takes HTTP/2, offered `offered` by `guest`, and the connection to it when
    /// that had to be learned. Once a site's choice is known (`PROTOCOL_MEMORY`), the sandbox's
    /// handshake is finished first and the site reached at its first request, as over HTTP/1.1:
    /// a sandbox that only opens connections reaches no site. Until then the site is reached
    /// before, by `MOST_EARLY_REACHES` of a sandbox's connections at once; the others wait, and
    /// most find it learned. `Err` says why the site may not be reached, when there is a why.
    async fn learn(
        &self,
        guest: &Guest,
        host: &str,
        addresses: &[SocketAddr],
        offered: &[&[u8]],
    ) -> Result<(Option<client::TlsStream<TcpStream>>, bool), Option<Why>> {
        if let Some(h2) = self.remembered(host) {
            return Ok((None, h2));
        }
        let early = lock(&self.state)
            .early
            .entry(guest.name.clone())
            .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(MOST_EARLY_REACHES)))
            .clone();
        let Ok(Ok(_reaching)) = tokio::time::timeout(NAME_TIME, early.acquire_owned()).await else {
            return Err(None);
        };
        if let Some(h2) = self.remembered(host) {
            return Ok((None, h2));
        }
        let site = self.reach(guest, host, Some(addresses), offered).await?;
        let h2 = site.get_ref().1.alpn_protocol() == Some(http2::H2);
        self.remember(host, h2);
        Ok((Some(site), h2))
    }

    /// Whether `host` took HTTP/2 when last offered it, if that was lately.
    fn remembered(&self, host: &str) -> Option<bool> {
        let protocols = lock(&self.protocols);
        let (at, h2) = protocols.get(host)?;
        (at.elapsed() < PROTOCOL_MEMORY).then_some(*h2)
    }

    /// Notes that `host` took HTTP/2 (`h2`) or did not; past `MOST_PROTOCOLS` sites, the ones
    /// noted longest ago go.
    fn remember(&self, host: &str, h2: bool) {
        let mut protocols = lock(&self.protocols);
        protocols.insert(host.to_owned(), (Instant::now(), h2));
        if protocols.len() > MOST_PROTOCOLS {
            protocols.retain(|_, (at, _)| at.elapsed() < PROTOCOL_MEMORY);
        }
        if protocols.len() > MOST_PROTOCOLS
            && let Some(oldest) = protocols
                .iter()
                .min_by_key(|(_, (at, _))| *at)
                .map(|(host, _)| host.clone())
        {
            protocols.remove(&oldest);
        }
    }

    /// HTTP/1.1 on `inside`, a TLS connection from `guest` the filter answered for `host`: each
    /// request is read as plain HTTP is, and only one for `host` on port 443 is passed on, to
    /// `outside` when the site was reached already, else to a connection reached at `addresses`.
    ///
    /// Both connections are kept for further requests, one at a time, while it is certain where
    /// each request and each answer ends (`HttpHead::may_continue`, `kept_exchange`): each
    /// request is checked as the first was. A request with a body, or anything doubtful, is
    /// passed on as the last, asking the site to close.
    async fn pass_http1(
        &self,
        mut inside: server::TlsStream<Replayed>,
        guest: &Guest,
        host: &str,
        addresses: &[SocketAddr],
        mut outside: Option<client::TlsStream<TcpStream>>,
    ) {
        let port = Web::Tls.port();
        // What came after the last request: the start of the next.
        let mut next = Vec::new();
        for count in 0..self.keeping.most {
            let wait = (count > 0).then_some(self.keeping.idle);
            let (http, rest) = match next_request(&mut inside, next, wait).await {
                Next::Request(http, rest) => (http, rest),
                Next::Unreadable => {
                    self.blocked(guest, "(no name)", port, Why::NoName, false).await;
                    refuse_inside(&mut inside, "this site", Why::NoName).await;
                    return;
                }
                Next::Gone => {
                    let _ = inside.shutdown().await;
                    return;
                }
            };
            if let Some(asked) = other_site(&http, host, port) {
                self.blocked(guest, &asked, port, Why::OtherSite, false).await;
                refuse_inside(&mut inside, &asked, Why::OtherSite).await;
                return;
            }
            // The rules may have changed since the connection was opened.
            if count > 0
                && let Err((why, asked)) = self.decide(&self.current(guest), host, port).await
            {
                self.blocked(guest, host, port, why, asked).await;
                refuse_inside(&mut inside, host, why).await;
                return;
            }
            let reached = match outside.take() {
                None => self.reach(guest, host, Some(addresses), &[HTTP1]).await,
                Some(mut kept) => match waited(&mut kept).await {
                    Waited::Open => Ok(kept),
                    // The site ended it while the sandbox was quiet: a new one, reached as the
                    // first was. Nothing was sent on the old one since its last answer.
                    Waited::Closed => self.reach(guest, host, None, &[HTTP1]).await,
                    // It sent more than its last answer: whatever that is, the sandbox does not
                    // get it as the answer to this request.
                    Waited::Spoke => {
                        let _ = inside.shutdown().await;
                        return;
                    }
                },
            };
            let mut site = match reached {
                Ok(site) => site,
                Err(why) => {
                    if let Some(why) = why {
                        refuse_inside(&mut inside, host, why).await;
                    }
                    return;
                }
            };
            if count == 0 {
                self.note(&guest.name, host, port, true, None).await;
            }
            if !http.may_continue || count + 1 == self.keeping.most {
                forward_http(&mut inside, &mut site, http, &rest).await;
                return;
            }
            match kept_exchange(&mut inside, &mut site, &http).await {
                Kept::Again => {
                    outside = Some(site);
                    next = rest;
                }
                Kept::Done => {
                    let _ = inside.shutdown().await;
                    return;
                }
                Kept::Over => return,
            }
        }
    }

    /// A TLS connection of the filter's own to `host`, offering `protocols`, at `addresses` or,
    /// when `None`, wherever it resolves now, by the same rules; its certificate checked for
    /// `host`. `Err` says why there is none when there is a why to tell, which is logged.
    async fn reach(
        &self,
        guest: &Guest,
        host: &str,
        addresses: Option<&[SocketAddr]>,
        protocols: &[&[u8]],
    ) -> Result<client::TlsStream<TcpStream>, Option<Why>> {
        let port = Web::Tls.port();
        let resolved;
        let addresses = match addresses {
            Some(addresses) => addresses,
            None => {
                resolved = self.dialable(host, port).await.map_err(|_| None)?;
                if resolved.is_empty() {
                    self.blocked(guest, host, port, Why::PrivateAddress, false).await;
                    return Err(Some(Why::PrivateAddress));
                }
                &resolved
            }
        };
        let tcp = dial(addresses).await.ok_or(None)?;
        let name = ServerName::try_from(host.to_owned()).map_err(|_| None)?;
        let alpn = protocols.iter().map(|protocol| protocol.to_vec()).collect();
        let connecting = self.reading.outside.with_alpn(alpn).connect(name, tcp);
        match tokio::time::timeout(CONNECT_TIME, connecting).await {
            Ok(Ok(outside)) => Ok(outside),
            Ok(Err(error)) if bad_certificate(&error) => {
                self.blocked(guest, host, port, Why::BadCertificate, false).await;
                Err(Some(Why::BadCertificate))
            }
            // The site's trouble, as a site that does not answer is.
            _ => Err(None),
        }
    }

    /// `guest` as the filter knows it now: an answer may have given it a site since.
    fn current(&self, guest: &Guest) -> Guest {
        lock(&self.guests)
            .iter()
            .find(|known| known.name == guest.name)
            .cloned()
            .unwrap_or_else(|| guest.clone())
    }

    /// Whether `guest` may reach `host`: `Err` says why not, and whether the user was asked.
    async fn decide(&self, guest: &Guest, host: &str, port: u16) -> Result<(), (Why, bool)> {
        // A rules file with a mistake blocks every site.
        let Ok(rules) = lock(&self.rules).current() else {
            return Err((Why::Rule, false));
        };
        let key = (guest.name.clone(), host.to_owned());
        let reach = rules.reach(&guest.sites, host);
        if reach == Reach::Never {
            return Err((Why::Rule, false));
        }
        // Inside TLS the filter cannot see which site a request is for, so a site kept to plain
        // HTTP gets no tunnel, whoever gave it to the sandbox. Nobody is asked: a yes could not
        // open it.
        if port == Web::Tls.port() && rules.http_only(host) {
            return Err((Why::HttpOnly, false));
        }
        if reach == Reach::Allowed {
            return Ok(());
        }
        if lock(&self.state).refused.contains(&key) {
            return Err((Why::RefusedByUser, false));
        }
        match reach {
            Reach::Unlisted(Rule::Ask) => {}
            Reach::Quiet => return Err((Why::Quiet, false)),
            _ => return Err((Why::NotListed, false)),
        }
        let Some(mut decided) = self.raise(guest, host, port).await else {
            return Err((Why::NotListed, false));
        };
        // Held while the user might answer: a yes in time lets this very connection through.
        match tokio::time::timeout(rules.ask.hold(), decided.wait_for(Option::is_some)).await {
            Ok(Ok(allowed)) if *allowed == Some(true) => Ok(()),
            Ok(Ok(_)) => Err((Why::RefusedByUser, true)),
            _ => Err((Why::NotListed, true)),
        }
    }

    /// Asks the user whether `guest` may reach `host`, or counts one more try of the question
    /// already open about it. Gives back where the answer is told; `None` when the sandbox has
    /// `MOST_QUESTIONS` open already, and the site is only counted on the newest.
    async fn raise(&self, guest: &Guest, host: &str, port: u16) -> Option<watch::Receiver<Option<bool>>> {
        let now = incus::now();
        let key = (guest.name.clone(), host.to_owned());
        enum Action {
            Retell {
                question: Option<Question>,
                rx: Option<watch::Receiver<Option<bool>>>,
            },
            Create {
                question: Question,
                number: u64,
                should_tell: bool,
                told: watch::Receiver<Option<bool>>,
            },
        }
        let action = {
            let mut state = lock(&self.state);
            if let Some(open) = state.open.get_mut(&key) {
                let about = &mut open.question.about;
                about.tries = Some(about.tries.unwrap_or(1) + 1);
                about.last_tried_at = Some(now);
                Action::Retell {
                    question: open.take_retell(),
                    rx: Some(open.decided.subscribe()),
                }
            } else {
                let (count, noticed) = state
                    .open
                    .iter()
                    .filter(|((name, _), _)| *name == guest.name)
                    .fold((0, false), |(count, noticed), (_, open)| {
                        (count + 1, noticed || open.notice.is_some() || open.noticing)
                    });
                if count >= MOST_QUESTIONS {
                    let folded = state.folded.entry(guest.name.clone()).or_default();
                    if folded.len() < MOST_FOLDED_PER_SANDBOX {
                        folded.insert(host.to_owned());
                    }
                    let count_folded = folded.len();
                    let question = state
                        .open
                        .iter_mut()
                        .filter(|((name, _), _)| *name == guest.name)
                        .map(|(_, open)| open)
                        .max_by_key(|open| open.number)
                        .and_then(|newest| {
                            let asked = newest.question.about.host.as_deref().unwrap_or_default();
                            newest.question.detail = site_detail(&guest.name, asked, count_folded);
                            newest.take_retell()
                        });
                    Action::Retell { question, rx: None }
                } else {
                    let (decided, told) = watch::channel(None);
                    let Ok(id) = asks::new_id() else { return Some(told) };
                    let question = Question {
                        v: asks::VERSION,
                        id,
                        asked_at: now,
                        gives_up_at: None,
                        asker: Asker::this_process(asks::PROXY_SOCKET),
                        about: About {
                            kind: Kind::Site,
                            tool: None,
                            call_id: None,
                            env_id: Some(guest.name.clone()),
                            host: Some(host.to_owned()),
                            port: Some(port),
                            rule: "network.blocked".to_owned(),
                            arguments: None,
                            tries: Some(1),
                            last_tried_at: Some(now),
                        },
                        agent: None,
                        open: Some(guest.name.clone()),
                        title: format!("Wants to reach {host}"),
                        detail: site_detail(&guest.name, host, 0),
                        choices: vec![
                            Choice::new("allow-sandbox", "Allow for this sandbox"),
                            Choice::new("allow-always", "Allow for every sandbox"),
                            Choice::new("deny", "Keep it blocked"),
                        ],
                        note: false,
                    };
                    if let Some(folded) = state.folded.get_mut(&guest.name) {
                        folded.remove(host);
                    }
                    state.opened += 1;
                    let number = state.opened;
                    let should_tell = !noticed;
                    state.open.insert(
                        key.clone(),
                        Open {
                            question: question.clone(),
                            number,
                            decided,
                            told_at: Instant::now(),
                            answering: false,
                            notice: None,
                            noticing: should_tell,
                        },
                    );
                    Action::Create {
                        question,
                        number,
                        should_tell,
                        told,
                    }
                }
            }
        };

        match action {
            Action::Retell { question, rx } => {
                if let Some(question) = question {
                    let dir = self.place.dir.clone();
                    let id = question.id.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        if let Err(error) = asks::post(&dir, &question) {
                            eprintln!("{error:#}");
                        }
                    })
                    .await;
                    // Answered or withdrawn while it was written: its file went then, and the
                    // writing put it back, a question nobody waits on any more.
                    let ended = !lock(&self.state).open.values().any(|open| open.question.id == id);
                    if ended {
                        let dir = self.place.dir.clone();
                        let _ = tokio::task::spawn_blocking(move || asks::remove(&dir, &id)).await;
                    }
                }
                rx
            }
            Action::Create {
                question,
                number,
                should_tell,
                told,
            } => {
                let dir = self.place.dir.clone();
                let log = self.place.log.clone();
                let tell = self.place.tell;
                let id = question.id.clone();
                let (posted, notice) = tokio::task::spawn_blocking(move || {
                    if let Err(error) = asks::post(&dir, &question) {
                        eprintln!("{error:#}");
                        return (false, None);
                    }
                    if let Err(error) = audit::asked(&log, &question.asking()) {
                        eprintln!("{error:#}");
                    }
                    let notice = if should_tell { tell(&question) } else { None };
                    (true, notice)
                })
                .await
                .unwrap_or((false, None));

                if !posted {
                    let mut state = lock(&self.state);
                    if state.open.get(&key).is_some_and(|open| open.number == number) {
                        state.open.remove(&key);
                    }
                    return Some(told);
                }

                let stale_notice = {
                    let mut state = lock(&self.state);
                    if let Some(open) = state.open.get_mut(&key).filter(|open| open.number == number) {
                        open.noticing = false;
                        open.notice = notice;
                        None
                    } else {
                        Some(notice)
                    }
                };
                if let Some(stale) = stale_notice {
                    let dir = self.place.dir.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        asks::remove(&dir, &id);
                        drop(stale);
                    })
                    .await;
                }
                Some(told)
            }
        }
    }

    /// Ends the question `open` with `answer`: its file goes, the log says so, and what is held
    /// for it is let through or refused.
    async fn close(&self, mut open: Open, answer: &str, allowed: bool, remember: bool) {
        let notice = open.notice.take();
        let question = open.question;
        if remember {
            let env_id = question.about.env_id.clone().unwrap_or_default();
            lock(&self.state).answered.insert(question.id.clone(), env_id);
        }
        let dir = self.place.dir.clone();
        let log = self.place.log.clone();
        let answer = answer.to_owned();
        let _ = tokio::task::spawn_blocking(move || {
            asks::remove(&dir, &question.id);
            let millis = incus::now().saturating_sub(question.asked_at) * 1000;
            if let Err(error) = audit::answered(&log, &question.asking(), &answer, millis, None) {
                eprintln!("{error:#}");
            }
            drop(notice);
        })
        .await;
        let _ = open.decided.send(Some(allowed));
    }

    /// The window's answer `choice` to the question `id`.
    async fn answer(&self, id: &str, choice: &str) -> Value {
        let found = {
            let mut state = lock(&self.state);
            let answered = state.answered.contains(id);
            let open = state.open.iter_mut().find(|(_, open)| open.question.id == id);
            match open {
                Some((_, open)) if open.answering => return asks::refusal("already answered"),
                Some((key, open)) => {
                    if !open.question.choices.iter().any(|offered| offered.key == choice) {
                        return asks::refusal(&format!("{choice:?} is not an answer to it"));
                    }
                    open.answering = true;
                    key.clone()
                }
                None if answered => return asks::refusal("already answered"),
                None => return asks::refusal("no such question"),
            }
        };
        let (name, host) = &found;
        let applied = match choice {
            "allow-sandbox" => self.grant(name, host).await,
            "allow-always" => {
                let (path, host) = (lock(&self.rules).path().to_owned(), host.clone());
                // It waits for the rules file's lock.
                tokio::task::spawn_blocking(move || rules::allow_everywhere(&path, &host))
                    .await
                    .unwrap_or_else(|error| Err(error.into()))
            }
            _ => {
                lock(&self.state).refused.insert(found.clone());
                Ok(())
            }
        };
        let open = {
            let mut state = lock(&self.state);
            if let Err(error) = applied {
                // The question stays open, to be answered again.
                if let Some(open) = state.open.get_mut(&found) {
                    open.answering = false;
                }
                return asks::refusal(&format!("{error:#}"));
            }
            state.open.remove(&found)
        };
        if let Some(open) = open {
            self.close(open, choice, choice != "deny", true).await;
        }
        json!({"ok": true})
    }

    /// Gives the sandbox `name` the site `host` for good, in Incus and in what the filter knows.
    /// One at a time, each added to what Incus holds then: two answers at once would each add
    /// their site to the same old list, and the later would drop the other's.
    async fn grant(&self, name: &str, host: &str) -> Result<()> {
        let _one = self.granting.lock().await;
        let mut sites = self
            .world
            .guests()
            .await?
            .into_iter()
            .find(|guest| guest.name == name)
            .map(|guest| guest.sites)
            .with_context(|| format!("{name} is gone"))?;
        if !sites.iter().any(|site| site == host) {
            sites.push(host.to_owned());
        }
        self.world.grant(name, &sites).await?;
        for guest in lock(&self.guests).iter_mut().filter(|guest| guest.name == name) {
            guest.sites.clone_from(&sites);
        }
        Ok(())
    }

    /// Writes into the action log that `name` reached `host` on `port`, or was blocked, unless
    /// it says so already, and within `MOST_LOGGED_PER_SANDBOX` of each of the two.
    async fn note(&self, name: &str, host: &str, port: u16, allowed: bool, why: Option<Why>) {
        let entry_to_log = {
            let mut state = lock(&self.state);
            let sandbox = state.logged.entry(name.to_owned()).or_default();
            let key = (host.to_owned(), port, allowed);
            let kind = usize::from(allowed);
            let verdict = if allowed { "allowed" } else { "blocked" };
            if sandbox.entries.contains(&key) {
                None
            } else if sandbox.count[kind] < MOST_LOGGED_PER_SANDBOX {
                sandbox.entries.insert(key);
                sandbox.count[kind] += 1;
                Some((host.to_owned(), port, verdict, why.map(Why::word)))
            } else if !sandbox.overflowed[kind] {
                sandbox.overflowed[kind] = true;
                Some(("(overflow)".to_owned(), 0, verdict, Some("overflow")))
            } else {
                None
            }
        };
        let Some((host, port, verdict, why_word)) = entry_to_log else {
            return;
        };
        let log = self.place.log.clone();
        let name = name.to_owned();
        let _ = tokio::task::spawn_blocking(move || {
            if let Err(error) = audit::site(&log, &name, &host, port, verdict, why_word) {
                eprintln!("{error:#}");
            }
        })
        .await;
    }

    /// Keeps a blocked attempt for `exec`'s note, and logs it the first time.
    async fn blocked(&self, guest: &Guest, host: &str, port: u16, why: Why, asked: bool) {
        self.note(&guest.name, host, port, false, Some(why)).await;
        let mut state = lock(&self.state);
        state.attempts.push_back(Attempt {
            env_id: guest.name.clone(),
            host: host.to_owned(),
            port,
            why,
            asked,
            at_ms: now_ms(),
        });
        while state.attempts.len() > KEPT_ATTEMPTS {
            state.attempts.pop_front();
        }
    }

    /// What was blocked for the sandbox `env_id` since `since_ms`: each site once, with how
    /// often and why, as the last try was told.
    fn blocked_since(&self, env_id: &str, since_ms: u64) -> Value {
        let state = lock(&self.state);
        let mut sites: Vec<(String, u16, u32, Why, bool)> = Vec::new();
        let recent = state
            .attempts
            .iter()
            .filter(|attempt| attempt.env_id == env_id && attempt.at_ms >= since_ms);
        for attempt in recent {
            match sites
                .iter_mut()
                .find(|(host, port, ..)| *host == attempt.host && *port == attempt.port)
            {
                Some(site) => {
                    site.2 += 1;
                    (site.3, site.4) = (attempt.why, attempt.asked);
                }
                None => sites.push((attempt.host.clone(), attempt.port, 1, attempt.why, attempt.asked)),
            }
        }
        let blocked: Vec<Value> = sites
            .into_iter()
            .map(|(host, port, tries, why, asked)| {
                json!({"host": host, "port": port, "tries": tries, "why": why.word(), "asked": asked, "says": why.note(asked)})
            })
            .collect();
        json!({"ok": true, "blocked": blocked})
    }

    /// What comes in on `proxy.sock`.
    async fn reply(&self, request: Request) -> Value {
        match request {
            // With the certificate of the authority it signs with, for a new sandbox to trust.
            Request::Hello => json!({"ok": true, "certificate": self.reading.sites.certificate()}),
            Request::Answer { id, choice, .. } => self.answer(&id, &choice).await,
            Request::Blocked { env_id, since_ms } => self.blocked_since(&env_id, since_ms),
        }
    }

    /// Listens on `proxy.sock` in the questions' folder.
    pub async fn listen(self: &Arc<Self>) -> Result<asks::Listening> {
        let filter = self.clone();
        let handler: asks::Handler = Arc::new(move |request| {
            let filter = filter.clone();
            Box::pin(async move { filter.reply(request).await })
        });
        let path = self.place.dir.join(asks::PROXY_SOCKET);
        asks::listen(path, self.place.may_answer, handler).await
    }
}

/// The TLS connection `start` asked for, answered with `config`; `None` when its handshake fails
/// or takes over `NAME_TIME`: a client that does not trust Heron's authority ends here.
async fn accepted(start: StartHandshake<Replayed>, config: Arc<ServerConfig>) -> Option<server::TlsStream<Replayed>> {
    tokio::time::timeout(NAME_TIME, start.into_stream(config))
        .await
        .ok()?
        .ok()
}

/// `served`, the settings that answer a TLS connection for a site with HTTP/1.1, offering HTTP/2
/// alone instead: the same certificate, and the same store of sessions, which are the site's.
fn speaking_h2(served: &ServerConfig) -> Arc<ServerConfig> {
    let mut config = served.clone();
    config.alpn_protocols = vec![http2::H2.to_vec()];
    Arc::new(config)
}

/// Reads from `stream` until the TLS server name is known.
async fn read_name(stream: &mut TcpStream, web: Web) -> io::Result<(Vec<u8>, Option<String>)> {
    let mut read = Vec::with_capacity(2048);
    let mut chunk = [0; 4096];
    loop {
        let sniffed = match web {
            Web::Tls => server_name(&read),
            Web::Http => http_host(&read),
        };
        match sniffed {
            Sniffed::Name(name) => return Ok((read, Some(name))),
            Sniffed::Nameless => return Ok((read, None)),
            Sniffed::More if read.len() >= MOST_HELLO => return Ok((read, None)),
            Sniffed::More => {}
        }
        let got = stream.read(&mut chunk).await?;
        if got == 0 {
            return Ok((read, None));
        }
        read.extend_from_slice(&chunk[..got]);
    }
}

/// Reads from `stream`, after `read` that came already, until the HTTP request head is complete
/// and parsed, returning the parsed head and any bytes already read after `\r\n\r\n`.
async fn read_http<S: AsyncRead + Unpin>(stream: &mut S, mut read: Vec<u8>) -> io::Result<Option<(HttpHead, Vec<u8>)>> {
    let mut chunk = [0; 4096];
    loop {
        match parse_http_head(&read) {
            HttpParsed::Head(head) => {
                let body_prefix = read[head.body_offset..].to_vec();
                return Ok(Some((head, body_prefix)));
            }
            HttpParsed::Invalid => return Ok(None),
            HttpParsed::More if read.len() >= MOST_HELLO => return Ok(None),
            HttpParsed::More => {}
        }
        let got = stream.read(&mut chunk).await?;
        if got == 0 {
            return Ok(None);
        }
        read.extend_from_slice(&chunk[..got]);
    }
}

/// What came of waiting for a request on a connection read inside TLS.
enum Next {
    /// A request's head, and what came after it.
    Request(HttpHead, Vec<u8>),
    /// Something that is no request the filter passes on: refused as such.
    Unreadable,
    /// Nothing in time, or the sandbox went: the connection ends quietly.
    Gone,
}

/// The next request on `inside`, which sent `read` of it already. Its whole head must come
/// within `NAME_TIME`, after its first byte within `wait`, the idle time between requests, for
/// a connection kept for another (none for the first request, whose head was due at once).
async fn next_request(inside: &mut impl Conn, mut read: Vec<u8>, wait: Option<Duration>) -> Next {
    if let Some(wait) = wait
        && read.is_empty()
    {
        let mut chunk = [0u8; 4096];
        match tokio::time::timeout(wait, inside.read(&mut chunk)).await {
            Ok(Ok(got)) if got > 0 => read.extend_from_slice(&chunk[..got]),
            _ => return Next::Gone,
        }
    }
    match tokio::time::timeout(NAME_TIME, read_http(inside, read)).await {
        Ok(Ok(Some((head, rest)))) => Next::Request(head, rest),
        Ok(Ok(None)) => Next::Unreadable,
        _ => Next::Gone,
    }
}

/// What a site question says: which sandbox tried which site, and how many more sites it tried
/// that got no question of their own, while it had `MOST_QUESTIONS` open.
fn site_detail(name: &str, host: &str, more: usize) -> String {
    let said = format!("{name} tried to reach {host}. It is not on this sandbox's list of sites.");
    let sites = if more == 1 { "site" } else { "sites" };
    match more {
        0 => said,
        more => {
            format!("{said} And {more} more {sites}: blocked without a question while it has {MOST_QUESTIONS} open.")
        }
    }
}

/// Tells the sandbox why: an HTTP page, or a TLS alert.
async fn refuse(stream: &mut TcpStream, web: Web, host: &str, why: Why, asked: bool) {
    let bytes = match web {
        Web::Tls => TLS_ACCESS_DENIED.to_vec(),
        Web::Http => why.answer(host, asked),
    };
    let _ = stream.write_all(&bytes).await;
    let _ = stream.shutdown().await;
}

/// Tells the sandbox why, inside a TLS connection the filter answered itself: an HTTP page.
async fn refuse_inside(stream: &mut impl Conn, host: &str, why: Why) {
    if write_with_idle(stream, &why.answer(host, false)).await.is_ok() {
        let _ = stream.shutdown().await;
    }
}

/// What a request on a connection opened for `host` on `port` asks for instead, when it is not
/// a plain request for `host` on that port: the name to log (`host` itself for another port, or
/// for `CONNECT`, which asks to be passed on).
fn other_site(http: &HttpHead, host: &str, port: u16) -> Option<String> {
    let named = rules::host_name(&http.host);
    let same = named.as_deref() == Some(host);
    if same && !http.connect && http.port.is_none_or(|named| named == port) {
        return None;
    }
    Some(match named {
        _ if same => host.to_owned(),
        Some(other) => other,
        None => "(no name)".to_owned(),
    })
}

/// Whether the TLS connection to a site failed on the site's certificate: expired, for another
/// name, from an authority not trusted, or not one at all.
fn bad_certificate(error: &io::Error) -> bool {
    let tls = error.get_ref().and_then(|inner| inner.downcast_ref::<rustls::Error>());
    matches!(
        tls,
        Some(rustls::Error::InvalidCertificate(_) | rustls::Error::NoCertificatesPresented)
    )
}

/// The first of `addresses` (up to `MAX_DIAL_ADDRESSES`) that answers within `CONNECT_TIME * 2`,
/// with keepalive on.
async fn dial(addresses: &[SocketAddr]) -> Option<TcpStream> {
    tokio::time::timeout(CONNECT_TIME * 2, async {
        for address in addresses.iter().take(MAX_DIAL_ADDRESSES) {
            let socket = match address {
                SocketAddr::V4(_) => TcpSocket::new_v4(),
                SocketAddr::V6(_) => TcpSocket::new_v6(),
            };
            let Ok(socket) = socket else { continue };
            let _ = socket.set_keepalive(true);
            let _ = socket.set_nodelay(true);
            if let Ok(Ok(stream)) = tokio::time::timeout(CONNECT_TIME, socket.connect(*address)).await {
                return Some(stream);
            }
        }
        None
    })
    .await
    .ok()
    .flatten()
}

/// Either end of a connection the filter passes bytes between: TCP, or TLS over it.
trait Conn: AsyncRead + AsyncWrite + Unpin {}

impl<T: AsyncRead + AsyncWrite + Unpin> Conn for T {}

/// Writes `bytes` and sends them on: TLS keeps what it is given until then.
async fn write_with_idle(stream: &mut impl Conn, bytes: &[u8]) -> io::Result<()> {
    let written = async {
        stream.write_all(bytes).await?;
        stream.flush().await
    };
    tokio::time::timeout(IDLE_TIME, written)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "write timed out"))?
}

async fn forward_exact_bytes(
    stream: &mut impl Conn,
    upstream: &mut impl Conn,
    buf: &mut [u8],
    pos: &mut usize,
    mut remaining: u64,
) -> io::Result<()> {
    if *pos < buf.len() && remaining > 0 {
        let avail = buf.len() - *pos;
        let take = usize::try_from(remaining).unwrap_or(usize::MAX).min(avail);
        write_with_idle(upstream, &buf[*pos..*pos + take]).await?;
        *pos += take;
        remaining -= take as u64;
    }
    let mut chunk = [0u8; 16 * 1024];
    while remaining > 0 {
        let to_read = usize::try_from(remaining).unwrap_or(usize::MAX).min(chunk.len());
        let n = tokio::time::timeout(IDLE_TIME, stream.read(&mut chunk[..to_read]))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "body read timed out"))??;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "unexpected EOF in body"));
        }
        write_with_idle(upstream, &chunk[..n]).await?;
        remaining -= n as u64;
    }
    Ok(())
}

async fn read_crlf_line(stream: &mut impl Conn, buf: &mut Vec<u8>, pos: &mut usize) -> io::Result<Vec<u8>> {
    loop {
        if let Some(rel) = buf[*pos..].windows(2).position(|w| w == b"\r\n") {
            let line_end = *pos + rel + 2;
            if buf[*pos..*pos + rel].iter().any(|&b| b == b'\n' || b == b'\r') {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "bare CR/LF in chunked body"));
            }
            let line = buf[*pos..line_end].to_vec();
            *pos = line_end;
            return Ok(line);
        }
        if buf.len() - *pos > MAX_CHUNK_LINE {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "chunked line too long"));
        }
        if *pos > 0 {
            buf.drain(..*pos);
            *pos = 0;
        }
        let mut tmp = [0u8; 4096];
        let n = tokio::time::timeout(IDLE_TIME, stream.read(&mut tmp))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "chunked body read timed out"))??;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected EOF in chunked body",
            ));
        }
        buf.extend_from_slice(&tmp[..n]);
    }
}

/// Passes a chunked body from `stream` on to `upstream`, its chunks and trailers exactly as they
/// came; gives back what was read past its end.
async fn forward_chunked_body(stream: &mut impl Conn, upstream: &mut impl Conn, prefix: &[u8]) -> io::Result<Vec<u8>> {
    let mut buf = prefix.to_vec();
    let mut pos = 0;
    loop {
        let size_line = read_crlf_line(stream, &mut buf, &mut pos).await?;
        let line_str = std::str::from_utf8(&size_line[..size_line.len() - 2])
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF8 chunk size"))?;
        let size_part = line_str.split(';').next().unwrap_or("").trim_end_matches([' ', '\t']);
        if size_part.is_empty() || !size_part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid chunk size"));
        }
        let size = u64::from_str_radix(size_part, 16)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "chunk size overflow"))?;
        write_with_idle(upstream, &size_line).await?;
        if size == 0 {
            loop {
                let trailer = read_crlf_line(stream, &mut buf, &mut pos).await?;
                write_with_idle(upstream, &trailer).await?;
                if trailer == b"\r\n" {
                    return Ok(buf.split_off(pos));
                }
            }
        }
        forward_exact_bytes(stream, upstream, &mut buf, &mut pos, size).await?;
        while buf.len() - pos < 2 {
            if pos > 0 {
                buf.drain(..pos);
                pos = 0;
            }
            let mut tmp = [0u8; 4096];
            let n = tokio::time::timeout(IDLE_TIME, stream.read(&mut tmp))
                .await
                .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "chunk CRLF read timed out"))??;
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "unexpected EOF after chunk",
                ));
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        if &buf[pos..pos + 2] != b"\r\n" {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "missing CRLF after chunk"));
        }
        pos += 2;
        write_with_idle(upstream, b"\r\n").await?;
    }
}

/// Forwards strictly one HTTP request and its exact body to `upstream`, and copies the single
/// upstream HTTP response back to `stream`. The way to the site stays open until its answer
/// ends: many sites (those behind Cloudflare, say) answer nothing to a sender that has
/// already hung up. `Connection: close` in the rewritten head makes the site end the answer.
///
/// A request for a WebSocket is the one exception to "one answer, then closed": when the site
/// agrees (`101`), the connection is passed on both ways. It carries WebSocket frames from
/// then on, which no site reads as a request for another of its names.
async fn forward_http(stream: &mut impl Conn, upstream: &mut impl Conn, head: HttpHead, body_prefix: &[u8]) {
    if write_with_idle(upstream, &head.rewritten(false)).await.is_err() {
        return;
    }
    // A sandbox that waits for a go-ahead before its body (`Expect: 100-continue`, as curl sends
    // a large upload) gets it from here, the site being asked without it: else it would wait
    // for an answer the site holds back until the body has come.
    let has_body = !matches!(head.framing, HttpFraming::None);
    if head.expects_continue && has_body && write_with_idle(stream, b"HTTP/1.1 100 Continue\r\n\r\n").await.is_err() {
        return;
    }
    let body_ok = match head.framing {
        HttpFraming::None => Ok(()),
        HttpFraming::ContentLength(len) => {
            let mut buf = body_prefix.to_vec();
            let mut pos = 0;
            forward_exact_bytes(stream, upstream, &mut buf, &mut pos, len).await
        }
        HttpFraming::Chunked => forward_chunked_body(stream, upstream, body_prefix).await.map(drop),
    };
    if body_ok.is_err() {
        return;
    }
    let mut buf = [0u8; 16 * 1024];
    if head.upgrade {
        let mut answer = Vec::new();
        while !answer.windows(4).any(|window| window == b"\r\n\r\n") && answer.len() < MOST_HELLO {
            match tokio::time::timeout(IDLE_TIME, upstream.read(&mut buf)).await {
                Ok(Ok(got)) if got > 0 => answer.extend_from_slice(&buf[..got]),
                _ => break,
            }
        }
        if write_with_idle(stream, &answer).await.is_err() {
            return;
        }
        if answer.starts_with(b"HTTP/1.1 101 ") {
            if write_with_idle(upstream, body_prefix).await.is_ok() {
                splice(stream, upstream, IDLE_TIME).await;
            }
            return;
        }
        // Any other answer is copied as that of every request, and then it is over.
    }
    pass_until_closed(stream, upstream, false).await;
}

/// Passes what `upstream` sends on to `stream` until the site closes: an answer whose end is
/// not otherwise known. When the sandbox stops sending or is gone, the site is told so, as the
/// sandbox itself would have told it: a sandbox that left in the middle of an answer that never
/// ends would else keep the connection, and its share of connections, until nothing came for
/// `IDLE_TIME`.
///
/// What the sandbox sends meanwhile goes nowhere. After a request that asked the site to close,
/// that is all; after one that asked it to keep the connection (`kept`), the site need not
/// close, and a sandbox sends again only once it takes the answer to be over: the connection
/// ends then, and the sandbox asks again on a new one rather than wait for an answer that
/// never comes.
async fn pass_until_closed(stream: &mut impl Conn, upstream: &mut impl Conn, kept: bool) {
    let mut buf = vec![0u8; 16 * 1024];
    let mut unread = [0u8; 4096];
    let mut sending = true;
    // Whether the site ended its answer as it should. Only then is the sandbox told that it
    // ended: inside TLS, an answer cut short must not end as if whole.
    let mut ended = false;
    loop {
        tokio::select! {
            answered = tokio::time::timeout(IDLE_TIME, upstream.read(&mut buf)) => match answered {
                Ok(Ok(0)) => {
                    ended = true;
                    break;
                }
                Ok(Ok(got)) => {
                    if write_with_idle(stream, &buf[..got]).await.is_err() {
                        break;
                    }
                }
                _ => break,
            },
            sent = stream.read(&mut unread), if sending => match sent {
                Ok(0) => {
                    sending = false;
                    let _ = upstream.shutdown().await;
                }
                Ok(_) if kept => break,
                Ok(_) => {}
                Err(_) => break,
            },
        }
    }
    if ended {
        let _ = stream.shutdown().await;
    }
}

/// How a connection kept for further requests stands after one answer.
#[derive(PartialEq, Eq, Debug)]
enum Kept {
    /// The answer ended where it said it would: the connection may carry another request.
    Again,
    /// The answer was passed on whole, but the connection ends here.
    Done,
    /// The connection is over: the answer was cut short, or passed on until the site closed or
    /// the sandbox sent again.
    Over,
}

/// Passes `head`, a request with no body that may be followed by another (`may_continue`), on
/// to `outside`, asking the site to keep the connection, and its answer back to `inside`. Where
/// the answer ends must be certain for the connection to carry another request: its length, or
/// its chunks, as `parse_answer_head` reads them, and nothing past them. Interim answers (`1xx`)
/// are passed on before it. An answer whose end is not certain is passed on until the site
/// closes or the sandbox sends again, whichever is first (`pass_until_closed`).
async fn kept_exchange(inside: &mut impl Conn, outside: &mut impl Conn, head: &HttpHead) -> Kept {
    if write_with_idle(outside, &head.rewritten(true)).await.is_err() {
        return Kept::Over;
    }
    let mut read = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    let mut interim = 0;
    loop {
        let parsed = loop {
            match parse_answer_head(&read) {
                AnswerParsed::More if read.len() < MOST_ANSWER_HEAD => {}
                AnswerParsed::More => break AnswerParsed::Doubtful,
                parsed => break parsed,
            }
            match tokio::time::timeout(IDLE_TIME, outside.read(&mut chunk)).await {
                Ok(Ok(got)) if got > 0 => read.extend_from_slice(&chunk[..got]),
                // Gone before its answer had a whole head: it is passed on as far as it came,
                // and the request is not sent again.
                _ => {
                    let _ = write_with_idle(inside, &read).await;
                    return Kept::Over;
                }
            }
        };
        let AnswerParsed::Head(answer) = parsed else {
            if write_with_idle(inside, &read).await.is_ok() {
                pass_until_closed(inside, outside, true).await;
            }
            return Kept::Over;
        };
        let mut rest = read.split_off(answer.end);
        if write_with_idle(inside, &read).await.is_err() {
            return Kept::Over;
        }
        if answer.interim {
            interim += 1;
            if interim > MOST_INTERIM {
                return Kept::Over;
            }
            read = rest;
            continue;
        }
        let length = match answer.length {
            _ if head.head_only => AnswerLength::None,
            length => length,
        };
        let past = match length {
            AnswerLength::None => rest,
            AnswerLength::Exact(size) => {
                let mut at = 0;
                if forward_exact_bytes(outside, inside, &mut rest, &mut at, size)
                    .await
                    .is_err()
                {
                    return Kept::Over;
                }
                rest.split_off(at)
            }
            AnswerLength::Chunked => match forward_chunked_body(outside, inside, &rest).await {
                Ok(past) => past,
                Err(_) => return Kept::Over,
            },
            AnswerLength::UntilClose => {
                if write_with_idle(inside, &rest).await.is_ok() {
                    pass_until_closed(inside, outside, true).await;
                }
                return Kept::Over;
            }
        };
        // Bytes past the answer's end are no part of it, nor of the next.
        return match past.is_empty() && !answer.closes {
            true => Kept::Again,
            false => Kept::Done,
        };
    }
}

/// What became of a connection to a site, kept for the next request, while that came.
enum Waited {
    Open,
    /// The site closed it, or it broke.
    Closed,
    /// The site sent something more.
    Spoke,
}

/// Whether the site closed or wrote to `outside` since its last answer, looked at once,
/// without waiting.
async fn waited(outside: &mut impl Conn) -> Waited {
    let mut byte = [0u8; 1];
    let mut buffer = ReadBuf::new(&mut byte);
    let polled =
        std::future::poll_fn(|context| Poll::Ready(Pin::new(&mut *outside).poll_read(context, &mut buffer))).await;
    match polled {
        Poll::Pending => Waited::Open,
        Poll::Ready(Ok(())) if buffer.filled().is_empty() => Waited::Closed,
        Poll::Ready(Ok(())) => Waited::Spoke,
        Poll::Ready(Err(_)) => Waited::Closed,
    }
}

/// Where an answer's body ends.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AnswerLength {
    /// It has none.
    None,
    Exact(u64),
    Chunked,
    /// Where the site closes the connection.
    UntilClose,
}

/// The head of a site's answer, as far as it tells where the answer ends.
#[derive(PartialEq, Eq, Debug)]
struct AnswerHead {
    /// Where its head ends, past its empty line.
    end: usize,
    /// An interim answer (`1xx` but `101`): the answer to the request follows it.
    interim: bool,
    length: AnswerLength,
    /// The site closes the connection after it.
    closes: bool,
}

#[derive(PartialEq, Eq, Debug)]
enum AnswerParsed {
    More,
    /// Its end cannot be told for certain.
    Doubtful,
    Head(AnswerHead),
}

/// Whether `text` is a token as HTTP's names and methods are: letters, digits and
/// ``!#$%&'*+-.^_`|~``.
fn token(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
}

/// Whether the header `name` spells one that frames a message or names its site with `_` for
/// `-`, which some servers read as the same.
fn disguised(name: &str) -> bool {
    const FRAMING: [&str; 6] = [
        "content-length",
        "transfer-encoding",
        "host",
        "connection",
        "upgrade",
        "expect",
    ];
    name.contains('_')
        && FRAMING
            .iter()
            .any(|real| name.replace('_', "-").eq_ignore_ascii_case(real))
}

/// The head of a site's answer at the start of `data`, strictly: whatever about it could be
/// read two ways (two lengths, a length and chunks, an odd name or line end, a coding other
/// than chunked) is `Doubtful`. Answers to `HEAD` have no body either; the caller knows those.
fn parse_answer_head(data: &[u8]) -> AnswerParsed {
    let found = data.windows(4).position(|four| four == b"\r\n\r\n");
    let head = &data[..found.unwrap_or(data.len())];
    let bare = head.iter().enumerate().any(|(at, &byte)| match byte {
        b'\n' => at == 0 || head[at - 1] != b'\r',
        b'\r' => at + 1 < head.len() && head[at + 1] != b'\n',
        _ => false,
    });
    let Some(found) = found else {
        return if bare {
            AnswerParsed::Doubtful
        } else {
            AnswerParsed::More
        };
    };
    if bare {
        return AnswerParsed::Doubtful;
    }
    // Values may hold bytes that are not UTF-8; only names and the few values read here count.
    let text = String::from_utf8_lossy(head);
    let mut lines = text.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let Some((version, rest)) = status_line.split_once(' ') else {
        return AnswerParsed::Doubtful;
    };
    let status = rest
        .get(..3)
        .filter(|digits| digits.bytes().all(|byte| byte.is_ascii_digit()));
    let (Some(status), true) = (status, rest.len() == 3 || rest.as_bytes()[3] == b' ') else {
        return AnswerParsed::Doubtful;
    };
    if !matches!(version, "HTTP/1.1" | "HTTP/1.0") || status == "101" {
        return AnswerParsed::Doubtful;
    }
    let mut closes = version == "HTTP/1.0";
    let (mut length, mut chunked) = (None, false);
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            return AnswerParsed::Doubtful;
        };
        if !token(name) || disguised(name) {
            return AnswerParsed::Doubtful;
        }
        let value = value.trim_matches([' ', '\t']);
        if name.eq_ignore_ascii_case("content-length") {
            match (length, value.parse::<u64>()) {
                (None, Ok(size)) if value.bytes().all(|byte| byte.is_ascii_digit()) => length = Some(size),
                _ => return AnswerParsed::Doubtful,
            }
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            if chunked || !value.eq_ignore_ascii_case("chunked") {
                return AnswerParsed::Doubtful;
            }
            chunked = true;
        } else if name.eq_ignore_ascii_case("connection") {
            closes |= value
                .split(',')
                .any(|option| option.trim_matches([' ', '\t']).eq_ignore_ascii_case("close"));
        }
    }
    let interim = status.starts_with('1');
    let length = match (length, chunked) {
        (Some(_), true) => return AnswerParsed::Doubtful,
        _ if interim || status == "204" || status == "304" => AnswerLength::None,
        (Some(size), false) => AnswerLength::Exact(size),
        (None, true) => AnswerLength::Chunked,
        (None, false) => AnswerLength::UntilClose,
    };
    AnswerParsed::Head(AnswerHead {
        end: found + 4,
        interim,
        length,
        closes,
    })
}

/// Passes bytes both ways between `inside` and `outside` until both have closed, or until
/// nothing has passed either way for `idle`: a quiet connection would otherwise keep its
/// sandbox's share and two of the filter's files for good.
async fn splice(inside: &mut impl Conn, outside: &mut impl Conn, idle: Duration) {
    let start = tokio::time::Instant::now();
    // When bytes last came from either side, in milliseconds since `start`.
    let heard = AtomicU64::new(0);
    let mut inside = Heard {
        stream: inside,
        start,
        heard: &heard,
    };
    let mut outside = Heard {
        stream: outside,
        start,
        heard: &heard,
    };
    let quiet = async {
        loop {
            let until = start + Duration::from_millis(heard.load(Ordering::Relaxed)) + idle;
            if tokio::time::Instant::now() >= until {
                return;
            }
            tokio::time::sleep_until(until).await;
        }
    };
    tokio::select! {
        _ = tokio::io::copy_bidirectional(&mut inside, &mut outside) => {}
        () = quiet => {}
    }
}

/// A stream that notes when bytes last came out of it.
struct Heard<'a, S> {
    stream: &'a mut S,
    start: tokio::time::Instant,
    heard: &'a AtomicU64,
}

impl<S: Conn> AsyncRead for Heard<'_, S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buffer.filled().len();
        let polled = Pin::new(&mut *self.stream).poll_read(context, buffer);
        if matches!(polled, Poll::Ready(Ok(()))) && buffer.filled().len() > before {
            let at = u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX);
            self.heard.store(at, Ordering::Relaxed);
        }
        polled
    }
}

impl<S: Conn> AsyncWrite for Heard<'_, S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut *self.stream).poll_write(context, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut std::task::Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.stream).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut std::task::Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut *self.stream).poll_shutdown(context)
    }
}

/// A connection whose first bytes were read already, to learn the site it wants: they come
/// out again first, to the TLS library that answers it.
struct Replayed {
    read: Vec<u8>,
    at: usize,
    stream: TcpStream,
}

impl AsyncRead for Replayed {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.at < self.read.len() {
            let take = (self.read.len() - self.at).min(buffer.remaining());
            buffer.put_slice(&self.read[self.at..self.at + take]);
            self.at += take;
            if self.at == self.read.len() {
                self.read = Vec::new();
                self.at = 0;
            }
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.stream).poll_read(context, buffer)
    }
}

impl AsyncWrite for Replayed {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(context, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut std::task::Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut std::task::Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}

/// What the start of a connection says about the site it wants.
#[derive(PartialEq, Eq, Debug)]
pub enum Sniffed {
    /// Not enough has come yet.
    More,
    Name(String),
    /// It names none, or is not what the port is for.
    Nameless,
}

fn u16_at(bytes: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?)))
}

/// The server name a TLS ClientHello asks for. The hello may be spread over several records,
/// each sent in several pieces: `More` until it is whole.
pub fn server_name(data: &[u8]) -> Sniffed {
    let mut handshake = Vec::new();
    let mut at = 0;
    loop {
        if handshake.len() >= 4 {
            // A ClientHello, with a 24-bit length.
            if handshake[0] != 1 {
                return Sniffed::Nameless;
            }
            let length = usize::from(handshake[1]) << 16 | usize::from(handshake[2]) << 8 | usize::from(handshake[3]);
            if let Some(hello) = handshake.get(4..4 + length) {
                return hello_name(hello).map_or(Sniffed::Nameless, Sniffed::Name);
            }
        }
        let Some(header) = data.get(at..at + 5) else {
            return Sniffed::More;
        };
        // Handshake records only, of TLS 1.0 or later.
        if header[0] != 0x16 || header[1] != 3 {
            return Sniffed::Nameless;
        }
        let Some(length) = u16_at(header, 3).filter(|length| (1..=16 * 1024).contains(length)) else {
            return Sniffed::Nameless;
        };
        let Some(body) = data.get(at + 5..at + 5 + length) else {
            return Sniffed::More;
        };
        handshake.extend_from_slice(body);
        at += 5 + length;
    }
}

/// The `server_name` extension of a ClientHello's body.
fn hello_name(hello: &[u8]) -> Option<String> {
    // Version (2) and random (32), then the session id.
    let mut at = 34;
    at += 1 + usize::from(*hello.get(at)?);
    at += 2 + u16_at(hello, at)?;
    at += 1 + usize::from(*hello.get(at)?);
    let end = (at + 2 + u16_at(hello, at)?).min(hello.len());
    at += 2;
    while at + 4 <= end {
        let (kind, length) = (u16_at(hello, at)?, u16_at(hello, at + 2)?);
        let body = hello.get(at + 4..at + 4 + length)?;
        if kind == 0 {
            // A list of names; the first of type 0, a host name.
            let mut inside = 2;
            while inside + 3 <= body.len() {
                let size = u16_at(body, inside + 1)?;
                let name = body.get(inside + 3..inside + 3 + size)?;
                if body[inside] == 0 {
                    return Some(std::str::from_utf8(name).ok()?.to_owned());
                }
                inside += 3 + size;
            }
            return None;
        }
        at += 4 + length;
    }
    None
}

enum HttpFraming {
    None,
    ContentLength(u64),
    Chunked,
}

struct HttpHead {
    host: String,
    /// The port it names, in its target or `Host` (an absolute target names its scheme's when
    /// it names none); `0` when the two differ or it is no port.
    port: Option<u16>,
    /// It asks to be passed on to wherever its target says (`CONNECT`).
    connect: bool,
    /// Its request line and the headers passed on, each with its line end; its own
    /// `Connection` headers are not among them (`rewritten`).
    lines: Vec<u8>,
    body_offset: usize,
    framing: HttpFraming,
    /// It asks for a WebSocket: `rewritten` then says `Connection: Upgrade`, not `close`.
    upgrade: bool,
    /// It waits for a go-ahead before it sends its body (`Expect: 100-continue`), which
    /// `rewritten` no longer asks of the site.
    expects_continue: bool,
    /// Another request may follow it on the connection: where it ends is certain for any
    /// server. An HTTP/1.1 `GET` or `HEAD` with no body (no length, or `Content-Length: 0`, and
    /// no `Transfer-Encoding`), no `Upgrade` or `Expect`, that does not ask to close.
    may_continue: bool,
    /// A `HEAD`: its answer has no body, whatever the answer's head says.
    head_only: bool,
}

impl HttpHead {
    /// The head as the site gets it: asked to keep the connection when `kept`, else to close it
    /// after the answer (or to switch to the WebSocket asked for).
    fn rewritten(&self, kept: bool) -> Vec<u8> {
        let connection: &[u8] = match (kept, self.upgrade) {
            (true, _) => b"",
            (false, true) => b"Connection: Upgrade\r\n",
            (false, false) => b"Connection: close\r\n",
        };
        [&self.lines[..], connection, b"\r\n"].concat()
    }
}

enum HttpParsed {
    More,
    Invalid,
    Head(HttpHead),
}

fn strip_http_scheme(target: &str) -> Option<&str> {
    if target.get(..7).is_some_and(|s| s.eq_ignore_ascii_case("http://")) {
        Some(&target[7..])
    } else if target.get(..8).is_some_and(|s| s.eq_ignore_ascii_case("https://")) {
        Some(&target[8..])
    } else {
        None
    }
}

fn strip_port(host_port: &str) -> Option<&str> {
    if host_port.is_empty() {
        return None;
    }
    // An IPv6 address in brackets is no name; it is kept to its bracket, and refused.
    if host_port.starts_with('[') {
        let end = host_port.find(']')?;
        let rest = &host_port[end + 1..];
        if !rest.is_empty() {
            let port = rest.strip_prefix(':')?;
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
        }
        return Some(&host_port[..=end]);
    }
    if let Some((host, port)) = host_port.split_once(':') {
        if host.is_empty() || port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some(host)
    } else {
        Some(host_port)
    }
}

fn authority_host(authority: &str) -> Option<&str> {
    let host_port = authority.rsplit('@').next().unwrap_or(authority);
    strip_port(host_port)
}

/// The port `host_port`, as `strip_port` passes it, names after its host: `0` for one too large
/// to be a port.
fn port_of(host_port: &str) -> Option<u16> {
    let after_host = match host_port.find(']') {
        Some(end) => &host_port[end + 1..],
        None => host_port,
    };
    let (_, port) = after_host.split_once(':')?;
    Some(port.parse().unwrap_or(0))
}

fn host_header_host(value: &str) -> Option<&str> {
    if value.contains('@')
        || value.chars().any(|c| c.is_whitespace() || c.is_control())
        || value.contains(['/', '?', '#'])
    {
        return None;
    }
    strip_port(value)
}

fn parse_http_head(data: &[u8]) -> HttpParsed {
    let end = data.windows(4).position(|four| four == b"\r\n\r\n");
    let check_len = end.unwrap_or(data.len());
    for i in 0..check_len {
        match data[i] {
            b'\n' if i == 0 || data[i - 1] != b'\r' => return HttpParsed::Invalid,
            b'\r' if i + 1 < check_len && data[i + 1] != b'\n' => return HttpParsed::Invalid,
            _ => {}
        }
    }
    let Some(end) = end else {
        return HttpParsed::More;
    };
    if end == 0 || data[end - 1] == b'\r' {
        return HttpParsed::Invalid;
    }
    let Ok(head) = std::str::from_utf8(&data[..end]) else {
        return HttpParsed::Invalid;
    };
    if head.contains('\0') {
        return HttpParsed::Invalid;
    }
    let mut lines = head.split("\r\n");
    let Some(request_line) = lines.next() else {
        return HttpParsed::Invalid;
    };
    let mut parts = request_line.split(' ');
    let (Some(method), Some(target), Some(version), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return HttpParsed::Invalid;
    };
    if !token(method)
        || target.is_empty()
        || target.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
        || !version.starts_with("HTTP/1.")
        || version.len() != 8
        || !version.as_bytes()[7].is_ascii_digit()
    {
        return HttpParsed::Invalid;
    }
    // Only the targets that name no site but the one checked here, as `http2::checked` demands of
    // HTTP/2: a path, `*` for OPTIONS, an http:// or https:// URI (held to `Host` below), and a
    // host and port for CONNECT, which `other_site` refuses on either port. Any other, such as
    // `ws://other.example/` or a GET of `other.example:443`, names a site a server may go by
    // instead of `Host`, which alone would have been checked. A path may start with `//`
    // (`curl http://site//simple/` sends it so): a server reads that as a path, never as a site.
    let connect = method.eq_ignore_ascii_case("CONNECT");
    let plain_target = match connect {
        true => !target.contains(['/', '?', '#']),
        false => {
            target.starts_with('/') || (target == "*" && method == "OPTIONS") || strip_http_scheme(target).is_some()
        }
    };
    if !plain_target {
        return HttpParsed::Invalid;
    }

    let (abs_host, abs_port) = if let Some(rest) = strip_http_scheme(target) {
        let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
        let Some(host) = authority_host(authority) else {
            return HttpParsed::Invalid;
        };
        let scheme_port = if target.len() - rest.len() == "http://".len() {
            80
        } else {
            443
        };
        let named = port_of(authority.rsplit('@').next().unwrap_or(authority));
        (Some(host), Some(named.unwrap_or(scheme_port)))
    } else {
        (None, None)
    };

    let (mut host_header, mut host_port): (Option<&str>, Option<u16>) = (None, None);
    let mut content_length: Option<u64> = None;
    let mut transfer_chunked = false;
    let (mut websocket, mut asks_upgrade, mut expects_continue) = (false, false, false);
    // Whatever makes it doubtful that another request may follow it on the connection.
    let (mut upgrade_named, mut expect_named, mut closes) = (false, false, false);
    let mut lines_kept = Vec::with_capacity(end + 32);
    lines_kept.extend_from_slice(request_line.as_bytes());
    lines_kept.extend_from_slice(b"\r\n");

    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            return HttpParsed::Invalid;
        };
        // A name that is no token (whitespace before the colon, a line folded onto the one
        // before it) or one spelled `Content_Length` is read one way here and another by some
        // server. So is a value with a control character in it.
        if !token(name) || disguised(name) || value.bytes().any(|b| b.is_ascii_control() && b != b'\t') {
            return HttpParsed::Invalid;
        }
        // Only the spaces and tabs HTTP allows around a value: any other whitespace stays, and a
        // `Host` with it is refused, rather than checked without it and passed on with it.
        let val = value.trim_matches([' ', '\t']);
        if name.eq_ignore_ascii_case("host") {
            if host_header.is_some() {
                return HttpParsed::Invalid;
            }
            let Some(h) = host_header_host(val) else {
                return HttpParsed::Invalid;
            };
            host_header = Some(h);
            host_port = port_of(val);
        } else if name.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() || val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                return HttpParsed::Invalid;
            }
            let Ok(len) = val.parse::<u64>() else {
                return HttpParsed::Invalid;
            };
            content_length = Some(len);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            if transfer_chunked || !val.eq_ignore_ascii_case("chunked") {
                return HttpParsed::Invalid;
            }
            transfer_chunked = true;
        } else if name.eq_ignore_ascii_case("upgrade") {
            upgrade_named = true;
            websocket |= val.eq_ignore_ascii_case("websocket");
        } else if name.eq_ignore_ascii_case("connection") {
            let options = || val.split(',').map(|option| option.trim_matches([' ', '\t']));
            asks_upgrade |= options().any(|option| option.eq_ignore_ascii_case("upgrade"));
            closes |= options().any(|option| option.eq_ignore_ascii_case("close"));
        } else if name.eq_ignore_ascii_case("expect") {
            expect_named = true;
            if val.eq_ignore_ascii_case("100-continue") {
                // Answered by the filter itself (`forward_http`): the site is asked without it.
                expects_continue = true;
                continue;
            }
        }
        if name.eq_ignore_ascii_case("connection")
            || name.eq_ignore_ascii_case("proxy-connection")
            || name.eq_ignore_ascii_case("keep-alive")
        {
            continue;
        }
        lines_kept.extend_from_slice(line.as_bytes());
        lines_kept.extend_from_slice(b"\r\n");
    }

    if content_length.is_some() && transfer_chunked {
        return HttpParsed::Invalid;
    }

    let host = match (abs_host, host_header) {
        (Some(a), Some(h)) => {
            if !a.eq_ignore_ascii_case(h) {
                return HttpParsed::Invalid;
            }
            a
        }
        (Some(a), None) => a,
        (None, Some(h)) => h,
        (None, None) => return HttpParsed::Invalid,
    };
    let port = match (abs_port, host_port) {
        (Some(target), Some(named)) if target != named => Some(0),
        (target, named) => target.or(named),
    };
    let framing = match (content_length, transfer_chunked) {
        (Some(len), false) => HttpFraming::ContentLength(len),
        (None, true) => HttpFraming::Chunked,
        (None, false) => HttpFraming::None,
        (Some(_), true) => unreachable!(),
    };
    // Only a WebSocket, and only asked for as a browser asks: any other upgrade (HTTP/2 in
    // clear text, say) could carry requests for other names, and stays a plain request.
    let upgrade = websocket && asks_upgrade && matches!(framing, HttpFraming::None);
    let bodiless = matches!(framing, HttpFraming::None | HttpFraming::ContentLength(0));
    let may_continue = version == "HTTP/1.1"
        && matches!(method, "GET" | "HEAD")
        && bodiless
        && !upgrade_named
        && !expect_named
        && !closes;

    HttpParsed::Head(HttpHead {
        host: host.to_owned(),
        port,
        connect,
        lines: lines_kept,
        body_offset: end + 4,
        framing,
        upgrade,
        expects_continue,
        may_continue,
        head_only: method == "HEAD",
    })
}

/// The host an HTTP request is for: that of an absolute URI, else its `Host` header, without
/// the port.
pub fn http_host(data: &[u8]) -> Sniffed {
    match parse_http_head(data) {
        HttpParsed::More => Sniffed::More,
        HttpParsed::Invalid => Sniffed::Nameless,
        HttpParsed::Head(head) => Sniffed::Name(head.host),
    }
}

/// Whether `address` is out on the internet: not this PC, the local network, a link-local,
/// shared, benchmarking, multicast or reserved address, in either family.
pub fn public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => public_v4(v4),
            // NAT64's well-known prefix, 64:ff9b::/96, reaches the IPv4 address in its last bits.
            None if v6.segments()[..6] == [0x64, 0xff9b, 0, 0, 0, 0] => {
                let [.., a, b, c, d] = v6.octets();
                public_v4(Ipv4Addr::new(a, b, c, d))
            }
            None => {
                let first = v6.segments()[0];
                !(v6.is_loopback()
                    || v6.is_unspecified()
                    || v6.is_multicast()
                    || first & 0xfe00 == 0xfc00
                    || first & 0xffc0 == 0xfe80)
            }
        },
    }
}

fn public_v4(address: Ipv4Addr) -> bool {
    let [a, b, ..] = address.octets();
    !(a == 0
        || a == 10
        || a == 127
        || (a == 100 && (64..128).contains(&b))
        || (a == 169 && b == 254)
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 168)
        || (a == 198 && (b == 18 || b == 19))
        || a >= 224)
}

/// One of this PC's own addresses with all of its bits, or a network one of its interfaces is
/// on: a site that resolves into one reaches the PC, or a device beside it, such as the router.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Prefix {
    network: IpAddr,
    bits: u8,
}

impl Prefix {
    fn holds(self, address: IpAddr) -> bool {
        match (self.network, address.to_canonical()) {
            (IpAddr::V4(network), IpAddr::V4(address)) => {
                let mask = u32::MAX.checked_shl(32 - u32::from(self.bits.min(32))).unwrap_or(0);
                network.to_bits() & mask == address.to_bits() & mask
            }
            (IpAddr::V6(network), IpAddr::V6(address)) => {
                let mask = u128::MAX.checked_shl(128 - u32::from(self.bits.min(128))).unwrap_or(0);
                network.to_bits() & mask == address.to_bits() & mask
            }
            _ => false,
        }
    }
}

/// This PC's own addresses and the networks its interfaces are on, from `/proc`.
fn nearby() -> Vec<Prefix> {
    let read = |path| std::fs::read_to_string(path).unwrap_or_default();
    let mut near = near_v4(&read("/proc/net/fib_trie"));
    near.extend(near_v6(&read("/proc/net/if_inet6")));
    near
}

/// From `/proc/net/fib_trie`, where each route's line follows its address's: each local
/// address (`/32 host LOCAL`) and each network a link reaches directly (`/24 link UNICAST`).
fn near_v4(trie: &str) -> Vec<Prefix> {
    let mut near = Vec::new();
    let mut last = None;
    for line in trie.lines().map(str::trim) {
        if let Some(address) = line.strip_prefix("|-- ") {
            last = address.parse::<Ipv4Addr>().ok();
            continue;
        }
        let mut words = line.split_whitespace();
        let (Some(address), Some(length), Some(scope), Some(kind)) = (
            last,
            words.next().and_then(|word| word.strip_prefix('/')),
            words.next(),
            words.next(),
        ) else {
            continue;
        };
        let near_here = matches!((scope, kind), ("host", "LOCAL") | ("link", "UNICAST"));
        if let (true, Ok(bits @ 1..=32)) = (near_here, length.parse::<u8>()) {
            near.push(Prefix {
                network: IpAddr::V4(address),
                bits,
            });
        }
    }
    near
}

/// From `/proc/net/if_inet6`: each address of an interface, with the length of its network's
/// prefix in hexadecimal in the third column. One without a length stands for itself.
fn near_v6(list: &str) -> Vec<Prefix> {
    list.lines()
        .filter_map(|line| {
            let mut columns = line.split_whitespace();
            let address = u128::from_str_radix(columns.next()?, 16).ok()?;
            let bits = u8::from_str_radix(columns.nth(1)?, 16).ok()?;
            Some(Prefix {
                network: IpAddr::V6(Ipv6Addr::from_bits(address)),
                bits: if bits == 0 { 128 } else { bits.min(128) },
            })
        })
        .collect()
}

/// Resolves a `"sites"` sandbox's address from `heronbr1` DHCP leases rather than guest-reported
/// `state.network`. Matches `eth0_hwaddr()` ASCII case-insensitively, falling back to
/// `hostname == instance.name` only when `eth0_hwaddr()` is missing/empty.
fn guest_address_from_leases(instance: &incus::Instance, leases: &[incus::Lease]) -> Option<IpAddr> {
    if let Some(mac) = instance.eth0_hwaddr().filter(|mac| !mac.is_empty()) {
        return leases
            .iter()
            .find(|lease| lease.hwaddr.eq_ignore_ascii_case(mac))
            .map(|lease| lease.address);
    }
    leases
        .iter()
        .find(|lease| lease.hostname == instance.name)
        .map(|lease| lease.address)
}

/// The PC itself: the sandboxes Incus knows, the host's resolver, and the addresses near it.
struct ThisPc {
    near: Mutex<Vec<Prefix>>,
    resolving: tokio::sync::Semaphore,
}

impl World for ThisPc {
    async fn guests(&self) -> Result<Vec<Guest>> {
        *lock(&self.near) = nearby();
        let instances = incus::list().await?;
        let sites: Vec<&incus::Instance> = instances
            .iter()
            .filter(|instance| instance.network() == Network::Sites)
            .collect();
        let leases = if sites.is_empty() {
            Vec::new()
        } else {
            incus::sites_leases().await?
        };
        Ok(sites
            .into_iter()
            .map(|instance| Guest {
                name: instance.name.clone(),
                address: guest_address_from_leases(instance, &leases),
                sites: instance.sites().into_iter().map(str::to_owned).collect(),
                https: instance.https(),
            })
            .collect())
    }

    async fn resolve(&self, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        tokio::time::timeout(CONNECT_TIME, async {
            let _permit = self
                .resolving
                .acquire()
                .await
                .map_err(|_| io::Error::other("resolver closed"))?;
            Ok(tokio::net::lookup_host((host, port)).await?.collect())
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "DNS lookup timed out"))?
    }

    fn may_dial(&self, address: IpAddr) -> bool {
        public(address) && !lock(&self.near).iter().any(|prefix| prefix.holds(address))
    }

    async fn grant(&self, name: &str, sites: &[String]) -> Result<()> {
        incus::set_sites(name, sites).await
    }
}

/// Follows Incus's lifecycle events in the sandboxes' project and looks the sandboxes up again
/// after each, and every 30 seconds anyway.
async fn keep_looking<W: World>(filter: Arc<Filter<W>>) {
    let (poke, mut poked) = tokio::sync::mpsc::channel::<()>(1);
    tokio::spawn(async move {
        loop {
            let monitor = tokio::process::Command::new("incus")
                .args([
                    "monitor",
                    "--project",
                    incus::PROJECT,
                    "--type=lifecycle",
                    "--format=json",
                ])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .spawn();
            if let Ok(mut monitor) = monitor
                && let Some(out) = monitor.stdout.take()
            {
                let mut lines = BufReader::new(out).lines();
                while let Ok(Some(_)) = lines.next_line().await {
                    let _ = poke.try_send(());
                }
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
    loop {
        if let Err(error) = filter.look().await {
            eprintln!("could not look up the sandboxes: {error:#}");
        }
        let _ = tokio::time::timeout(LOOK_EVERY, poked.recv()).await;
        // One change often comes as several events: take them together.
        tokio::time::sleep(Duration::from_millis(200)).await;
        while poked.try_recv().is_ok() {}
    }
}

/// The address of the sandboxes' bridge, once it exists.
async fn bridge_address() -> IpAddr {
    let mut said = false;
    loop {
        match incus::sites_bridge_address().await {
            Ok(Some(address)) => return address,
            // Said once: it is looked for every 5 seconds until the user makes it.
            Ok(None) if !said => {
                said = true;
                eprintln!(
                    "the bridge {} does not exist yet; the user can make it with: sudo bash setup-incus.sh",
                    incus::SITES_BRIDGE
                );
            }
            Ok(None) => {}
            Err(error) => eprintln!("{error:#}"),
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// Binds `address`:`port`, trying again every 5 seconds until it works.
async fn bind(address: IpAddr, port: u16) -> TcpListener {
    loop {
        match TcpListener::bind((address, port)).await {
            Ok(listener) => return listener,
            Err(error) => eprintln!("could not listen on {address}:{port}: {error}"),
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

/// `heron-server proxy`: the site filter, for as long as it runs.
pub async fn run() -> Result<()> {
    let place = Place::of_user()?;
    asks::sweep_async(place.dir.clone()).await;
    let world = ThisPc {
        near: Mutex::new(nearby()),
        resolving: tokio::sync::Semaphore::new(MAX_RESOLVE_CONCURRENCY),
    };
    let reading = Reading::of_user()?;
    let filter = Arc::new(Filter::new(world, rules::Watched::of_user()?, place, reading));
    let _socket = filter.listen().await?;
    tokio::spawn(keep_looking(filter.clone()));
    let address = bridge_address().await;
    let (tls, http) = tokio::join!(bind(address, TLS_PORT), bind(address, HTTP_PORT));
    eprintln!("Heron's site filter listens on {address}:{TLS_PORT} and {address}:{HTTP_PORT}");
    tokio::join!(filter.clone().serve(tls, Web::Tls), filter.serve(http, Web::Http));
    Ok(())
}

/// Asks the site filter what it blocked for the sandbox `env_id` since `since_ms`, and says it
/// in a few words for `exec`'s reply; `None` when nothing was blocked.
pub async fn blocked_note(env_id: &str, since_ms: u64) -> Option<String> {
    let socket = asks::dir().ok()?.join(asks::PROXY_SOCKET);
    let request = Request::Blocked {
        env_id: env_id.to_owned(),
        since_ms,
    };
    let reply = asks::request(&socket, request).await.ok()?;
    let blocked = reply.get("blocked")?.as_array()?;
    let sites: Vec<String> = blocked
        .iter()
        .filter_map(|site| {
            let host = site.get("host")?.as_str()?;
            let says = site.get("says")?.as_str()?;
            Some(format!("{host} ({says})"))
        })
        .collect();
    (!sites.is_empty()).then(|| {
        format!(
            "blocked: {}. Only web addresses (http/https) to listed sites can be reached.",
            sites.join(", ")
        )
    })
}

/// Whether the site filter runs: it answers on its socket.
pub async fn running() -> bool {
    let Ok(dir) = asks::dir() else { return false };
    asks::request(&dir.join(asks::PROXY_SOCKET), Request::Hello)
        .await
        .is_ok_and(|reply| asks::accepted(&reply).is_ok())
}

/// The certificate, in PEM, of the authority the running site filter signs with: what a new
/// sandbox whose HTTPS is read is to trust. `None` when the filter does not run, or is one from
/// before it read HTTPS.
pub async fn certificate() -> Option<String> {
    let socket = asks::dir().ok()?.join(asks::PROXY_SOCKET);
    let reply = asks::request(&socket, Request::Hello).await.ok()?;
    asks::accepted(&reply).ok()?;
    Some(reply.get("certificate")?.as_str()?.to_owned())
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, pem::PemObject};
    use tokio_rustls::TlsAcceptor;

    use super::*;

    mod http2;

    /// A folder of its own in the temporary one.
    fn folder() -> PathBuf {
        let dir = heron_core::test_tmp().join(format!("heron-proxy-test-{}", heron_core::random_hex(12).unwrap()));
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    /// A ClientHello for `name` (none when `None`), padded with an extension of `padding`
    /// bytes, in records of at most `record` bytes.
    fn client_hello(name: Option<&str>, padding: usize, record: usize) -> Vec<u8> {
        let mut extensions = Vec::new();
        if let Some(name) = name {
            let mut list = vec![0];
            list.extend((name.len() as u16).to_be_bytes());
            list.extend(name.as_bytes());
            let mut body = (list.len() as u16).to_be_bytes().to_vec();
            body.extend(list);
            extensions.extend([0, 0]);
            extensions.extend((body.len() as u16).to_be_bytes());
            extensions.extend(body);
        }
        // Padding (21), as large hellos with post-quantum key shares make them.
        extensions.extend([0, 21]);
        extensions.extend((padding as u16).to_be_bytes());
        extensions.extend(vec![0; padding]);
        let mut hello = vec![3, 3];
        hello.extend([7; 32]);
        hello.extend([32]);
        hello.extend([9; 32]);
        hello.extend([0, 4, 0x13, 0x01, 0x13, 0x02]);
        hello.extend([1, 0]);
        hello.extend((extensions.len() as u16).to_be_bytes());
        hello.extend(extensions);
        let mut handshake = vec![1, 0];
        handshake.extend((hello.len() as u16).to_be_bytes());
        handshake.extend(hello);
        handshake
            .chunks(record)
            .flat_map(|piece| {
                let mut out = vec![0x16, 3, 1];
                out.extend((piece.len() as u16).to_be_bytes());
                out.extend(piece);
                out
            })
            .collect()
    }

    #[test]
    fn the_server_name_is_read_from_a_whole_client_hello_only() {
        let hello = client_hello(Some("PyPI.org"), 100, 16 * 1024);
        assert_eq!(server_name(&hello), Sniffed::Name("PyPI.org".into()));
        // Every piece short of the whole asks for more.
        for cut in [0, 3, 5, 40, hello.len() - 1] {
            assert_eq!(server_name(&hello[..cut]), Sniffed::More, "cut at {cut}");
        }
        // About 1.8 KB in two records, as Chrome-like hellos with big key shares can come.
        let big = client_hello(Some("files.pythonhosted.org"), 1600, 1000);
        assert!(big.len() > 1700);
        assert_eq!(server_name(&big[..1100]), Sniffed::More);
        assert_eq!(server_name(&big), Sniffed::Name("files.pythonhosted.org".into()));
        assert_eq!(server_name(&client_hello(None, 50, 16 * 1024)), Sniffed::Nameless);
        assert_eq!(server_name(b"GET / HTTP/1.1\r\n\r\n"), Sniffed::Nameless);
        assert_eq!(server_name(&[0x16, 3, 1, 0, 0]), Sniffed::Nameless, "an empty record");
        let mut lying = client_hello(Some("a.org"), 10, 16 * 1024);
        lying[5] = 2; // a ServerHello
        assert_eq!(server_name(&lying), Sniffed::Nameless);
    }

    /// The ClientHello curl 8.23 with OpenSSL 4.1 sent for https://pypi.org on this PC, 1.6 KB
    /// with its post-quantum key share.
    #[test]
    fn the_server_name_is_read_from_what_curl_sends() {
        let recorded = include_bytes!("client-hello-curl.bin");
        assert_eq!(server_name(recorded), Sniffed::Name("pypi.org".into()));
    }

    #[test]
    fn the_host_is_read_from_an_http_request() {
        let host = |request: &str| http_host(request.as_bytes());
        assert_eq!(
            host("GET / HTTP/1.1\r\nHost: deb.debian.org:80\r\nAccept: */*\r\n\r\n"),
            Sniffed::Name("deb.debian.org".into())
        );
        assert_eq!(
            host("GET http://me@example.org:8080/x?y HTTP/1.1\r\nHost: Example.ORG:8080\r\n\r\n"),
            Sniffed::Name("example.org".into()),
            "matching absolute form and Host header pass"
        );
        assert_eq!(
            host("GET HTTP://evil.com/x HTTP/1.1\r\nHost: allowed.test\r\n\r\n"),
            Sniffed::Nameless,
            "mismatched uppercase HTTP:// scheme and Host rejected"
        );
        assert_eq!(
            host("GET HTTP://example.org/x HTTP/1.1\r\n\r\n"),
            Sniffed::Name("example.org".into()),
            "uppercase HTTP:// scheme parsed case-insensitively"
        );
        assert_eq!(
            host("GET / HTTP/1.1\r\nhOsT:a.org\r\n\r\n"),
            Sniffed::Name("a.org".into())
        );
        assert_eq!(host("GET / HTTP/1.1\r\nHost: a.org\r\n"), Sniffed::More);
        assert_eq!(host("GET / HTTP/1.0\r\n\r\n"), Sniffed::Nameless);
        assert_eq!(
            host("GET / HTTP/1.1\r\nHost: [::1]:80\r\n\r\n"),
            Sniffed::Name("[::1]".into())
        );
        assert_eq!(rules::host_name("[::1]"), None, "which is then refused");
        // Around a value only the spaces and tabs HTTP allows are taken away: a name with any
        // other whitespace would be checked without it, and pass on with it.
        assert_eq!(
            host("GET / HTTP/1.1\r\nHost: \t deb.debian.org \t\r\n\r\n"),
            Sniffed::Name("deb.debian.org".into())
        );
        for odd in ['\u{3000}', '\u{a0}', '\u{85}', '\u{2028}', '\u{b}'] {
            for value in [format!("{odd}deb.debian.org"), format!("deb.debian.org{odd}")] {
                let request = format!("GET / HTTP/1.1\r\nHost: {value}\r\n\r\n");
                assert_eq!(host(&request), Sniffed::Nameless, "{value:?}");
            }
        }
        // Parser differentials rejected:
        assert_eq!(
            host("GET / HTTP/1.1\nHost: allowed.test\r\n\r\n"),
            Sniffed::Nameless,
            "bare LF rejected"
        );
        assert_eq!(
            host("GET / HTTP/1.1\rHost: allowed.test\r\n\r\n"),
            Sniffed::Nameless,
            "bare CR rejected"
        );
        assert_eq!(
            host("GET / HTTP/1.1\r\nHost: allowed.test\r\nHost: evil.com\r\n\r\n"),
            Sniffed::Nameless,
            "duplicate Host rejected"
        );
        assert_eq!(
            host("GET / HTTP/1.1\r\nHost : evil.com\r\n\r\n"),
            Sniffed::Nameless,
            "whitespace before colon rejected"
        );
        assert_eq!(
            host("GET / HTTP/1.1\r\nHost: evil@deb.debian.org\r\n\r\n"),
            Sniffed::Nameless,
            "@ inside Host header rejected"
        );
        assert_eq!(
            host("POST / HTTP/1.1\r\nHost: a.org\r\nContent-Length: 5\r\nContent-Length: 5\r\n\r\nhello"),
            Sniffed::Nameless,
            "duplicate Content-Length rejected"
        );
        assert_eq!(
            host("POST / HTTP/1.1\r\nHost: a.org\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\nhello"),
            Sniffed::Nameless,
            "Content-Length + Transfer-Encoding rejected"
        );
        assert_eq!(
            host("POST / HTTP/1.1\r\nHost: a.org\r\nTransfer-Encoding: gzip, chunked\r\n\r\n0\r\n\r\n"),
            Sniffed::Nameless,
            "unknown Transfer-Encoding rejected"
        );
    }

    #[test]
    fn only_public_addresses_may_be_dialled() {
        for private in [
            "0.1.2.3",
            "10.43.84.1",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.10",
            "198.18.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "::1",
            "::",
            "fc00::1",
            "fd12::1",
            "fe80::1",
            "ff02::1",
            "::ffff:192.168.1.10",
            "::ffff:127.0.0.1",
        ] {
            assert!(!public(private.parse().unwrap()), "{private}");
        }
        for open in [
            "151.101.0.223",
            "172.32.0.1",
            "100.128.0.1",
            "2a04:4e42::223",
            "::ffff:151.101.0.223",
        ] {
            assert!(public(open.parse().unwrap()), "{open}");
        }
        // 64:ff9b::/96 is NAT64's: it reaches the IPv4 address in its last bits.
        assert!(!public("64:ff9b::c0a8:10a".parse().unwrap()), "192.168.1.10");
        assert!(public("64:ff9b::9765:df".parse().unwrap()), "151.101.0.223");
        let near = nearby();
        assert!(near.iter().any(|prefix| prefix.holds("127.0.0.1".parse().unwrap())));
    }

    /// What this PC's own interfaces are on, from `/proc` as a PC with a public network at home
    /// shows it: a site there would reach a device beside the PC.
    #[test]
    fn the_networks_this_pc_is_on_may_not_be_dialled() {
        let trie = "\
Main:
  +-- 0.0.0.0/0 3 0 5
     |-- 0.0.0.0
        /0 universe UNICAST
     +-- 81.2.69.0/24 2 0 2
        |-- 81.2.69.0
           /24 link UNICAST
        |-- 81.2.69.17
           /32 host LOCAL
        |-- 81.2.69.255
           /32 link BROADCAST
";
        let interfaces = "\
2a0204e8a1b200000211 garbage
00000000000000000000000000000001 01 80 10 80       lo
2a0204e8a1b200000211223344556677 02 40 00 00     eth0
fe800000000000000211223344556677 02 40 20 80     eth0
2a0204e8a1b2ffff0000000000000009 03 00 00 00      wg0
";
        let near: Vec<Prefix> = near_v4(trie).into_iter().chain(near_v6(interfaces)).collect();
        let held = |address: &str| near.iter().any(|prefix| prefix.holds(address.parse().unwrap()));
        for beside in [
            "81.2.69.1",
            "81.2.69.17",
            "::ffff:81.2.69.200",
            "2a02:4e8:a1b2::1",
            "2a02:4e8:a1b2:0:ffff::1",
            "2a02:4e8:a1b2:ffff::9",
            "::1",
        ] {
            assert!(held(beside), "{beside}");
        }
        for away in [
            "81.2.70.1",
            "0.0.0.1",
            "2a02:4e8:a1b2:1::1",
            "2a02:4e8:a1b2:ffff::8",
            "2a04:4e42::223",
        ] {
            assert!(!held(away), "{away}");
        }
    }

    /// A stand-in PC: one sandbox, at 127.0.0.1 unless a test moves it, given `allowed.test`,
    /// and every site name resolving to the stand-in upstream.
    struct StandIn {
        upstream: SocketAddr,
        /// Where the sandbox is: `None` once it is deleted, `Some(None)` while it has no address.
        there: Mutex<Option<Option<IpAddr>>>,
        granted: Mutex<Vec<(String, Vec<String>)>>,
        /// What the filter is to do with its HTTPS, as Incus has it marked.
        https: Mutex<Https>,
        /// Where every site's name leads once set, `private.test`'s aside.
        moved: Mutex<Option<SocketAddr>>,
        /// How long each lookup of the sandboxes takes, as Incus takes it, and how many came.
        look_takes: Mutex<Duration>,
        looked: std::sync::atomic::AtomicUsize,
    }

    /// An address on the loopback that stands for one on the local network: the stand-in may not
    /// dial it, and a test listens there for a filter that dials it all the same.
    const STANDS_FOR_PRIVATE: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 9));

    const SANDBOX: &str = "debian-13-test01";

    impl World for Arc<StandIn> {
        async fn guests(&self) -> Result<Vec<Guest>> {
            self.looked.fetch_add(1, Ordering::SeqCst);
            let takes = *lock(&self.look_takes);
            tokio::time::sleep(takes).await;
            let sites = lock(&self.granted)
                .last()
                .map_or_else(|| vec!["allowed.test".to_owned()], |(_, sites)| sites.clone());
            let there = *lock(&self.there);
            Ok(there
                .map(|address| Guest {
                    name: SANDBOX.to_owned(),
                    address,
                    sites,
                    https: *lock(&self.https),
                })
                .into_iter()
                .collect())
        }

        async fn resolve(&self, host: &str, _: u16) -> io::Result<Vec<SocketAddr>> {
            match host {
                "private.test" => Ok(vec!["192.168.1.10:80".parse().unwrap()]),
                _ => Ok(vec![lock(&self.moved).unwrap_or(self.upstream)]),
            }
        }

        fn may_dial(&self, address: IpAddr) -> bool {
            address.is_loopback() && address != STANDS_FOR_PRIVATE
        }

        async fn grant(&self, name: &str, sites: &[String]) -> Result<()> {
            // As long as Incus takes, and more: long enough for a second answer to come.
            tokio::time::sleep(Duration::from_millis(200)).await;
            lock(&self.granted).push((name.to_owned(), sites.to_vec()));
            Ok(())
        }
    }

    /// An upstream that keeps what each connection sent first and answers `ok`.
    async fn upstream() -> (SocketAddr, Arc<Mutex<Vec<Vec<u8>>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let kept = heard.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let kept = kept.clone();
                tokio::spawn(async move {
                    let mut buffer = vec![0; 64 * 1024];
                    let got = stream.read(&mut buffer).await.unwrap_or(0);
                    lock(&kept).push(buffer[..got].to_vec());
                    let _ = stream
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                        .await;
                });
            }
        });
        (address, heard)
    }

    struct Running {
        dir: PathBuf,
        place: Place,
        http: SocketAddr,
        tls: SocketAddr,
        stand_in: Arc<StandIn>,
        filter: Arc<Filter<Arc<StandIn>>>,
        heard: Arc<Mutex<Vec<Vec<u8>>>>,
        /// How many connections the stand-in content network took, when it is the site.
        connections: Arc<std::sync::atomic::AtomicUsize>,
        /// The filter's own certificate authority, as a sandbox that trusts it holds it.
        authority: CertificateDer<'static>,
        _socket: asks::Listening,
    }

    /// How long the filters of these tests keep a connection for the next request: short, so
    /// that a test's client that reads to the end is not kept waiting.
    const TEST_KEEPING: Keeping = Keeping {
        idle: Duration::from_millis(300),
        most: MOST_KEPT_REQUESTS,
        stream_idle: IDLE_TIME,
    };

    /// The filter on 127.0.0.1, with the rules `rules` and the stand-in PC, telling nobody.
    async fn running(rules: &str) -> Running {
        running_telling(rules, |_| None).await
    }

    /// The same, telling the desktop with `tell`.
    async fn running_telling(rules: &str, tell: fn(&Question) -> Option<Notice>) -> Running {
        running_with(rules, tell, upstream().await).await
    }

    /// The same, with the site every name resolves to being `upstream`, which keeps what it
    /// hears in `heard`.
    async fn running_with(
        rules: &str,
        tell: fn(&Question) -> Option<Notice>,
        upstream: (SocketAddr, Arc<Mutex<Vec<Vec<u8>>>>),
    ) -> Running {
        running_keeping(rules, tell, upstream, TEST_KEEPING).await
    }

    /// The same, keeping connections read inside TLS as `keeping` says.
    async fn running_keeping(
        rules: &str,
        tell: fn(&Question) -> Option<Notice>,
        (upstream, heard): (SocketAddr, Arc<Mutex<Vec<Vec<u8>>>>),
        keeping: Keeping,
    ) -> Running {
        let dir = folder();
        let rules_path = dir.join("rules.toml");
        std::fs::write(&rules_path, rules).unwrap();
        let place = Place {
            dir: dir.join("asks"),
            log: dir.join("actions.jsonl"),
            may_answer: |_| true,
            tell,
        };
        let stand_in = Arc::new(StandIn {
            upstream,
            there: Mutex::new(Some(Some("127.0.0.1".parse().unwrap()))),
            granted: Mutex::new(Vec::new()),
            https: Mutex::new(Https::Passed),
            moved: Mutex::new(None),
            look_takes: Mutex::new(Duration::ZERO),
            looked: Default::default(),
        });
        // The sites' certificates come from the stand-in sites' authority, as real ones come
        // from one this PC trusts.
        let made = Authority::at(&dir.join("authority")).unwrap();
        let authority = CertificateDer::from_pem_slice(made.certificate().as_bytes()).unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(SITES_ROOT.certificate.clone()).unwrap();
        let filter = Arc::new(
            Filter::new(
                stand_in.clone(),
                rules::Watched::at(rules_path),
                place.clone(),
                Reading::new(made, roots).unwrap(),
            )
            .keeping(keeping),
        );
        let socket = filter.listen().await.unwrap();
        let (http, tls) = (
            TcpListener::bind("127.0.0.1:0").await.unwrap(),
            TcpListener::bind("127.0.0.1:0").await.unwrap(),
        );
        let (http_at, tls_at) = (http.local_addr().unwrap(), tls.local_addr().unwrap());
        tokio::spawn(filter.clone().serve(http, Web::Http));
        tokio::spawn(filter.clone().serve(tls, Web::Tls));
        Running {
            dir,
            place,
            http: http_at,
            tls: tls_at,
            stand_in,
            filter,
            heard,
            connections: Arc::default(),
            authority,
            _socket: socket,
        }
    }

    /// Sends `bytes` to `at` and gives back all that comes back.
    async fn exchange(at: SocketAddr, bytes: &[u8]) -> Vec<u8> {
        let mut stream = TcpStream::connect(at).await.unwrap();
        stream.write_all(bytes).await.unwrap();
        let mut back = Vec::new();
        let _ = stream.read_to_end(&mut back).await;
        back
    }

    fn get(host: &str) -> Vec<u8> {
        format!("GET / HTTP/1.1\r\nHost: {host}\r\nAccept: */*\r\n\r\n").into_bytes()
    }

    fn log(path: &Path) -> Vec<Value> {
        std::fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn quick(hold_seconds: u32) -> String {
        rules::DEFAULTS.replace("hold_seconds = 20", &format!("hold_seconds = {hold_seconds}"))
    }

    #[tokio::test]
    async fn a_listed_site_goes_through_whole_and_is_logged_once() {
        let filter = running(&quick(0)).await;
        let request = get("allowed.test");
        for _ in 0..2 {
            let back = exchange(filter.http, &request).await;
            assert!(back.ends_with(b"\r\n\r\nok"), "{}", String::from_utf8_lossy(&back));
        }
        assert_eq!(
            lock(&filter.heard)[0],
            b"GET / HTTP/1.1\r\nHost: allowed.test\r\nAccept: */*\r\nConnection: close\r\n\r\n",
            "HTTP head is rewritten with Connection: close"
        );
        let hello = client_hello(Some("allowed.test"), 1600, 1000);
        exchange(filter.tls, &hello).await;
        assert_eq!(lock(&filter.heard)[2], hello, "inside TLS it is passed on as it came");
        let back = exchange(filter.http, &get("deb.debian.org")).await;
        assert!(back.ends_with(b"\r\n\r\nok"), "every sandbox gets the debian list");
        let sites: Vec<(String, u64, String)> = log(&filter.place.log)
            .iter()
            .filter(|event| event["event"] == "site")
            .map(|event| {
                (
                    event["host"].as_str().unwrap().to_owned(),
                    event["port"].as_u64().unwrap(),
                    event["verdict"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        assert_eq!(
            sites,
            [
                ("allowed.test".into(), 80, "allowed".into()),
                ("allowed.test".into(), 443, "allowed".into()),
                ("deb.debian.org".into(), 80, "allowed".into())
            ]
        );
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn connections_that_come_while_the_sandboxes_are_first_looked_up_are_all_served() {
        let filter = running(&quick(0)).await;
        // No sandbox is known yet: the first connection looks them up, as slowly as Incus can,
        // and the others come meanwhile.
        *lock(&filter.stand_in.look_takes) = Duration::from_millis(300);
        let (at, ask) = (filter.http, get("allowed.test"));
        let asks: Vec<_> = (0..6)
            .map(|_| {
                let ask = ask.clone();
                tokio::spawn(async move { exchange(at, &ask).await })
            })
            .collect();
        for ask in asks {
            let back = ask.await.unwrap();
            assert!(back.ends_with(b"\r\n\r\nok"), "{}", String::from_utf8_lossy(&back));
        }
        assert_eq!(lock(&filter.heard).len(), 6);
        assert_eq!(
            filter.stand_in.looked.load(Ordering::SeqCst),
            1,
            "one lookup, waited for"
        );
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    /// Inside TLS the filter sees the name a connection opens with and nothing after it, and a
    /// server that many sites share serves any of them (`curl https://deb.debian.org -H 'Host:
    /// www.python.org'` got python.org): a site kept to plain HTTP gets no tunnel.
    #[tokio::test]
    async fn a_site_kept_to_plain_http_gets_no_tls_tunnel() {
        let filter = running(&quick(0)).await;
        let tls = exchange(filter.tls, &client_hello(Some("deb.debian.org"), 10, 16 * 1024)).await;
        assert_eq!(tls, TLS_ACCESS_DENIED);
        assert!(lock(&filter.heard).is_empty(), "nothing reached the site");
        assert!(
            asks::open_questions(&filter.place.dir).is_empty(),
            "nobody is asked: a yes could not open it"
        );
        let back = exchange(filter.http, &get("deb.debian.org")).await;
        assert!(back.ends_with(b"\r\n\r\nok"), "over plain HTTP it passes");
        let blocked: Vec<(String, u64, String)> = log(&filter.place.log)
            .iter()
            .filter(|event| event["verdict"] == "blocked")
            .map(|event| {
                (
                    event["host"].as_str().unwrap().to_owned(),
                    event["port"].as_u64().unwrap(),
                    event["why"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
        assert_eq!(blocked, [("deb.debian.org".into(), 443, "http-only".into())]);
        std::fs::remove_dir_all(&filter.dir).unwrap();
        // A site the sandbox was given by name is kept to it just the same.
        let rules = quick(0).replace(
            "http_only     = [\"debian\"]",
            "http_only     = [\"debian\", \"allowed.test\"]",
        );
        let filter = running(&rules).await;
        let tls = exchange(filter.tls, &client_hello(Some("allowed.test"), 10, 16 * 1024)).await;
        assert_eq!(tls, TLS_ACCESS_DENIED);
        assert!(lock(&filter.heard).is_empty());
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn an_unlisted_site_is_blocked_and_asked_about_once_however_often_it_is_tried() {
        let filter = running(&quick(0)).await;
        let back = String::from_utf8(exchange(filter.http, &get("Asked.Test")).await).unwrap();
        assert!(
            back.starts_with("HTTP/1.1 403 Forbidden\r\nX-Heron-Blocked: not-listed\r\n"),
            "{back}"
        );
        assert!(back.ends_with(
            "Heron blocked asked.test: it is not on this sandbox's list of sites. The user has been asked in \
             Heron's window; once they allow it, try again.\n"
        ));
        let tls = exchange(filter.tls, &client_hello(Some("asked.test"), 10, 16 * 1024)).await;
        assert_eq!(tls, TLS_ACCESS_DENIED, "a TLS client is told access denied");
        tokio::time::sleep(RETELL).await;
        exchange(filter.http, &get("asked.test")).await;
        let questions = asks::open_questions(&filter.place.dir);
        let [question] = &questions[..] else {
            panic!("one question, got {questions:?}");
        };
        assert_eq!(question.about.host.as_deref(), Some("asked.test"));
        assert_eq!(question.about.env_id.as_deref(), Some(SANDBOX));
        assert_eq!(question.about.tries, Some(3), "the tries fold into it");
        assert_eq!(question.title, "Wants to reach asked.test");
        assert!(lock(&filter.heard).is_empty(), "nothing reached the site");
        let events = log(&filter.place.log);
        let kinds: Vec<&str> = events.iter().map(|event| event["event"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["asked", "site", "site"], "one question; blocked once per port");
        assert_eq!(events[1]["why"], "not-listed");
        // `exec`'s note: each site and port once, with how often, since the command began.
        let request = Request::Blocked {
            env_id: SANDBOX.to_owned(),
            since_ms: 0,
        };
        let reply = asks::request(&filter.place.dir.join(asks::PROXY_SOCKET), request)
            .await
            .unwrap();
        let blocked: Vec<(&str, u64, u64)> = reply["blocked"]
            .as_array()
            .unwrap()
            .iter()
            .map(|site| {
                let host = site["host"].as_str().unwrap();
                (host, site["port"].as_u64().unwrap(), site["tries"].as_u64().unwrap())
            })
            .collect();
        assert_eq!(blocked, [("asked.test", 80, 2), ("asked.test", 443, 1)]);
        let later = Request::Blocked {
            env_id: SANDBOX.to_owned(),
            since_ms: now_ms() + 1000,
        };
        let reply = asks::request(&filter.place.dir.join(asks::PROXY_SOCKET), later)
            .await
            .unwrap();
        assert_eq!(reply["blocked"], json!([]), "nothing before the command began counts");
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn a_yes_while_it_is_held_lets_the_same_connection_through_and_stays() {
        let filter = running(&quick(10)).await;
        let held = tokio::spawn({
            let at = filter.http;
            async move { exchange(at, &get("asked.test")).await }
        });
        let question = loop {
            if let [one] = &asks::open_questions(&filter.place.dir)[..] {
                break one.clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        let answered = tokio::task::spawn_blocking({
            let dir = filter.place.dir.clone();
            move || asks::answer(&dir, asks::PROXY_SOCKET, &question.id, "allow-sandbox", None)
        });
        answered.await.unwrap().unwrap();
        let back = held.await.unwrap();
        assert!(back.ends_with(b"\r\n\r\nok"), "{}", String::from_utf8_lossy(&back));
        assert_eq!(
            *lock(&filter.stand_in.granted),
            [(
                SANDBOX.to_owned(),
                vec!["allowed.test".to_owned(), "asked.test".to_owned()]
            )]
        );
        assert!(
            asks::open_questions(&filter.place.dir).is_empty(),
            "the question is gone"
        );
        // The next connection needs no question.
        assert!(exchange(filter.http, &get("asked.test")).await.ends_with(b"ok"));
        let answers: Vec<Value> = log(&filter.place.log)
            .into_iter()
            .filter(|event| event["event"] == "answered")
            .collect();
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0]["answer"], "allow-sandbox");
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn keep_it_blocked_stays_quiet_and_private_names_never_pass() {
        let filter = running(&quick(0)).await;
        exchange(filter.http, &get("asked.test")).await;
        let [question] = &asks::open_questions(&filter.place.dir)[..] else {
            panic!("one question");
        };
        let id = question.id.clone();
        let dir = filter.place.dir.clone();
        tokio::task::spawn_blocking(move || asks::answer(&dir, asks::PROXY_SOCKET, &id, "deny", None))
            .await
            .unwrap()
            .unwrap();
        let back = String::from_utf8(exchange(filter.http, &get("asked.test")).await).unwrap();
        assert!(back.contains("X-Heron-Blocked: refused-by-user"), "{back}");
        assert!(asks::open_questions(&filter.place.dir).is_empty(), "no new question");
        let private = rules::DEFAULTS.replace(
            "every_sandbox = [\"debian\"]",
            "every_sandbox = [\"debian\", \"private.test\"]",
        );
        std::fs::write(filter.dir.join("rules.toml"), private).unwrap();
        let back = String::from_utf8(exchange(filter.http, &get("private.test")).await).unwrap();
        assert!(back.contains("X-Heron-Blocked: private-address"), "{back}");
        let back = String::from_utf8(exchange(filter.http, b"GET / HTTP/1.1\r\nHost: 1.2.3.4\r\n\r\n").await).unwrap();
        assert!(back.contains("X-Heron-Blocked: no-name"), "{back}");
        assert!(lock(&filter.heard).is_empty());
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    /// "Allow for this sandbox" on a host named like a list, `python`, gave the sandbox the whole
    /// list: its sites are list names and sites alike. A name of one label is no site, so it is
    /// blocked as no name, and nobody is asked about it.
    #[tokio::test]
    async fn a_host_named_like_a_list_is_no_site_and_never_asked_about() {
        let filter = running(&quick(0)).await;
        let back = String::from_utf8(exchange(filter.http, &get("python")).await).unwrap();
        assert!(back.contains("X-Heron-Blocked: no-name"), "{back}");
        let tls = exchange(filter.tls, &client_hello(Some("windows-background"), 10, 16 * 1024)).await;
        assert_eq!(tls, TLS_ACCESS_DENIED);
        assert!(asks::open_questions(&filter.place.dir).is_empty(), "nobody is asked");
        assert!(lock(&filter.heard).is_empty());
        assert!(lock(&filter.stand_in.granted).is_empty());
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    /// The question about `host` among those open in `dir`.
    fn question_about(dir: &Path, host: &str) -> Question {
        asks::open_questions(dir)
            .into_iter()
            .find(|question| question.about.host.as_deref() == Some(host))
            .unwrap_or_else(|| panic!("no question about {host}"))
    }

    /// Answers the question `id` in `dir` with `choice`, as the window does.
    async fn answer(dir: &Path, id: &str, choice: &'static str) -> Result<()> {
        let (dir, id) = (dir.to_owned(), id.to_owned());
        tokio::task::spawn_blocking(move || asks::answer(&dir, asks::PROXY_SOCKET, &id, choice, None))
            .await
            .unwrap()
    }

    /// The titles of the desktop notices `tell_and_count` showed.
    static TOLD: Mutex<Vec<String>> = Mutex::new(Vec::new());

    fn tell_and_count(question: &Question) -> Option<Notice> {
        lock(&TOLD).push(question.title.clone());
        let shown = std::process::Command::new("sleep").arg("60").spawn().ok()?;
        Some(Notice::shown_by(shown))
    }

    /// A sandbox that tries name after name gets `MOST_QUESTIONS` questions, the rest folded
    /// into the newest, and one desktop notice.
    #[tokio::test]
    async fn a_sandbox_has_a_few_questions_open_at_most_and_one_notice() {
        let filter = running_telling(&quick(0), tell_and_count).await;
        for at in 0..MOST_QUESTIONS {
            exchange(filter.http, &get(&format!("flood{at}.test"))).await;
        }
        assert_eq!(asks::open_questions(&filter.place.dir).len(), MOST_QUESTIONS);
        for more in ["more1.test", "more2.test", "more1.test"] {
            // The newest question is written out again at most once a `RETELL`.
            tokio::time::sleep(RETELL).await;
            let back = String::from_utf8(exchange(filter.http, &get(more)).await).unwrap();
            assert!(back.contains("X-Heron-Blocked: not-listed"), "{back}");
            assert!(!back.contains("has been asked"), "{back}");
        }
        assert_eq!(
            asks::open_questions(&filter.place.dir).len(),
            MOST_QUESTIONS,
            "none for the rest"
        );
        let newest = question_about(&filter.place.dir, &format!("flood{}.test", MOST_QUESTIONS - 1));
        assert!(
            newest.detail.ends_with(&format!(
                "list of sites. And 2 more sites: blocked without a question while it has {MOST_QUESTIONS} open."
            )),
            "{}",
            newest.detail
        );
        let first = question_about(&filter.place.dir, "flood0.test");
        assert!(first.detail.ends_with("list of sites."), "{}", first.detail);
        let told: Vec<String> = lock(&TOLD)
            .iter()
            .filter(|title| title.contains("flood") || title.contains("more"))
            .cloned()
            .collect();
        assert_eq!(told, ["Wants to reach flood0.test"]);
        // Once one is answered, the next site has a question of its own again.
        answer(&filter.place.dir, &first.id, "deny").await.unwrap();
        exchange(filter.http, &get("more2.test")).await;
        question_about(&filter.place.dir, "more2.test");
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn a_sandbox_without_an_address_keeps_its_questions_and_refusals_until_it_is_deleted() {
        let filter = running(&quick(0)).await;
        exchange(filter.http, &get("asked.test")).await;
        exchange(filter.http, &get("refused.test")).await;
        let refused = question_about(&filter.place.dir, "refused.test");
        answer(&filter.place.dir, &refused.id, "deny").await.unwrap();
        // Stopped, say: no address for a while.
        *lock(&filter.stand_in.there) = Some(None);
        filter.filter.look().await.unwrap();
        let asked = question_about(&filter.place.dir, "asked.test");
        answer(&filter.place.dir, &asked.id, "allow-sandbox").await.unwrap();
        assert_eq!(
            lock(&filter.stand_in.granted).last().unwrap().1,
            ["allowed.test", "asked.test"]
        );
        // Started again: what the user said still holds.
        *lock(&filter.stand_in.there) = Some(Some("127.0.0.1".parse().unwrap()));
        filter.filter.look().await.unwrap();
        let back = String::from_utf8(exchange(filter.http, &get("refused.test")).await).unwrap();
        assert!(back.contains("X-Heron-Blocked: refused-by-user"), "{back}");
        assert!(exchange(filter.http, &get("asked.test")).await.ends_with(b"ok"));
        exchange(filter.http, &get("later.test")).await;
        question_about(&filter.place.dir, "later.test");
        // Deleted: its question is withdrawn, and what was refused for it forgotten.
        *lock(&filter.stand_in.there) = None;
        filter.filter.look().await.unwrap();
        assert!(asks::open_questions(&filter.place.dir).is_empty());
        assert!(lock(&filter.filter.state).refused.is_empty());
        let answers: Vec<String> = log(&filter.place.log)
            .iter()
            .filter(|event| event["event"] == "answered")
            .map(|event| event["answer"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(answers, ["deny", "allow-sandbox", "withdrawn"]);
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn two_sites_allowed_for_a_sandbox_at_once_are_both_kept() {
        let filter = running(&quick(0)).await;
        exchange(filter.http, &get("one.test")).await;
        exchange(filter.http, &get("two.test")).await;
        let (one, two) = (
            question_about(&filter.place.dir, "one.test"),
            question_about(&filter.place.dir, "two.test"),
        );
        let (first, second) = tokio::join!(
            answer(&filter.place.dir, &one.id, "allow-sandbox"),
            answer(&filter.place.dir, &two.id, "allow-sandbox"),
        );
        first.unwrap();
        second.unwrap();
        let mut kept = lock(&filter.stand_in.granted).last().unwrap().1.clone();
        kept.sort();
        assert_eq!(kept, ["allowed.test", "one.test", "two.test"]);
        assert!(exchange(filter.http, &get("one.test")).await.ends_with(b"ok"));
        assert!(exchange(filter.http, &get("two.test")).await.ends_with(b"ok"));
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn a_connection_that_passes_nothing_for_a_while_is_closed() {
        // The sandbox's end and the filter's inside one; the filter's outside one and the site's.
        async fn pair() -> (TcpStream, TcpStream) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let near = TcpStream::connect(listener.local_addr().unwrap()).await.unwrap();
            (near, listener.accept().await.unwrap().0)
        }
        let (mut sandbox, mut inside) = pair().await;
        let (mut outside, mut site) = pair().await;
        let idle = Duration::from_millis(500);
        let spliced = tokio::spawn(async move { splice(&mut inside, &mut outside, idle).await });
        // A byte one way or the other every 100 ms keeps it open well past `idle`.
        let mut byte = [0];
        for at in 0..10 {
            if at % 2 == 0 {
                sandbox.write_all(b"x").await.unwrap();
                site.read_exact(&mut byte).await.unwrap();
            } else {
                site.write_all(b"y").await.unwrap();
                sandbox.read_exact(&mut byte).await.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        assert!(!spliced.is_finished(), "open while bytes pass");
        // Then nothing passes: it is closed, and both ends hear it.
        tokio::time::timeout(Duration::from_secs(5), spliced)
            .await
            .expect("closed when quiet")
            .unwrap();
        let mut rest = Vec::new();
        assert_eq!(site.read_to_end(&mut rest).await.unwrap(), 0);
        assert_eq!(sandbox.read_to_end(&mut rest).await.unwrap(), 0);
    }

    /// Starts an upstream that keeps all it is sent and answers `ok` to a request, as the sites
    /// behind Cloudflare do: nothing at all to a sender that hung up before the answer.
    async fn hangup_wary_upstream() -> (SocketAddr, Arc<Mutex<Vec<Vec<u8>>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let kept = heard.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let kept = kept.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 1024];
                    // The request has come whole once nothing more follows for a moment.
                    let hung_up = loop {
                        match tokio::time::timeout(Duration::from_millis(100), stream.read(&mut chunk)).await {
                            Ok(Ok(0) | Err(_)) => break true,
                            Ok(Ok(n)) => buf.extend_from_slice(&chunk[..n]),
                            Err(_) => break false,
                        }
                    };
                    if !hung_up {
                        let _ = stream
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                            .await;
                        let _ = stream.shutdown().await;
                        let _ = stream.read_to_end(&mut buf).await;
                    }
                    lock(&kept).push(buf);
                });
            }
        });
        (address, heard)
    }

    /// What the upstream was sent on its `nth` connection, once that one has ended.
    async fn heard(filter: &Running, nth: usize) -> String {
        for _ in 0..500 {
            let found = lock(&filter.heard).get(nth).cloned();
            if let Some(bytes) = found {
                return String::from_utf8(bytes).unwrap();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the upstream's connection {nth} did not end");
    }

    #[tokio::test]
    async fn http_enforces_one_request_per_connection_and_forwards_bodies() {
        let filter = running_with(&quick(0), |_| None, hangup_wary_upstream().await).await;

        // 1. Keep-alive 2nd request on same TCP connection is blocked/never reaches upstream.
        let mut stream = TcpStream::connect(filter.http).await.unwrap();
        stream
            .write_all(b"GET /1 HTTP/1.1\r\nHost: allowed.test\r\nConnection: keep-alive\r\nProxy-Connection: keep-alive\r\nKeep-Alive: timeout=5\r\n\r\n")
            .await
            .unwrap();
        // Send a 2nd request on the same connection targeting an unlisted host.
        let _ = stream.write_all(b"GET /2 HTTP/1.1\r\nHost: evil.test\r\n\r\n").await;
        let mut back = Vec::new();
        let _ = stream.read_to_end(&mut back).await;
        assert!(back.ends_with(b"\r\n\r\nok"), "{}", String::from_utf8_lossy(&back));
        let first_heard = heard(&filter, 0).await;
        assert_eq!(
            first_heard,
            "GET /1 HTTP/1.1\r\nHost: allowed.test\r\nConnection: close\r\n\r\n"
        );
        assert!(!first_heard.contains("evil.test"));

        // 2. Pipelined 2nd request in the same write is never forwarded.
        let pipelined = b"GET /a HTTP/1.1\r\nHost: allowed.test\r\n\r\nGET /b HTTP/1.1\r\nHost: evil.test\r\n\r\n";
        let back = exchange(filter.http, pipelined).await;
        assert!(back.ends_with(b"\r\n\r\nok"));
        let second_heard = heard(&filter, 1).await;
        assert_eq!(
            second_heard,
            "GET /a HTTP/1.1\r\nHost: allowed.test\r\nConnection: close\r\n\r\n"
        );

        // 3. POST with Content-Length forwards exact body and drops trailing pipelined bytes.
        let cl_post = b"POST /cl HTTP/1.1\r\nHost: allowed.test\r\nContent-Length: 5\r\n\r\nhelloGET /evil HTTP/1.1\r\nHost: evil.test\r\n\r\n";
        let back = exchange(filter.http, cl_post).await;
        assert!(back.ends_with(b"\r\n\r\nok"));
        let cl_heard = heard(&filter, 2).await;
        assert_eq!(
            cl_heard,
            "POST /cl HTTP/1.1\r\nHost: allowed.test\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello"
        );

        // 4. POST with Transfer-Encoding: chunked forwards exact chunks + trailers and drops trailing pipelined bytes.
        let chunked_post = b"POST /ch HTTP/1.1\r\nHost: allowed.test\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nworld\r\n0\r\nX-Trail: 1\r\n\r\nGET /evil HTTP/1.1\r\nHost: evil.test\r\n\r\n";
        let back = exchange(filter.http, chunked_post).await;
        assert!(back.ends_with(b"\r\n\r\nok"));
        let ch_heard = heard(&filter, 3).await;
        assert_eq!(
            ch_heard,
            "POST /ch HTTP/1.1\r\nHost: allowed.test\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nworld\r\n0\r\nX-Trail: 1\r\n\r\n"
        );

        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    /// Over http://, a `CONNECT` or a request that names another port than 80 is refused as
    /// inside read TLS: a site may take it for another site, or pass it on as a proxy would.
    #[tokio::test]
    async fn a_request_over_http_for_another_port_or_a_tunnel_is_refused() {
        let filter = running(&quick(0)).await;
        let refused: [&[u8]; 3] = [
            b"CONNECT evil.test:80 HTTP/1.1\r\nHost: allowed.test\r\nContent-Length: 35\r\n\r\nGET / HTTP/1.1\r\nHost: evil.test\r\n\r\n",
            b"GET http://allowed.test:8080/ HTTP/1.1\r\nHost: allowed.test:8080\r\n\r\n",
            b"GET / HTTP/1.1\r\nHost: allowed.test:8080\r\n\r\n",
        ];
        for request in refused {
            let back = String::from_utf8(exchange(filter.http, request).await).unwrap();
            assert!(
                back.starts_with("HTTP/1.1 403 Forbidden\r\nX-Heron-Blocked: other-site\r\n"),
                "{back} for {}",
                String::from_utf8_lossy(request)
            );
        }
        assert_eq!(
            blocked_in(&filter),
            [("allowed.test".to_owned(), 80, "other-site".to_owned())]
        );
        // Port 80 named outright is the port the connection is for.
        let passed: [&[u8]; 2] = [
            b"GET / HTTP/1.1\r\nHost: allowed.test:80\r\n\r\n",
            b"GET http://allowed.test:80/ HTTP/1.1\r\nHost: allowed.test\r\n\r\n",
        ];
        for request in passed {
            let back = exchange(filter.http, request).await;
            assert!(back.ends_with(b"\r\n\r\nok"), "{}", String::from_utf8_lossy(&back));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            lock(&filter.heard).len(),
            2,
            "only the two for port 80 reached the site"
        );
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    /// Starts an upstream that is asked for a WebSocket. One that `agrees` answers `101` and
    /// then sends back whatever it is sent. One that does not answers `200` and keeps the
    /// connection, as a site does that knows no WebSockets, and keeps all it is sent after.
    async fn websocket_upstream(agrees: bool) -> (SocketAddr, Arc<Mutex<Vec<Vec<u8>>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let kept = heard.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let kept = kept.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while !buf.windows(4).any(|window| window == b"\r\n\r\n") {
                        match stream.read(&mut chunk).await {
                            Ok(got) if got > 0 => buf.extend_from_slice(&chunk[..got]),
                            _ => return,
                        }
                    }
                    if agrees {
                        lock(&kept).push(buf);
                        let agreed =
                            b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n";
                        let _ = stream.write_all(agreed).await;
                        let (mut from, mut to) = stream.split();
                        let _ = tokio::io::copy(&mut from, &mut to).await;
                    } else {
                        let _ = stream
                            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nno")
                            .await;
                        let listening = async {
                            while let Ok(got) = stream.read(&mut chunk).await {
                                if got == 0 {
                                    break;
                                }
                                buf.extend_from_slice(&chunk[..got]);
                            }
                        };
                        let _ = tokio::time::timeout(Duration::from_millis(300), listening).await;
                        lock(&kept).push(buf);
                    }
                });
            }
        });
        (address, heard)
    }

    const WEBSOCKET: &[u8] =
        b"GET /chat HTTP/1.1\r\nHost: allowed.test\r\nUpgrade: websocket\r\nConnection: keep-alive, Upgrade\r\n\r\n";

    #[tokio::test]
    async fn a_websocket_the_site_agrees_to_passes_both_ways() {
        let filter = running_with(&quick(0), |_| None, websocket_upstream(true).await).await;
        let mut stream = TcpStream::connect(filter.http).await.unwrap();
        stream.write_all(WEBSOCKET).await.unwrap();
        let mut back = Vec::new();
        let mut chunk = [0u8; 1024];
        while !back.windows(4).any(|window| window == b"\r\n\r\n") {
            let got = stream.read(&mut chunk).await.unwrap();
            assert!(got > 0, "closed after {:?}", String::from_utf8_lossy(&back));
            back.extend_from_slice(&chunk[..got]);
        }
        assert!(back.starts_with(b"HTTP/1.1 101 "), "{}", String::from_utf8_lossy(&back));
        // The site was asked as the sandbox asked, not told to close.
        assert_eq!(
            heard(&filter, 0).await,
            "GET /chat HTTP/1.1\r\nHost: allowed.test\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n"
        );
        // What the sandbox sends from now on reaches the site, and the site's answer comes back.
        for frame in [&b"first frame"[..], b"second"] {
            stream.write_all(frame).await.unwrap();
            let mut echo = vec![0u8; frame.len()];
            tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut echo))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(echo, frame);
        }
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn a_websocket_the_site_refuses_carries_no_second_request() {
        let filter = running_with(&quick(0), |_| None, websocket_upstream(false).await).await;
        let mut stream = TcpStream::connect(filter.http).await.unwrap();
        stream.write_all(WEBSOCKET).await.unwrap();
        let mut back = vec![0u8; b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nno".len()];
        stream.read_exact(&mut back).await.unwrap();
        assert!(back.ends_with(b"\r\n\r\nno"));
        // The site kept the connection, and the sandbox tries another of its names on it.
        stream
            .write_all(b"GET / HTTP/1.1\r\nHost: evil.test\r\n\r\n")
            .await
            .unwrap();
        let heard = heard(&filter, 0).await;
        assert!(heard.starts_with("GET /chat HTTP/1.1\r\n"), "{heard}");
        assert!(!heard.contains("evil.test"), "{heard}");
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn a_sandbox_that_leaves_before_the_answer_frees_the_connection() {
        // A site that never answers: it only notes when whoever asked is gone.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let gone = Arc::new(Mutex::new(Vec::new()));
        let kept = gone.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let kept = kept.clone();
                tokio::spawn(async move {
                    let mut all = Vec::new();
                    let _ = stream.read_to_end(&mut all).await;
                    lock(&kept).push(all);
                });
            }
        });
        let filter = running_with(&quick(0), |_| None, (address, gone)).await;
        let mut stream = TcpStream::connect(filter.http).await.unwrap();
        stream.write_all(&get("allowed.test")).await.unwrap();
        // Until the request is with the site, so that leaving is what ends it.
        while lock(&filter.filter.state)
            .connections
            .get(SANDBOX)
            .copied()
            .unwrap_or(0)
            == 0
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(stream);
        // The site hears of it at once, not after ten minutes without a byte.
        assert!(heard(&filter, 0).await.starts_with("GET / HTTP/1.1\r\n"));
        for _ in 0..200 {
            if lock(&filter.filter.state)
                .connections
                .get(SANDBOX)
                .copied()
                .unwrap_or(0)
                == 0
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(
            lock(&filter.filter.state)
                .connections
                .get(SANDBOX)
                .copied()
                .unwrap_or(0),
            0
        );
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn flooding_blocked_hosts_caps_logged_folded_and_audit_entries() {
        let filter = running(&quick(0)).await;
        let guest = Guest {
            name: SANDBOX.to_owned(),
            address: Some("127.0.0.1".parse().unwrap()),
            sites: vec!["allowed.test".to_owned()],
            https: Https::Passed,
        };
        for i in 0..1000 {
            let host = format!("flood-{i}.test");
            let _ = filter.filter.decide(&guest, &host, 80).await;
            filter
                .filter
                .blocked(&guest, &host, 80, Why::NotListed, i < MOST_QUESTIONS)
                .await;
        }
        // What the sandbox really reaches is still logged after all those tries.
        let back = exchange(filter.http, &get("allowed.test")).await;
        assert!(back.ends_with(b"\r\n\r\nok"), "{}", String::from_utf8_lossy(&back));
        {
            let state = lock(&filter.filter.state);
            let logged = &state.logged[SANDBOX];
            assert_eq!(logged.count, [MOST_LOGGED_PER_SANDBOX, 1]);
            assert_eq!(logged.overflowed, [true, false]);
            assert_eq!(state.folded[SANDBOX].len(), MOST_FOLDED_PER_SANDBOX);
            assert_eq!(state.attempts.len(), KEPT_ATTEMPTS);
        }
        let site_events: Vec<Value> = log(&filter.place.log)
            .into_iter()
            .filter(|event| event["event"] == "site")
            .collect();
        // The blocked tries up to the cap, one line that says more came, and the site reached.
        assert_eq!(site_events.len(), MOST_LOGGED_PER_SANDBOX + 2);
        let said_more = &site_events[MOST_LOGGED_PER_SANDBOX];
        assert_eq!(
            (&said_more["host"], &said_more["why"]),
            (&json!("(overflow)"), &json!("overflow"))
        );
        let reached = site_events.last().unwrap();
        assert_eq!(
            (&reached["host"], &reached["verdict"]),
            (&json!("allowed.test"), &json!("allowed"))
        );

        // Also check answered bound & pruning when guest disappears.
        {
            let mut state = lock(&filter.filter.state);
            for i in 0..(MOST_ANSWERED + 200) {
                state.answered.insert(format!("q-{i}"), SANDBOX.to_owned());
            }
            assert_eq!(state.answered.guests.len(), MOST_ANSWERED);
            assert_eq!(state.answered.order.len(), MOST_ANSWERED);
        }
        *lock(&filter.stand_in.there) = None;
        filter.filter.look().await.unwrap();
        {
            let state = lock(&filter.filter.state);
            assert!(state.answered.guests.is_empty());
            assert!(state.answered.order.is_empty());
            assert!(state.logged.is_empty());
            assert!(state.folded.is_empty());
        }

        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[test]
    fn guest_address_matches_eth0_hwaddr_from_leases_and_ignores_guest_nics() {
        let vm: incus::Instance = serde_json::from_value(json!({
            "name": "debian-13-vm01",
            "status": "Running",
            "config": {
                "volatile.eth0.hwaddr": "00:16:3E:AA:BB:CC",
                "user.heron.network": "sites"
            },
            "state": {
                "network": {
                    "a0": { "addresses": [{ "family": "inet", "address": "10.99.0.2", "scope": "global" }] },
                    "docker0": { "addresses": [{ "family": "inet", "address": "172.17.0.1", "scope": "global" }] },
                    "eth0": { "addresses": [{ "family": "inet", "address": "10.99.0.3", "scope": "global" }] }
                }
            }
        }))
        .unwrap();
        let leases = vec![
            incus::Lease {
                hostname: "spoofed-other".to_owned(),
                address: "10.88.0.42".parse().unwrap(),
                hwaddr: "00:16:3e:aa:bb:cc".to_owned(),
            },
            incus::Lease {
                hostname: "debian-13-vm01".to_owned(),
                address: "10.88.0.99".parse().unwrap(),
                hwaddr: "00:16:3e:11:22:33".to_owned(),
            },
        ];
        // Case-insensitive MAC match wins; guest-reported docker0 / dummy NIC a0 / spoofed hostname are ignored.
        assert_eq!(
            guest_address_from_leases(&vm, &leases),
            Some("10.88.0.42".parse().unwrap())
        );

        // When eth0_hwaddr is present but not in leases, does NOT fall back to spoofed hostname.
        let unmatched_vm: incus::Instance = serde_json::from_value(json!({
            "name": "debian-13-vm01",
            "status": "Running",
            "config": { "volatile.eth0.hwaddr": "00:16:3e:ff:ff:ff" }
        }))
        .unwrap();
        assert_eq!(guest_address_from_leases(&unmatched_vm, &leases), None);

        // When eth0_hwaddr is missing/empty, falls back to hostname == instance.name.
        let no_mac: incus::Instance = serde_json::from_value(json!({
            "name": "debian-13-vm01",
            "status": "Running",
            "config": {}
        }))
        .unwrap();
        assert_eq!(
            guest_address_from_leases(&no_mac, &leases),
            Some("10.88.0.99".parse().unwrap())
        );
    }

    /// An authority for the stand-in sites, as this PC's own list holds one for real sites.
    struct SitesRoot {
        issuer: rcgen::Issuer<'static, rcgen::KeyPair>,
        certificate: CertificateDer<'static>,
    }

    fn new_root(name: &str) -> SitesRoot {
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let mut params = rcgen::CertificateParams::default();
        params.distinguished_name = rcgen::DistinguishedName::new();
        params.distinguished_name.push(rcgen::DnType::CommonName, name);
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        params.key_usages = vec![rcgen::KeyUsagePurpose::KeyCertSign];
        let certificate = params.self_signed(&key).unwrap().der().clone();
        SitesRoot {
            issuer: rcgen::Issuer::new(params, key),
            certificate,
        }
    }

    /// The one the filter checks the stand-in sites against in these tests.
    static SITES_ROOT: std::sync::LazyLock<SitesRoot> =
        std::sync::LazyLock::new(|| new_root("Stand-in sites' authority"));

    /// A certificate from `root` for `names`, and its key: one that ran out yesterday when
    /// `expired`.
    fn site_certificate(
        root: &SitesRoot,
        names: &[&str],
        expired: bool,
    ) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
        let mut params = rcgen::CertificateParams::new(names).unwrap();
        if expired {
            let now = std::time::SystemTime::now();
            params.not_before = (now - Duration::from_secs(10 * 24 * 3600)).into();
            params.not_after = (now - Duration::from_secs(24 * 3600)).into();
        }
        let certificate = params.signed_by(&key, &root.issuer).unwrap().der().clone();
        (certificate, PrivatePkcs8KeyDer::from(key.serialize_der()).into())
    }

    /// How long the stand-in content network's answer to `/big` is, and its byte at `at`.
    const BIG: usize = 4 * 1024 * 1024;

    fn big_byte(at: usize) -> u8 {
        u8::try_from(at % 251).unwrap()
    }

    /// Splits one whole request, head and body, off the start of what `stream` sends into
    /// `buffer`: its head in small letters, and its bytes.
    async fn site_request(stream: &mut (impl AsyncRead + Unpin), buffer: &mut Vec<u8>) -> Option<(String, Vec<u8>)> {
        let mut chunk = [0u8; 16 * 1024];
        loop {
            if let Some(end) = buffer.windows(4).position(|four| four == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buffer[..end]).to_ascii_lowercase();
                let body = &buffer[end + 4..];
                let length = head
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .map(|length| length.trim().parse::<usize>().unwrap());
                let whole = match length {
                    Some(length) => (body.len() >= length).then_some(end + 4 + length),
                    None if head.contains("transfer-encoding: chunked") => body
                        .windows(5)
                        .position(|five| five == b"0\r\n\r\n")
                        .map(|at| end + 4 + at + 5),
                    None => Some(end + 4),
                };
                if let Some(whole) = whole {
                    let rest = buffer.split_off(whole);
                    return Some((head, std::mem::replace(buffer, rest)));
                }
            }
            let got = stream.read(&mut chunk).await.ok()?;
            if got == 0 {
                return None;
            }
            buffer.extend_from_slice(&chunk[..got]);
        }
    }

    /// A content network's server on 127.0.0.1, serving `certificate`, as one that many sites
    /// share, which keeps a connection for more requests as such servers do. It answers each
    /// request for the site its `Host` names (`page of allowed.test`, `page of other.test`) with
    /// its length, a `HEAD` with that head alone, and these paths their own way: `/big` with
    /// `BIG` bytes; `/chunked` in chunks, with a trailer; `/nocontent` a 204; `/notmodified` a
    /// 304 that names a length; `/hints` a 103 first; `/nolength` no length, closing after it;
    /// `/extra` more than its length; `/close` saying it closes; `/bye` closing after it without
    /// saying so; `/die` closing without one; `/cut` cut short; `/ws` a WebSocket that sends back
    /// what it is sent. A request that asks to close is answered and closed. It speaks HTTP/1.1
    /// alone, and says so in TLS.
    ///
    /// It keeps each request whole as it comes, and what came after the last one when a
    /// connection ends; `(no handshake)` for one whose TLS failed. It counts the connections it
    /// took.
    async fn content_network(
        (certificate, key): (CertificateDer<'static>, PrivateKeyDer<'static>),
    ) -> (
        SocketAddr,
        Arc<Mutex<Vec<Vec<u8>>>>,
        Arc<std::sync::atomic::AtomicUsize>,
    ) {
        let provider = authority::crypto();
        let mut config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key)
            .unwrap();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let heard = Arc::new(Mutex::new(Vec::new()));
        let connections: Arc<std::sync::atomic::AtomicUsize> = Arc::default();
        let (kept, counted) = (heard.clone(), connections.clone());
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                counted.fetch_add(1, Ordering::SeqCst);
                let (acceptor, kept) = (acceptor.clone(), kept.clone());
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(stream).await else {
                        lock(&kept).push(b"(no handshake)".to_vec());
                        return;
                    };
                    let mut buffer = Vec::new();
                    while let Some((head, request)) = site_request(&mut tls, &mut buffer).await {
                        lock(&kept).push(request);
                        let host = head
                            .lines()
                            .find_map(|line| line.strip_prefix("host:"))
                            .unwrap_or("")
                            .trim()
                            .to_owned();
                        let mut words = head.split(' ');
                        let (method, path) = (words.next().unwrap_or(""), words.next().unwrap_or("/"));
                        let page = format!("page of {host}");
                        let sized = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", page.len());
                        let answer = match (method, path) {
                            ("head", _) => sized.into_bytes(),
                            (_, "/chunked") => format!(
                                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n8\r\npage of \r\n{:x}\r\n{host}\r\n\
                                 0\r\nX-Trail: 1\r\n\r\n",
                                host.len()
                            )
                            .into_bytes(),
                            (_, "/nocontent") => b"HTTP/1.1 204 No Content\r\n\r\n".to_vec(),
                            (_, "/notmodified") => {
                                b"HTTP/1.1 304 Not Modified\r\nETag: \"1\"\r\nContent-Length: 99\r\n\r\n".to_vec()
                            }
                            (_, "/hints") => {
                                format!("HTTP/1.1 103 Early Hints\r\nLink: </a.css>; rel=preload\r\n\r\n{sized}{page}")
                                    .into_bytes()
                            }
                            (_, "/nolength") => b"HTTP/1.1 200 OK\r\n\r\nno length".to_vec(),
                            (_, "/extra") => {
                                format!("{sized}{page}HTTP/1.1 200 OK\r\nContent-Length: 6\r\n\r\nforged").into_bytes()
                            }
                            (_, "/close") => format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
                                page.len()
                            )
                            .into_bytes(),
                            (_, "/die") => Vec::new(),
                            (_, "/twolengths") => {
                                b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nContent-Length: 5\r\n\r\nabcd".to_vec()
                            }
                            // Two lengths, then the site keeps its connection for more.
                            (_, "/doubtful") => {
                                b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 5\r\n\r\nhello".to_vec()
                            }
                            (_, "/unsized") => b"HTTP/1.1 200 OK\r\n\r\nno length".to_vec(),
                            (_, "/cut") => b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nthe start of it".to_vec(),
                            (_, "/ws") => {
                                b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n"
                                    .to_vec()
                            }
                            (_, "/big") => {
                                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {BIG}\r\n\r\n");
                                let mut big = head.into_bytes();
                                big.extend((0..BIG).map(big_byte));
                                big
                            }
                            _ => format!("{sized}{page}").into_bytes(),
                        };
                        let _ = tls.write_all(&answer).await;
                        let _ = tls.flush().await;
                        match path {
                            "/ws" => {
                                let (mut from, mut to) = tokio::io::split(tls);
                                let _ = tokio::io::copy(&mut from, &mut to).await;
                                return;
                            }
                            // Gone without TLS's word that it is done, as a broken connection goes.
                            "/cut" => {
                                drop(tls.into_inner().0);
                                return;
                            }
                            "/nolength" | "/bye" | "/die" | "/twolengths" => break,
                            _ if head.lines().any(|line| line == "connection: close") => break,
                            _ => {}
                        }
                    }
                    let _ = tls.shutdown().await;
                    // Whatever comes after the last whole request is kept too.
                    let mut chunk = [0u8; 4096];
                    let rest = async {
                        while let Ok(got @ 1..) = tls.read(&mut chunk).await {
                            buffer.extend_from_slice(&chunk[..got]);
                        }
                    };
                    let _ = tokio::time::timeout(Duration::from_millis(300), rest).await;
                    if !buffer.is_empty() {
                        lock(&kept).push(buffer);
                    }
                });
            }
        });
        (address, heard, connections)
    }

    /// The filter with the default rules, a sandbox whose HTTPS is read, and every site at one
    /// content network that serves a certificate for both `allowed.test` and `other.test`.
    async fn reading() -> Running {
        reading_keeping(TEST_KEEPING).await
    }

    /// The same, keeping connections as `keeping` says.
    async fn reading_keeping(keeping: Keeping) -> Running {
        let certificate = site_certificate(&SITES_ROOT, &["allowed.test", "other.test"], false);
        let (address, heard, connections) = content_network(certificate).await;
        let mut filter = running_keeping(&quick(0), |_| None, (address, heard), keeping).await;
        filter.connections = connections;
        *lock(&filter.stand_in.https) = Https::Read;
        filter
    }

    /// A TLS connection through the filter at `at` for `name`, by a client that trusts `root`
    /// and offers `alpn`.
    async fn tls_to(
        at: SocketAddr,
        name: &str,
        root: &CertificateDer<'static>,
        alpn: &[&[u8]],
    ) -> io::Result<tokio_rustls::client::TlsStream<TcpStream>> {
        let mut roots = RootCertStore::empty();
        roots.add(root.clone()).unwrap();
        let mut config = ClientConfig::builder_with_provider(authority::crypto())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = alpn.iter().map(|protocol| protocol.to_vec()).collect();
        let tcp = TcpStream::connect(at).await?;
        let name = ServerName::try_from(name.to_owned()).unwrap();
        let connecting = TlsConnector::from(Arc::new(config)).connect(name, tcp);
        tokio::time::timeout(Duration::from_secs(10), connecting).await.unwrap()
    }

    /// Sends `bytes` inside TLS through the filter for `name`, as a client that trusts `root`
    /// and offers HTTP/2 and HTTP/1.1, as most do, and gives back all that comes back.
    async fn exchange_inside(filter: &Running, name: &str, root: &CertificateDer<'static>, bytes: &[u8]) -> Vec<u8> {
        let mut stream = tls_to(filter.tls, name, root, &[b"h2", b"http/1.1"]).await.unwrap();
        stream.write_all(bytes).await.unwrap();
        stream.flush().await.unwrap();
        let mut back = Vec::new();
        let reading = stream.read_to_end(&mut back);
        let _ = tokio::time::timeout(Duration::from_secs(20), reading).await.unwrap();
        back
    }

    /// What the action log says was blocked: site, port, why.
    fn blocked_in(filter: &Running) -> Vec<(String, u64, String)> {
        log(&filter.place.log)
            .iter()
            .filter(|event| event["verdict"] == "blocked")
            .map(|event| {
                (
                    event["host"].as_str().unwrap().to_owned(),
                    event["port"].as_u64().unwrap(),
                    event["why"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn an_honest_request_inside_tls_reaches_its_site_once() {
        let filter = reading().await;
        let back = exchange_inside(&filter, "allowed.test", &filter.authority, &get("allowed.test")).await;
        let back = String::from_utf8(back).unwrap();
        assert!(
            back.starts_with("HTTP/1.1 200 OK\r\n") && back.ends_with("\r\n\r\npage of allowed.test"),
            "{back}"
        );
        assert_eq!(
            heard(&filter, 0).await,
            "GET / HTTP/1.1\r\nHost: allowed.test\r\nAccept: */*\r\n\r\n",
            "asked as it came: the connection may carry another"
        );
        assert_eq!(lock(&filter.heard).len(), 1, "one request");
        assert_eq!(filter.connections.load(Ordering::SeqCst), 1, "over one connection");
        let reached: Vec<Value> = log(&filter.place.log);
        assert!(reached.iter().any(|event| event["event"] == "site"
            && event["host"] == "allowed.test"
            && event["port"] == 443
            && event["verdict"] == "allowed"));
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    /// The finding: a content network answers for the site the request names. Unread, a
    /// connection opened for `allowed.test` gets `other.test`'s page; read, it is refused and the
    /// content network hears nothing at all.
    #[tokio::test]
    async fn a_request_for_another_site_inside_tls_is_refused_before_anything_goes_out() {
        let filter = reading().await;
        let back = exchange_inside(&filter, "allowed.test", &filter.authority, &get("other.test")).await;
        let back = String::from_utf8(back).unwrap();
        assert!(
            back.starts_with("HTTP/1.1 403 Forbidden\r\nX-Heron-Blocked: other-site\r\n"),
            "{back}"
        );
        assert!(back.contains("Heron blocked other.test: a connection reaches only the site"));
        assert_eq!(blocked_in(&filter), [("other.test".into(), 443, "other-site".into())]);
        let tried = filter.filter.blocked_since(SANDBOX, 0);
        assert_eq!(tried["blocked"][0]["why"], "other-site");
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(lock(&filter.heard).is_empty(), "the content network heard nothing");

        // A sandbox whose HTTPS is not read, as before: the same request goes through.
        *lock(&filter.stand_in.https) = Https::Passed;
        filter.filter.look().await.unwrap();
        let closing = b"GET / HTTP/1.1\r\nHost: other.test\r\nConnection: close\r\n\r\n";
        let back = exchange_inside(&filter, "allowed.test", &SITES_ROOT.certificate, closing).await;
        assert!(
            back.ends_with(b"\r\n\r\npage of other.test"),
            "{}",
            String::from_utf8_lossy(&back)
        );
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn inside_tls_each_request_must_be_a_plain_one_for_the_same_site_and_port() {
        let filter = reading().await;
        let heron = filter.authority.clone();
        // A second request for another site, sent with the first, is refused when its turn comes.
        let two = b"GET /1 HTTP/1.1\r\nHost: allowed.test\r\n\r\nGET /2 HTTP/1.1\r\nHost: other.test\r\n\r\n";
        let back = String::from_utf8(exchange_inside(&filter, "allowed.test", &heron, two).await).unwrap();
        assert!(back.starts_with("HTTP/1.1 200 OK\r\n"), "{back}");
        assert!(back.contains("\r\n\r\npage of allowed.testHTTP/1.1 403 Forbidden\r\nX-Heron-Blocked: other-site\r\n"));
        assert_eq!(heard(&filter, 0).await, "GET /1 HTTP/1.1\r\nHost: allowed.test\r\n\r\n");
        // The port it names, by `Host` or a target with its scheme, is 443 or none.
        let same = b"GET https://allowed.test/x HTTP/1.1\r\nHost: allowed.test:443\r\n\r\n";
        assert!(
            exchange_inside(&filter, "allowed.test", &heron, same)
                .await
                .ends_with(b"page of allowed.test:443")
        );
        assert!(
            heard(&filter, 1)
                .await
                .starts_with("GET https://allowed.test/x HTTP/1.1\r\n")
        );
        let refused: [&[u8]; 6] = [
            b"GET https://other.test/ HTTP/1.1\r\nHost: other.test\r\n\r\n",
            b"GET https://other.test/ HTTP/1.1\r\n\r\n",
            b"GET / HTTP/1.1\r\nHost: allowed.test:8443\r\n\r\n",
            b"GET http://allowed.test/ HTTP/1.1\r\nHost: allowed.test\r\n\r\n",
            b"GET https://allowed.test:443/ HTTP/1.1\r\nHost: allowed.test:444\r\n\r\n",
            b"CONNECT allowed.test:443 HTTP/1.1\r\nHost: allowed.test:443\r\n\r\n",
        ];
        for request in refused {
            let back = String::from_utf8(exchange_inside(&filter, "allowed.test", &heron, request).await).unwrap();
            assert!(
                back.starts_with("HTTP/1.1 403 Forbidden\r\nX-Heron-Blocked: other-site\r\n"),
                "{back} for {}",
                String::from_utf8_lossy(request)
            );
        }
        // A `Host` with whitespace other than spaces and tabs is no name, not the name without it.
        let odd = "GET / HTTP/1.1\r\nHost: \u{3000}allowed.test\r\n\r\n";
        let back = String::from_utf8(exchange_inside(&filter, "allowed.test", &heron, odd.as_bytes()).await).unwrap();
        assert!(
            back.starts_with("HTTP/1.1 403 Forbidden\r\nX-Heron-Blocked: no-name\r\n"),
            "{back}"
        );
        let other_site = |host: &str| (host.to_owned(), 443, "other-site".to_owned());
        assert_eq!(
            blocked_in(&filter),
            [
                other_site("other.test"),
                other_site("allowed.test"),
                ("(no name)".to_owned(), 443, "no-name".to_owned())
            ]
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            lock(&filter.heard).len(),
            2,
            "only the two that passed reached the site"
        );
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    /// Request lines that name a site otherwise than by a path under `Host` or an http(s) URI
    /// held to it: another scheme, a host and port for any method but CONNECT, `*` for any
    /// method but OPTIONS. Each passed the check of `Host` and went to the site as it came, which
    /// may go by the line instead.
    const ODD_TARGETS: [&str; 6] = [
        "GET ws://other.test/ HTTP/1.1",
        "GET wss://other.test/ HTTP/1.1",
        "GET ftp://other.test/ HTTP/1.1",
        "GET other.test:443 HTTP/1.1",
        "GET * HTTP/1.1",
        "CONNECT http://other.test/ HTTP/1.1",
    ];

    #[test]
    fn a_request_line_names_its_site_by_a_path_or_an_http_uri_only() {
        let host = |line: &str| http_host(format!("{line}\r\nHost: allowed.test\r\n\r\n").as_bytes());
        for line in ODD_TARGETS {
            assert_eq!(host(line), Sniffed::Nameless, "{line}");
        }
        for line in [
            "GET / HTTP/1.1",
            "GET /a//b?c HTTP/1.1",
            "GET //simple//pkg/ HTTP/1.1",
            "GET /redirect?to=ws://other.test/ HTTP/1.1",
            "OPTIONS * HTTP/1.1",
            "GET http://allowed.test/ HTTP/1.1",
            "GET HTTPS://allowed.test HTTP/1.1",
            "CONNECT allowed.test:443 HTTP/1.1",
        ] {
            assert_eq!(host(line), Sniffed::Name("allowed.test".into()), "{line}");
        }
    }

    /// Such a line is refused as one that names no site, on port 80 and inside read TLS alike,
    /// and the site hears nothing.
    #[tokio::test]
    async fn a_request_line_naming_a_site_by_another_scheme_is_refused_and_nothing_goes_out() {
        let plain = running(&quick(0)).await;
        let read = reading().await;
        for line in ODD_TARGETS {
            let request = format!("{line}\r\nHost: allowed.test\r\n\r\n");
            let back = String::from_utf8(exchange(plain.http, request.as_bytes()).await).unwrap();
            assert!(
                back.starts_with("HTTP/1.1 403 Forbidden\r\nX-Heron-Blocked: no-name\r\n"),
                "{back} for {line} on port 80"
            );
            let back = exchange_inside(&read, "allowed.test", &read.authority, request.as_bytes()).await;
            let back = String::from_utf8(back).unwrap();
            assert!(
                back.starts_with("HTTP/1.1 403 Forbidden\r\nX-Heron-Blocked: no-name\r\n"),
                "{back} for {line} inside TLS"
            );
        }
        // Logged once each: the same block again is folded into it.
        let nameless = |port| ("(no name)".to_owned(), port, "no-name".to_owned());
        assert_eq!(blocked_in(&plain), [nameless(80)]);
        assert_eq!(blocked_in(&read), [nameless(443)]);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            lock(&plain.heard).is_empty() && lock(&read.heard).is_empty(),
            "no site heard any"
        );
        std::fs::remove_dir_all(&plain.dir).unwrap();
        std::fs::remove_dir_all(&read.dir).unwrap();
    }

    #[tokio::test]
    async fn bodies_and_a_large_answer_pass_whole_inside_tls() {
        let filter = reading().await;
        let heron = filter.authority.clone();
        let chunked = b"POST /ch HTTP/1.1\r\nHost: allowed.test\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let back = exchange_inside(&filter, "allowed.test", &heron, chunked).await;
        assert!(back.ends_with(b"page of allowed.test"));
        assert_eq!(
            heard(&filter, 0).await,
            "POST /ch HTTP/1.1\r\nHost: allowed.test\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n\
             5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n"
        );
        let body: Vec<u8> = (0..1024 * 1024).map(|at| big_byte(at * 7)).collect();
        let mut sized = format!(
            "POST /cl HTTP/1.1\r\nHost: allowed.test\r\nContent-Length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        sized.extend_from_slice(&body);
        let back = exchange_inside(&filter, "allowed.test", &heron, &sized).await;
        assert!(back.ends_with(b"page of allowed.test"));
        let head = format!(
            "POST /cl HTTP/1.1\r\nHost: allowed.test\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        for _ in 0..500 {
            if lock(&filter.heard).len() > 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let arrived = lock(&filter.heard)[1].clone();
        assert_eq!(arrived.len(), head.len() + body.len());
        assert!(
            arrived.starts_with(head.as_bytes()) && arrived.ends_with(&body),
            "the body came whole"
        );
        let big = b"GET /big HTTP/1.1\r\nHost: allowed.test\r\n\r\n";
        let back = exchange_inside(&filter, "allowed.test", &heron, big).await;
        let end = back.windows(4).position(|four| four == b"\r\n\r\n").unwrap() + 4;
        assert_eq!(back.len() - end, BIG);
        assert!(
            back[end..].iter().enumerate().all(|(at, byte)| *byte == big_byte(at)),
            "the answer came whole"
        );
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn a_websocket_inside_tls_passes_both_ways() {
        let filter = reading().await;
        let mut stream = tls_to(filter.tls, "allowed.test", &filter.authority, &[b"http/1.1"])
            .await
            .unwrap();
        stream
            .write_all(b"GET /ws HTTP/1.1\r\nHost: allowed.test\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n")
            .await
            .unwrap();
        stream.flush().await.unwrap();
        let mut back = Vec::new();
        let mut chunk = [0u8; 1024];
        while !back.windows(4).any(|window| window == b"\r\n\r\n") {
            let got = stream.read(&mut chunk).await.unwrap();
            assert!(got > 0, "closed after {:?}", String::from_utf8_lossy(&back));
            back.extend_from_slice(&chunk[..got]);
        }
        assert!(back.starts_with(b"HTTP/1.1 101 "));
        assert_eq!(
            heard(&filter, 0).await,
            "GET /ws HTTP/1.1\r\nHost: allowed.test\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n"
        );
        for frame in [&b"first frame"[..], b"second"] {
            stream.write_all(frame).await.unwrap();
            stream.flush().await.unwrap();
            let mut echo = vec![0u8; frame.len()];
            tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut echo))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(echo, frame);
        }
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    /// A client that offers HTTP/2 alone has no protocol in common with a site that speaks
    /// HTTP/1.1 alone: nothing is translated, and its handshake fails. One that does not trust
    /// Heron's authority fails its handshake, whatever it offers. No request goes out.
    #[tokio::test]
    async fn a_client_that_shares_no_protocol_with_its_site_or_does_not_trust_heron_gets_nothing_through() {
        let filter = reading().await;
        let h2 = tls_to(filter.tls, "allowed.test", &filter.authority, &[b"h2"]).await;
        assert!(h2.is_err(), "no HTTP/2 to the sandbox while the site speaks HTTP/1.1");
        for offered in [&[&b"http/1.1"[..]][..], &[b"h2", b"http/1.1"]] {
            let distrusting = tls_to(filter.tls, "allowed.test", &SITES_ROOT.certificate, offered).await;
            let error = distrusting.err().unwrap();
            assert!(error.to_string().contains("UnknownIssuer"), "{error}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        let asked = asked(&filter);
        assert!(
            asked.iter().all(|request| request == "(no handshake)"),
            "no request went out: {asked:?}"
        );
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn a_site_whose_certificate_fails_the_check_is_refused_and_logged() {
        let elsewhere = new_root("An authority this PC does not trust");
        for certificate in [
            site_certificate(&SITES_ROOT, &["wrong.test"], false),
            site_certificate(&SITES_ROOT, &["allowed.test"], true),
            site_certificate(&elsewhere, &["allowed.test"], false),
        ] {
            let (address, kept, _) = content_network(certificate).await;
            let filter = running_with(&quick(0), |_| None, (address, kept)).await;
            *lock(&filter.stand_in.https) = Https::Read;
            let back = exchange_inside(&filter, "allowed.test", &filter.authority, &get("allowed.test")).await;
            let back = String::from_utf8(back).unwrap();
            assert!(
                back.starts_with("HTTP/1.1 502 Bad Gateway\r\nX-Heron-Blocked: bad-certificate\r\n"),
                "{back}"
            );
            assert_eq!(
                blocked_in(&filter),
                [("allowed.test".into(), 443, "bad-certificate".into())]
            );
            assert_eq!(
                heard(&filter, 0).await,
                "(no handshake)",
                "nothing of the request was sent"
            );
            std::fs::remove_dir_all(&filter.dir).unwrap();
        }
    }

    #[tokio::test]
    async fn before_any_tls_is_accepted_http_only_and_unlisted_sites_are_decided_as_ever() {
        let filter = reading().await;
        let tls = exchange(filter.tls, &client_hello(Some("deb.debian.org"), 10, 16 * 1024)).await;
        assert_eq!(tls, TLS_ACCESS_DENIED, "http_only wins: a bare alert, no handshake");
        let tls = exchange(filter.tls, &client_hello(Some("asked.test"), 10, 16 * 1024)).await;
        assert_eq!(tls, TLS_ACCESS_DENIED);
        assert_eq!(question_about(&filter.place.dir, "asked.test").about.port, Some(443));
        assert!(lock(&filter.heard).is_empty());
        assert_eq!(
            blocked_in(&filter),
            [
                ("deb.debian.org".into(), 443, "http-only".into()),
                ("asked.test".into(), 443, "not-listed".into())
            ]
        );
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn an_answer_the_site_cuts_short_does_not_end_as_if_whole() {
        let filter = reading().await;
        let answer = async |request: &[u8]| {
            let mut stream = tls_to(filter.tls, "allowed.test", &filter.authority, &[b"http/1.1"])
                .await
                .unwrap();
            stream.write_all(request).await.unwrap();
            stream.flush().await.unwrap();
            let mut back = Vec::new();
            let ended = tokio::time::timeout(Duration::from_secs(10), stream.read_to_end(&mut back)).await;
            (back, ended.unwrap())
        };
        let (back, ended) = answer(b"GET /cut HTTP/1.1\r\nHost: allowed.test\r\n\r\n").await;
        assert!(back.ends_with(b"\r\n\r\nthe start of it"));
        assert_eq!(ended.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        let (back, ended) = answer(&get("allowed.test")).await;
        assert!(
            back.ends_with(b"page of allowed.test") && ended.is_ok(),
            "a whole one ends as such"
        );
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn an_upload_that_waits_for_a_go_ahead_gets_it_at_once() {
        let filter = reading().await;
        let mut stream = tls_to(filter.tls, "allowed.test", &filter.authority, &[b"http/1.1"])
            .await
            .unwrap();
        let head = b"PUT /up HTTP/1.1\r\nHost: allowed.test\r\nContent-Length: 5\r\nExpect: 100-continue\r\n\r\n";
        stream.write_all(head).await.unwrap();
        stream.flush().await.unwrap();
        // curl waits a second for it, and then sends the body anyway.
        let mut go = [0u8; 25];
        tokio::time::timeout(Duration::from_millis(500), stream.read_exact(&mut go))
            .await
            .expect("a go-ahead at once")
            .unwrap();
        assert_eq!(&go, b"HTTP/1.1 100 Continue\r\n\r\n");
        stream.write_all(b"hello").await.unwrap();
        stream.flush().await.unwrap();
        let mut back = Vec::new();
        let _ = stream.read_to_end(&mut back).await;
        assert!(back.ends_with(b"page of allowed.test"));
        assert_eq!(
            heard(&filter, 0).await,
            "PUT /up HTTP/1.1\r\nHost: allowed.test\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
            "the site is asked without it, and gets the body"
        );
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    /// What a new sandbox is made to trust is what the running filter answers on its socket:
    /// the authority it signs with, even once its file is gone.
    #[tokio::test]
    async fn the_filter_tells_the_authority_it_signs_with() {
        let filter = reading().await;
        std::fs::remove_dir_all(filter.dir.join("authority")).unwrap();
        let socket = filter.place.dir.join(asks::PROXY_SOCKET);
        let hello = asks::request(&socket, Request::Hello).await.unwrap();
        let told = hello["certificate"].as_str().unwrap();
        let told = CertificateDer::from_pem_slice(told.as_bytes()).unwrap();
        assert_eq!(told, filter.authority);
        let back = exchange_inside(&filter, "allowed.test", &told, &get("allowed.test")).await;
        assert!(back.ends_with(b"page of allowed.test"));
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    /// A client's store of TLS sessions that offers the one it was given for any site to every
    /// site, as a sandbox would that tries to resume one site's session in a connection for
    /// another; `offered` counts the TLS 1.3 sessions it offered.
    #[derive(Debug)]
    struct AnyName {
        sessions: rustls::client::ClientSessionMemoryCache,
        offered: std::sync::atomic::AtomicUsize,
    }

    impl AnyName {
        fn name() -> ServerName<'static> {
            ServerName::try_from("allowed.test").unwrap()
        }
    }

    impl rustls::client::ClientSessionStore for AnyName {
        fn set_kx_hint(&self, _: ServerName<'static>, group: rustls::NamedGroup) {
            self.sessions.set_kx_hint(Self::name(), group);
        }

        fn kx_hint(&self, _: &ServerName<'_>) -> Option<rustls::NamedGroup> {
            self.sessions.kx_hint(&Self::name())
        }

        fn set_tls12_session(&self, _: ServerName<'static>, value: rustls::client::Tls12ClientSessionValue) {
            self.sessions.set_tls12_session(Self::name(), value);
        }

        fn tls12_session(&self, _: &ServerName<'_>) -> Option<rustls::client::Tls12ClientSessionValue> {
            self.sessions.tls12_session(&Self::name())
        }

        fn remove_tls12_session(&self, _: &ServerName<'static>) {
            self.sessions.remove_tls12_session(&Self::name());
        }

        fn insert_tls13_ticket(&self, _: ServerName<'static>, value: rustls::client::Tls13ClientSessionValue) {
            self.sessions.insert_tls13_ticket(Self::name(), value);
        }

        fn take_tls13_ticket(&self, _: &ServerName<'static>) -> Option<rustls::client::Tls13ClientSessionValue> {
            let taken = self.sessions.take_tls13_ticket(&Self::name());
            if taken.is_some() {
                self.offered.fetch_add(1, Ordering::SeqCst);
            }
            taken
        }
    }

    /// Sessions are resumed, which spares a client part of each new handshake, but only within
    /// the site they were made for: a session for `allowed.test` offered in a connection opened
    /// for `other.test` comes to nothing, and that connection is a whole new one, with
    /// `other.test`'s certificate and request.
    #[tokio::test]
    async fn a_session_made_for_one_site_never_resumes_a_connection_for_another() {
        let filter = reading().await;
        let both = vec!["allowed.test".to_owned(), "other.test".to_owned()];
        lock(&filter.stand_in.granted).push((SANDBOX.to_owned(), both));
        filter.filter.look().await.unwrap();
        let store = Arc::new(AnyName {
            sessions: rustls::client::ClientSessionMemoryCache::new(8),
            offered: std::sync::atomic::AtomicUsize::new(0),
        });
        // One client, as rustls offers a session only to connections with the settings it was
        // made with.
        let mut roots = RootCertStore::empty();
        roots.add(filter.authority.clone()).unwrap();
        let mut config = ClientConfig::builder_with_provider(authority::crypto())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.resumption = rustls::client::Resumption::store(store.clone());
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let client = TlsConnector::from(Arc::new(config));
        let connect = async |name: &str| {
            let tcp = TcpStream::connect(filter.tls).await.unwrap();
            let server_name = ServerName::try_from(name.to_owned()).unwrap();
            let mut tls = client.connect(server_name, tcp).await.unwrap();
            let kind = tls.get_ref().1.handshake_kind().unwrap();
            let certificate = tls.get_ref().1.peer_certificates().unwrap()[0].clone();
            tls.write_all(&get(name)).await.unwrap();
            tls.flush().await.unwrap();
            // Reading the answer takes in the sessions the filter hands out after the handshake.
            let mut back = Vec::new();
            let _ = tls.read_to_end(&mut back).await;
            (kind, certificate, back)
        };
        let (kind, allowed, back) = connect("allowed.test").await;
        assert_eq!(kind, rustls::HandshakeKind::Full);
        assert!(back.ends_with(b"page of allowed.test"));
        let (kind, _, back) = connect("allowed.test").await;
        assert_eq!(
            kind,
            rustls::HandshakeKind::Resumed,
            "a session is resumed for its own site"
        );
        assert!(back.ends_with(b"page of allowed.test"));
        let offered = store.offered.load(Ordering::SeqCst);
        let (kind, certificate, back) = connect("other.test").await;
        assert_eq!(
            store.offered.load(Ordering::SeqCst),
            offered + 1,
            "allowed.test's session was offered"
        );
        assert_eq!(kind, rustls::HandshakeKind::Full, "and came to nothing");
        assert_ne!(certificate, allowed);
        assert!(back.ends_with(b"page of other.test"));
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn a_sandbox_still_being_made_to_trust_heron_has_its_https_refused_until_it_does() {
        let filter = reading().await;
        *lock(&filter.stand_in.https) = Https::Pending;
        let tls = exchange(filter.tls, &client_hello(Some("allowed.test"), 10, 16 * 1024)).await;
        assert_eq!(tls, TLS_ACCESS_DENIED, "refused, not passed unread");
        *lock(&filter.stand_in.https) = Https::Read;
        // The filter still has it as it was until it looks again, as it does every while.
        filter.filter.look().await.unwrap();
        let back = exchange_inside(&filter, "allowed.test", &filter.authority, &get("allowed.test")).await;
        assert!(
            back.ends_with(b"page of allowed.test"),
            "{}",
            String::from_utf8_lossy(&back)
        );
        assert!(
            heard(&filter, 0)
                .await
                .starts_with("GET / HTTP/1.1\r\nHost: allowed.test\r\n"),
            "the refused connection never reached the site; the next one did"
        );
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[test]
    fn a_request_may_be_followed_by_another_only_when_its_end_is_certain() {
        let parsed = |request: &str| match parse_http_head(request.as_bytes()) {
            HttpParsed::Head(head) => Some(head.may_continue),
            _ => None,
        };
        let head = |method: &str, more: &str| format!("{method} / HTTP/1.1\r\nHost: a.org\r\n{more}\r\n");
        assert_eq!(parsed(&head("GET", "")), Some(true));
        assert_eq!(parsed(&head("HEAD", "")), Some(true));
        assert_eq!(parsed(&head("GET", "Content-Length: 0\r\n")), Some(true));
        for passed_as_the_last in [
            head("GET", "Content-Length: 5\r\n"),
            head("GET", "Transfer-Encoding: chunked\r\n"),
            head("POST", ""),
            head("get", ""),
            head("GET", "Upgrade: h2c\r\n"),
            head("GET", "Expect: 100-continue\r\n"),
            head("GET", "Expect: something\r\n"),
            head("GET", "Connection: keep-alive, close\r\n"),
            "GET / HTTP/1.0\r\nHost: a.org\r\n\r\n".to_owned(),
        ] {
            assert_eq!(parsed(&passed_as_the_last), Some(false), "{passed_as_the_last:?}");
        }
        // What a lenient server might read as a body, or as a second request, is no request.
        for refused in [
            head("GET", "Content-Length: 0\r\nContent-Length: 5\r\n"),
            head("GET", "Content_Length: 5\r\n"),
            head("GET", "transfer_encoding: chunked\r\n"),
            head("GET", "X-A: 1\r\n Transfer-Encoding: chunked\r\n"),
            head("GET", "X-A: 1\r\n\tHost: other.test\r\n"),
            head("GET", "Content-Length : 5\r\n"),
            head("GET", "X-[A]: 1\r\n"),
            head("GET", "X-A: 1\u{b}2\r\n"),
            head("GET", "X-A: 1\u{7f}\r\n"),
            head("G(T", ""),
            head("GET", "Transfer-Encoding: chunked, identity\r\n"),
        ] {
            assert_eq!(parsed(&refused), None, "{refused:?}");
        }
    }

    #[test]
    fn an_answer_s_end_is_read_strictly() {
        let parsed = |answer: &str| parse_answer_head(answer.as_bytes());
        // A whole head, `text`, read as ending where it does.
        let head = |text: &str, length, closes, interim| {
            AnswerParsed::Head(AnswerHead {
                end: text.len(),
                interim,
                length,
                closes,
            })
        };
        let sized = "HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\n";
        let with_body = format!("{sized}hello");
        assert_eq!(parsed(&with_body), head(sized, AnswerLength::Exact(5), false, false));
        assert_eq!(parsed(&sized[..20]), AnswerParsed::More);
        let chunked = "HTTP/1.1 200 OK\r\ntransfer-encoding: Chunked\r\n\r\n";
        assert_eq!(parsed(chunked), head(chunked, AnswerLength::Chunked, false, false));
        let open = "HTTP/1.1 200 OK\r\n\r\n";
        assert_eq!(parsed(open), head(open, AnswerLength::UntilClose, false, false));
        let unchanged = "HTTP/1.1 304 Not Modified\r\nContent-Length: 99\r\n\r\n";
        assert_eq!(parsed(unchanged), head(unchanged, AnswerLength::None, false, false));
        let empty = "HTTP/1.1 204 No Content\r\n\r\n";
        assert_eq!(parsed(empty), head(empty, AnswerLength::None, false, false));
        let hints = "HTTP/1.1 103 Early Hints\r\nLink: </a.css>\r\n\r\n";
        assert_eq!(parsed(hints), head(hints, AnswerLength::None, false, true));
        let closing = "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: keep-alive, Close\r\n\r\n";
        assert_eq!(parsed(closing), head(closing, AnswerLength::Exact(0), true, false));
        let older = "HTTP/1.0 200 OK\r\nContent-Length: 0\r\n\r\n";
        assert_eq!(parsed(older), head(older, AnswerLength::Exact(0), true, false));
        for doubtful in [
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 5\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\n",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: +5\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent_Length: 5\r\n\r\n",
            "HTTP/1.1 200 OK\r\nX-A: 1\r\n Content-Length: 5\r\n\r\n",
            "HTTP/1.1 200 OK\nContent-Length: 5\r\n\r\n",
            "HTTP/1.1 101 Switching Protocols\r\n\r\n",
            "HTTP/2 200\r\n\r\n",
            "HTTP/1.1 20 OK\r\n\r\n",
        ] {
            assert_eq!(parsed(doubtful), AnswerParsed::Doubtful, "{doubtful:?}");
        }
    }

    /// A sandbox's client on one connection read inside TLS, for `allowed.test`, that reads each
    /// answer by what its head says, as one that keeps a connection does.
    struct Client {
        tls: tokio_rustls::client::TlsStream<TcpStream>,
        buffer: Vec<u8>,
    }

    impl Client {
        async fn to(filter: &Running) -> Self {
            let tls = tls_to(filter.tls, "allowed.test", &filter.authority, &[b"http/1.1"]);
            Self {
                tls: tls.await.unwrap(),
                buffer: Vec::new(),
            }
        }

        async fn send(&mut self, bytes: &[u8]) {
            self.tls.write_all(bytes).await.unwrap();
            self.tls.flush().await.unwrap();
        }

        /// More of what comes: `false` once the connection has ended.
        async fn more(&mut self) -> bool {
            let mut chunk = [0u8; 16 * 1024];
            match tokio::time::timeout(Duration::from_secs(5), self.tls.read(&mut chunk)).await {
                Ok(Ok(got)) if got > 0 => {
                    self.buffer.extend_from_slice(&chunk[..got]);
                    true
                }
                Ok(_) => false,
                Err(_) => panic!("nothing came"),
            }
        }

        /// The next answer, head and body; no body for `head_only` (one to a `HEAD`), a `1xx`,
        /// `204` or `304`.
        async fn answer(&mut self, head_only: bool) -> (String, Vec<u8>) {
            let end = loop {
                if let Some(at) = self.buffer.windows(4).position(|four| four == b"\r\n\r\n") {
                    break at + 4;
                }
                assert!(
                    self.more().await,
                    "ended before an answer: {:?}",
                    String::from_utf8_lossy(&self.buffer)
                );
            };
            let head = String::from_utf8_lossy(&self.buffer[..end]).into_owned();
            let lower = head.to_ascii_lowercase();
            let status = &head[9..12];
            let length = lower
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .map(|length| length.trim().parse::<usize>().unwrap());
            let body_end = loop {
                let body = &self.buffer[end..];
                let found = if head_only || status.starts_with('1') || status == "204" || status == "304" {
                    Some(0)
                } else if let Some(length) = length {
                    (body.len() >= length).then_some(length)
                } else {
                    // Chunked: its last chunk, then its trailers up to an empty line.
                    let last = if body.starts_with(b"0\r\n") {
                        Some(0)
                    } else {
                        body.windows(5).position(|five| five == b"\r\n0\r\n").map(|at| at + 2)
                    };
                    last.and_then(|last| {
                        let after = &body[last..];
                        let trailers = after.windows(4).position(|four| four == b"\r\n\r\n");
                        let blank = after.starts_with(b"0\r\n\r\n").then_some(1);
                        blank.or(trailers).map(|at| last + at + 4)
                    })
                };
                if let Some(found) = found {
                    break found;
                }
                assert!(
                    self.more().await,
                    "ended in an answer: {:?}",
                    String::from_utf8_lossy(&self.buffer)
                );
            };
            let rest = self.buffer.split_off(end + body_end);
            let body = self.buffer.split_off(end);
            self.buffer = rest;
            (head, body)
        }

        /// Whether the filter ended the connection, with nothing more than what was read.
        async fn ended(&mut self) -> bool {
            self.buffer.is_empty() && !self.more().await
        }
    }

    fn request(method: &str, path: &str) -> Vec<u8> {
        format!("{method} {path} HTTP/1.1\r\nHost: allowed.test\r\n\r\n").into_bytes()
    }

    /// What the site was asked, each request as it came.
    fn asked(filter: &Running) -> Vec<String> {
        lock(&filter.heard)
            .iter()
            .map(|request| String::from_utf8_lossy(request).into_owned())
            .collect()
    }

    #[tokio::test]
    async fn bodiless_requests_share_one_connection_to_the_site_and_get_their_own_answers() {
        let filter = reading().await;
        let mut client = Client::to(&filter).await;
        let page = b"page of allowed.test".to_vec();
        client.send(&request("GET", "/")).await;
        assert_eq!(client.answer(false).await.1, page);
        client.send(&request("GET", "/chunked")).await;
        let chunked = b"8\r\npage of \r\nc\r\nallowed.test\r\n0\r\nX-Trail: 1\r\n\r\n".to_vec();
        assert_eq!(client.answer(false).await.1, chunked, "chunks and trailer as they came");
        client.send(&request("HEAD", "/")).await;
        let (head, body) = client.answer(true).await;
        assert!(head.contains("Content-Length: 20") && body.is_empty());
        client.send(&request("GET", "/nocontent")).await;
        assert!(client.answer(false).await.0.starts_with("HTTP/1.1 204 "));
        client.send(&request("GET", "/notmodified")).await;
        assert!(
            client.answer(false).await.0.starts_with("HTTP/1.1 304 "),
            "its length names no body"
        );
        client.send(&request("GET", "/hints")).await;
        assert!(client.answer(false).await.0.starts_with("HTTP/1.1 103 "));
        assert_eq!(client.answer(false).await.1, page, "the answer after the hints");
        // Two at once: answered in turn.
        client
            .send(&[request("GET", "/1"), request("GET", "/2")].concat())
            .await;
        assert_eq!(client.answer(false).await.1, page);
        assert_eq!(client.answer(false).await.1, page);
        let paths = ["/", "/chunked", "/", "/nocontent", "/notmodified", "/hints", "/1", "/2"];
        let methods = ["GET", "GET", "HEAD", "GET", "GET", "GET", "GET", "GET"];
        let sent: Vec<String> = methods
            .iter()
            .zip(paths)
            .map(|(method, path)| String::from_utf8(request(method, path)).unwrap())
            .collect();
        assert_eq!(asked(&filter), sent, "each as it came, none asked to close");
        assert_eq!(filter.connections.load(Ordering::SeqCst), 1, "all over one connection");
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn a_later_request_on_a_kept_connection_is_checked_as_the_first_was() {
        let filter = reading().await;
        let later: [(&[u8], &str); 4] = [
            (b"GET / HTTP/1.1\r\nHost: other.test\r\n\r\n", "other-site"),
            (b"GET / HTTP/1.1\r\nHost: allowed.test:8443\r\n\r\n", "other-site"),
            (
                b"CONNECT allowed.test:443 HTTP/1.1\r\nHost: allowed.test:443\r\n\r\n",
                "other-site",
            ),
            (
                b"GET / HTTP/1.1\r\nHost: allowed.test\r\nX-A: 1\r\n Host: other.test\r\n\r\n",
                "no-name",
            ),
        ];
        for (passed, (request, why)) in later.into_iter().enumerate() {
            let mut client = Client::to(&filter).await;
            client.send(&get("allowed.test")).await;
            assert_eq!(client.answer(false).await.1, b"page of allowed.test");
            client.send(request).await;
            let (head, _) = client.answer(false).await;
            assert!(head.contains(&format!("X-Heron-Blocked: {why}\r\n")), "{head}");
            assert!(client.ended().await, "and it ends there");
            assert_eq!(lock(&filter.heard).len(), passed + 1, "only the first reached the site");
        }
        // Nothing more reaches it when the connections to it end.
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(lock(&filter.heard).len(), 4);
        assert_eq!(
            blocked_in(&filter),
            [
                ("other.test".to_owned(), 443, "other-site".to_owned()),
                ("allowed.test".to_owned(), 443, "other-site".to_owned()),
                ("(no name)".to_owned(), 443, "no-name".to_owned())
            ]
        );
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    /// Each first request is followed, in the same write, by one a lenient server could take
    /// for the rest of it: no site ever sees that one.
    #[tokio::test]
    async fn what_a_lenient_server_could_read_as_more_never_reaches_it() {
        let filter = reading().await;
        let smuggled = "GET /smuggled HTTP/1.1\r\nHost: allowed.test\r\n\r\n";
        let refused = [
            "Content-Length: 0\r\nContent-Length: 47\r\n",
            "Content_Length: 47\r\n",
            "Transfer_Encoding: chunked\r\n",
            "X-A: 1\r\n\tTransfer-Encoding: chunked\r\n",
            "X-[A]: 1\r\n",
            "X-A: 1\u{b}\r\n",
        ];
        for more in refused {
            let mut client = Client::to(&filter).await;
            client
                .send(format!("GET / HTTP/1.1\r\nHost: allowed.test\r\n{more}\r\n{smuggled}").as_bytes())
                .await;
            let (head, _) = client.answer(false).await;
            assert!(head.contains("X-Heron-Blocked: no-name"), "{more:?}: {head}");
            assert!(client.ended().await);
        }
        // Passed on as the last request on its connection, with a body or with something that
        // makes its end doubtful: what follows it goes nowhere.
        let passed = [
            "GET / HTTP/1.1\r\nHost: allowed.test\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: allowed.test\r\nContent-Length: 5\r\n\r\nhello",
            "GET / HTTP/1.1\r\nHost: allowed.test\r\nExpect: 100-continue\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: allowed.test\r\nUpgrade: h2c\r\nConnection: Upgrade\r\n\r\n",
            "GET / HTTP/1.1\r\nHost: allowed.test\r\nConnection: close\r\n\r\n",
            "GET / HTTP/1.0\r\nHost: allowed.test\r\n\r\n",
            "get / HTTP/1.1\r\nHost: allowed.test\r\n\r\n",
        ];
        for first in passed {
            let both = format!("{first}{smuggled}");
            let back = exchange_inside(&filter, "allowed.test", &filter.authority, both.as_bytes()).await;
            assert!(back.ends_with(b"page of allowed.test"), "{first:?}");
        }
        tokio::time::sleep(Duration::from_millis(600)).await;
        let asked = asked(&filter);
        assert_eq!(asked.len(), passed.len(), "{asked:?}");
        assert!(asked.iter().all(|request| request.contains("Connection: close\r\n")));
        assert!(!asked.iter().any(|request| request.contains("smuggled")));
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn an_answer_whose_end_is_not_certain_ends_the_connection() {
        let filter = reading().await;
        // No length: passed on until the site closes; the request sent with it goes nowhere.
        for (path, answer) in [
            ("/nolength", &b"HTTP/1.1 200 OK\r\n\r\nno length"[..]),
            (
                "/twolengths",
                b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nContent-Length: 5\r\n\r\nabcd",
            ),
        ] {
            let both = [request("GET", path), request("GET", "/after")].concat();
            assert_eq!(
                exchange_inside(&filter, "allowed.test", &filter.authority, &both).await,
                answer
            );
        }
        // Bytes past an answer's length are no part of it, nor of the next one: the connection
        // ends, and a request sent on it gets nothing.
        let mut client = Client::to(&filter).await;
        client.send(&request("GET", "/extra")).await;
        assert_eq!(client.answer(false).await.1, b"page of allowed.test");
        // Sent as the filter ends it: the write may find it gone.
        let _ = client.tls.write_all(&request("GET", "/after")).await;
        let _ = client.tls.flush().await;
        assert!(client.ended().await, "it ends without them");
        // A site that says it closes, and has not yet: the connection ends all the same, and a
        // request sent on it gets nothing.
        let mut client = Client::to(&filter).await;
        client.send(&request("GET", "/close")).await;
        assert_eq!(client.answer(false).await.1, b"page of allowed.test");
        let _ = client.tls.write_all(&request("GET", "/after")).await;
        let _ = client.tls.flush().await;
        assert!(client.ended().await);
        tokio::time::sleep(Duration::from_millis(400)).await;
        let asked = asked(&filter);
        assert!(!asked.iter().any(|request| request.contains("/after")), "{asked:?}");
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn a_sandbox_that_asks_again_after_an_answer_of_doubtful_end_is_not_left_waiting() {
        let filter = reading().await;
        // Answers whose end is not certain, from a site that keeps its connection: a kept request
        // did not ask it to close.
        for (path, answer) in [
            (
                "/doubtful",
                &b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 5\r\n\r\nhello"[..],
            ),
            ("/unsized", b"HTTP/1.1 200 OK\r\n\r\nno length"),
        ] {
            let mut client = Client::to(&filter).await;
            client.send(&request("GET", path)).await;
            while client.buffer.len() < answer.len() {
                assert!(client.more().await, "{path}");
            }
            assert_eq!(client.buffer, answer, "{path}");
            client.buffer.clear();
            // Taking it for whole, the sandbox asks again: the connection ends at once, rather
            // than when nothing came for `IDLE_TIME`.
            client.send(&request("GET", "/after")).await;
            assert!(client.ended().await, "{path}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        let asked = asked(&filter);
        assert_eq!(asked.len(), 2, "{asked:?}");
        assert!(!asked.iter().any(|request| request.contains("/after")), "{asked:?}");
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn a_site_that_closed_between_requests_is_reached_again_and_nothing_is_sent_twice() {
        let filter = reading().await;
        let mut client = Client::to(&filter).await;
        client.send(&request("GET", "/bye")).await;
        assert_eq!(client.answer(false).await.1, b"page of allowed.test");
        // The site has closed its end by the time the next request comes.
        tokio::time::sleep(Duration::from_millis(100)).await;
        client.send(&request("GET", "/next")).await;
        assert_eq!(client.answer(false).await.1, b"page of allowed.test");
        assert_eq!(filter.connections.load(Ordering::SeqCst), 2, "a new connection for it");
        // One it closes on without an answer is not asked again: the sandbox's connection ends.
        client.send(&request("GET", "/die")).await;
        assert!(client.ended().await);
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(filter.connections.load(Ordering::SeqCst), 2);
        let sent: Vec<String> = ["/bye", "/next", "/die"]
            .iter()
            .map(|path| String::from_utf8(request("GET", path)).unwrap())
            .collect();
        assert_eq!(asked(&filter), sent, "each once");
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn a_site_reached_again_is_refused_when_its_name_now_leads_to_a_private_address() {
        let filter = reading().await;
        let private = TcpListener::bind((STANDS_FOR_PRIVATE, 0)).await.unwrap();
        let mut client = Client::to(&filter).await;
        client.send(&request("GET", "/bye")).await;
        assert_eq!(client.answer(false).await.1, b"page of allowed.test");
        // The site has closed its end, and its name now leads to the local network.
        *lock(&filter.stand_in.moved) = Some(private.local_addr().unwrap());
        tokio::time::sleep(Duration::from_millis(100)).await;
        client.send(&request("GET", "/next")).await;
        let (head, _) = client.answer(false).await;
        assert!(head.contains("X-Heron-Blocked: private-address\r\n"), "{head}");
        assert!(client.ended().await);
        let dialled = tokio::time::timeout(Duration::from_millis(300), private.accept()).await;
        assert!(dialled.is_err(), "nothing reached the private address");
        assert_eq!(asked(&filter).len(), 1);
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn rules_changed_while_a_connection_is_kept_apply_to_its_next_request() {
        let filter = reading().await;
        let mut client = Client::to(&filter).await;
        client.send(&request("GET", "/")).await;
        assert_eq!(client.answer(false).await.1, b"page of allowed.test");
        let never = quick(0).replace("never         = []", "never         = [\"allowed.test\"]");
        std::fs::write(filter.dir.join("rules.toml"), never).unwrap();
        client.send(&request("GET", "/then")).await;
        let (head, _) = client.answer(false).await;
        assert!(head.contains("X-Heron-Blocked: rule\r\n"), "{head}");
        assert!(client.ended().await);
        assert_eq!(lock(&filter.heard).len(), 1, "the second never reached the site");
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }

    #[tokio::test]
    async fn a_kept_connection_ends_when_idle_or_after_its_most_requests() {
        let filter = reading().await;
        let mut client = Client::to(&filter).await;
        let sent = Instant::now();
        client.send(&request("GET", "/")).await;
        client.answer(false).await;
        assert!(client.ended().await);
        assert!(sent.elapsed() >= TEST_KEEPING.idle, "ended once idle");
        std::fs::remove_dir_all(&filter.dir).unwrap();

        let filter = reading_keeping(Keeping {
            most: 3,
            ..TEST_KEEPING
        })
        .await;
        let mut client = Client::to(&filter).await;
        for path in ["/1", "/2", "/3"] {
            client.send(&request("GET", path)).await;
            assert_eq!(client.answer(false).await.1, b"page of allowed.test");
        }
        assert!(client.ended().await, "after the third");
        let asked = asked(&filter);
        assert!(!asked[0].contains("Connection") && !asked[1].contains("Connection"));
        assert!(
            asked[2].ends_with("Connection: close\r\n\r\n"),
            "the last is asked to close"
        );
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }
}
