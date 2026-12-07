//! HTTP/2 in the read path: a sandbox's HTTP/2 connection, opened for one site, passed on to that
//! site over an HTTP/2 connection of the filter's own, and to no other.
//!
//! Each stream is checked as a request read over HTTP/1.1 is (`checked`), as it comes, before
//! the next is taken: no `CONNECT`, the scheme `https`, an `:authority` (and a `host`, when it
//! has one) that names the site the connection was opened for on port 443, a path that names
//! nothing else; and for every stream after the first the rules are asked again. One that fails
//! is answered with the same page as over HTTP/1.1, logged the same way, and nothing of it goes
//! out. The connection ends then: the sandbox is told so (`GOAWAY`), and no stream goes out after
//! it, not one sent with it either, nor one taken before it that had not yet gone out; those
//! passed on already, each checked as this one was, finish.
//!
//! The streams of one sandbox connection share one connection to the site, and no other's.
//! Bodies pass a frame at a time both ways, within flow control: room in one end's window is given
//! back only once the other end has taken what filled it, so a slow reader holds the sender back
//! and nothing is gathered whole. Trailers pass; a reset of either end reaches the other; the site
//! may push nothing. The site is reached at the first stream, unless it was reached already to
//! learn its protocol (`Filter::learn`). When it goes away, the next stream has it reached again with every check
//! (`Filter::reach`), the old connection is driven until its streams end, and nothing that was
//! sent is sent again: a stream the site went away from is reset, `REFUSED_STREAM` when the site
//! said it never read it, so that the sandbox may ask again on a stream of its own.
//!
//! Limits: `MOST_AT_ONCE` streams at once; request and answer heads of `MOST_ANSWER_HEAD`;
//! windows of a few megabytes and a frame waiting for each stream: about 30 MiB for one
//! connection at the very worst (with `MOST_RETIRED` old connections to the site), nearly all of
//! it heads, and bodies one end holds back by not reading; `Keeping`'s idle time without a
//! stream, its most streams, and the time a stream may pass nothing. The h2 crate's own guards
//! hold too (streams reset before they are taken, streams it resets for a peer's errors, small
//! DATA frames), and `Guarded` ends a connection that resets or reorders streams more than any
//! client needs. A `PING` or `SETTINGS` is answered one at a time: the crate reads nothing more
//! until its answer is written, so a flood of them goes as fast as the sandbox reads the answers
//! and holds nothing back, and, carrying no stream, the connection ends at its idle time. They
//! are not counted: clients that measure their bandwidth send one whenever data comes.

use std::{
    future::{Future, poll_fn},
    io,
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use bytes::Bytes;
use h2::{
    Reason, RecvStream, SendStream, client,
    server::{self, SendResponse},
};
use http::{Method, Request, Response, Version, header};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::TcpStream,
    sync::{Mutex, Notify},
    task::{JoinHandle, JoinSet},
    time::Instant,
};

use super::{
    CONNECT_TIME, Conn, Filter, Guest, HTTP1, MOST_ANSWER_HEAD, MOST_INTERIM, NAME_TIME, Web, Why, World,
    host_header_host, port_of, rules,
};

/// HTTP/2's name in TLS.
pub(super) const H2: &[u8] = b"h2";
/// The most streams one sandbox connection may have open at once.
const MOST_AT_ONCE: u32 = 100;
/// The flow-control windows, for each stream and for the whole connection: what a sandbox may
/// send before the filter has passed it on (it is next door: a small window keeps up), and what
/// a site may (far away: a window is what may be under way).
const INSIDE_STREAM_WINDOW: u32 = 256 * 1024;
const INSIDE_WINDOW: u32 = 1024 * 1024;
const OUTSIDE_STREAM_WINDOW: u32 = 2 * 1024 * 1024;
const OUTSIDE_WINDOW: u32 = 4 * 1024 * 1024;
/// What one stream may have waiting to be written, toward either end: a frame.
const MOST_BUFFERED: usize = 16 * 1024;
/// Streams a peer resets before the filter has taken them, and streams the filter resets for a
/// peer's mistakes, at most: past them the h2 crate ends the connection.
const MOST_PENDING_RESETS: usize = 20;
const MOST_ERROR_RESETS: usize = 100;
/// The frames a sandbox may send that cost the filter work and carry no request (`RST_STREAM`,
/// `PRIORITY`): this many, and this many more for each second the connection lasts. Clients send
/// a few; a flood of them ends the connection.
const CONTROL_FRAMES: u64 = 200;
const CONTROL_FRAMES_PER_SECOND: u64 = 20;
/// The most connections to the site that went away, driven while their streams end.
const MOST_RETIRED: usize = 2;

/// One sandbox connection's HTTP/2, which its streams share.
struct Passing<W: World> {
    filter: Arc<Filter<W>>,
    guest: Guest,
    host: String,
    site: Mutex<Site>,
    /// A stream was refused: nothing more goes out, and the connection ends.
    refused: AtomicBool,
    ending: Notify,
    /// The action log has been told that the site was reached.
    noted: AtomicBool,
}

/// The connection to the site.
struct Site {
    /// What sends a stream on it; `None` until it is reached.
    send: Option<client::SendRequest<Bytes>>,
    /// How many times the site was reached: a connection found gone is replaced once, however
    /// many streams find it so.
    reached: u64,
    /// Where the site was found when the sandbox's connection was opened, for the first reach.
    addresses: Option<Vec<SocketAddr>>,
    driving: Option<Driving>,
    /// Connections the site went away from (`GOAWAY`), driven until the streams it said it
    /// would finish have ended.
    retired: Vec<Driving>,
}

impl Site {
    /// Keeps `old` driven until its streams end, with `MOST_RETIRED` at most: the oldest is cut.
    fn retire(&mut self, old: Driving) {
        self.retired.retain(|driving| !driving.0.is_finished());
        if self.retired.len() >= MOST_RETIRED {
            self.retired.remove(0);
        }
        self.retired.push(old);
    }
}

/// The task that drives a connection to a site, ended with it.
struct Driving(JoinHandle<()>);

impl Drop for Driving {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// How a stream was cut short: which end, and why. The other end is reset with the same reason.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Cut {
    Inside(Reason),
    Outside(Reason),
}

impl Cut {
    /// The sandbox's end (`inside`) or the site's, as `error` ended it: a connection that broke
    /// says no reason of its own.
    fn by(inside: bool, error: &h2::Error) -> Self {
        if inside {
            Self::Inside(error.reason().unwrap_or(Reason::CANCEL))
        } else {
            Self::Outside(error.reason().unwrap_or(Reason::INTERNAL_ERROR))
        }
    }

    /// The same, for what `poll_reset` told.
    fn reset(inside: bool, reset: Result<Reason, h2::Error>) -> Self {
        match (reset, inside) {
            (Ok(reason), true) => Self::Inside(reason),
            (Ok(reason), false) => Self::Outside(reason),
            (Err(error), inside) => Self::by(inside, &error),
        }
    }
}

/// `work`, unless nothing comes of it for `quiet`: then the stream is reset both ways.
async fn idle<T>(quiet: Duration, work: impl Future<Output = Result<T, Cut>>) -> Result<T, Cut> {
    tokio::time::timeout(quiet, work)
        .await
        .unwrap_or(Err(Cut::Inside(Reason::CANCEL)))
}

/// What the filter tells a sandbox it takes on HTTP/2.
fn inside_settings() -> server::Builder {
    let mut builder = server::Builder::new();
    builder
        .max_concurrent_streams(MOST_AT_ONCE)
        .max_header_list_size(MOST_ANSWER_HEAD as u32)
        .initial_window_size(INSIDE_STREAM_WINDOW)
        .initial_connection_window_size(INSIDE_WINDOW)
        .max_send_buffer_size(MOST_BUFFERED)
        .max_pending_accept_reset_streams(MOST_PENDING_RESETS)
        .max_local_error_reset_streams(Some(MOST_ERROR_RESETS));
    builder
}

/// What the filter tells a site it takes: no pushed streams among it.
fn outside_settings() -> client::Builder {
    let mut builder = client::Builder::new();
    builder
        .enable_push(false)
        .max_header_list_size(MOST_ANSWER_HEAD as u32)
        .initial_window_size(OUTSIDE_STREAM_WINDOW)
        .initial_connection_window_size(OUTSIDE_WINDOW)
        .max_send_buffer_size(MOST_BUFFERED)
        .max_pending_accept_reset_streams(MOST_PENDING_RESETS)
        .max_local_error_reset_streams(Some(MOST_ERROR_RESETS));
    builder
}

/// HTTP/2 over `site`, a TLS connection to the site on which it took `h2`, driven by a task of
/// its own.
async fn speak_to(site: tokio_rustls::client::TlsStream<TcpStream>) -> Option<(client::SendRequest<Bytes>, Driving)> {
    let (send, connection) = tokio::time::timeout(CONNECT_TIME, outside_settings().handshake(site))
        .await
        .ok()?
        .ok()?;
    let driving = Driving(tokio::spawn(async move {
        let _ = connection.await;
    }));
    Some((send, driving))
}

/// Passes the HTTP/2 of `inside`, a TLS connection from `guest` the filter answered for `host`
/// with `h2`, on to the site: over `site`, the filter's own TLS connection to `host` on which
/// the site took `h2` too, when it was reached already, else over one reached at the first stream
/// at `addresses`.
pub(super) async fn pass<W: World>(
    filter: &Arc<Filter<W>>,
    inside: impl Conn + Send + 'static,
    site: Option<tokio_rustls::client::TlsStream<TcpStream>>,
    guest: &Guest,
    host: &str,
    addresses: &[SocketAddr],
) {
    let keeping = filter.keeping;
    let (send, driving, addresses) = match site {
        Some(site) => {
            let Some((send, driving)) = speak_to(site).await else {
                return;
            };
            (Some(send), Some(driving), None)
        }
        None => (None, None, Some(addresses.to_vec())),
    };
    let guarded = Guarded::new(inside, keeping.most);
    let Ok(Ok(mut connection)) = tokio::time::timeout(NAME_TIME, inside_settings().handshake(guarded)).await else {
        return;
    };
    let passing = Arc::new(Passing {
        filter: filter.clone(),
        guest: guest.clone(),
        host: host.to_owned(),
        site: Mutex::new(Site {
            send,
            reached: 0,
            addresses,
            driving,
            retired: Vec::new(),
        }),
        refused: AtomicBool::new(false),
        ending: Notify::new(),
        noted: AtomicBool::new(false),
    });
    // Dropped with the connection, which ends every stream still passing.
    let mut streams = JoinSet::new();
    let mut taken = 0;
    let mut closing = false;
    // Without a stream for this long the connection is told to end (`GOAWAY`); and once told, it
    // ends this long after its last stream at the latest: the crate waits for the sandbox to
    // answer a ping first, which one that will not would make it wait for ever.
    let quiet = tokio::time::sleep(keeping.idle);
    tokio::pin!(quiet);
    loop {
        let ending = tokio::select! {
            next = connection.accept() => {
                // The sandbox went, broke the protocol, or every stream ended after a `GOAWAY`.
                let Some(Ok((request, mut respond))) = next else { break };
                taken += 1;
                if closing {
                    respond.send_reset(Reason::REFUSED_STREAM);
                    continue;
                }
                // Checked here, before the next stream is taken: one sent with a refused one,
                // in the same packet, finds the connection ending.
                match checked(&request, host) {
                    Err((name, why)) => {
                        passing.refuse(respond, &name, why);
                        filter.blocked(guest, &name, Web::Tls.port(), why, false).await;
                        true
                    }
                    Ok(()) => {
                        streams.spawn(stream(passing.clone(), request, respond, taken == 1));
                        taken >= keeping.most
                    }
                }
            }
            Some(_) = streams.join_next(), if !streams.is_empty() => {
                if streams.is_empty() {
                    quiet.as_mut().reset(Instant::now() + keeping.idle);
                }
                false
            }
            () = passing.ending.notified(), if !closing => true,
            () = &mut quiet, if streams.is_empty() => {
                if closing {
                    break;
                }
                true
            }
        };
        if ending && !closing {
            connection.graceful_shutdown();
            closing = true;
            quiet.as_mut().reset(Instant::now() + keeping.idle);
        }
    }
}

/// Answers a TLS connection the filter took with `h2` and has nothing to pass on for: its first
/// stream is told `why`, about `host`, and that is all.
pub(super) async fn refuse(inside: impl Conn, host: &str, why: Why) {
    let told = async {
        let mut connection = inside_settings().handshake(inside).await.ok()?;
        let (_, respond) = connection.accept().await?.ok()?;
        answer_refused(respond, host, why);
        connection.graceful_shutdown();
        while connection.accept().await.is_some() {}
        Some(())
    };
    let _ = tokio::time::timeout(NAME_TIME, told).await;
}

/// Answers the stream `respond` with why it was refused, about `name`, as over HTTP/1.1.
fn answer_refused(mut respond: SendResponse<Bytes>, name: &str, why: Why) {
    let page = why.page(name, false);
    let response = Response::builder()
        .status(why.status().0)
        .header("x-heron-blocked", why.word())
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::CONTENT_LENGTH, page.len())
        .body(());
    let Ok(response) = response else { return };
    if let Ok(mut body) = respond.send_response(response, false) {
        let _ = body.send_data(Bytes::from(page), true);
    }
}

impl<W: World> Passing<W> {
    /// Refuses the stream `respond` for `why`, about `name`, and ends the connection.
    fn refuse(&self, respond: SendResponse<Bytes>, name: &str, why: Why) {
        self.refused.store(true, Ordering::SeqCst);
        self.ending.notify_one();
        answer_refused(respond, name, why);
    }

    /// What sends a stream to the site: the connection there is while it takes streams, else a
    /// new one, reached with every check as the first was, offered HTTP/2 and HTTP/1.1. `Err`
    /// with why the site may not be reached now (logged already); `Err(None)` when it cannot be:
    /// it does not answer, or now takes HTTP/1.1, into which nothing is translated (and which is
    /// remembered, so that the sandbox's next connection is answered with it).
    async fn site(&self) -> Result<client::SendRequest<Bytes>, Option<Why>> {
        let quiet = self.filter.keeping.stream_idle;
        let mut renewed = false;
        loop {
            let (send, reached) = {
                let site = self.site.lock().await;
                (site.send.clone(), site.reached)
            };
            // Not ready while the site has as many streams open as it takes: the wait is part of
            // the stream's, and ends with it.
            if let Some(send) = send {
                match tokio::time::timeout(quiet, send.ready()).await {
                    Ok(Ok(ready)) => return Ok(ready),
                    Ok(Err(_)) => {}
                    Err(_) => return Err(None),
                }
            }
            let mut site = self.site.lock().await;
            if site.reached != reached {
                continue;
            }
            if renewed {
                return Err(None);
            }
            renewed = true;
            site.send = None;
            if let Some(old) = site.driving.take() {
                site.retire(old);
            }
            let addresses = site.addresses.take();
            let tls = self
                .filter
                .reach(&self.guest, &self.host, addresses.as_deref(), &[H2, HTTP1])
                .await?;
            let h2 = tls.get_ref().1.alpn_protocol() == Some(H2);
            self.filter.remember(&self.host, h2);
            if !h2 {
                return Err(None);
            }
            let (send, driving) = speak_to(tls).await.ok_or(None)?;
            site.send = Some(send);
            site.driving = Some(driving);
            site.reached += 1;
        }
    }
}

/// One stream of `passing`'s connection, checked as it came (`checked`): passed on and answered.
/// The first was decided with the connection.
async fn stream<W: World>(
    passing: Arc<Passing<W>>,
    request: Request<RecvStream>,
    mut respond: SendResponse<Bytes>,
    first: bool,
) {
    let Passing {
        filter, guest, host, ..
    } = &*passing;
    let port = Web::Tls.port();
    // The rules may have changed since the connection was opened.
    if !first && let Err((why, asked)) = filter.decide(&filter.current(guest), host, port).await {
        passing.refuse(respond, host, why);
        filter.blocked(guest, host, port, why, asked).await;
        return;
    }
    // A stream was refused while this one waited: nothing more goes out, the site is not even
    // reached for it.
    if passing.refused.load(Ordering::SeqCst) {
        return respond.send_reset(Reason::REFUSED_STREAM);
    }
    let send = match passing.site().await {
        Ok(send) => send,
        Err(Some(why)) => return passing.refuse(respond, host, why),
        Err(None) => {
            respond.send_reset(Reason::REFUSED_STREAM);
            passing.refused.store(true, Ordering::SeqCst);
            passing.ending.notify_one();
            return;
        }
    };
    if passing.refused.load(Ordering::SeqCst) {
        return respond.send_reset(Reason::REFUSED_STREAM);
    }
    if !passing.noted.swap(true, Ordering::SeqCst) {
        filter.note(&guest.name, host, port, true, None).await;
    }
    exchange(request, respond, send, filter.keeping.stream_idle).await;
}

/// What a stream asks for instead, when it is not a plain request for `host` on port 443: the
/// name to log, and why. Its `:authority`, and its `host` when it has one, are each read as a
/// `Host` header is over HTTP/1.1; a path must start with `/` (or be `*`, for `OPTIONS`), not
/// name a site of its own.
fn checked(request: &Request<RecvStream>, host: &str) -> Result<(), (String, Why)> {
    let named = |value: &str| {
        let name = host_header_host(value).and_then(rules::host_name);
        let same = name.as_deref() == Some(host);
        if same && port_of(value).is_none_or(|port| port == Web::Tls.port()) {
            return Ok(());
        }
        Err((
            match name {
                _ if same => host.to_owned(),
                Some(other) => other,
                None => "(no name)".to_owned(),
            },
            Why::OtherSite,
        ))
    };
    let uri = request.uri();
    // Without one, a request names its site only in `host`, as one passed on from HTTP/1.1 does:
    // no client speaking HTTP/2 itself sends one so.
    let Some(authority) = uri.authority() else {
        return Err(("(no name)".to_owned(), Why::NoName));
    };
    named(authority.as_str())?;
    let hosts = request.headers().get_all(header::HOST);
    if hosts.iter().count() > 1 {
        return Err(("(no name)".to_owned(), Why::NoName));
    }
    for value in hosts {
        named(value.to_str().unwrap_or_default())?;
    }
    let path = uri.path_and_query().map_or("", |path| path.as_str());
    let plain_path = path.starts_with('/') || (path == "*" && request.method() == Method::OPTIONS);
    if request.method() == Method::CONNECT || uri.scheme_str() != Some("https") || !plain_path {
        return Err((host.to_owned(), Why::OtherSite));
    }
    Ok(())
}

/// Passes one stream: `request` on to the site over `send`, and the site's answer back to
/// `respond`, each body as it comes. A reset of either end resets the other, and so does nothing
/// passing either way for `quiet`.
async fn exchange(
    request: Request<RecvStream>,
    mut respond: SendResponse<Bytes>,
    mut send: client::SendRequest<Bytes>,
    quiet: Duration,
) {
    let (parts, mut body) = request.into_parts();
    let bodiless = body.is_end_stream();
    // Its method, target and fields as they came; nothing else of what h2 noted on it.
    let mut onward = Request::new(());
    *onward.method_mut() = parts.method;
    *onward.uri_mut() = parts.uri;
    *onward.version_mut() = Version::HTTP_2;
    *onward.headers_mut() = parts.headers;
    let (answer, mut upload) = match send.send_request(onward, bodiless) {
        Ok(sent) => sent,
        // Not sent: the connection went just now. The sandbox may ask again.
        Err(_) => return respond.send_reset(Reason::REFUSED_STREAM),
    };
    let mut download = None;
    let passed = {
        let up = async {
            match bodiless {
                true => Ok(()),
                false => pump(&mut body, &mut upload, false, quiet).await,
            }
        };
        let down = down(answer, &mut respond, &mut download, quiet);
        tokio::try_join!(up, down)
    };
    match passed {
        Ok(_) => {}
        Err(Cut::Inside(reason)) => upload.send_reset(reason),
        Err(Cut::Outside(reason)) => match &mut download {
            Some(download) => download.send_reset(reason),
            None => respond.send_reset(reason),
        },
    }
}

/// Passes the site's answer to `respond`: interim answers, its head, its body and trailers. The
/// stream to the sandbox, once answered, is left in `download`.
async fn down(
    mut answer: client::ResponseFuture,
    respond: &mut SendResponse<Bytes>,
    download: &mut Option<SendStream<Bytes>>,
    quiet: Duration,
) -> Result<(), Cut> {
    let mut interim = 0;
    let head = idle(
        quiet,
        poll_fn(|context| {
            if let Poll::Ready(reset) = respond.poll_reset(context) {
                return Poll::Ready(Err(Cut::reset(true, reset)));
            }
            while let Poll::Ready(Some(hint)) = answer.poll_informational(context) {
                interim += 1;
                match hint {
                    Ok(hint) if interim <= MOST_INTERIM => {
                        let _ = respond.send_informational(hint);
                    }
                    Ok(_) => return Poll::Ready(Err(Cut::Outside(Reason::PROTOCOL_ERROR))),
                    Err(error) => return Poll::Ready(Err(unanswered(&error))),
                }
            }
            Pin::new(&mut answer).poll(context).map_err(|error| unanswered(&error))
        }),
    )
    .await?;
    let (parts, mut body) = head.into_parts();
    let ends = body.is_end_stream();
    let mut response = Response::new(());
    *response.status_mut() = parts.status;
    *response.headers_mut() = parts.headers;
    let sent = respond
        .send_response(response, ends)
        .map_err(|error| Cut::by(true, &error))?;
    let to = download.insert(sent);
    match ends {
        true => Ok(()),
        false => pump(&mut body, to, true, quiet).await,
    }
}

/// How a stream the site gave no answer to was cut: one it went away from without reading it
/// (a `GOAWAY` that says nothing went wrong, sent before the stream reached it) may be asked
/// again, and the sandbox is told so; else as the site said.
fn unanswered(error: &h2::Error) -> Cut {
    if error.is_go_away() && error.is_remote() && error.reason() == Some(Reason::NO_ERROR) {
        return Cut::Outside(Reason::REFUSED_STREAM);
    }
    Cut::by(false, error)
}

/// Passes a body from `from` on to `to`, a frame at a time, and then its trailers: toward the
/// sandbox when `inward`. The room a frame took in `from`'s window is given back once `to` has
/// taken the frame: an end that does not read holds the other back. While `to` has no room, one
/// more frame may be taken from `from`, to see a reset as it comes. A reset of either end ends it.
async fn pump(from: &mut RecvStream, to: &mut SendStream<Bytes>, inward: bool, quiet: Duration) -> Result<(), Cut> {
    let (source, sink) = (!inward, inward);
    let mut ahead: Option<Bytes> = None;
    let mut ended = false;
    loop {
        let mut frame = match ahead.take() {
            Some(frame) => frame,
            None if ended => break,
            None => {
                let next = idle(
                    quiet,
                    poll_fn(|context| {
                        if let Poll::Ready(reset) = to.poll_reset(context) {
                            return Poll::Ready(Err(Cut::reset(sink, reset)));
                        }
                        from.poll_data(context).map(Ok)
                    }),
                )
                .await?;
                match next {
                    Some(Ok(frame)) => frame,
                    Some(Err(error)) => return Err(Cut::by(source, &error)),
                    None => break,
                }
            }
        };
        let taken = frame.len();
        while !frame.is_empty() {
            let room = to.capacity();
            if room > 0 {
                let piece = frame.split_to(room.min(frame.len()));
                to.send_data(piece, false).map_err(|error| Cut::by(sink, &error))?;
                continue;
            }
            to.reserve_capacity(frame.len());
            idle(
                quiet,
                poll_fn(|context| {
                    if let Poll::Ready(reset) = to.poll_reset(context) {
                        return Poll::Ready(Err(Cut::reset(sink, reset)));
                    }
                    if ahead.is_none() && !ended {
                        match from.poll_data(context) {
                            Poll::Ready(Some(Ok(more))) => ahead = Some(more),
                            Poll::Ready(Some(Err(error))) => return Poll::Ready(Err(Cut::by(source, &error))),
                            Poll::Ready(None) => ended = true,
                            Poll::Pending => {}
                        }
                    }
                    match to.poll_capacity(context) {
                        Poll::Ready(Some(Ok(_))) => Poll::Ready(Ok(())),
                        Poll::Ready(Some(Err(error))) => Poll::Ready(Err(Cut::by(sink, &error))),
                        Poll::Ready(None) => Poll::Ready(Err(Cut::reset(sink, Ok(Reason::CANCEL)))),
                        Poll::Pending => Poll::Pending,
                    }
                }),
            )
            .await?;
        }
        from.flow_control()
            .release_capacity(taken)
            .map_err(|error| Cut::by(source, &error))?;
    }
    let trailers = idle(quiet, async {
        tokio::select! {
            trailers = from.trailers() => trailers.map_err(|error| Cut::by(source, &error)),
            reset = poll_fn(|context| to.poll_reset(context)) => Err(Cut::reset(sink, reset)),
        }
    })
    .await?;
    match trailers {
        Some(trailers) => to.send_trailers(trailers),
        None => to.send_data(Bytes::new(), true),
    }
    .map_err(|error| Cut::by(sink, &error))
}

/// The sandbox's end of an HTTP/2 connection, read by the h2 crate through this, which counts
/// the frames as they come. One that resets or reorders streams more than `CONTROL_FRAMES` (and
/// `CONTROL_FRAMES_PER_SECOND`) allow, or sends far more heads than its streams can have, is cut
/// off (`InvalidData`): the connection ends there.
struct Guarded<S> {
    stream: S,
    /// What is left to come of the client's preface; of a frame's head, what came; of its
    /// payload, what is left to come.
    preface: usize,
    head: [u8; 9],
    have: usize,
    skip: usize,
    since: Instant,
    control: u64,
    heads: u64,
    most_heads: u64,
}

/// The kinds of frame `Guarded` counts.
const HEADERS: u8 = 1;
const PRIORITY: u8 = 2;
const RST_STREAM: u8 = 3;

impl<S> Guarded<S> {
    /// `stream`, on a connection that carries at most `most` streams: each has a head, and
    /// trailers or a reset make a second; some more are refused.
    fn new(stream: S, most: usize) -> Self {
        Self {
            stream,
            preface: 24,
            head: [0; 9],
            have: 0,
            skip: 0,
            since: Instant::now(),
            control: 0,
            heads: 0,
            most_heads: 2 * most as u64 + u64::from(MOST_AT_ONCE),
        }
    }

    /// Counts the frames that start in `bytes`, which came after all that came before.
    fn count(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            let passed = if self.preface > 0 {
                let passed = self.preface.min(bytes.len());
                self.preface -= passed;
                passed
            } else if self.skip > 0 {
                let passed = self.skip.min(bytes.len());
                self.skip -= passed;
                passed
            } else {
                let passed = (self.head.len() - self.have).min(bytes.len());
                self.head[self.have..self.have + passed].copy_from_slice(&bytes[..passed]);
                self.have += passed;
                if self.have == self.head.len() {
                    self.have = 0;
                    self.counted()?;
                }
                passed
            };
            bytes = &bytes[passed..];
        }
        Ok(())
    }

    /// Counts the frame whose head is whole.
    fn counted(&mut self) -> io::Result<()> {
        let [a, b, c, kind, ..] = self.head;
        self.skip = usize::from(a) << 16 | usize::from(b) << 8 | usize::from(c);
        match kind {
            HEADERS => self.heads += 1,
            PRIORITY | RST_STREAM => self.control += 1,
            _ => {}
        }
        let allowed = CONTROL_FRAMES + CONTROL_FRAMES_PER_SECOND * self.since.elapsed().as_secs();
        if self.control > allowed || self.heads > self.most_heads {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "more HTTP/2 resets, priorities or heads than a client needs",
            ));
        }
        Ok(())
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Guarded<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buffer.filled().len();
        let polled = Pin::new(&mut self.stream).poll_read(context, buffer);
        if let Poll::Ready(Ok(())) = polled {
            self.count(&buffer.filled()[before..])?;
        }
        polled
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Guarded<S> {
    fn poll_write(mut self: Pin<&mut Self>, context: &mut Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(context, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A frame's head and payload, as a client writes it.
    fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
        let mut frame = u32::try_from(payload.len()).unwrap().to_be_bytes()[1..].to_vec();
        frame.extend([kind, flags]);
        frame.extend(stream.to_be_bytes());
        frame.extend(payload);
        frame
    }

    #[test]
    fn resets_and_priorities_are_counted_however_frames_are_cut_and_a_flood_of_them_is_refused() {
        let preface = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
        let reset = frame(RST_STREAM, 0, 1, &[0, 0, 0, 8]);
        let mut honest = preface.clone();
        // Pings, settings and their acknowledgements, bodies (whose bytes look like a reset's
        // head) and window updates are not counted, however many.
        for _ in 0..1000 {
            honest.extend(
                [
                    &frame(6, 0, 0, &[7; 8])[..],
                    &frame(6, 1, 0, &[7; 8]),
                    &frame(4, 0, 0, &[]),
                    &frame(0, 0, 1, &[RST_STREAM; 100]),
                    &frame(8, 0, 0, &[0, 0, 1, 0]),
                ]
                .concat(),
            );
        }
        honest.extend(&reset);
        for cut in [1, 5, 9, 17, 4096] {
            let mut guarded = Guarded::new((), 10);
            for piece in honest.chunks(cut) {
                guarded.count(piece).unwrap();
            }
            assert_eq!(guarded.control, 1, "cut every {cut}");
        }
        let mut guarded = Guarded::new((), 10);
        guarded.count(&preface).unwrap();
        for sent in 1..=CONTROL_FRAMES {
            guarded.count(&reset).unwrap_or_else(|_| panic!("refused at {sent}"));
        }
        let error = guarded.count(&reset).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        // Each second the connection lasts allows some more.
        let mut guarded = Guarded::new((), 10);
        guarded.since -= std::time::Duration::from_secs(10);
        guarded.count(&preface).unwrap();
        for _ in 0..CONTROL_FRAMES + 10 * CONTROL_FRAMES_PER_SECOND {
            guarded.count(&reset).unwrap();
        }
        assert!(guarded.count(&frame(PRIORITY, 0, 1, &[0; 5])).is_err());
        // Heads: two for each stream a connection carries, and some refused.
        let mut guarded = Guarded::new((), 10);
        guarded.count(&preface).unwrap();
        let head = frame(HEADERS, 5, 1, &[0x82]);
        for _ in 0..20 + MOST_AT_ONCE {
            guarded.count(&head).unwrap();
        }
        assert!(guarded.count(&head).is_err());
    }
}
