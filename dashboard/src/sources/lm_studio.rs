//! LM Studio: the models it holds, and those it has that it could load, with their size.
//!
//! Asked only at an address where one of its own processes already listens, which it does while
//! its server runs ("Start server" in the app, or `lms server start`). Its `lms` command is never
//! run: it starts LM Studio when LM Studio is not running.

use std::net::SocketAddr;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::{
    model::Loaded,
    sources::{
        gpu, http, procs,
        runtimes::{self, Installed, Report},
    },
};

/// Where LM Studio's server listens unless it is told otherwise: tried first among the
/// addresses its processes listen on.
const PORT: u16 = 1234;
/// How many of the addresses its processes listen on are tried: the app listens on a few of
/// its own, which answer nothing useful.
const TRIES: usize = 4;
const WHO: &str = "LM Studio";

/// What the LM Studio whose processes are `family`, listening on `addresses`, holds and has.
pub fn report(addresses: &[SocketAddr], family: &[u32], held: &[gpu::Held]) -> Result<Report> {
    if addresses.is_empty() {
        bail!("LM Studio's server is off: other programs, and this window, can ask it only while it runs");
    }
    let mut addresses = addresses.to_vec();
    addresses.sort_by_key(|address| address.port() != PORT);
    for address in addresses.into_iter().take(TRIES) {
        let report = http::get(WHO, address, "/api/v1/models")
            .and_then(|body| models(&body))
            .or_else(|_| http::get(WHO, address, "/api/v0/models").and_then(|body| models_before_v1(&body)));
        if let Ok(mut report) = report {
            // Its models share its processes: what they hold on a card is one model's only
            // while it holds one. Exclude Electron's own GUI processes (`--type=…`), which
            // hold memory on the display card even when the model sits on another card.
            if let [model] = report.loaded.as_mut_slice() {
                let workers: Vec<u32> = family
                    .iter()
                    .copied()
                    .filter(|&pid| !procs::command(pid).iter().any(|word| word.starts_with("--type=")))
                    .collect();
                model.cards = runtimes::cards_of(&workers, held);
            }
            return Ok(report);
        }
    }
    bail!("LM Studio's server does not answer")
}

/// What `/api/v1/models` answers (LM Studio 0.4 and later): every model it has, with the size
/// of its file, and each instance of it that is loaded.
fn models(body: &str) -> Result<Report> {
    #[derive(Deserialize)]
    struct List {
        models: Vec<Model>,
    }
    #[derive(Deserialize)]
    struct Model {
        key: String,
        size_bytes: Option<u64>,
        #[serde(default)]
        loaded_instances: Vec<Instance>,
    }
    #[derive(Deserialize)]
    struct Instance {
        id: String,
        config: Option<Config>,
    }
    #[derive(Deserialize)]
    struct Config {
        context_length: Option<u64>,
    }
    let list: List = serde_json::from_str(body).context("unexpected list of models from LM Studio")?;
    let mut report = Report::default();
    for model in list.models {
        if model.loaded_instances.is_empty() {
            report.installed.push(Installed {
                name: model.key,
                mib: model.size_bytes.map(|bytes| bytes >> 20),
            });
            continue;
        }
        report
            .loaded
            .extend(model.loaded_instances.into_iter().map(|instance| Loaded {
                name: instance.id,
                context: instance.config.and_then(|config| config.context_length).unwrap_or(0),
                ..Loaded::default()
            }));
    }
    Ok(report)
}

/// What `/api/v0/models` answers (LM Studio before 0.4): every model, loaded or not, without
/// sizes.
fn models_before_v1(body: &str) -> Result<Report> {
    #[derive(Deserialize)]
    struct List {
        data: Vec<Model>,
    }
    #[derive(Deserialize)]
    struct Model {
        id: String,
        #[serde(default)]
        state: String,
        loaded_context_length: Option<u64>,
    }
    let list: List = serde_json::from_str(body).context("unexpected list of models from LM Studio")?;
    let mut report = Report::default();
    for model in list.data {
        match model.state.as_str() {
            "loaded" => report.loaded.push(Loaded {
                name: model.id,
                context: model.loaded_context_length.unwrap_or(0),
                ..Loaded::default()
            }),
            _ => report.installed.push(Installed {
                name: model.id,
                mib: None,
            }),
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_lm_studio_holds_and_has_is_read_from_its_list() {
        // The example of LM Studio's documentation for `GET /api/v1/models`, cut short (never
        // seen live: LM Studio is installed here, but its server does not run).
        let body = r#"{"models":[{"type":"llm","publisher":"google","key":"google/gemma-4-26b-a4b","display_name":"Gemma 4 26B A4B",
            "architecture":"gemma4","quantization":{"name":"Q4_K_M","bits_per_weight":4},"size_bytes":17990911801,"params_string":"26B-A4B",
            "loaded_instances":[{"id":"google/gemma-4-26b-a4b","config":{"context_length":4096,"eval_batch_size":512,"parallel":4,
            "flash_attention":true,"num_experts":8,"offload_kv_cache_to_gpu":true}}],"max_context_length":262144,"format":"gguf"},
            {"type":"embedding","publisher":"gaianet","key":"text-embedding-nomic-embed-text-v1.5-embedding","display_name":"Nomic Embed Text v1.5",
            "quantization":{"name":"F16","bits_per_weight":16},"size_bytes":274290560,"params_string":null,"loaded_instances":[],
            "max_context_length":2048,"format":"gguf"}]}"#;
        let report = models(body).unwrap();
        assert_eq!(report.loaded.len(), 1);
        assert_eq!(
            (report.loaded[0].name.as_str(), report.loaded[0].context),
            ("google/gemma-4-26b-a4b", 4096)
        );
        assert_eq!(
            report.installed,
            [Installed {
                name: "text-embedding-nomic-embed-text-v1.5-embedding".to_owned(),
                mib: Some(261)
            }]
        );
        // What another program that listens there answers is no list.
        assert!(models(r#"{"error":"Unexpected endpoint or method. (GET /api/v1/models)"}"#).is_err());
    }

    #[test]
    fn an_older_lm_studio_lists_its_models_without_sizes() {
        // The examples of LM Studio's documentation for `GET /api/v0/models`.
        let body = r#"{"object":"list","data":[{"id":"gemma-3n-e4b-it-mlx","object":"model","type":"vlm","publisher":"lmstudio-community",
            "arch":"gemma3n","compatibility_type":"mlx","quantization":"4bit","state":"loaded","max_context_length":32768,
            "loaded_context_length":4096},{"id":"meta-llama-3.1-8b-instruct","object":"model","type":"llm","state":"not-loaded",
            "max_context_length":131072}]}"#;
        let report = models_before_v1(body).unwrap();
        assert_eq!(
            (report.loaded[0].name.as_str(), report.loaded[0].context),
            ("gemma-3n-e4b-it-mlx", 4096)
        );
        assert_eq!(
            report.installed,
            [Installed {
                name: "meta-llama-3.1-8b-instruct".to_owned(),
                mib: None
            }]
        );
    }

    #[test]
    fn lm_studio_is_not_asked_while_its_server_is_off() {
        let off = report(&[], &[1], &[]).unwrap_err();
        assert!(format!("{off:#}").starts_with("LM Studio's server is off"));
    }
}
