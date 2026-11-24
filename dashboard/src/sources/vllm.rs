//! vLLM: the model it serves, how many requests it answers and how many wait, and how fast it
//! writes, from its `/v1/models` and its `/metrics`.
//!
//! vLLM takes most of a graphics card for itself however small its model (`--gpu-memory-
//! utilization`, nine tenths unless told otherwise), so what it holds on the card says nothing
//! of whether the model fits. Whether part of it was put in the PC's memory (`--cpu-offload-gb`)
//! it does not say as a share of the model: the window says nothing of that.

use std::net::SocketAddr;

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::{
    model::{Loaded, Speed, rate},
    sources::{
        gpu, http,
        runtimes::{self, Report},
    },
};

/// Where vLLM listens unless it is told otherwise.
pub const PORT: u16 = 8000;
const WHO: &str = "vLLM";

/// What the vLLM at `address`, whose processes are `family`, serves.
pub fn report(address: SocketAddr, family: &[u32], held: &[gpu::Held]) -> Result<Report> {
    let models = http::get(WHO, address, "/v1/models")?;
    let metrics = http::get(WHO, address, "/metrics").ok();
    let mut loaded = read(&models, metrics.as_deref())?;
    if let [model] = loaded.as_mut_slice() {
        model.cards = runtimes::cards_of(family, held);
    }
    Ok(Report {
        loaded,
        installed: Vec::new(),
    })
}

/// What `/v1/models` and `/metrics` answer. An adapter (a LoRA, which names the model it rides
/// on as its parent) is no model of its own in memory, and is left out.
fn read(models: &str, metrics: Option<&str>) -> Result<Vec<Loaded>> {
    #[derive(Deserialize)]
    struct List {
        data: Vec<Model>,
    }
    #[derive(Deserialize)]
    struct Model {
        id: String,
        parent: Option<String>,
        max_model_len: Option<u64>,
    }
    let list: List = serde_json::from_str(models).context("unexpected list of models from vLLM")?;
    let speed = metrics.map(speed).unwrap_or_default();
    let models = list
        .data
        .into_iter()
        .filter(|model| model.parent.is_none())
        .map(|model| Loaded {
            name: model.id,
            context: model.max_model_len.unwrap_or(0),
            speed,
            ..Loaded::default()
        });
    Ok(models.collect())
}

/// How busy and how fast it is: how long each token took on average since it started, which
/// newer vLLM calls `inter_token_latency_seconds` and older `time_per_output_token_seconds`.
fn speed(metrics: &str) -> Speed {
    let count = |name: &str| runtimes::metric(metrics, name).map(|value| value as u32);
    let pace = ["vllm:inter_token_latency_seconds", "vllm:time_per_output_token_seconds"]
        .iter()
        .find_map(|name| {
            let seconds = runtimes::metric(metrics, &format!("{name}_sum"))?;
            let tokens = runtimes::metric(metrics, &format!("{name}_count"))?;
            // Before its first token the time is none: `rate` takes no division by it.
            rate(tokens / seconds)
        });
    Speed {
        tokens_per_second: pace,
        answering: count("vllm:num_requests_running"),
        waiting: count("vllm:num_requests_waiting"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_vllm_serves_is_read_with_how_busy_and_fast_it_is() {
        // As vLLM's documentation shows them (never seen live: vLLM does not run on this PC).
        let models = r#"{"object":"list","data":[{"id":"Qwen/Qwen2.5-1.5B-Instruct","object":"model","created":1763900000,
            "owned_by":"vllm","root":"Qwen/Qwen2.5-1.5B-Instruct","parent":null,"max_model_len":32768,"permission":[]},
            {"id":"sql-lora","object":"model","owned_by":"vllm","root":"/adapters/sql","parent":"Qwen/Qwen2.5-1.5B-Instruct"}]}"#;
        let metrics = r#"# HELP vllm:num_requests_running Number of requests in model execution batches.
# TYPE vllm:num_requests_running gauge
vllm:num_requests_running{engine="0",model_name="Qwen/Qwen2.5-1.5B-Instruct"} 3.0
# HELP vllm:num_requests_waiting Number of requests waiting to be processed.
# TYPE vllm:num_requests_waiting gauge
vllm:num_requests_waiting{engine="0",model_name="Qwen/Qwen2.5-1.5B-Instruct"} 0.0
# HELP vllm:inter_token_latency_seconds Histogram of inter-token latency in seconds.
# TYPE vllm:inter_token_latency_seconds histogram
vllm:inter_token_latency_seconds_bucket{engine="0",le="0.01",model_name="Qwen/Qwen2.5-1.5B-Instruct"} 120.0
vllm:inter_token_latency_seconds_bucket{engine="0",le="+Inf",model_name="Qwen/Qwen2.5-1.5B-Instruct"} 2000.0
vllm:inter_token_latency_seconds_count{engine="0",model_name="Qwen/Qwen2.5-1.5B-Instruct"} 2000.0
vllm:inter_token_latency_seconds_sum{engine="0",model_name="Qwen/Qwen2.5-1.5B-Instruct"} 25.0
"#;
        let loaded = read(models, Some(metrics)).unwrap();
        assert_eq!(loaded.len(), 1, "the adapter rides on its model");
        assert_eq!(
            (loaded[0].name.as_str(), loaded[0].context),
            ("Qwen/Qwen2.5-1.5B-Instruct", 32768)
        );
        assert_eq!(
            loaded[0].speed,
            Speed {
                tokens_per_second: Some(80),
                answering: Some(3),
                waiting: Some(0)
            }
        );
        assert_eq!(
            loaded[0].speed.words(),
            ["answering 3 requests", "about 80 tokens a second when it answers"]
        );
        // An older vLLM, before it has written a token.
        let older = "vllm:time_per_output_token_seconds_count{model_name=\"q\"} 0.0\nvllm:time_per_output_token_seconds_sum{model_name=\"q\"} 0.0\n";
        assert_eq!(speed(older).tokens_per_second, None);
        // Without `/metrics` it says only what it serves.
        assert_eq!(read(models, None).unwrap()[0].speed, Speed::default());
    }
}
