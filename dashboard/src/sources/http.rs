//! Asking a program on this PC over its local web address: one request, little patience, and
//! the answer read whole. Ollama, llama.cpp, llama-swap, LM Studio and vLLM are asked this way.
//!
//! The request is HTTP/1.0 with `Connection: close`: the answer ends when the program closes the
//! connection, and comes in one piece, so there is nothing to piece together.

use std::{
    io::{ErrorKind, Read, Write},
    net::{SocketAddr, TcpStream},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;

/// How long a program may take to take the call, and to send each part of its answer.
pub const PATIENCE: Duration = Duration::from_millis(800);
/// The most bytes read from one local answer, so a stuck or streaming port cannot grow memory.
const MAX_BODY: u64 = 4 * 1024 * 1024;
/// The most characters of a refusal's status line and of its reason that go into the window's
/// text: the program wrote them, and could write megabytes.
const SAID_MOST: usize = 300;

/// Sends `request` to the program `who` at `address`, and gives back the body of its answer,
/// which must say it went well.
pub fn ask(who: &str, address: SocketAddr, request: &str, patience: Duration) -> Result<String> {
    let deadline = Instant::now() + patience;
    let mut stream = TcpStream::connect_timeout(&address, patience.min(PATIENCE))
        .with_context(|| format!("{who} does not answer on port {}", address.port()))?;
    stream.set_write_timeout(Some(patience.min(PATIENCE)))?;
    stream.write_all(request.as_bytes())?;
    let mut answer = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            bail!("{who} stopped answering");
        };
        if remaining.is_zero() {
            bail!("{who} stopped answering");
        }
        stream.set_read_timeout(Some(remaining.min(patience)))?;
        let left = (MAX_BODY + 1).saturating_sub(answer.len() as u64) as usize;
        if left == 0 {
            break;
        }
        let to_read = left.min(chunk.len());
        match stream.read(&mut chunk[..to_read]) {
            Ok(0) => break,
            Ok(n) => answer.extend_from_slice(&chunk[..n]),
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(err).with_context(|| format!("{who} stopped answering")),
        }
    }
    ensure!(answer.len() as u64 <= MAX_BODY, "{who}'s answer is too large");
    let answer = String::from_utf8_lossy(&answer);
    let (head, body) = answer
        .split_once("\r\n\r\n")
        .with_context(|| format!("{who}'s answer is not HTTP"))?;
    ensure!(
        head.starts_with("HTTP/1.") && head.lines().next().is_some_and(|status| status.contains(" 200 ")),
        "{who} answered: {}{}",
        at_most(head.lines().next().unwrap_or("")),
        refusal(body)
            .map(|why| format!(" ({})", at_most(&why)))
            .unwrap_or_default()
    );
    Ok(body.to_owned())
}

/// The body of what `who` at `address` answers to a GET of `path`.
pub fn get(who: &str, address: SocketAddr, path: &str) -> Result<String> {
    get_with(who, address, path, None)
}

/// As `get`, showing `key` to a program that asks for one (`Authorization: Bearer …`). A key
/// that is not plain visible characters is not sent: it could not stand in a header.
pub fn get_with(who: &str, address: SocketAddr, path: &str, key: Option<&str>) -> Result<String> {
    let key = key
        .filter(|key| !key.is_empty() && key.bytes().all(|byte| byte.is_ascii_graphic()))
        .map(|key| format!("Authorization: Bearer {key}\r\n"))
        .unwrap_or_default();
    let request = format!("GET {path} HTTP/1.0\r\nHost: localhost\r\n{key}Connection: close\r\n\r\n");
    ask(who, address, &request, PATIENCE)
}

/// A POST of `body`, as JSON, to `path`.
pub fn post(path: &str, body: &serde_json::Value) -> String {
    let body = body.to_string();
    format!(
        "POST {path} HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// Why a program refused, as it says in the body of its answer: `{"error": "…"}` (Ollama), or
/// `{"error": {"message": "…"}}` (llama.cpp, vLLM, LM Studio, as OpenAI's API does).
fn refusal(body: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Refusal {
        error: Error,
    }
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Error {
        Words(String),
        Told { message: String },
    }
    match serde_json::from_str::<Refusal>(body).ok()?.error {
        Error::Words(words) | Error::Told { message: words } => Some(words),
    }
}

/// `text` cut to `SAID_MOST` characters, ending in `…` when something was left out.
fn at_most(text: &str) -> String {
    match text.char_indices().nth(SAID_MOST) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_says_why_it_refused() {
        assert_eq!(
            refusal(r#"{"error":"model 'gone' not found"}"#).as_deref(),
            Some("model 'gone' not found")
        );
        // As llama.cpp says it, recorded from the one Ollama runs here.
        assert_eq!(
            refusal(
                r#"{"error":{"code":501,"message":"This server does not support metrics endpoint. Start it with `--metrics`","type":"not_supported_error"}}"#
            )
            .as_deref(),
            Some("This server does not support metrics endpoint. Start it with `--metrics`")
        );
        assert_eq!(refusal("404 page not found"), None);
    }

    #[test]
    fn a_post_says_how_long_its_body_is() {
        let request = post("/api/show", &serde_json::json!({"model": "qwen3:8b"}));
        let (head, body) = request.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("POST /api/show HTTP/1.0\r\n"));
        assert!(head.contains(&format!("Content-Length: {}", body.len())));
        assert_eq!(body, r#"{"model":"qwen3:8b"}"#);
    }

    #[test]
    fn an_answer_past_the_limit_is_refused() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut request = [0; 256];
                let _ = stream.read(&mut request);
                let _ = stream.write_all(b"HTTP/1.0 200 OK\r\n\r\n");
                let chunk = vec![b'x'; 64 * 1024];
                for _ in 0..(MAX_BODY / (64 * 1024) + 2) {
                    if stream.write_all(&chunk).is_err() {
                        break;
                    }
                }
            }
        });
        let error = get("test", address, "/big").unwrap_err();
        assert!(format!("{error:#}").contains("too large"), "{error:#}");
        let _ = server.join();
    }

    /// What a program says when it refuses goes into the window's text: a few hundred
    /// characters of it, however much it sent.
    #[test]
    fn a_long_refusal_is_cut_short() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut request = [0; 256];
                let _ = stream.read(&mut request);
                let status = format!("HTTP/1.0 500 {}\r\n\r\n", "y".repeat(100_000));
                let body = format!("{{\"error\":\"{}\"}}", "x".repeat(1_000_000));
                let _ = stream.write_all(format!("{status}{body}").as_bytes());
            }
        });
        let said = format!("{:#}", get("test", address, "/api/ps").unwrap_err());
        let _ = server.join();
        assert!(said.starts_with("test answered: HTTP/1.0 500 yyy"), "{}", &said[..40]);
        assert!(said.contains("(xxx"), "the reason is left out");
        assert!(said.chars().count() < 1000, "{} characters", said.chars().count());
    }

    #[test]
    fn a_key_is_shown_to_a_program_that_asks_for_one() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut request = [0; 512];
                let read = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..read]);
                let answer = match request.contains("\r\nAuthorization: Bearer sk-right\r\n") {
                    true => "HTTP/1.0 200 OK\r\n\r\nin",
                    false => "HTTP/1.0 401 Unauthorized\r\n\r\n{\"error\":\"missing API key\"}",
                };
                let _ = stream.write_all(answer.as_bytes());
            }
        });
        let refused = get("test", address, "/running").unwrap_err();
        assert!(
            format!("{refused:#}").contains("401 Unauthorized (missing API key)"),
            "{refused:#}"
        );
        assert_eq!(get_with("test", address, "/running", Some("sk-right")).unwrap(), "in");
        // A key with a line end in it would add a line of its own to the request: it is left out.
        assert!(get_with("test", address, "/running", Some("sk-right\r\nX: y")).is_err());
        let _ = server.join();
    }

    #[test]
    fn a_slow_trickling_answer_times_out_within_patience() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut request = [0; 256];
                let _ = stream.read(&mut request);
                let _ = stream.write_all(b"HTTP/1.0 200 OK\r\n\r\n");
                for _ in 0..30 {
                    std::thread::sleep(Duration::from_millis(25));
                    if stream.write_all(b"a").is_err() {
                        break;
                    }
                }
            }
        });
        let started = Instant::now();
        let error = ask(
            "test",
            address,
            "GET /slow HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\n\r\n",
            Duration::from_millis(120),
        )
        .unwrap_err();
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "took {:?}",
            started.elapsed()
        );
        assert!(format!("{error:#}").contains("stopped answering"), "{error:#}");
        let _ = server.join();
    }
}
