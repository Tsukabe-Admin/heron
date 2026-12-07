//! The read path over HTTP/2, against a stand-in content network that speaks it.

use std::{collections::HashMap, future::poll_fn, sync::atomic::AtomicUsize};

use bytes::Bytes;
use h2::{Reason, RecvStream, SendStream, client::SendRequest, server::SendResponse};
use http::{HeaderMap, HeaderValue, Method, Request, Response, StatusCode, Version};
use tokio::{sync::Notify, task::JoinHandle};

use super::*;

/// How long the stand-in's answer to `/huge` is.
const HUGE: usize = 32 * 1024 * 1024;

/// A content network's server on 127.0.0.1 that many sites share, speaking HTTP/2 (and HTTP/1.1
/// to a client that offers only that). It answers each stream for the site its `:authority`
/// names, `page of allowed.test/path`, and these paths their own way: `/slow` after 300 ms;
/// `/echo` with the body and trailers it is sent, as they come; `/huge` with `HUGE` bytes;
/// `/sink` reads its body only after 500 ms, and answers how long it was; `/trailers` with
/// trailers; `/hints` with a 103 first, `/manyhints` with nine; `/reset` resets the stream;
/// `/hold` never answers, and notes the reset that ends it; `/bye` answers and then goes away
/// (`GOAWAY`, finishing the streams under way, and closes).
///
/// It keeps `method authority path` for each stream as it comes (`(no handshake)` for a TLS
/// connection that failed), the protocol each connection took, and counts its connections.
struct Network {
    address: SocketAddr,
    heard: Arc<Mutex<Vec<Vec<u8>>>>,
    connections: Arc<AtomicUsize>,
    protocols: Mutex<Vec<String>>,
    /// The trailers requests ended with, and the resets the site was told of, by path.
    trailers: Mutex<Vec<(String, HeaderMap)>>,
    resets: Mutex<Vec<(String, Reason)>>,
    /// How much of `/huge` it has handed to its connection, and how much of what was sent to
    /// `/sink` it has read.
    sent: AtomicUsize,
}

async fn network((certificate, key): (CertificateDer<'static>, PrivateKeyDer<'static>)) -> Arc<Network> {
    let mut config = rustls::ServerConfig::builder_with_provider(authority::crypto())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)
        .unwrap();
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let network = Arc::new(Network {
        address: listener.local_addr().unwrap(),
        heard: Arc::default(),
        connections: Arc::default(),
        protocols: Mutex::default(),
        trailers: Mutex::default(),
        resets: Mutex::default(),
        sent: AtomicUsize::new(0),
    });
    let serving = network.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            serving.connections.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(serving.clone().connection(acceptor.clone(), stream));
        }
    });
    network
}

impl Network {
    fn hear(&self, what: String) {
        lock(&self.heard).push(what.into_bytes());
    }

    async fn connection(self: Arc<Self>, acceptor: TlsAcceptor, stream: TcpStream) {
        let Ok(mut tls) = acceptor.accept(stream).await else {
            return self.hear("(no handshake)".to_owned());
        };
        let protocol = tls.get_ref().1.alpn_protocol().unwrap_or(b"none");
        let protocol = String::from_utf8_lossy(protocol).into_owned();
        lock(&self.protocols).push(protocol.clone());
        if protocol != "h2" {
            let mut buffer = Vec::new();
            while let Some((head, _)) = site_request(&mut tls, &mut buffer).await {
                let host = head.lines().find_map(|line| line.strip_prefix("host:"));
                let host = host.unwrap_or("").trim().to_owned();
                let path = head.split(' ').nth(1).unwrap_or("/").to_owned();
                self.hear(format!("GET {host} {path} over {protocol}"));
                let page = format!("page of {host}{path}");
                let answer = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{page}", page.len());
                let _ = tls.write_all(answer.as_bytes()).await;
            }
            return;
        }
        let Ok(mut connection) = h2::server::handshake(tls).await else {
            return;
        };
        let bye = Arc::new(Notify::new());
        let mut going = false;
        loop {
            tokio::select! {
                next = connection.accept() => {
                    let Some(Ok((request, respond))) = next else { break };
                    tokio::spawn(self.clone().answer(request, respond, bye.clone()));
                }
                () = bye.notified(), if !going => {
                    connection.graceful_shutdown();
                    going = true;
                }
            }
        }
    }

    async fn answer(self: Arc<Self>, request: Request<RecvStream>, mut respond: SendResponse<Bytes>, bye: Arc<Notify>) {
        let authority = request.uri().authority().map_or("", |authority| authority.as_str());
        let path = request
            .uri()
            .path_and_query()
            .map_or("", |path| path.as_str())
            .to_owned();
        self.hear(format!("{} {authority} {path}", request.method()));
        let page = format!("page of {authority}{path}");
        let (_, mut body) = request.into_parts();
        let ok = || Response::builder().status(200).body(()).unwrap();
        match path.split('?').next().unwrap_or_default() {
            "/echo" => {
                let mut back = respond.send_response(ok(), false).unwrap();
                while let Some(Ok(chunk)) = body.data().await {
                    let length = chunk.len();
                    send_all(&mut back, chunk).await;
                    let _ = body.flow_control().release_capacity(length);
                }
                let trailers = body.trailers().await.unwrap().unwrap_or_default();
                lock(&self.trailers).push((path, trailers.clone()));
                let _ = back.send_trailers(trailers);
            }
            "/huge" => {
                let mut back = respond.send_response(ok(), false).unwrap();
                for start in (0..HUGE).step_by(16 * 1024) {
                    let piece: Vec<u8> = (start..start + 16 * 1024).map(big_byte).collect();
                    send_all(&mut back, Bytes::from(piece)).await;
                    self.sent.fetch_add(16 * 1024, Ordering::SeqCst);
                }
                let _ = back.send_data(Bytes::new(), true);
            }
            "/sink" => {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let (read, _) = read_all(&mut body).await.unwrap();
                let told = format!("{} bytes, {}", read.len(), read == upload_body(read.len()));
                let mut back = respond.send_response(ok(), false).unwrap();
                let _ = back.send_data(Bytes::from(told), true);
            }
            "/trailers" => {
                let mut back = respond.send_response(ok(), false).unwrap();
                let _ = back.send_data(Bytes::from(page), false);
                let mut trailers = HeaderMap::new();
                trailers.insert("x-trail", HeaderValue::from_static("1"));
                let _ = back.send_trailers(trailers);
            }
            "/reset" => respond.send_reset(Reason::ENHANCE_YOUR_CALM),
            "/hints" | "/manyhints" => {
                let many = if path == "/manyhints" { 9 } else { 1 };
                for _ in 0..many {
                    let hints = Response::builder().status(103).header("link", "</a.css>; rel=preload");
                    respond.send_informational(hints.body(()).unwrap()).unwrap();
                }
                let mut back = respond.send_response(ok(), false).unwrap();
                let _ = back.send_data(Bytes::from(page), true);
            }
            "/hold" => {
                let reset = poll_fn(|context| respond.poll_reset(context)).await;
                lock(&self.resets).push((path, reset.unwrap_or(Reason::NO_ERROR)));
            }
            slow_or_not => {
                if slow_or_not == "/slow" {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                let _ = read_all(&mut body).await;
                let mut back = respond.send_response(ok(), false).unwrap();
                let _ = back.send_data(Bytes::from(page), true);
                if slow_or_not == "/bye" {
                    bye.notify_one();
                }
            }
        }
    }
}

/// Sends `data` on `stream` as room for it comes.
async fn send_all(stream: &mut SendStream<Bytes>, mut data: Bytes) {
    while !data.is_empty() {
        if stream.capacity() == 0 {
            stream.reserve_capacity(data.len());
            match poll_fn(|context| stream.poll_capacity(context)).await {
                Some(Ok(_)) => continue,
                _ => return,
            }
        }
        let piece = data.split_to(stream.capacity().min(data.len()));
        if stream.send_data(piece, false).is_err() {
            return;
        }
    }
}

/// A body and its trailers, read whole, its room given back as it comes.
async fn read_all(body: &mut RecvStream) -> Result<(Vec<u8>, Option<HeaderMap>), h2::Error> {
    let mut read = Vec::new();
    while let Some(chunk) = body.data().await {
        let chunk = chunk?;
        body.flow_control().release_capacity(chunk.len())?;
        read.extend_from_slice(&chunk);
    }
    Ok((read, body.trailers().await?))
}

/// What the tests upload: `length` bytes that differ from place to place.
fn upload_body(length: usize) -> Vec<u8> {
    (0..length).map(|at| big_byte(at * 7)).collect()
}

/// The filter with the rules `rules`, keeping connections as `keeping` says, a sandbox whose
/// HTTPS is read, and every site at one stand-in that speaks HTTP/2, whose certificate is for
/// `names`.
async fn reading_h2_with(keeping: Keeping, rules: &str, names: &[&str]) -> (Running, Arc<Network>) {
    let network = network(site_certificate(&SITES_ROOT, names, false)).await;
    let mut filter = running_keeping(rules, |_| None, (network.address, network.heard.clone()), keeping).await;
    filter.connections = network.connections.clone();
    *lock(&filter.stand_in.https) = Https::Read;
    (filter, network)
}

async fn reading_h2() -> (Running, Arc<Network>) {
    reading_h2_with(TEST_KEEPING, &quick(0), &["allowed.test", "other.test"]).await
}

/// Connections kept long enough that a test sees them end only for what it does, not for their
/// idle time.
const LONG_KEEPING: Keeping = Keeping {
    idle: Duration::from_secs(30),
    ..TEST_KEEPING
};

async fn reading_h2_long() -> (Running, Arc<Network>) {
    reading_h2_with(LONG_KEEPING, &quick(0), &["allowed.test", "other.test"]).await
}

/// A sandbox's HTTP/2 client on one connection through the filter for `name`, offering HTTP/2
/// and HTTP/1.1 as most do; and the task that drives its connection, which ends with it.
async fn h2_to(filter: &Running, name: &str) -> (SendRequest<Bytes>, JoinHandle<()>) {
    let tls = tls_to(filter.tls, name, &filter.authority, &[b"h2", b"http/1.1"])
        .await
        .unwrap();
    assert_eq!(tls.get_ref().1.alpn_protocol(), Some(&b"h2"[..]), "HTTP/2 both ways");
    let (send, connection) = h2::client::handshake(tls).await.unwrap();
    let driving = tokio::spawn(async move {
        let _ = connection.await;
    });
    (send, driving)
}

/// A whole answer.
struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
    trailers: Option<HeaderMap>,
}

impl Answer {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

fn get_h2(target: &str) -> Request<()> {
    Request::get(format!("https://{target}")).body(()).unwrap()
}

/// Sends `request` with no body on `send` and reads its whole answer.
async fn fetch(send: &SendRequest<Bytes>, request: Request<()>) -> Result<Answer, h2::Error> {
    let mut ready = send.clone().ready().await?;
    let (answer, _) = ready.send_request(request, true)?;
    whole(answer).await
}

async fn whole(answer: h2::client::ResponseFuture) -> Result<Answer, h2::Error> {
    let (parts, mut body) = answer.await?.into_parts();
    let (body, trailers) = read_all(&mut body).await?;
    Ok(Answer {
        status: parts.status,
        headers: parts.headers,
        body,
        trailers,
    })
}

/// Waits until `done` holds, five seconds at most.
async fn until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{what} did not happen");
}

#[tokio::test]
async fn http2_streams_share_one_connection_to_the_site_and_each_gets_its_own_answer() {
    let (filter, network) = reading_h2().await;
    let (send, _) = h2_to(&filter, "allowed.test").await;
    let asking = (0..20).map(|number| {
        let send = send.clone();
        tokio::spawn(async move { fetch(&send, get_h2(&format!("allowed.test/{number}"))).await })
    });
    for (number, answer) in asking.enumerate() {
        let answer = answer.await.unwrap().unwrap();
        assert_eq!(answer.status, StatusCode::OK);
        assert_eq!(answer.text(), format!("page of allowed.test/{number}"));
    }
    let mut asked = asked(&filter);
    asked.sort();
    let mut sent: Vec<String> = (0..20).map(|number| format!("GET allowed.test /{number}")).collect();
    sent.sort();
    assert_eq!(asked, sent, "each once, as it came");
    assert_eq!(filter.connections.load(Ordering::SeqCst), 1, "all over one connection");
    assert_eq!(*lock(&network.protocols), ["h2"]);
    let reached: Vec<Value> = log(&filter.place.log)
        .into_iter()
        .filter(|event| event["event"] == "site")
        .collect();
    assert_eq!(reached.len(), 1, "logged once: {reached:?}");
    assert_eq!(reached[0]["verdict"], "allowed");
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

#[tokio::test]
async fn bodies_pass_both_ways_in_flow_control_and_a_slow_reader_holds_the_sender_back() {
    // Kept while the test looks at what came: a connection quiet for its idle time ends.
    let (filter, network) = reading_h2_long().await;
    let (send, _) = h2_to(&filter, "allowed.test").await;
    // A large answer the sandbox does not read for a while: the site gets only so far.
    let mut ready = send.clone().ready().await.unwrap();
    let (answer, _) = ready.send_request(get_h2("allowed.test/huge"), true).unwrap();
    let (_, mut body) = answer.await.unwrap().into_parts();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let sent = network.sent.load(Ordering::SeqCst);
    assert!(
        sent < 8 * 1024 * 1024,
        "the site sent {sent} bytes to a sandbox that read none"
    );
    let (read, _) = read_all(&mut body).await.unwrap();
    assert_eq!(read.len(), HUGE);
    assert!(
        read.iter().enumerate().all(|(at, byte)| *byte == big_byte(at)),
        "it came whole"
    );
    // A large upload to a site that does not read it for a while: the sandbox gets only so far.
    let mut ready = send.clone().ready().await.unwrap();
    let post = |path: &str| Request::post(format!("https://allowed.test{path}")).body(()).unwrap();
    let (answer, mut upload) = ready.send_request(post("/sink"), false).unwrap();
    let length = 16 * 1024 * 1024;
    let progress = Arc::new(AtomicUsize::new(0));
    let uploading = tokio::spawn({
        let progress = progress.clone();
        async move {
            let mut rest = Bytes::from(upload_body(length));
            while !rest.is_empty() {
                let piece = rest.split_to(rest.len().min(64 * 1024));
                progress.fetch_add(piece.len(), Ordering::SeqCst);
                send_all(&mut upload, piece).await;
            }
            upload.send_data(Bytes::new(), true).unwrap();
        }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let taken = progress.load(Ordering::SeqCst);
    assert!(
        taken < 4 * 1024 * 1024,
        "the sandbox sent {taken} bytes to a site that read none"
    );
    let answer = whole(answer).await.unwrap();
    uploading.await.unwrap();
    assert_eq!(answer.text(), format!("{length} bytes, true"));
    // Both ways at once, with trailers each way.
    let mut ready = send.clone().ready().await.unwrap();
    let (answer, mut upload) = ready.send_request(post("/echo"), false).unwrap();
    let sending = tokio::spawn(async move {
        send_all(&mut upload, Bytes::from(upload_body(4 * 1024 * 1024))).await;
        let mut trailers = HeaderMap::new();
        trailers.insert("x-asked", HeaderValue::from_static("yes"));
        upload.send_trailers(trailers).unwrap();
    });
    let answer = whole(answer).await.unwrap();
    sending.await.unwrap();
    assert!(answer.body == upload_body(4 * 1024 * 1024), "the body came back whole");
    assert_eq!(
        answer.trailers.unwrap()["x-asked"],
        "yes",
        "the request's trailers went on and back"
    );
    assert_eq!(lock(&network.trailers)[0].1["x-asked"], "yes");
    let answer = fetch(&send, get_h2("allowed.test/trailers")).await.unwrap();
    assert_eq!(answer.text(), "page of allowed.test/trailers");
    assert_eq!(answer.trailers.unwrap()["x-trail"], "1", "the answer's trailers");
    assert_eq!(filter.connections.load(Ordering::SeqCst), 1);
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

#[tokio::test]
async fn an_interim_answer_passes_before_the_answer() {
    let (filter, _network) = reading_h2().await;
    let (send, _) = h2_to(&filter, "allowed.test").await;
    let mut ready = send.clone().ready().await.unwrap();
    let (mut answer, _) = ready.send_request(get_h2("allowed.test/hints"), true).unwrap();
    let hint = poll_fn(|context| answer.poll_informational(context)).await;
    let hint = hint.unwrap().unwrap();
    assert_eq!(hint.status(), StatusCode::EARLY_HINTS);
    assert_eq!(hint.headers()["link"], "</a.css>; rel=preload");
    assert_eq!(whole(answer).await.unwrap().text(), "page of allowed.test/hints");
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

#[tokio::test]
async fn a_reset_from_either_end_reaches_the_other() {
    let (filter, network) = reading_h2().await;
    let (send, _) = h2_to(&filter, "allowed.test").await;
    let error = fetch(&send, get_h2("allowed.test/reset")).await.err().unwrap();
    assert_eq!(error.reason(), Some(Reason::ENHANCE_YOUR_CALM), "{error}");
    let mut ready = send.clone().ready().await.unwrap();
    let (answer, mut request) = ready.send_request(get_h2("allowed.test/hold"), false).unwrap();
    until("the site hearing /hold", || asked(&filter).len() == 2).await;
    request.send_reset(Reason::INADEQUATE_SECURITY);
    until("the site hearing of the reset", || !lock(&network.resets).is_empty()).await;
    assert_eq!(
        *lock(&network.resets),
        [("/hold".to_owned(), Reason::INADEQUATE_SECURITY)]
    );
    assert!(answer.await.is_err());
    // The connection carries on.
    let answer = fetch(&send, get_h2("allowed.test/after")).await.unwrap();
    assert_eq!(answer.text(), "page of allowed.test/after");
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

#[tokio::test]
async fn a_stream_for_another_site_port_or_scheme_or_a_connect_is_refused_and_never_reaches_the_site() {
    let (filter, _network) = reading_h2_long().await;
    let with = |request: Request<()>, name: &str, value: &str| {
        let (mut parts, ()) = request.into_parts();
        parts
            .headers
            .insert(name.parse::<http::HeaderName>().unwrap(), value.parse().unwrap());
        Request::from_parts(parts, ())
    };
    let mut only_host = with(Request::get("/").body(()).unwrap(), "host", "allowed.test");
    *only_host.version_mut() = Version::HTTP_11;
    let refused = [
        (get_h2("other.test/"), "other.test", "other-site"),
        (get_h2("allowed.test:8443/"), "allowed.test", "other-site"),
        (get_h2("user@allowed.test/"), "(no name)", "other-site"),
        (
            with(get_h2("allowed.test/"), "host", "other.test"),
            "other.test",
            "other-site",
        ),
        (
            with(get_h2("allowed.test/"), "host", "allowed.test:444"),
            "allowed.test",
            "other-site",
        ),
        (
            Request::get("http://allowed.test/").body(()).unwrap(),
            "allowed.test",
            "other-site",
        ),
        (
            Request::builder()
                .method(Method::CONNECT)
                .uri("allowed.test:443")
                .body(())
                .unwrap(),
            "allowed.test",
            "other-site",
        ),
        (only_host, "(no name)", "no-name"),
    ];
    for (request, name, why) in refused {
        let shown = format!("{} {}", request.method(), request.uri());
        let (send, driving) = h2_to(&filter, "allowed.test").await;
        let answer = fetch(&send, request).await.unwrap();
        assert_eq!(answer.status, StatusCode::FORBIDDEN, "{shown}");
        assert_eq!(answer.headers["x-heron-blocked"], why, "{shown}");
        let why = match why {
            "no-name" => Why::NoName,
            _ => Why::OtherSite,
        };
        assert_eq!(answer.text(), why.page(name, false), "{shown}");
        // And the connection ends there.
        tokio::time::timeout(Duration::from_secs(5), driving)
            .await
            .unwrap()
            .unwrap();
    }
    let other_site = |host: &str| (host.to_owned(), 443, "other-site".to_owned());
    assert_eq!(
        blocked_in(&filter),
        [
            other_site("other.test"),
            other_site("allowed.test"),
            other_site("(no name)")
        ],
        "each site, port and verdict logged once"
    );
    let tried = filter.filter.blocked_since(SANDBOX, 0);
    let nameless = tried["blocked"]
        .as_array()
        .unwrap()
        .iter()
        .find(|site| site["host"] == "(no name)");
    assert_eq!(nameless.unwrap()["tries"], 2);
    assert_eq!(nameless.unwrap()["why"], "no-name", "as the last try was told");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        asked(&filter).is_empty(),
        "the site heard nothing: {:?}",
        asked(&filter)
    );
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

/// A path that names a site of its own, `https://other.test/`, is no path: the stream is reset
/// as malformed before the filter sees it, and the site hears nothing.
#[tokio::test]
async fn a_path_that_names_a_site_of_its_own_is_reset_and_never_reaches_the_site() {
    let (filter, _network) = reading_h2().await;
    let mut block = vec![0x82, 0x87, 0x04, 19];
    block.extend(b"https://other.test/");
    block.extend([0x01, 12]);
    block.extend(b"allowed.test");
    let kinds = flood(&filter, frame(1, 0x5, 1, &block)).await;
    assert_eq!(kinds.get(&3), Some(&1), "reset: {kinds:?}");
    assert_eq!(kinds.get(&1), None, "and not answered");
    // A path that starts with a query, `*` for another method than `OPTIONS`, and two `host`
    // fields, each read some way by some server, are refused by the filter.
    let mut two_hosts = get_frame_to(1, "allowed.test", "/");
    let mut fields = Vec::new();
    for _ in 0..2 {
        fields.extend([0x0f, 0x17, 12]);
        fields.extend(b"allowed.test");
    }
    two_hosts[2] += u8::try_from(fields.len()).unwrap();
    two_hosts.extend(fields);
    for refused in [
        get_frame_to(1, "allowed.test", "?x"),
        get_frame_to(1, "allowed.test", "*"),
        two_hosts,
    ] {
        let kinds = flood(&filter, refused).await;
        assert_eq!(kinds.get(&1), Some(&1), "answered: {kinds:?}");
    }
    let tried = filter.filter.blocked_since(SANDBOX, 0);
    let refused: Vec<(String, String)> = tried["blocked"]
        .as_array()
        .unwrap()
        .iter()
        .map(|site| {
            (
                site["host"].as_str().unwrap().to_owned(),
                site["why"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        refused,
        [
            ("allowed.test".to_owned(), "other-site".to_owned()),
            ("(no name)".to_owned(), "no-name".to_owned())
        ]
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        asked(&filter).is_empty(),
        "the site heard nothing: {:?}",
        asked(&filter)
    );
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

/// A ClientHello whose server name extension lists `names`, each of its kind (`0`, a host
/// name), and nothing else of note.
fn hello_naming(names: &[(u8, &str)]) -> Vec<u8> {
    let mut list = Vec::new();
    for (kind, name) in names {
        list.push(*kind);
        list.extend(u16::try_from(name.len()).unwrap().to_be_bytes());
        list.extend(name.as_bytes());
    }
    let mut body = u16::try_from(list.len()).unwrap().to_be_bytes().to_vec();
    body.extend(list);
    let mut extensions = vec![0, 0];
    extensions.extend(u16::try_from(body.len()).unwrap().to_be_bytes());
    extensions.extend(body);
    let mut hello = vec![3, 3];
    hello.extend([7; 32]);
    hello.extend([0]);
    hello.extend([0, 4, 0x13, 0x01, 0x13, 0x02]);
    hello.extend([1, 0]);
    hello.extend(u16::try_from(extensions.len()).unwrap().to_be_bytes());
    hello.extend(extensions);
    let mut handshake = vec![1, 0];
    handshake.extend(u16::try_from(hello.len()).unwrap().to_be_bytes());
    handshake.extend(hello);
    let mut record = vec![0x16, 3, 1];
    record.extend(u16::try_from(handshake.len()).unwrap().to_be_bytes());
    record.extend(handshake);
    record
}

/// The certificate, the sessions and the site all go by one name: a hello whose name could be
/// read two ways (the filter reads on past a name of a kind it does not know to `allowed.test`;
/// rustls stops there) gets no handshake, only an alert, and the site is not reached.
#[tokio::test]
async fn a_hello_whose_name_could_be_read_two_ways_gets_no_handshake() {
    let (filter, _network) = reading_h2().await;
    let two_ways = hello_naming(&[(1, "x"), (0, "allowed.test")]);
    assert_eq!(server_name(&two_ways), Sniffed::Name("allowed.test".into()));
    let back = exchange(filter.tls, &two_ways).await;
    assert_eq!(back.first(), Some(&0x15), "an alert: {back:?}");
    assert!(!back.contains(&0x16), "no handshake: {back:?}");
    assert_eq!(filter.connections.load(Ordering::SeqCst), 0, "the site was not reached");
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

/// The fifth stream, for another site, comes while four honest ones are under way: it is
/// refused and goes nowhere, the four (each checked as it came) get their answers, and the
/// connection then ends: a stream sent after the refusal goes nowhere either.
#[tokio::test]
async fn a_refused_fifth_stream_ends_the_connection_and_the_four_under_way_finish() {
    let (filter, _network) = reading_h2_long().await;
    let (send, driving) = h2_to(&filter, "allowed.test").await;
    let honest: Vec<_> = (0..4)
        .map(|number| {
            let send = send.clone();
            tokio::spawn(async move { fetch(&send, get_h2(&format!("allowed.test/slow?{number}"))).await })
        })
        .collect();
    until("the four reaching the site", || asked(&filter).len() == 4).await;
    let refused = fetch(&send, get_h2("other.test/")).await.unwrap();
    assert_eq!(refused.status, StatusCode::FORBIDDEN);
    assert_eq!(refused.headers["x-heron-blocked"], "other-site");
    let after = fetch(&send, get_h2("allowed.test/after")).await;
    assert!(after.is_err(), "nothing passes after the refusal");
    for (number, answer) in honest.into_iter().enumerate() {
        let answer = answer.await.unwrap().unwrap();
        assert_eq!(answer.text(), format!("page of allowed.test/slow?{number}"));
    }
    tokio::time::timeout(Duration::from_secs(5), driving)
        .await
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut asked = asked(&filter);
    asked.sort();
    let sent: Vec<String> = (0..4)
        .map(|number| format!("GET allowed.test /slow?{number}"))
        .collect();
    assert_eq!(asked, sent, "only the four reached the site");
    assert_eq!(
        blocked_in(&filter),
        [("other.test".to_owned(), 443, "other-site".to_owned())]
    );
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

/// Each connection speaks one protocol both ways: a site that speaks HTTP/1.1 alone has the
/// sandbox answered HTTP/1.1, whatever it offered, and a sandbox that offers HTTP/1.1 alone
/// has the site spoken to in HTTP/1.1.
#[tokio::test]
async fn the_sandbox_and_the_site_are_spoken_to_in_the_same_protocol() {
    let filter = reading().await;
    let tls = tls_to(filter.tls, "allowed.test", &filter.authority, &[b"h2", b"http/1.1"]).await;
    let mut tls = tls.unwrap();
    assert_eq!(tls.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
    tls.write_all(&get("allowed.test")).await.unwrap();
    tls.flush().await.unwrap();
    let mut back = vec![0; 1024];
    let got = tls.read(&mut back).await.unwrap();
    assert!(back[..got].ends_with(b"\r\n\r\npage of allowed.test"));
    std::fs::remove_dir_all(&filter.dir).unwrap();

    let (filter, network) = reading_h2().await;
    let mut tls = tls_to(filter.tls, "allowed.test", &filter.authority, &[b"http/1.1"])
        .await
        .unwrap();
    assert_eq!(tls.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
    tls.write_all(&get("allowed.test")).await.unwrap();
    tls.flush().await.unwrap();
    let got = tls.read(&mut back).await.unwrap();
    assert!(back[..got].ends_with(b"\r\n\r\npage of allowed.test/"));
    assert_eq!(*lock(&network.protocols), ["http/1.1"]);
    assert_eq!(asked(&filter), ["GET allowed.test / over http/1.1"]);
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

#[tokio::test]
async fn a_site_that_goes_away_between_streams_is_reached_again_and_nothing_is_sent_twice() {
    let (filter, network) = reading_h2().await;
    let (send, _) = h2_to(&filter, "allowed.test").await;
    assert_eq!(
        fetch(&send, get_h2("allowed.test/bye")).await.unwrap().text(),
        "page of allowed.test/bye"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    let answer = fetch(&send, get_h2("allowed.test/next")).await.unwrap();
    assert_eq!(answer.text(), "page of allowed.test/next");
    assert_eq!(filter.connections.load(Ordering::SeqCst), 2, "a new connection for it");
    assert_eq!(*lock(&network.protocols), ["h2", "h2"]);
    assert_eq!(
        asked(&filter),
        ["GET allowed.test /bye", "GET allowed.test /next"],
        "each once"
    );
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

#[tokio::test]
async fn a_site_reached_again_over_http2_is_refused_when_its_name_now_leads_to_a_private_address() {
    let (filter, _network) = reading_h2_long().await;
    let private = TcpListener::bind((STANDS_FOR_PRIVATE, 0)).await.unwrap();
    let (send, driving) = h2_to(&filter, "allowed.test").await;
    fetch(&send, get_h2("allowed.test/bye")).await.unwrap();
    *lock(&filter.stand_in.moved) = Some(private.local_addr().unwrap());
    tokio::time::sleep(Duration::from_millis(100)).await;
    let answer = fetch(&send, get_h2("allowed.test/next")).await.unwrap();
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert_eq!(answer.headers["x-heron-blocked"], "private-address");
    tokio::time::timeout(Duration::from_secs(5), driving)
        .await
        .unwrap()
        .unwrap();
    let dialled = tokio::time::timeout(Duration::from_millis(300), private.accept()).await;
    assert!(dialled.is_err(), "nothing reached the private address");
    assert_eq!(asked(&filter), ["GET allowed.test /bye"]);
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

/// A frame's head and payload, as a client writes it.
fn frame(kind: u8, flags: u8, stream: u32, payload: &[u8]) -> Vec<u8> {
    let mut frame = u32::try_from(payload.len()).unwrap().to_be_bytes()[1..].to_vec();
    frame.extend([kind, flags]);
    frame.extend(stream.to_be_bytes());
    frame.extend(payload);
    frame
}

/// `GET https://allowed.test/` on `stream`, with no body: its head in HPACK, every field
/// written out.
fn get_frame(stream: u32) -> Vec<u8> {
    get_frame_to(stream, "allowed.test", "/")
}

/// `GET https://{authority}{path}` on `stream`, likewise.
fn get_frame_to(stream: u32, authority: &str, path: &str) -> Vec<u8> {
    let mut block = vec![0x82, 0x87, 0x04, u8::try_from(path.len()).unwrap()];
    block.extend(path.as_bytes());
    block.extend([0x01, u8::try_from(authority.len()).unwrap()]);
    block.extend(authority.as_bytes());
    frame(1, 0x5, stream, &block)
}

/// Writes `frames`, after the preface and settings, on a new HTTP/2 connection through the
/// filter for `allowed.test`, reading all that comes back meanwhile. Gives back how many frames
/// of each kind came before the filter ended the connection, which it must within 10 seconds.
async fn flood(filter: &Running, frames: Vec<u8>) -> HashMap<u8, usize> {
    in_packets(filter, vec![frames], Duration::ZERO).await
}

/// The same, writing each of `packets` `gap` after the one before.
async fn in_packets(filter: &Running, packets: Vec<Vec<u8>>, gap: Duration) -> HashMap<u8, usize> {
    let tls = tls_to(filter.tls, "allowed.test", &filter.authority, &[b"h2"])
        .await
        .unwrap();
    let (mut from, mut to) = tokio::io::split(tls);
    let reading = tokio::spawn(async move {
        let mut kinds = HashMap::new();
        let mut buffer = Vec::new();
        let mut chunk = vec![0u8; 64 * 1024];
        while let Ok(got @ 1..) = from.read(&mut chunk).await {
            buffer.extend_from_slice(&chunk[..got]);
            while buffer.len() >= 9 {
                let length = usize::from(buffer[0]) << 16 | usize::from(buffer[1]) << 8 | usize::from(buffer[2]);
                if buffer.len() < 9 + length {
                    break;
                }
                *kinds.entry(buffer[3]).or_insert(0) += 1;
                buffer.drain(..9 + length);
            }
        }
        kinds
    });
    let mut bytes = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
    bytes.extend(frame(4, 0, 0, &[]));
    for (number, packet) in packets.into_iter().enumerate() {
        if number > 0 {
            tokio::time::sleep(gap).await;
        }
        bytes.extend(packet);
        let _ = to.write_all(&bytes).await;
        let _ = to.flush().await;
        bytes.clear();
    }
    tokio::time::timeout(Duration::from_secs(10), reading)
        .await
        .expect("the filter ended the connection")
        .unwrap()
}

#[tokio::test]
async fn floods_of_resets_or_streams_end_the_connection_within_bounds() {
    let (filter, _network) = reading_h2_with(
        Keeping {
            idle: Duration::from_secs(30),
            most: 50,
            ..TEST_KEEPING
        },
        &quick(0),
        &["allowed.test"],
    )
    .await;
    // Opened and reset at once, again and again.
    let resets: Vec<u8> = (0..10_000u32)
        .flat_map(|n| [get_frame(2 * n + 1), frame(3, 0, 2 * n + 1, &8u32.to_be_bytes())].concat())
        .collect();
    flood(&filter, resets).await;
    let reached = asked(&filter).len();
    assert!(reached <= 50, "{reached} of 10,000 reset streams reached the site");
    // Opened and never reset: at most `most` reach the site.
    let streams: Vec<u8> = (0..10_000u32).flat_map(|n| get_frame(2 * n + 1)).collect();
    flood(&filter, streams).await;
    let reached = asked(&filter).len();
    assert!(reached <= 100, "{reached} streams reached the site");
    std::fs::remove_dir_all(&filter.dir).unwrap();
    // Opened, taken, and only then reset, one after another: the h2 crate counts no reset of a
    // stream it handed over; the filter ends the connection past `CONTROL_FRAMES` of them,
    // well before the most streams a connection carries.
    let (filter, _network) = reading_h2_long().await;
    let paced: Vec<Vec<u8>> = (0..300u32)
        .flat_map(|n| [get_frame(2 * n + 1), frame(3, 0, 2 * n + 1, &8u32.to_be_bytes())])
        .collect();
    in_packets(&filter, paced, Duration::from_millis(1)).await;
    let reached = asked(&filter).len();
    assert!(reached <= 210, "{reached} of 300 reset streams reached the site");
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

/// Pings and settings are answered one for one, the next read only once the last answer is
/// written: a flood of them goes as fast as the sandbox reads, and a connection that carries
/// nothing else ends at its idle time, read or not.
#[tokio::test]
async fn pings_and_settings_are_answered_one_for_one_and_a_connection_of_nothing_else_ends_when_idle() {
    let (filter, _network) = reading_h2().await;
    for (kind, payload) in [(6, &[7u8; 8][..]), (4, &[])] {
        let sent = Instant::now();
        let flooding: Vec<u8> = (0..10_000).flat_map(|_| frame(kind, 0, 0, payload)).collect();
        let kinds = flood(&filter, flooding).await;
        // And the filter's own settings and their acknowledgement, and its ping as it ends.
        let answered = kinds.get(&kind).copied().unwrap_or(0);
        assert!((1..=10_002).contains(&answered), "{answered} of 10,000 answered");
        assert!(sent.elapsed() < Duration::from_secs(5), "ended in {:?}", sent.elapsed());
    }
    // Pings sent on and on, their answers never read: the filter reads no more of them, and
    // ends the connection.
    let tls = tls_to(filter.tls, "allowed.test", &filter.authority, &[b"h2"])
        .await
        .unwrap();
    let (unread, mut to) = tokio::io::split(tls);
    let sent = Instant::now();
    let pings: Vec<u8> = (0..1000).flat_map(|_| frame(6, 0, 0, &[7; 8])).collect();
    let flooding = async {
        let mut start = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
        start.extend(frame(4, 0, 0, &[]));
        to.write_all(&start).await?;
        loop {
            to.write_all(&pings).await?;
        }
    };
    let ended: io::Result<()> = tokio::time::timeout(Duration::from_secs(10), flooding).await.unwrap();
    assert!(ended.is_err());
    assert!(sent.elapsed() < Duration::from_secs(5), "ended in {:?}", sent.elapsed());
    drop(unread);
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

/// A client that measures its bandwidth as grpc-go's does: a ping whenever data comes and none
/// is waiting for its answer. Hundreds of them, and its download comes whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_that_pings_whenever_data_comes_gets_its_whole_download() {
    let (filter, _network) = reading_h2_long().await;
    let tls = tls_to(filter.tls, "allowed.test", &filter.authority, &[b"h2"])
        .await
        .unwrap();
    let (send, mut connection) = h2::client::Builder::new()
        .initial_window_size(4 * 1024 * 1024)
        .initial_connection_window_size(8 * 1024 * 1024)
        .handshake::<_, Bytes>(tls)
        .await
        .unwrap();
    let mut pong = connection.ping_pong().unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let data_came = Arc::new(Notify::new());
    let pings = Arc::new(AtomicUsize::new(0));
    let pinging = tokio::spawn({
        let (data_came, pings) = (data_came.clone(), pings.clone());
        async move {
            loop {
                data_came.notified().await;
                if pong.ping(h2::Ping::opaque()).await.is_err() {
                    return;
                }
                pings.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    let mut ready = send.clone().ready().await.unwrap();
    let (answer, _) = ready.send_request(get_h2("allowed.test/huge"), true).unwrap();
    let (_, mut body) = answer.await.unwrap().into_parts();
    let mut read = 0;
    while let Some(chunk) = body.data().await {
        let chunk = chunk.unwrap();
        read += chunk.len();
        body.flow_control().release_capacity(chunk.len()).unwrap();
        data_came.notify_one();
    }
    pinging.abort();
    let pinged = pings.load(Ordering::SeqCst);
    assert_eq!(read, HUGE, "after {pinged} pings");
    assert!(pinged > 100, "{pinged} pings answered: as many as a flood once counted");
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

#[tokio::test]
async fn an_http2_connection_ends_when_idle_or_after_its_most_streams() {
    let (filter, _network) = reading_h2().await;
    let (send, driving) = h2_to(&filter, "allowed.test").await;
    fetch(&send, get_h2("allowed.test/")).await.unwrap();
    let answered = Instant::now();
    tokio::time::timeout(Duration::from_secs(5), driving)
        .await
        .unwrap()
        .unwrap();
    assert!(
        answered.elapsed() >= TEST_KEEPING.idle - Duration::from_millis(20),
        "ended once idle"
    );
    std::fs::remove_dir_all(&filter.dir).unwrap();

    let (filter, _network) = reading_h2_with(
        Keeping {
            most: 3,
            ..TEST_KEEPING
        },
        &quick(0),
        &["allowed.test"],
    )
    .await;
    let (send, driving) = h2_to(&filter, "allowed.test").await;
    for path in ["/1", "/2", "/3"] {
        let answer = fetch(&send, get_h2(&format!("allowed.test{path}"))).await.unwrap();
        assert_eq!(answer.text(), format!("page of allowed.test{path}"));
    }
    assert!(fetch(&send, get_h2("allowed.test/4")).await.is_err(), "no fourth");
    tokio::time::timeout(Duration::from_secs(5), driving)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(asked(&filter).len(), 3);
    // Five sent at once: the three first pass, and those after them find the connection ending.
    let five: Vec<u8> = (0..5u32)
        .flat_map(|n| get_frame_to(2 * n + 1, "allowed.test", &format!("/c{n}")))
        .collect();
    flood(&filter, five).await;
    let mut asked = asked(&filter).split_off(3);
    asked.sort();
    assert_eq!(
        asked,
        ["GET allowed.test /c0", "GET allowed.test /c1", "GET allowed.test /c2"]
    );
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

#[tokio::test]
async fn rules_changed_while_an_http2_connection_is_open_apply_to_its_next_stream() {
    let (filter, _network) = reading_h2_long().await;
    let (send, driving) = h2_to(&filter, "allowed.test").await;
    fetch(&send, get_h2("allowed.test/")).await.unwrap();
    let never = quick(0).replace("never         = []", "never         = [\"allowed.test\"]");
    std::fs::write(filter.dir.join("rules.toml"), never).unwrap();
    let answer = fetch(&send, get_h2("allowed.test/then")).await.unwrap();
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    assert_eq!(answer.headers["x-heron-blocked"], "rule");
    tokio::time::timeout(Duration::from_secs(5), driving)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(asked(&filter).len(), 1, "the second never reached the site");
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

/// Answers "allow for this sandbox" to the one question that comes in `filter`.
async fn allow_when_asked(filter: &Running) {
    let question = loop {
        if let [one] = &asks::open_questions(&filter.place.dir)[..] {
            break one.clone();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    answer(&filter.place.dir, &question.id, "allow-sandbox").await.unwrap();
}

/// A TLS connection through `filter` for `asked.test`, offering `alpn`, made while the user is
/// asked about the site and says yes.
async fn allowed_while_held(
    filter: &Running,
    alpn: &'static [&'static [u8]],
) -> tokio_rustls::client::TlsStream<TcpStream> {
    let connecting = tokio::spawn({
        let (at, root) = (filter.tls, filter.authority.clone());
        async move { tls_to(at, "asked.test", &root, alpn).await }
    });
    allow_when_asked(filter).await;
    connecting.await.unwrap().unwrap()
}

/// A site the user allows while the connection that asked is held: that connection passes, and
/// so do its later streams and requests, with no second question.
#[tokio::test]
async fn a_yes_while_a_read_connection_is_held_lets_its_later_requests_through_without_asking_again() {
    let names = ["allowed.test", "asked.test"];
    let network = network(site_certificate(&SITES_ROOT, &names, false)).await;
    let filter = running_with(&quick(5), |_| None, (network.address, network.heard.clone())).await;
    *lock(&filter.stand_in.https) = Https::Read;
    let tls = allowed_while_held(&filter, &[b"h2", b"http/1.1"]).await;
    let (send, connection) = h2::client::handshake(tls).await.unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    for path in ["/1", "/2"] {
        let answer = fetch(&send, get_h2(&format!("asked.test{path}"))).await.unwrap();
        assert_eq!(
            answer.text(),
            format!("page of asked.test{path}"),
            "{:?}",
            answer.headers
        );
    }
    assert!(asks::open_questions(&filter.place.dir).is_empty(), "no second question");
    std::fs::remove_dir_all(&filter.dir).unwrap();

    let (address, heard, _) = content_network(site_certificate(&SITES_ROOT, &names, false)).await;
    let filter = running_with(&quick(5), |_| None, (address, heard)).await;
    *lock(&filter.stand_in.https) = Https::Read;
    let mut client = Client {
        tls: allowed_while_held(&filter, &[b"http/1.1"]).await,
        buffer: Vec::new(),
    };
    for path in ["/1", "/2"] {
        client
            .send(format!("GET {path} HTTP/1.1\r\nHost: asked.test\r\n\r\n").as_bytes())
            .await;
        let (head, body) = client.answer(false).await;
        assert_eq!(body, b"page of asked.test", "{head}");
    }
    assert!(asks::open_questions(&filter.place.dir).is_empty(), "no second question");
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

/// What is decided before any TLS is decided so for a client that offers HTTP/2 too: a site kept
/// to plain HTTP, one not on the list, a sandbox still being made to trust Heron. The site is
/// not reached at all.
#[tokio::test]
async fn before_any_tls_http_only_unlisted_and_pending_are_decided_for_a_client_that_offers_http2() {
    let names = ["allowed.test", "deb.debian.org", "asked.test"];
    let (filter, _network) = reading_h2_with(TEST_KEEPING, &quick(0), &names).await;
    for name in ["deb.debian.org", "asked.test"] {
        let tls = tls_to(filter.tls, name, &filter.authority, &[b"h2", b"http/1.1"]).await;
        assert!(tls.is_err(), "{name}");
    }
    *lock(&filter.stand_in.https) = Https::Pending;
    filter.filter.look().await.unwrap();
    let tls = tls_to(filter.tls, "allowed.test", &filter.authority, &[b"h2", b"http/1.1"]).await;
    assert!(tls.is_err(), "a sandbox being made to trust Heron");
    assert_eq!(filter.connections.load(Ordering::SeqCst), 0, "the site was not reached");
    assert_eq!(
        blocked_in(&filter),
        [
            ("deb.debian.org".into(), 443, "http-only".into()),
            ("asked.test".into(), 443, "not-listed".into()),
            ("allowed.test".into(), 443, "not-ready".into())
        ]
    );
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

/// A client that offers HTTP/2 alone is told in HTTP/2 why its site's certificate failed.
#[tokio::test]
async fn a_client_that_offers_only_http2_is_told_in_http2_why_its_site_s_certificate_failed() {
    let network = network(site_certificate(&SITES_ROOT, &["allowed.test"], true)).await;
    let filter = running_with(&quick(0), |_| None, (network.address, network.heard.clone())).await;
    *lock(&filter.stand_in.https) = Https::Read;
    let tls = tls_to(filter.tls, "allowed.test", &filter.authority, &[b"h2"])
        .await
        .unwrap();
    assert_eq!(tls.get_ref().1.alpn_protocol(), Some(&b"h2"[..]));
    let (send, connection) = h2::client::handshake(tls).await.unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let answer = fetch(&send, get_h2("allowed.test/")).await.unwrap();
    assert_eq!(answer.status, StatusCode::BAD_GATEWAY);
    assert_eq!(answer.headers["x-heron-blocked"], "bad-certificate");
    assert!(answer.text().starts_with("Heron blocked allowed.test: its certificate"));
    assert_eq!(
        blocked_in(&filter),
        [("allowed.test".into(), 443, "bad-certificate".into())]
    );
    assert_eq!(asked(&filter), ["(no handshake)"], "nothing of the request was sent");
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

/// Over HTTP/2 as over HTTP/1.1, a session is resumed only within the site it was made for: a
/// session for `allowed.test` offered in a connection opened for `other.test` comes to nothing.
#[tokio::test]
async fn an_http2_session_is_resumed_only_for_its_own_site() {
    let (filter, _network) = reading_h2().await;
    let both = vec!["allowed.test".to_owned(), "other.test".to_owned()];
    lock(&filter.stand_in.granted).push((SANDBOX.to_owned(), both));
    filter.filter.look().await.unwrap();
    let store = Arc::new(AnyName {
        sessions: rustls::client::ClientSessionMemoryCache::new(8),
        offered: AtomicUsize::new(0),
    });
    let mut roots = RootCertStore::empty();
    roots.add(filter.authority.clone()).unwrap();
    let mut config = ClientConfig::builder_with_provider(authority::crypto())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.resumption = rustls::client::Resumption::store(store.clone());
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    let client = TlsConnector::from(Arc::new(config));
    let connect = async |name: &str| {
        let tcp = TcpStream::connect(filter.tls).await.unwrap();
        let tls = client.connect(ServerName::try_from(name.to_owned()).unwrap(), tcp);
        let tls = tls.await.unwrap();
        let kind = tls.get_ref().1.handshake_kind().unwrap();
        let certificate = tls.get_ref().1.peer_certificates().unwrap()[0].clone();
        assert_eq!(tls.get_ref().1.alpn_protocol(), Some(&b"h2"[..]));
        let (send, connection) = h2::client::handshake(tls).await.unwrap();
        let driving = tokio::spawn(async move {
            let _ = connection.await;
        });
        let text = fetch(&send, get_h2(&format!("{name}/"))).await.unwrap().text();
        drop(send);
        // Its end takes in the sessions the filter hands out after the handshake.
        let _ = tokio::time::timeout(Duration::from_secs(5), driving).await;
        (kind, certificate, text)
    };
    let (kind, allowed, text) = connect("allowed.test").await;
    assert_eq!(kind, rustls::HandshakeKind::Full);
    assert_eq!(text, "page of allowed.test/");
    let (kind, _, _) = connect("allowed.test").await;
    assert_eq!(kind, rustls::HandshakeKind::Resumed, "resumed for its own site");
    let offered = store.offered.load(Ordering::SeqCst);
    let (kind, certificate, text) = connect("other.test").await;
    assert_eq!(
        store.offered.load(Ordering::SeqCst),
        offered + 1,
        "allowed.test's was offered"
    );
    assert_eq!(kind, rustls::HandshakeKind::Full, "and came to nothing");
    assert_ne!(certificate, allowed);
    assert_eq!(text, "page of other.test/");
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

/// A stream sent in the same packet as one refused, after it, never goes out: it finds the
/// connection ending. Nor does one taken before it that had not gone out yet: with the site's
/// protocol known, the site is not even reached for it. Many times over, many at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_sent_with_a_refused_one_never_goes_out() {
    let (filter, _network) = reading_h2().await;
    fetch(&h2_to(&filter, "allowed.test").await.0, get_h2("allowed.test/learn"))
        .await
        .unwrap();
    let rounds = (0..30).map(|round| {
        let packet = [
            get_frame_to(1, "other.test", "/x"),
            get_frame_to(3, "allowed.test", &format!("/after{round}")),
        ]
        .concat();
        let (at, root) = (filter.tls, filter.authority.clone());
        async move { flood_at(at, &root, packet).await }
    });
    let backs = futures_join(rounds).await;
    assert!(
        backs.iter().all(|kinds| kinds.get(&1) == Some(&1)),
        "each refused: {backs:?}"
    );
    let asked = asked(&filter);
    assert!(!asked.iter().any(|request| request.contains("/after")), "{asked:?}");
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

/// The same, on one thread, with an honest stream first: taken before the refused one, it had
/// not gone out when that came, and does not.
#[tokio::test]
async fn a_stream_not_yet_gone_out_when_another_is_refused_does_not_go_out() {
    let (filter, _network) = reading_h2().await;
    fetch(&h2_to(&filter, "allowed.test").await.0, get_h2("allowed.test/learn"))
        .await
        .unwrap();
    for round in 0..10 {
        let packet = [
            get_frame_to(1, "allowed.test", &format!("/first{round}")),
            get_frame_to(3, "other.test", "/x"),
            get_frame_to(5, "allowed.test", &format!("/after{round}")),
        ]
        .concat();
        flood(&filter, packet).await;
    }
    assert_eq!(asked(&filter), ["GET allowed.test /learn"]);
    assert_eq!(
        filter.connections.load(Ordering::SeqCst),
        1,
        "the site was not reached again"
    );
    // A stream that waits for the site to be reached (slowly here) when another is refused
    // does not go out once it is.
    let delayed = delayed(filter.stand_in.upstream, Duration::from_millis(300)).await;
    *lock(&filter.stand_in.moved) = Some(delayed);
    let packets = vec![
        get_frame_to(1, "allowed.test", "/waited"),
        get_frame_to(3, "other.test", "/x"),
    ];
    let kinds = in_packets(&filter, packets, Duration::from_millis(50)).await;
    assert_eq!(kinds.get(&1), Some(&1), "only the refusal answered: {kinds:?}");
    assert_eq!(
        filter.connections.load(Ordering::SeqCst),
        2,
        "reached, and nothing sent"
    );
    assert_eq!(asked(&filter), ["GET allowed.test /learn"]);
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

/// Runs `rounds` at once.
async fn futures_join<T: Send + 'static>(
    rounds: impl Iterator<Item = impl Future<Output = T> + Send + 'static>,
) -> Vec<T> {
    let tasks: Vec<_> = rounds.map(tokio::spawn).collect();
    let mut done = Vec::new();
    for task in tasks {
        done.push(task.await.unwrap());
    }
    done
}

/// `flood`, through the filter at `at` that signs with `root`.
async fn flood_at(at: SocketAddr, root: &CertificateDer<'static>, frames: Vec<u8>) -> HashMap<u8, usize> {
    let tls = tls_to(at, "allowed.test", root, &[b"h2"]).await.unwrap();
    let (mut from, mut to) = tokio::io::split(tls);
    let mut bytes = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n".to_vec();
    bytes.extend(frame(4, 0, 0, &[]));
    bytes.extend(frames);
    let _ = to.write_all(&bytes).await;
    let _ = to.flush().await;
    let mut kinds = HashMap::new();
    let mut buffer = Vec::new();
    let mut chunk = vec![0u8; 64 * 1024];
    let reading = async {
        while let Ok(got @ 1..) = from.read(&mut chunk).await {
            buffer.extend_from_slice(&chunk[..got]);
            while buffer.len() >= 9 {
                let length = usize::from(buffer[0]) << 16 | usize::from(buffer[1]) << 8 | usize::from(buffer[2]);
                if buffer.len() < 9 + length {
                    break;
                }
                *kinds.entry(buffer[3]).or_insert(0) += 1;
                buffer.drain(..9 + length);
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(10), reading)
        .await
        .expect("the filter ended the connection");
    kinds
}

/// A way to `to` on 127.0.0.1 that holds each connection `delay` before passing it on.
async fn delayed(to: SocketAddr, delay: Duration) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                if let Ok(mut onward) = TcpStream::connect(to).await {
                    let _ = tokio::io::copy_bidirectional(&mut stream, &mut onward).await;
                }
            });
        }
    });
    address
}

/// A site's graceful `GOAWAY` (as at a deploy, or past its most requests) while a download is
/// under way, and a new stream after it: the new one gets a new connection, and the download,
/// which the site said it would finish, comes whole.
#[tokio::test]
async fn a_download_under_way_finishes_when_the_site_goes_away_and_a_new_stream_comes() {
    let (filter, network) = reading_h2_long().await;
    let tls = tls_to(filter.tls, "allowed.test", &filter.authority, &[b"h2"])
        .await
        .unwrap();
    let (send, connection) = h2::client::Builder::new()
        .initial_connection_window_size(64 * 1024 * 1024)
        .handshake::<_, Bytes>(tls)
        .await
        .unwrap();
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let mut ready = send.clone().ready().await.unwrap();
    let (answer, _) = ready.send_request(get_h2("allowed.test/huge"), true).unwrap();
    let (_, mut body) = answer.await.unwrap().into_parts();
    let mut read = Vec::with_capacity(HUGE);
    while read.len() < 1024 * 1024 {
        let chunk = body.data().await.unwrap().unwrap();
        body.flow_control().release_capacity(chunk.len()).unwrap();
        read.extend_from_slice(&chunk);
    }
    assert_eq!(
        fetch(&send, get_h2("allowed.test/bye")).await.unwrap().text(),
        "page of allowed.test/bye"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    let next = fetch(&send, get_h2("allowed.test/next")).await.unwrap();
    assert_eq!(next.text(), "page of allowed.test/next");
    assert_eq!(network.connections.load(Ordering::SeqCst), 2);
    let (rest, _) = read_all(&mut body).await.unwrap();
    read.extend(rest);
    assert_eq!(read.len(), HUGE);
    assert!(
        read.iter().enumerate().all(|(at, byte)| *byte == big_byte(at)),
        "it came whole"
    );
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

/// The first bytes of a TLS connection that offers `alpn` for `name`: its ClientHello.
fn hello_offering(name: &str, alpn: &[&[u8]]) -> Vec<u8> {
    let mut config = ClientConfig::builder_with_provider(authority::crypto())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(RootCertStore::empty())
        .with_no_client_auth();
    config.alpn_protocols = alpn.iter().map(|protocol| protocol.to_vec()).collect();
    let name = ServerName::try_from(name.to_owned()).unwrap();
    let mut connection = rustls::ClientConnection::new(Arc::new(config), name).unwrap();
    let mut hello = Vec::new();
    connection.write_tls(&mut hello).unwrap();
    hello
}

/// Sends `count` ClientHellos offering HTTP/2 to the filter at `at` at once, each connection
/// held for `hold` and then closed.
async fn bare_hellos(at: SocketAddr, count: usize, hold: Duration) {
    let hello = hello_offering("allowed.test", &[b"h2", b"http/1.1"]);
    let sending = (0..count).map(|_| {
        let hello = hello.clone();
        async move {
            let mut stream = TcpStream::connect(at).await.unwrap();
            let _ = stream.write_all(&hello).await;
            tokio::time::sleep(hold).await;
        }
    });
    futures_join(sending).await;
}

/// A sandbox that only opens connections and says hello reaches a site only to learn which
/// protocol it takes, with a few connections at once; once that is known, not at all.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bare_hellos_reach_a_site_only_to_learn_its_protocol_and_a_few_at_a_time() {
    for speaks_http2 in [true, false] {
        let filter = match speaks_http2 {
            true => reading_h2().await.0,
            false => reading().await,
        };
        bare_hellos(filter.tls, 200, Duration::ZERO).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let reached = filter.connections.load(Ordering::SeqCst);
        assert!(
            (1..=MOST_EARLY_REACHES).contains(&reached),
            "reached {reached} times for 200 hellos (HTTP/2: {speaks_http2})"
        );
        std::fs::remove_dir_all(&filter.dir).unwrap();
    }
    // While no reach has learned it (the site holds every connection and says nothing), a few at
    // once try; the others wait.
    let (filter, _network) = reading_h2().await;
    let mute = TcpListener::bind("127.0.0.1:0").await.unwrap();
    *lock(&filter.stand_in.moved) = Some(mute.local_addr().unwrap());
    let tried = Arc::new(AtomicUsize::new(0));
    let holding = tokio::spawn({
        let tried = tried.clone();
        async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = mute.accept().await {
                tried.fetch_add(1, Ordering::SeqCst);
                held.push(stream);
            }
        }
    });
    let hellos = tokio::spawn(bare_hellos(filter.tls, 20, Duration::from_secs(2)));
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(tried.load(Ordering::SeqCst), MOST_EARLY_REACHES);
    hellos.abort();
    holding.abort();
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

/// Once a site's protocol is known, a sandbox's connection is answered at once, and the site is
/// reached at its first request, not before: over HTTP/2 and over HTTP/1.1 alike.
#[tokio::test]
async fn a_site_whose_protocol_is_known_is_reached_at_the_first_request_not_before() {
    let (filter, _network) = reading_h2().await;
    fetch(&h2_to(&filter, "allowed.test").await.0, get_h2("allowed.test/learn"))
        .await
        .unwrap();
    assert_eq!(filter.connections.load(Ordering::SeqCst), 1);
    let (send, _) = h2_to(&filter, "allowed.test").await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        filter.connections.load(Ordering::SeqCst),
        1,
        "not reached for a handshake"
    );
    let answer = fetch(&send, get_h2("allowed.test/first")).await.unwrap();
    assert_eq!(answer.text(), "page of allowed.test/first");
    assert_eq!(filter.connections.load(Ordering::SeqCst), 2);
    std::fs::remove_dir_all(&filter.dir).unwrap();

    let filter = reading().await;
    for round in 0..2 {
        let mut tls = tls_to(filter.tls, "allowed.test", &filter.authority, &[b"h2", b"http/1.1"])
            .await
            .unwrap();
        assert_eq!(tls.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(filter.connections.load(Ordering::SeqCst), 1, "round {round}");
        tls.write_all(&get("allowed.test")).await.unwrap();
        tls.flush().await.unwrap();
        let mut back = vec![0; 1024];
        let got = tls.read(&mut back).await.unwrap();
        assert!(back[..got].ends_with(b"page of allowed.test"));
    }
    assert_eq!(
        filter.connections.load(Ordering::SeqCst),
        2,
        "learned once, then reached at the request"
    );
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

/// A site remembered to take HTTP/2 that has come to speak HTTP/1.1 alone: the connection that
/// finds it so ends cleanly, the stream refused for the sandbox to ask again, nothing sent; the
/// next is answered with HTTP/1.1 and passes.
#[tokio::test]
async fn a_site_remembered_for_http2_that_now_speaks_only_http1_fails_one_connection_cleanly() {
    let (filter, _network) = reading_h2().await;
    fetch(&h2_to(&filter, "allowed.test").await.0, get_h2("allowed.test/learn"))
        .await
        .unwrap();
    let (address, heard, reached) = content_network(site_certificate(&SITES_ROOT, &["allowed.test"], false)).await;
    *lock(&filter.stand_in.moved) = Some(address);
    let (send, driving) = h2_to(&filter, "allowed.test").await;
    let error = fetch(&send, get_h2("allowed.test/now")).await.err().unwrap();
    assert_eq!(error.reason(), Some(Reason::REFUSED_STREAM), "{error}");
    tokio::time::timeout(Duration::from_secs(5), driving)
        .await
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(lock(&heard).is_empty(), "nothing sent: {:?}", lock(&heard));
    let mut tls = tls_to(filter.tls, "allowed.test", &filter.authority, &[b"h2", b"http/1.1"])
        .await
        .unwrap();
    assert_eq!(tls.get_ref().1.alpn_protocol(), Some(&b"http/1.1"[..]));
    assert_eq!(
        reached.load(Ordering::SeqCst),
        1,
        "known now: not reached before the request"
    );
    tls.write_all(&get("allowed.test")).await.unwrap();
    tls.flush().await.unwrap();
    let mut back = vec![0; 1024];
    let got = tls.read(&mut back).await.unwrap();
    assert!(back[..got].ends_with(b"page of allowed.test"));
    assert_eq!(lock(&heard).len(), 1);
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

#[tokio::test]
async fn a_site_may_send_a_few_interim_answers_and_no_more() {
    let (filter, _network) = reading_h2().await;
    let (send, _) = h2_to(&filter, "allowed.test").await;
    let mut ready = send.clone().ready().await.unwrap();
    let (mut answer, _) = ready.send_request(get_h2("allowed.test/manyhints"), true).unwrap();
    let mut hints = 0;
    while let Some(Ok(_)) = poll_fn(|context| answer.poll_informational(context)).await {
        hints += 1;
    }
    // Those passed on before the one too many may go with the stream's reset.
    assert!(hints <= MOST_INTERIM, "{hints} passed");
    let error = answer.await.err().unwrap();
    assert_eq!(error.reason(), Some(Reason::PROTOCOL_ERROR), "{error}");
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

#[tokio::test]
async fn a_stream_that_passes_nothing_for_a_while_is_reset_both_ways() {
    let keeping = Keeping {
        stream_idle: Duration::from_millis(300),
        ..LONG_KEEPING
    };
    let (filter, network) = reading_h2_with(keeping, &quick(0), &["allowed.test"]).await;
    let (send, _) = h2_to(&filter, "allowed.test").await;
    let asked_at = Instant::now();
    let held = tokio::time::timeout(Duration::from_secs(5), fetch(&send, get_h2("allowed.test/hold")));
    let error = held.await.expect("reset in time").err().unwrap();
    assert_eq!(error.reason(), Some(Reason::CANCEL), "{error}");
    assert!(asked_at.elapsed() >= Duration::from_millis(300));
    until("the site hearing of it", || !lock(&network.resets).is_empty()).await;
    assert_eq!(*lock(&network.resets), [("/hold".to_owned(), Reason::CANCEL)]);
    // The connection carries on.
    let answer = fetch(&send, get_h2("allowed.test/after")).await.unwrap();
    assert_eq!(answer.text(), "page of allowed.test/after");
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

/// A site that speaks HTTP/2 by hand: it says its settings, and at the first request's head says
/// it goes away (`GOAWAY`, last stream 0, no error) and closes. It counts the heads it got.
async fn going_site() -> (SocketAddr, Arc<AtomicUsize>) {
    let (certificate, key) = site_certificate(&SITES_ROOT, &["allowed.test"], false);
    let mut config = rustls::ServerConfig::builder_with_provider(authority::crypto())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate], key)
        .unwrap();
    config.alpn_protocols = vec![b"h2".to_vec()];
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let heads: Arc<AtomicUsize> = Arc::default();
    let counted = heads.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (acceptor, counted) = (acceptor.clone(), counted.clone());
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(stream).await else {
                    return;
                };
                let mut buffer = Vec::new();
                let mut chunk = [0u8; 16 * 1024];
                let _ = tls.write_all(&frame(4, 0, 0, &[])).await;
                let mut at = 24;
                loop {
                    let Ok(got @ 1..) = tls.read(&mut chunk).await else {
                        return;
                    };
                    buffer.extend_from_slice(&chunk[..got]);
                    while buffer.len() >= at + 9 {
                        let length = usize::from(buffer[at]) << 16
                            | usize::from(buffer[at + 1]) << 8
                            | usize::from(buffer[at + 2]);
                        let (kind, flags) = (buffer[at + 3], buffer[at + 4]);
                        if buffer.len() < at + 9 + length {
                            break;
                        }
                        at += 9 + length;
                        match kind {
                            4 if flags & 1 == 0 => {
                                let _ = tls.write_all(&frame(4, 1, 0, &[])).await;
                            }
                            1 => {
                                counted.fetch_add(1, Ordering::SeqCst);
                                let _ = tls.write_all(&frame(7, 0, 0, &[0; 8])).await;
                                let _ = tls.shutdown().await;
                                return;
                            }
                            _ => {}
                        }
                    }
                }
            });
        }
    });
    (address, heads)
}

/// A stream the site goes away from without having read it (`GOAWAY` naming an earlier stream)
/// is refused to the sandbox, which may ask again; the filter does not send it again.
#[tokio::test]
async fn a_stream_the_site_went_away_from_unread_is_refused_for_the_sandbox_to_ask_again() {
    let (address, heads) = going_site().await;
    let filter = running_with(&quick(0), |_| None, (address, Arc::default())).await;
    *lock(&filter.stand_in.https) = Https::Read;
    let (send, _) = h2_to(&filter, "allowed.test").await;
    let error = fetch(&send, get_h2("allowed.test/")).await.err().unwrap();
    assert_eq!(error.reason(), Some(Reason::REFUSED_STREAM), "{error}");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(heads.load(Ordering::SeqCst), 1, "sent once");
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

/// Has the filter see the sandbox as `pending`, as it does in the moment after a new one is made:
/// marked so, and looked up.
async fn pending(filter: &Running) {
    *lock(&filter.stand_in.https) = Https::Pending;
    filter.filter.look().await.unwrap();
}

/// Marks the sandbox `read` `after` from now, as the server does once it has put Heron's
/// certificate into it; the filter has not looked since.
fn marked_read_after(filter: &Running, after: Duration) {
    let stand_in = filter.stand_in.clone();
    tokio::spawn(async move {
        tokio::time::sleep(after).await;
        *lock(&stand_in.https) = Https::Read;
    });
}

/// `GET /` over HTTP/1.1 through the filter at `at` for `allowed.test`, and all that comes back.
async fn page_at(at: SocketAddr, root: CertificateDer<'static>) -> Vec<u8> {
    let mut tls = tls_to(at, "allowed.test", &root, &[b"http/1.1"]).await.unwrap();
    tls.write_all(&get("allowed.test")).await.unwrap();
    tls.flush().await.unwrap();
    let mut back = Vec::new();
    let reading = tls.read_to_end(&mut back);
    let _ = tokio::time::timeout(Duration::from_secs(10), reading).await.unwrap();
    back
}

/// A new sandbox's first HTTPS comes while the filter still has it as being made to trust
/// Heron: it waits for the filter to look again, and passes, over either protocol, with nothing
/// logged as blocked.
#[tokio::test]
async fn a_new_sandbox_s_first_https_waits_for_its_mark_and_passes_over_either_protocol() {
    let filter = reading().await;
    pending(&filter).await;
    marked_read_after(&filter, Duration::from_millis(300));
    let back = page_at(filter.tls, filter.authority.clone()).await;
    assert!(
        back.ends_with(b"page of allowed.test"),
        "{}",
        String::from_utf8_lossy(&back)
    );
    assert!(blocked_in(&filter).is_empty());
    std::fs::remove_dir_all(&filter.dir).unwrap();

    let (filter, _network) = reading_h2().await;
    pending(&filter).await;
    marked_read_after(&filter, Duration::from_millis(300));
    let (send, _) = h2_to(&filter, "allowed.test").await;
    let answer = fetch(&send, get_h2("allowed.test/first")).await.unwrap();
    assert_eq!(answer.text(), "page of allowed.test/first");
    assert!(blocked_in(&filter).is_empty());
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

/// Connections that come together while the filter has the sandbox as `pending` share the look
/// they wait for: one for ten.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connections_that_wait_for_a_new_sandbox_s_mark_share_one_look() {
    let filter = reading().await;
    pending(&filter).await;
    let looked = filter.stand_in.looked.load(Ordering::SeqCst);
    marked_read_after(&filter, Duration::from_millis(300));
    let asking = (0..10).map(|_| page_at(filter.tls, filter.authority.clone()));
    for back in futures_join(asking).await {
        assert!(
            back.ends_with(b"page of allowed.test"),
            "{}",
            String::from_utf8_lossy(&back)
        );
    }
    assert_eq!(filter.stand_in.looked.load(Ordering::SeqCst) - looked, 1);
    std::fs::remove_dir_all(&filter.dir).unwrap();
}

/// A sandbox that stays `pending` (its trust step failed) has its HTTPS refused after a short
/// wait, logged once with why, as `exec`'s note says it; its next connections for a while are
/// refused at once, with no look of their own.
#[tokio::test]
async fn a_sandbox_that_stays_pending_is_refused_after_a_short_wait_and_logged_once_with_why() {
    let filter = reading().await;
    pending(&filter).await;
    let looked = filter.stand_in.looked.load(Ordering::SeqCst);
    let asked_at = Instant::now();
    let error = tls_to(filter.tls, "allowed.test", &filter.authority, &[b"http/1.1"])
        .await
        .err()
        .unwrap();
    assert!(error.to_string().contains("AccessDenied"), "{error}");
    let waited = asked_at.elapsed();
    assert!(
        (LOOK_AT_MOST..Duration::from_secs(4)).contains(&waited),
        "waited {waited:?}"
    );
    let looks = filter.stand_in.looked.load(Ordering::SeqCst) - looked;
    assert!((1..=PENDING_LOOKS).contains(&looks), "{looks} looks");
    assert_eq!(blocked_in(&filter), [("allowed.test".into(), 443, "not-ready".into())]);
    let looked = filter.stand_in.looked.load(Ordering::SeqCst);
    for _ in 0..5 {
        let asked_at = Instant::now();
        assert!(
            tls_to(filter.tls, "allowed.test", &filter.authority, &[b"http/1.1"])
                .await
                .is_err()
        );
        assert!(asked_at.elapsed() < Duration::from_millis(500), "refused at once");
    }
    assert_eq!(filter.stand_in.looked.load(Ordering::SeqCst), looked, "with no look");
    assert_eq!(blocked_in(&filter).len(), 1, "logged once");
    let tried = filter.filter.blocked_since(SANDBOX, 0);
    assert_eq!(tried["blocked"][0]["tries"], 6);
    assert_eq!(tried["blocked"][0]["says"], Why::NotReady.note(false));
    assert_eq!(filter.connections.load(Ordering::SeqCst), 0, "the site was not reached");
    std::fs::remove_dir_all(&filter.dir).unwrap();
}
