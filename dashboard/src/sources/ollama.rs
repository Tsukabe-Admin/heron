//! Ollama: which language models it holds in memory right now, and letting go of one.
//!
//! Asked over its own local web address. `ollama ps` shows the same but only as a table,
//! and LM Studio is deliberately never asked: its `lms ps` starts LM Studio when it is not
//! running.

use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use crate::model::Loaded;

const ADDRESS: ([u8; 4], u16) = ([127, 0, 0, 1], 11434);
const PATIENCE: Duration = Duration::from_millis(800);
/// How long Ollama may take to let go of a model: it first finishes what it is answering with it.
const UNLOAD_PATIENCE: Duration = Duration::from_secs(30);

pub fn loaded() -> Result<Vec<Loaded>> {
    ask(b"GET /api/ps HTTP/1.0\r\nHost: localhost\r\n\r\n", PATIENCE, parse)
}

/// Has Ollama let go of `model` now, which frees the memory it holds, on the graphics card
/// too. Nothing is lost: the next request for it loads it again.
pub fn unload(model: &str) -> Result<()> {
    ask(unloading(model).as_bytes(), UNLOAD_PATIENCE, |_| Ok(()))
}

/// The request that unloads `model`, Ollama's own way: a generation with nothing to say, after
/// which the model is kept for no time at all.
fn unloading(model: &str) -> String {
    let body = serde_json::json!({ "model": model, "keep_alive": 0 }).to_string();
    format!(
        "POST /api/generate HTTP/1.0\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// Sends `request` to Ollama, and `read`s the body of its answer, which must say it went well.
fn ask<T>(request: &[u8], patience: Duration, read: impl FnOnce(&str) -> Result<T>) -> Result<T> {
    let mut stream = TcpStream::connect_timeout(&SocketAddr::from(ADDRESS), PATIENCE)
        .context("Ollama does not answer on port 11434")?;
    stream.set_read_timeout(Some(patience))?;
    stream.set_write_timeout(Some(PATIENCE))?;
    // HTTP/1.0: the answer ends when Ollama closes the connection, so there is nothing to
    // piece together.
    stream.write_all(request)?;
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).context("Ollama stopped answering")?;
    let answer = String::from_utf8_lossy(&answer);
    let (head, body) = answer.split_once("\r\n\r\n").context("Ollama's answer is not HTTP")?;
    ensure!(
        head.starts_with("HTTP/1.") && head.contains(" 200 "),
        "Ollama answered: {}{}",
        head.lines().next().unwrap_or(""),
        refusal(body).map(|why| format!(" ({why})")).unwrap_or_default()
    );
    read(body)
}

/// Why Ollama refused, as it says in the body of its answer: `{"error": "…"}`.
fn refusal(body: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Refusal {
        error: String,
    }
    serde_json::from_str::<Refusal>(body).ok().map(|refusal| refusal.error)
}

fn parse(body: &str) -> Result<Vec<Loaded>> {
    #[derive(Deserialize)]
    struct Ps {
        #[serde(default)]
        models: Vec<Model>,
    }
    #[derive(Deserialize)]
    struct Model {
        name: String,
        #[serde(default)]
        size: u64,
        #[serde(default)]
        size_vram: u64,
        #[serde(default)]
        context_length: u64,
        expires_at: Option<String>,
    }
    let ps: Ps = serde_json::from_str(body).context("unexpected answer from Ollama")?;
    let models = ps.models.into_iter().map(|model| Loaded {
        name: model.name.strip_suffix(":latest").unwrap_or(&model.name).to_owned(),
        memory_mib: model.size >> 20,
        gpu_mib: model.size_vram >> 20,
        context: model.context_length,
        unloads_at: model.expires_at.as_deref().and_then(seconds_since_1970),
    });
    Ok(models.collect())
}

/// "2026-11-21T03:17:48.852742756-08:00" as seconds since 1970.
fn seconds_since_1970(time: &str) -> Option<u64> {
    let number = |from: usize, to: usize| time.get(from..to)?.parse::<i64>().ok();
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    // What follows the seconds: a fraction, then "Z" or how far ahead of UTC the clock is.
    let zone = time
        .get(19..)?
        .trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let ahead = match zone.as_bytes() {
        b"Z" | b"z" => 0,
        [sign @ (b'+' | b'-'), ..] => {
            let minutes = zone.get(1..3)?.parse::<i64>().ok()? * 60 + zone.get(4..6)?.parse::<i64>().ok()?;
            if *sign == b'+' { minutes } else { -minutes }
        }
        _ => return None,
    };
    // Days since 1970 for a date of the calendar in use today (Howard Hinnant's method).
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    u64::try_from(days * 86_400 + hour * 3600 + minute * 60 + second - ahead * 60).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_with_a_fraction_and_a_zone_becomes_seconds() {
        // date -d '2026-11-21T03:17:48-08:00' +%s
        assert_eq!(
            seconds_since_1970("2026-11-21T03:17:48.852742756-08:00"),
            Some(1_795_259_868)
        );
        assert_eq!(seconds_since_1970("2026-11-21T11:17:48Z"), Some(1_795_259_868));
        assert_eq!(seconds_since_1970("2024-02-29T23:59:59+05:30"), Some(1_709_231_399));
        assert_eq!(seconds_since_1970("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(seconds_since_1970("soon"), None);
    }

    #[test]
    fn a_loaded_model_is_read_from_the_answer() {
        let body = r#"{"models":[{"name":"bge-m3-vault:latest","size":689187061,"size_vram":689187061,
            "context_length":4096,"expires_at":"2026-11-21T03:17:48.852742756-08:00","details":{"family":"bert"}}]}"#;
        let loaded = parse(body).unwrap();
        assert_eq!(loaded[0].name, "bge-m3-vault");
        assert_eq!(
            (loaded[0].memory_mib, loaded[0].gpu_mib, loaded[0].context),
            (657, 657, 4096)
        );
        assert_eq!(loaded[0].unloads_at, Some(1_795_259_868));
        assert!(parse(r#"{"models":[]}"#).unwrap().is_empty());
    }

    #[test]
    fn unloading_asks_ollama_to_keep_the_model_for_no_time() {
        let request = unloading("qwen3:8b");
        let (head, body) = request.split_once("\r\n\r\n").unwrap();
        let mut lines = head.lines();
        assert_eq!(lines.next(), Some("POST /api/generate HTTP/1.0"));
        let headers: Vec<&str> = lines.collect();
        assert!(headers.contains(&"Content-Type: application/json"));
        assert!(headers.contains(&format!("Content-Length: {}", body.len()).as_str()));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(body).unwrap(),
            serde_json::json!({"model": "qwen3:8b", "keep_alive": 0})
        );
        // A name with quotes in it stays one name.
        let odd = unloading(r#"say "hi""#);
        let (_, body) = odd.split_once("\r\n\r\n").unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(body).unwrap()["model"],
            r#"say "hi""#
        );
    }

    #[test]
    fn ollama_says_why_it_refused() {
        assert_eq!(
            refusal(r#"{"error":"model 'gone' not found"}"#).as_deref(),
            Some("model 'gone' not found")
        );
        assert_eq!(refusal("404 page not found"), None);
    }
}
