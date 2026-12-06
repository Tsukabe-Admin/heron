//! Ollama: which language models it holds in memory right now, on which graphics card and
//! whether part of one spilled into the PC's memory, which models it has that it could load,
//! letting go of one, and loading one again.
//!
//! Asked over its own local web address. `ollama ps` shows the same but only as a table.
//! Ollama does not tell how fast it answers until it has answered, so the window says nothing
//! of its speed.

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::{
    model::Loaded,
    sources::{
        gpu, http, procs,
        runtimes::{self, Installed, Report},
    },
};

/// Where Ollama listens unless it is told otherwise.
pub const PORT: u16 = 11434;
const WHO: &str = "Ollama";
/// How long Ollama may take to let go of a model: it first finishes what it is answering with it.
const UNLOAD_PATIENCE: Duration = Duration::from_secs(30);
/// How long Ollama may take to load a model: a big one read from a cold disk takes minutes.
const LOAD_PATIENCE: Duration = Duration::from_secs(300);

/// The models the Ollama at its usual address holds, for the wall.
pub fn loaded() -> Result<Vec<Loaded>> {
    parse(&http::get(WHO, usual(), "/api/ps")?)
}

/// Has Ollama let go of `model` now, which frees the memory it holds, on the graphics card
/// too. Nothing is lost: the next request for it loads it again.
pub fn unload(model: &str) -> Result<()> {
    http::ask(WHO, usual(), &unloading(model), UNLOAD_PATIENCE).map(drop)
}

/// Has Ollama load `model`, reading `context` tokens at once (0: as many as it chooses) and
/// kept for `keep_secs` (`None`: as long as it chooses), and says how much of it, in percent,
/// then lies in the PC's memory rather than on a graphics card. Asked for the same context as
/// before, the model's own users find it as they left it: Ollama loads a model anew for a
/// request that asks for another.
pub fn load(model: &str, context: u64, keep_secs: Option<u64>) -> Result<u32> {
    let address = usual();
    let ask = |path| http::ask(WHO, address, &loading(path, model, context, keep_secs), LOAD_PATIENCE);
    // A model that writes is loaded by a generation with nothing to say. One that only embeds
    // refuses that ("400 … does not support generate"), and is loaded by embedding nothing.
    if let Err(refused) = ask("/api/generate") {
        if !format!("{refused:#}").contains(" 400 ") {
            return Err(refused);
        }
        ask("/api/embed")?;
    }
    let held = loaded()?;
    let name = short(model);
    let now = held
        .iter()
        .find(|held| held.name == name)
        .with_context(|| format!("Ollama loaded {model} and let go of it again"))?;
    Ok(now.spilled().unwrap_or(0))
}

/// The models the Ollama at its usual address has that can call tools, which an agent needs:
/// those Codex is offered. Asking loads none of them.
pub fn tool_models() -> Result<Vec<String>> {
    let installed = tags(&http::get(WHO, usual(), "/api/tags")?)?;
    let calls_tools = |model: &str| {
        let request = http::post("/api/show", &serde_json::json!({ "model": model }));
        http::ask(WHO, usual(), &request, http::PATIENCE).is_ok_and(|body| uses_tools(&body))
    };
    Ok(installed
        .into_iter()
        .map(|model| model.name)
        .filter(|name| calls_tools(name))
        .collect())
}

/// Whether `/api/show` says the model can call tools.
fn uses_tools(body: &str) -> bool {
    #[derive(Deserialize)]
    struct Show {
        #[serde(default)]
        capabilities: Vec<String>,
    }
    serde_json::from_str::<Show>(body).is_ok_and(|show| show.capabilities.iter().any(|can| can == "tools"))
}

fn usual() -> SocketAddr {
    let raw = std::env::var("OLLAMA_HOST").ok();
    parse_host(raw.as_deref(), runtimes::is_host_ip)
}

fn parse_host(raw: Option<&str>, is_host_ip: impl Fn(IpAddr) -> bool) -> SocketAddr {
    let default = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), PORT);
    let Some(raw) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return default;
    };
    let text = raw.split_once("://").map_or(raw, |(_, rest)| rest);
    let text = text.split('/').next().unwrap_or("");
    let (host, port) = if text.starts_with('[') {
        let Some((host, rest)) = text.split_once(']') else {
            return default;
        };
        if rest.is_empty() {
            (host, PORT)
        } else if let Some(port) = rest.strip_prefix(':').and_then(|p| p.parse().ok()) {
            (host, port)
        } else {
            return default;
        }
    } else if text.parse::<IpAddr>().is_ok() {
        (text, PORT)
    } else if let Some((host, port)) = text.rsplit_once(':') {
        if host.contains(':') {
            return default;
        }
        let Ok(port) = port.parse() else {
            return default;
        };
        (host, port)
    } else {
        (text, PORT)
    };
    runtimes::local_ip(host, is_host_ip).map_or(default, |ip| SocketAddr::new(ip, port))
}

/// The request that unloads `model`, Ollama's own way: a generation with nothing to say, after
/// which the model is kept for no time at all.
fn unloading(model: &str) -> String {
    http::post("/api/generate", &serde_json::json!({ "model": model, "keep_alive": 0 }))
}

/// The request to `path` that loads `model` and asks for nothing else: `/api/generate` with no
/// prompt, or `/api/embed` with nothing to embed.
fn loading(path: &str, model: &str, context: u64, keep_secs: Option<u64>) -> String {
    let mut body = serde_json::json!({ "model": model });
    if context > 0 {
        body["options"] = serde_json::json!({ "num_ctx": context });
    }
    // Kept for no time at all would unload it again.
    if let Some(secs) = keep_secs {
        body["keep_alive"] = secs.max(1).into();
    }
    http::post(path, &body)
}

/// What the Ollama at `address`, whose processes are `family` (itself first), holds and has.
/// Each model it holds runs in a process of its own, a runner started with the model's file:
/// what that runner holds on each card is where the model sits.
pub fn report(address: SocketAddr, family: &[u32], held: &[gpu::Held]) -> Result<Report> {
    let mut loaded = parse(&http::get(WHO, address, "/api/ps")?)?;
    let runners: Vec<(u32, String)> = family
        .iter()
        .skip(1)
        .filter_map(|&pid| {
            let command = procs::command(pid);
            runtimes::flag(&command, &["--model"]).map(|file| (pid, file.to_owned()))
        })
        .collect();
    let one_model = loaded.len() == 1;
    // All the questions of where a model sits get as long as one answer may: the list is
    // whatever answers at the address, and could name thousands of models.
    let deadline = Instant::now() + http::PATIENCE;
    for model in &mut loaded {
        // One runner for one model needs no asking; with more, Ollama names each model's file.
        let runner = match runners.as_slice() {
            [] => None,
            [(pid, _)] if one_model => Some(*pid),
            _ => file_of(address, &model.name, deadline)
                .and_then(|file| runners.iter().find(|(_, of)| *of == file))
                .map(|(pid, _)| *pid),
        };
        if let Some(pid) = runner {
            model.cards = runtimes::cards_of(&procs::family(pid), held);
        }
    }
    // A list that cannot be read leaves only that part of the view empty.
    let installed = http::get(WHO, address, "/api/tags")
        .and_then(|body| tags(&body))
        .unwrap_or_default()
        .into_iter()
        .filter(|model| !loaded.iter().any(|held| held.name == model.name))
        .collect();
    Ok(Report {
        loaded,
        installed,
        ..Report::default()
    })
}

/// The file Ollama loads `model` from, as `/api/show` names it in the model's Modelfile, if it
/// answers before `deadline`. Asking this loads nothing.
fn file_of(address: SocketAddr, model: &str, deadline: Instant) -> Option<String> {
    let patience = deadline
        .checked_duration_since(Instant::now())
        .filter(|left| !left.is_zero())?;
    let request = http::post("/api/show", &serde_json::json!({ "model": model }));
    model_file(&http::ask(WHO, address, &request, patience).ok()?)
}

/// The line "FROM /usr/share/ollama/.ollama/models/blobs/sha256-…" of the Modelfile in what
/// `/api/show` answers.
fn model_file(body: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct Show {
        #[serde(default)]
        modelfile: String,
    }
    let show: Show = serde_json::from_str(body).ok()?;
    let path = show.modelfile.lines().find_map(|line| line.strip_prefix("FROM /"))?;
    Some(format!("/{}", path.trim()))
}

/// What `/api/ps` answers: the models in memory, each with how much it takes in all, how much
/// of that is on graphics cards, and when Ollama lets go of it.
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
        name: short(&model.name),
        memory_mib: model.size >> 20,
        gpu_mib: model.size_vram >> 20,
        context: model.context_length,
        unloads_at: model.expires_at.as_deref().and_then(seconds_since_1970),
        in_ram_percent: (model.size > 0).then(|| {
            let in_ram = u128::from(model.size.saturating_sub(model.size_vram));
            ((in_ram * 100 + u128::from(model.size) / 2) / u128::from(model.size)) as u32
        }),
        ..Loaded::default()
    });
    Ok(models.collect())
}

/// What `/api/tags` answers: every model Ollama has, with the size of its files.
fn tags(body: &str) -> Result<Vec<Installed>> {
    #[derive(Deserialize)]
    struct Tags {
        #[serde(default)]
        models: Vec<Tag>,
    }
    #[derive(Deserialize)]
    struct Tag {
        name: String,
        size: Option<u64>,
    }
    let tags: Tags = serde_json::from_str(body).context("unexpected list of models from Ollama")?;
    let models = tags.models.into_iter().map(|tag| Installed {
        name: short(&tag.name),
        mib: tag.size.map(|bytes| bytes >> 20),
    });
    Ok(models.collect())
}

/// A model's name as people write it: "qwen3:8b", and "bge-m3-vault" for "bge-m3-vault:latest".
fn short(name: &str) -> String {
    name.strip_suffix(":latest").unwrap_or(name).to_owned()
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
    use std::{
        io::{Read, Write},
        process::Command,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        thread,
    };

    use super::*;

    /// What `/api/show` answered for three models of this PC, on 2026-11-23, shortened.
    #[test]
    fn only_a_model_that_calls_tools_is_offered_to_an_agent() {
        assert!(uses_tools(r#"{"capabilities":["completion","tools","thinking"]}"#));
        assert!(!uses_tools(r#"{"capabilities":["completion"]}"#));
        assert!(!uses_tools(r#"{"capabilities":["embedding"]}"#));
        assert!(!uses_tools("not json"));
    }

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
        // All of it is on the card: nothing spilled.
        assert_eq!((loaded[0].in_ram_percent, loaded[0].spilled()), (Some(0), None));
        assert!(parse(r#"{"models":[]}"#).unwrap().is_empty());
    }

    #[test]
    fn a_model_that_did_not_fit_on_the_card_is_seen_to_have_spilled() {
        // phi4 with too little of the card free: Ollama kept 48% of it in the PC's memory.
        let body = r#"{"models":[{"name":"phi4:14b","size":9812000000,"size_vram":5100000000,
            "context_length":4096,"expires_at":"2026-11-21T03:17:48Z"}]}"#;
        let phi4 = &parse(body).unwrap()[0];
        assert_eq!(phi4.spilled(), Some(48));
        // On a PC without a card it runs on the processor alone.
        let none = r#"{"models":[{"name":"qwen3:8b","size":5000000000,"size_vram":0}]}"#;
        assert_eq!(parse(none).unwrap()[0].spilled(), Some(100));
    }

    /// As this PC's Ollama (0.40.12) took them on 2026-11-28: bge-m3 came back with 8,192
    /// tokens and the time it had left, and vault-brain's next request did not load it anew.
    #[test]
    fn a_model_is_loaded_as_it_was_and_asked_for_nothing_else() {
        let body = |request: String| -> serde_json::Value {
            let (_, body) = request.split_once("\r\n\r\n").unwrap();
            serde_json::from_str(body).unwrap()
        };
        let asked = loading("/api/embed", "bge-m3", 8192, Some(2640));
        assert!(asked.starts_with("POST /api/embed "));
        assert_eq!(
            body(asked),
            serde_json::json!({ "model": "bge-m3", "options": { "num_ctx": 8192 }, "keep_alive": 2640 })
        );
        // What Ollama did not tell is left to it; and a model is never loaded only to be dropped.
        assert_eq!(
            body(loading("/api/generate", "qwen3:8b", 0, None)),
            serde_json::json!({ "model": "qwen3:8b" })
        );
        assert_eq!(
            body(loading("/api/generate", "qwen3:8b", 0, Some(0))),
            serde_json::json!({ "model": "qwen3:8b", "keep_alive": 1 })
        );
    }

    #[test]
    fn the_models_ollama_has_are_listed_with_their_size() {
        // As this PC's Ollama (0.40.12) answers, cut short.
        let body = r#"{"models":[{"name":"phi4:14b","model":"phi4:14b","modified_at":"2026-11-13T22:44:34.126217166-08:00",
            "size":9053116391,"digest":"ac896e5b8b34","details":{"format":"gguf","family":"phi3","parameter_size":"14.7B",
            "quantization_level":"Q4_K_M"}},{"name":"bge-m3-vault:latest","size":1157671198}]}"#;
        assert_eq!(
            tags(body).unwrap(),
            [
                Installed {
                    name: "phi4:14b".to_owned(),
                    mib: Some(8633)
                },
                Installed {
                    name: "bge-m3-vault".to_owned(),
                    mib: Some(1104)
                },
            ]
        );
    }

    #[test]
    fn the_file_of_a_model_is_read_from_its_modelfile() {
        // As this PC's Ollama answers `/api/show` for bge-m3-vault, cut short.
        let body = r##"{"modelfile":"# Modelfile generated by \"ollama show\"\n# To build a new Modelfile based on this, replace FROM with:\n# FROM bge-m3-vault:latest\n\nFROM /usr/share/ollama/.ollama/models/blobs/sha256-d71c675775fb4b580803d43934bdf67f1e189c0ca502edfcd7d84ee2adf24a3e\nTEMPLATE {{ .Prompt }}\n","details":{"runner":"llamacpp"}}"##;
        assert_eq!(
            model_file(body).as_deref(),
            Some(
                "/usr/share/ollama/.ollama/models/blobs/sha256-d71c675775fb4b580803d43934bdf67f1e189c0ca502edfcd7d84ee2adf24a3e"
            )
        );
        assert_eq!(model_file(r#"{"modelfile":"FROM llama3"}"#), None);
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
    fn ollama_host_is_respected_when_local_and_defaults_safely() {
        let addr = |text: &str| text.parse::<SocketAddr>().unwrap();
        let none = |_: IpAddr| false;
        assert_eq!(parse_host(None, none), addr("127.0.0.1:11434"));
        assert_eq!(parse_host(Some(""), none), addr("127.0.0.1:11434"));
        assert_eq!(parse_host(Some("127.0.0.1:11435"), none), addr("127.0.0.1:11435"));
        assert_eq!(
            parse_host(Some("http://127.0.0.1:11435/"), none),
            addr("127.0.0.1:11435")
        );
        assert_eq!(
            parse_host(Some("http://localhost:11436"), none),
            addr("127.0.0.1:11436")
        );
        assert_eq!(parse_host(Some("localhost"), none), addr("127.0.0.1:11434"));
        assert_eq!(parse_host(Some("0.0.0.0"), none), addr("127.0.0.1:11434"));
        assert_eq!(parse_host(Some("[::1]:11437"), none), addr("[::1]:11437"));
        assert_eq!(parse_host(Some("::1"), none), addr("[::1]:11434"));
        // Off-host / external targets fall back to default loopback.
        assert_eq!(
            parse_host(Some("http://93.184.216.34:11435"), none),
            addr("127.0.0.1:11434")
        );
        assert_eq!(
            parse_host(Some("remote.example.com:11435"), none),
            addr("127.0.0.1:11434")
        );
    }

    /// A size no model has is still counted in full, not wrapped around to "all on the card".
    #[test]
    fn a_model_of_any_size_is_counted_in_full() {
        let body = format!(r#"{{"models":[{{"name":"huge","size":{},"size_vram":0}}]}}"#, u64::MAX);
        assert_eq!(parse(&body).unwrap()[0].in_ram_percent, Some(100));
    }

    /// An Ollama stand-in at a port of its own that holds `models` and has nothing else, and
    /// answers each `/api/show`, which it counts, after `slow`.
    fn stand_in(models: usize, slow: Duration) -> (SocketAddr, Arc<AtomicUsize>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let shown = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&shown);
        let held: Vec<serde_json::Value> = (0..models)
            .map(|n| serde_json::json!({"name": format!("m{n}"), "size": 1 << 30, "size_vram": 1 << 30}))
            .collect();
        let ps = serde_json::json!({ "models": held }).to_string();
        // Left to run until the tests end.
        thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let (ps, counted) = (ps.clone(), Arc::clone(&counted));
                thread::spawn(move || {
                    let mut request = [0; 512];
                    let read = stream.read(&mut request).unwrap_or(0);
                    let request = String::from_utf8_lossy(&request[..read]);
                    let body = if request.starts_with("GET /api/ps ") {
                        ps
                    } else if request.starts_with("POST /api/show ") {
                        counted.fetch_add(1, Ordering::SeqCst);
                        thread::sleep(slow);
                        r#"{"modelfile":"FROM /m/elsewhere"}"#.to_owned()
                    } else {
                        r#"{"models":[]}"#.to_owned()
                    };
                    let _ = stream.write_all(format!("HTTP/1.0 200 OK\r\n\r\n{body}").as_bytes());
                });
            }
        });
        (address, shown)
    }

    /// Where each model sits is asked only to tell its runner among several: with none to
    /// tell, nothing is asked.
    #[test]
    fn ollama_is_not_asked_where_its_models_sit_when_it_runs_no_runner() {
        let (address, shown) = stand_in(5, Duration::ZERO);
        let report = report(address, &[std::process::id()], &[]).unwrap();
        assert_eq!(report.loaded.len(), 5);
        assert_eq!(shown.load(Ordering::SeqCst), 0);
    }

    /// However many models it lists, asking where each sits takes as long as one answer may.
    #[test]
    fn asking_where_its_models_sit_takes_no_longer_than_one_answer_may() {
        // A runner as Ollama starts one: its command names a model's file.
        let mut runner = Command::new("sh")
            .args(["-c", "sleep 30; :", "--model", "/m/a"])
            .spawn()
            .unwrap();
        let (address, shown) = stand_in(8, Duration::from_millis(300));
        let asked = Instant::now();
        let report = report(address, &[std::process::id(), runner.id()], &[]);
        let took = asked.elapsed();
        runner.kill().unwrap();
        runner.wait().unwrap();
        assert_eq!(report.unwrap().loaded.len(), 8);
        assert!(took < Duration::from_millis(1500), "took {took:?}");
        assert!(shown.load(Ordering::SeqCst) < 8);
    }
}
