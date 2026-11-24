//! The programs that run language models, asked what they hold: which models are in memory,
//! on which graphics card, whether part of one spilled into the PC's memory, how busy and how
//! fast they are, and which models they have that could be loaded.
//!
//! Each is asked over its own local web address, with little patience, and only while its view
//! is open. Where it listens is read from how it was started (`--port 8080`), else from the
//! sockets its processes listen on (only the user's own processes tell), else its own default.
//! Nothing here loads or unloads a model, and LM Studio is only asked while its server already
//! runs: its `lms` command would start LM Studio.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use anyhow::Result;
use serde::Serialize;

use crate::{
    model::{Loaded, OnCard},
    sources::{gpu, llama_server, llama_swap, lm_studio, ollama, procs, vllm},
};

/// A program the window knows how to ask about its models.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Runtime {
    Ollama,
    /// llama.cpp's own server, `llama-server`.
    LlamaServer,
    /// llama-swap, which starts a server for a model when it is asked for, and stops it again.
    LlamaSwap,
    LmStudio,
    Vllm,
}

impl Runtime {
    /// The runtime a model item's `runtime` names (as `sight` names them); `None` for a program
    /// the window knows no questions for.
    pub fn of(key: &str) -> Option<Self> {
        Some(match key {
            "ollama" => Self::Ollama,
            "llama.cpp" => Self::LlamaServer,
            "llama-swap" => Self::LlamaSwap,
            "lm-studio" => Self::LmStudio,
            "vllm" => Self::Vllm,
            _ => return None,
        })
    }
}

/// What a runtime holds in memory, and what it has that it could load.
#[derive(Clone, PartialEq, Debug, Default, Serialize)]
pub struct Report {
    pub loaded: Vec<Loaded>,
    /// The models it has and does not hold, in its own order.
    pub installed: Vec<Installed>,
}

/// A model a runtime has and does not hold in memory.
#[derive(Clone, PartialEq, Eq, Debug, Serialize)]
pub struct Installed {
    pub name: String,
    /// The size of its file; `None` where the runtime does not say.
    pub mib: Option<u64>,
}

/// Asks `runtime`, whose topmost process is `pid`, what it holds and has.
pub fn look(runtime: Runtime, pid: u32) -> Result<Report> {
    let family = procs::family(pid);
    let command = procs::command(pid);
    // Without the card tool the models are still listed; only where each sits is not known.
    let held = gpu::held_on_every_card().unwrap_or_default();
    match runtime {
        Runtime::Ollama => {
            let address = procs::listening(&[pid])
                .into_iter()
                .next()
                .unwrap_or_else(|| local("127.0.0.1", ollama::PORT));
            ollama::report(address, &family, &held)
        }
        Runtime::LlamaServer => {
            let mut model = llama_server::loaded(address(&command, pid, llama_server::PORT), &command)?;
            model.cards = cards_of(&family, &held);
            Ok(Report {
                loaded: vec![model],
                installed: Vec::new(),
            })
        }
        Runtime::LlamaSwap => {
            let address = flag(&command, &["--listen", "-listen"])
                .and_then(listen_address)
                .or_else(|| procs::listening(&[pid]).into_iter().next())
                .unwrap_or_else(|| local("127.0.0.1", llama_swap::PORT));
            llama_swap::report(address, pid, &command, &family, &held)
        }
        Runtime::LmStudio => lm_studio::report(&procs::listening(&family), &family, &held),
        Runtime::Vllm => vllm::report(address(&command, pid, vllm::PORT), &family, &held),
    }
}

/// What the processes `pids` hold on each graphics card, the first card first.
pub fn cards_of(pids: &[u32], held: &[gpu::Held]) -> Vec<OnCard> {
    let mut cards: Vec<OnCard> = Vec::new();
    for held in held.iter().filter(|held| pids.contains(&held.pid)) {
        match cards.iter_mut().find(|on| on.card == held.card) {
            Some(on) => on.mib += held.mib,
            None => cards.push(OnCard {
                card: held.card,
                mib: held.mib,
            }),
        }
    }
    cards.sort_by_key(|on| on.card);
    cards
}

/// Where a program started with `command` waits for requests: the address its command names
/// (`--host`, `--port`), else where process `pid` listens, else its own default port.
fn address(command: &[String], pid: u32, default: u16) -> SocketAddr {
    let host = flag(command, &["--host"]).unwrap_or("127.0.0.1");
    match flag(command, &["--port"]).and_then(|port| port.parse().ok()) {
        Some(port) => local(host, port),
        None => procs::listening(&[pid])
            .into_iter()
            .next()
            .unwrap_or_else(|| local(host, default)),
    }
}

/// The value of the first of the options `names` in `command`, written either `--port 8080`
/// or `--port=8080`.
pub fn flag<'a>(command: &'a [String], names: &[&str]) -> Option<&'a str> {
    let mut words = command.iter();
    while let Some(word) = words.next() {
        for name in names {
            if word == name {
                return words.next().map(String::as_str);
            }
            if let Some(value) = word.strip_prefix(name).and_then(|rest| rest.strip_prefix('=')) {
                return Some(value);
            }
        }
    }
    None
}

/// The address at which this PC reaches a program that listens on `host`: one that listens on
/// every address (`0.0.0.0`, `::`) or on a name is reached at this PC's own.
pub fn local(host: &str, port: u16) -> SocketAddr {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let ip = match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        Ok(IpAddr::V6(ip)) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        Ok(ip) => ip,
        Err(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
    };
    SocketAddr::new(ip, port)
}

/// An address as Go programs take it: ":8080", "127.0.0.1:8080", "[::]:8080", "localhost:8080";
/// or as a web address names it: "http://127.0.0.1:5800/v1".
pub fn listen_address(text: &str) -> Option<SocketAddr> {
    let text = text.split_once("://").map_or(text, |(_, rest)| rest);
    let text = text.split('/').next()?;
    let (host, port) = text.rsplit_once(':')?;
    Some(local(host, port.parse().ok()?))
}

/// The sum of every sample of `name` in Prometheus's text format, whatever its labels:
/// `vllm:num_requests_running{model_name="qwen"} 2.0`. `None` where there is none.
pub fn metric(text: &str, name: &str) -> Option<f64> {
    let values = text.lines().filter(|line| !line.starts_with('#')).filter_map(|line| {
        let rest = line.strip_prefix(name)?;
        // The labels end at the last brace: a label's value may hold a space.
        let rest = match rest.strip_prefix('{') {
            Some(labels) => &labels[labels.rfind('}')? + 1..],
            None => rest,
        };
        // A sample of another series that starts with the same name ("…_total") is not this one.
        if !rest.starts_with([' ', '\t']) {
            return None;
        }
        let value: f64 = rest.split_whitespace().next()?.parse().ok()?;
        value.is_finite().then_some(value)
    });
    values.reduce(|sum, value| sum + value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_owned).collect()
    }

    #[test]
    fn an_option_is_read_both_ways_it_is_written() {
        let command = words("llama-server -m /models/q.gguf --port 8081 --host=0.0.0.0 -ngl 99");
        assert_eq!(flag(&command, &["--port"]), Some("8081"));
        assert_eq!(flag(&command, &["--host"]), Some("0.0.0.0"));
        assert_eq!(flag(&command, &["-ngl", "--n-gpu-layers"]), Some("99"));
        assert_eq!(flag(&command, &["--alias"]), None);
        // An option whose name starts the same is another option.
        assert_eq!(flag(&words("vllm serve q --port-offset 3"), &["--port"]), None);
    }

    #[test]
    fn a_program_that_listens_everywhere_is_reached_at_this_pc() {
        let address = |text: &str| text.parse::<SocketAddr>().unwrap();
        assert_eq!(local("0.0.0.0", 8000), address("127.0.0.1:8000"));
        assert_eq!(local("::", 8000), address("[::1]:8000"));
        assert_eq!(local("localhost", 8000), address("127.0.0.1:8000"));
        assert_eq!(local("10.43.83.1", 8000), address("10.43.83.1:8000"));
        assert_eq!(listen_address(":8080"), Some(address("127.0.0.1:8080")));
        assert_eq!(listen_address("[::]:9292"), Some(address("[::1]:9292")));
        assert_eq!(listen_address("http://127.0.0.1:5800"), Some(address("127.0.0.1:5800")));
        assert_eq!(
            listen_address("http://localhost:5801/v1"),
            Some(address("127.0.0.1:5801"))
        );
        assert_eq!(listen_address("8080"), None);
    }

    #[test]
    fn a_metric_is_summed_over_its_labels() {
        let text = r#"# HELP vllm:num_requests_running Number of requests in model execution batches.
# TYPE vllm:num_requests_running gauge
vllm:num_requests_running{engine="0",model_name="Qwen/Qwen2.5 1.5B"} 2.0
vllm:num_requests_running{engine="1",model_name="Qwen/Qwen2.5 1.5B"} 1.0
vllm:num_requests_running_total 7.0
llamacpp:requests_processing 1
llamacpp:n_tokens_max NaN
"#;
        assert_eq!(metric(text, "vllm:num_requests_running"), Some(3.0));
        assert_eq!(metric(text, "llamacpp:requests_processing"), Some(1.0));
        assert_eq!(metric(text, "llamacpp:n_tokens_max"), None);
        assert_eq!(metric(text, "vllm:num_requests_waiting"), None);
    }

    #[test]
    fn what_a_runtime_holds_on_each_card_is_added_up_by_card() {
        let held = [
            gpu::Held {
                card: 1,
                pid: 20,
                mib: 800,
            },
            gpu::Held {
                card: 0,
                pid: 21,
                mib: 300,
            },
            gpu::Held {
                card: 1,
                pid: 21,
                mib: 60,
            },
            gpu::Held {
                card: 0,
                pid: 99,
                mib: 5000,
            },
        ];
        assert_eq!(
            cards_of(&[20, 21], &held),
            [OnCard { card: 0, mib: 300 }, OnCard { card: 1, mib: 860 }]
        );
        assert!(cards_of(&[7], &held).is_empty());
    }
}
