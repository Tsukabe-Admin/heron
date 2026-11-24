//! Asking a program on this PC over its local web address: one request, little patience, and
//! the answer read whole. Ollama, llama.cpp, llama-swap, LM Studio and vLLM are asked this way.
//!
//! The request is HTTP/1.0 with `Connection: close`: the answer ends when the program closes the
//! connection, and comes in one piece, so there is nothing to piece together.

use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

/// How long a program may take to take the call, and to send each part of its answer.
pub const PATIENCE: Duration = Duration::from_millis(800);
/// The most bytes read from one local answer, so a stuck or streaming port cannot grow memory.
const MAX_BODY: u64 = 4 * 1024 * 1024;

/// Sends `request` to the program `who` at `address`, and gives back the body of its answer,
/// which must say it went well.
pub fn ask(who: &str, address: SocketAddr, request: &str, patience: Duration) -> Result<String> {
    let mut stream = TcpStream::connect_timeout(&address, PATIENCE)
        .with_context(|| format!("{who} does not answer on port {}", address.port()))?;
    stream.set_read_timeout(Some(patience))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    stream.write_all(request.as_bytes())?;
    let mut answer = Vec::new();
    stream
        .take(MAX_BODY + 1)
        .read_to_end(&mut answer)
        .with_context(|| format!("{who} stopped answering"))?;
    ensure!(answer.len() as u64 <= MAX_BODY, "{who}'s answer is too large");
    let answer = String::from_utf8_lossy(&answer);
    let (head, body) = answer
        .split_once("\r\n\r\n")
        .with_context(|| format!("{who}'s answer is not HTTP"))?;
    ensure!(
        head.starts_with("HTTP/1.") && head.lines().next().is_some_and(|status| status.contains(" 200 ")),
        "{who} answered: {}{}",
        head.lines().next().unwrap_or(""),
        refusal(body).map(|why| format!(" ({why})")).unwrap_or_default()
    );
    Ok(body.to_owned())
}

/// The body of what `who` at `address` answers to a GET of `path`.
pub fn get(who: &str, address: SocketAddr, path: &str) -> Result<String> {
    let request = format!("GET {path} HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\n\r\n");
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
}
