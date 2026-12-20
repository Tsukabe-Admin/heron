//! llama.cpp's own server, `llama-server`: the model it holds, how much of the model it was
//! told to keep off the graphics card, and how busy and how fast it is.
//!
//! It names its model at `/v1/models` and how much it reads at once at `/props`. `/slots` says
//! which of its request slots are answering; `/metrics`, only when it was started with
//! `--metrics`, also how fast it writes. Reading `/metrics` restarts the averages it keeps
//! between two readings; the counts it keeps from its start, which are what is used here, stay.

use std::{
    io::{self, BufReader, Read},
    net::SocketAddr,
    path::Path,
};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::{
    model::{Loaded, Speed, rate},
    sources::{http, procs, runtimes},
};

/// Where `llama-server` listens unless it is told otherwise.
pub const PORT: u16 = 8080;
const WHO: &str = "llama.cpp";

/// The model the `llama-server` at `address`, started with `command`, holds. `key` is shown to
/// one that asks for a key (see `key`).
pub fn loaded(address: SocketAddr, command: &[String], key: Option<&str>) -> Result<Loaded> {
    let get = |path| http::get_with(WHO, address, path, key);
    let models = get("/v1/models")?;
    // Each of these can be switched off (`--no-slots`, no `--metrics`): then it says nothing.
    let props = get("/props").ok();
    let slots = get("/slots").ok();
    let metrics = get("/metrics").ok();
    let (mut model, file) = read(&models, props.as_deref(), slots.as_deref(), metrics.as_deref())?;
    let file = runtimes::flag(command, &["-m", "--model"]).map(str::to_owned).or(file);
    model.in_ram_percent = in_ram(command, file.as_deref());
    Ok(model)
}

/// The key the `llama-server` process `pid` asks for: the first it was started with
/// (`--api-key`), else the first in its environment (`LLAMA_API_KEY`), which only the user's own
/// processes tell. `None` when it asks for none, or keeps its keys in a file (`--api-key-file`).
pub fn key(pid: u32) -> Option<String> {
    let command = procs::command(pid);
    let keys = runtimes::flag(&command, &["--api-key"])
        .map(str::to_owned)
        .or_else(|| procs::variable(pid, "LLAMA_API_KEY"))?;
    keys.split(',').next().map(str::to_owned)
}

/// What `llama-server` answers: its model, named by its alias or by its file without the folder
/// and ".gguf"; how many tokens it reads at once; how busy and fast it is. Also the model's file,
/// as `/props` names it.
fn read(
    models: &str,
    props: Option<&str>,
    slots: Option<&str>,
    metrics: Option<&str>,
) -> Result<(Loaded, Option<String>)> {
    #[derive(Deserialize)]
    struct List {
        data: Vec<Entry>,
    }
    #[derive(Deserialize)]
    struct Entry {
        id: String,
        meta: Option<Meta>,
        status: Option<Status>,
    }
    #[derive(Deserialize)]
    struct Status {
        value: Option<String>,
    }
    #[derive(Deserialize)]
    struct Meta {
        n_ctx: Option<u64>,
    }
    #[derive(Deserialize)]
    struct Props {
        default_generation_settings: Option<Settings>,
        model_path: Option<String>,
    }
    #[derive(Deserialize)]
    struct Settings {
        n_ctx: Option<u64>,
    }
    let list: List = serde_json::from_str(models).context("unexpected list of models from llama.cpp")?;
    // In router mode `/v1/models` lists unloaded models too, each with `status.value`.
    let entry = list
        .data
        .into_iter()
        .find(|entry| {
            entry
                .status
                .as_ref()
                .and_then(|s| s.value.as_deref())
                .is_none_or(|v| v == "loaded")
        })
        .context("llama.cpp holds no model")?;
    let props: Option<Props> = props.and_then(|body| serde_json::from_str(body).ok());
    let context = props
        .as_ref()
        .and_then(|props| props.default_generation_settings.as_ref()?.n_ctx)
        .or(entry.meta.and_then(|meta| meta.n_ctx));
    let file = entry.id.rsplit('/').next().unwrap_or(&entry.id);
    let model = Loaded {
        name: file.strip_suffix(".gguf").unwrap_or(file).to_owned(),
        context: context.unwrap_or(0),
        speed: speed(slots, metrics),
        ..Loaded::default()
    };
    Ok((model, props.and_then(|props| props.model_path)))
}

/// How busy and how fast it is: from `/metrics` where it tells, else how many of its slots
/// are answering.
fn speed(slots: Option<&str>, metrics: Option<&str>) -> Speed {
    #[derive(Deserialize)]
    struct Slot {
        #[serde(default)]
        is_processing: bool,
    }
    let busy_slots = slots
        .and_then(|body| serde_json::from_str::<Vec<Slot>>(body).ok())
        .map(|slots| slots.iter().filter(|slot| slot.is_processing).count() as u32);
    let Some(text) = metrics else {
        return Speed {
            answering: busy_slots,
            ..Speed::default()
        };
    };
    let count = |name: &str| runtimes::metric(text, name).map(|value| value as u32);
    let written = runtimes::metric(text, "llamacpp:tokens_predicted_total");
    let writing = runtimes::metric(text, "llamacpp:tokens_predicted_seconds_total");
    Speed {
        // Before its first token the time is none: `rate` takes no division by it.
        tokens_per_second: written
            .zip(writing)
            .and_then(|(tokens, seconds)| rate(tokens / seconds)),
        answering: count("llamacpp:requests_processing").or(busy_slots),
        waiting: count("llamacpp:requests_deferred"),
    }
}

/// How much of the model, in percent of its layers, llama.cpp was told to keep off the graphics
/// card: `-ngl 20` of a model of 40 layers leaves 21 of 41 in the PC's memory, the last one
/// being the output layer, which llama.cpp counts as one more. `None` where it was given no
/// number (it then puts on the card what fits, which only its log tells), or the model's file
/// cannot be read.
pub fn in_ram(command: &[String], file: Option<&str>) -> Option<u32> {
    let on_card: u64 = runtimes::flag(command, &["-ngl", "--gpu-layers", "--n-gpu-layers"])?
        .parse()
        .ok()?;
    let file = Path::new(file?);
    let layers = u64::from(layers(file.is_absolute().then_some(file)?)?).checked_add(1)?;
    let off = layers.saturating_sub(on_card);
    let percent = off.checked_mul(100)?.checked_add(layers / 2)? / layers;
    u32::try_from(percent).ok()
}

/// How many layers the model in the GGUF file at `path` has: the `<architecture>.block_count`
/// in its header. `None` for a file this user may not read, or one that does not say.
pub fn layers(path: &Path) -> Option<u32> {
    // The path is one a running program was started with: a pipe there must not be waited on.
    read_layers(&mut BufReader::new(super::open_plain(path, true)?.0))
}

/// Bounds on a GGUF header read: a corrupt or hostile file cannot spin or overflow the stack.
const MAX_HEADER: u64 = 16 * 1024 * 1024;
const MAX_ENTRIES: u64 = 100_000;
const MAX_LAYERS: u32 = 100_000;
const MAX_DEPTH: usize = 8;

/// Reads a GGUF header up to the key that ends in ".block_count". The header lists the model's
/// shape first and its tokenizer's long lists last, so little of the file is read.
fn read_layers(file: &mut impl Read) -> Option<u32> {
    let mut file = file.take(MAX_HEADER);
    let mut magic = [0; 4];
    file.read_exact(&mut magic).ok()?;
    // Version 1 counted in 32 bits; 2 and 3 in 64.
    if &magic != b"GGUF" || read_u32(&mut file)? < 2 {
        return None;
    }
    let _tensors = read_u64(&mut file)?;
    let entries = read_u64(&mut file)?;
    if entries > MAX_ENTRIES {
        return None;
    }
    for _ in 0..entries {
        let key = read_string(&mut file)?;
        let kind = read_u32(&mut file)?;
        if key.ends_with(".block_count") {
            let layers = match kind {
                4 => read_u32(&mut file)?,
                5 => u32::try_from(read_i32(&mut file)?).ok()?,
                10 => u32::try_from(read_u64(&mut file)?).ok()?,
                11 => u32::try_from(read_i64(&mut file)?).ok()?,
                _ => return None,
            };
            return (1..=MAX_LAYERS).contains(&layers).then_some(layers);
        }
        skip(&mut file, kind, 0)?;
    }
    None
}

/// The size of a value of the GGUF type `kind` that has one: whole numbers, decimals, yes or no.
fn size_of(kind: u32) -> Option<u64> {
    match kind {
        0 | 1 | 7 => Some(1),
        2 | 3 => Some(2),
        4..=6 => Some(4),
        10..=12 => Some(8),
        _ => None,
    }
}

/// Reads past a value of the GGUF type `kind`: 8 a text, 9 a list of values of one type.
fn skip(file: &mut impl Read, kind: u32, depth: usize) -> Option<()> {
    if depth >= MAX_DEPTH {
        return None;
    }
    match kind {
        8 => {
            let length = read_u64(file)?;
            discard(file, length)
        }
        9 => {
            let inner = read_u32(file)?;
            let count = read_u64(file)?;
            match size_of(inner) {
                Some(size) => discard(file, size.checked_mul(count)?),
                None if count <= MAX_ENTRIES => (0..count).try_for_each(|_| skip(file, inner, depth + 1)),
                None => None,
            }
        }
        kind => discard(file, size_of(kind)?),
    }
}

fn discard(file: &mut impl Read, bytes: u64) -> Option<()> {
    (io::copy(&mut file.by_ref().take(bytes), &mut io::sink()).ok()? == bytes).then_some(())
}

fn read_string(file: &mut impl Read) -> Option<String> {
    let length = read_u64(file)?;
    // A key is a short name; anything longer is not a header this reads.
    if length > 1024 {
        return None;
    }
    let mut bytes = vec![0; length as usize];
    file.read_exact(&mut bytes).ok()?;
    String::from_utf8(bytes).ok()
}

fn read_u32(file: &mut impl Read) -> Option<u32> {
    let mut bytes = [0; 4];
    file.read_exact(&mut bytes).ok()?;
    Some(u32::from_le_bytes(bytes))
}

fn read_i32(file: &mut impl Read) -> Option<i32> {
    let mut bytes = [0; 4];
    file.read_exact(&mut bytes).ok()?;
    Some(i32::from_le_bytes(bytes))
}

fn read_u64(file: &mut impl Read) -> Option<u64> {
    let mut bytes = [0; 8];
    file.read_exact(&mut bytes).ok()?;
    Some(u64::from_le_bytes(bytes))
}

fn read_i64(file: &mut impl Read) -> Option<i64> {
    let mut bytes = [0; 8];
    file.read_exact(&mut bytes).ok()?;
    Some(i64::from_le_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As the `llama-server` that Ollama 0.40.12 runs for bge-m3-vault on this PC answers, cut
    /// short, with Ollama's name for the model's file changed to one a person would give it.
    const MODELS: &str = r#"{"models":[{"name":"/usr/share/ollama/.ollama/models/blobs/sha256-d71c675775fb4b580803d43934bdf67f1e189c0ca502edfcd7d84ee2adf24a3e","model":"/usr/share/ollama/.ollama/models/blobs/sha256-d71c675775fb4b580803d43934bdf67f1e189c0ca502edfcd7d84ee2adf24a3e","type":"model","capabilities":["completion"]}],"object":"list","data":[{"id":"/home/u/models/bge-m3-F16.gguf","aliases":["/home/u/models/bge-m3-F16.gguf"],"tags":[],"object":"model","created":1795480131,"owned_by":"llamacpp","meta":{"vocab_type":4,"n_vocab":250002,"n_ctx":4096,"n_ctx_train":8192,"n_embd":1024,"n_params":566703104,"size":1150828544,"ftype":"F16"}}]}"#;
    const PROPS: &str = r#"{"default_generation_settings":{"params":{"seed":4294967295,"temperature":0.800000011920929},"n_ctx":4096},"total_slots":1,"model_alias":"/home/u/models/bge-m3-F16.gguf","model_ftype":"F16","model_path":"/home/u/models/bge-m3-F16.gguf","endpoint_slots":true,"endpoint_props":false,"endpoint_metrics":false,"build_info":"b1-5320c87ff","is_sleeping":false}"#;
    const SLOTS: &str = r#"[{"id":0,"n_ctx":4096,"speculative":false,"is_processing":false,"id_task":372,"n_prompt_tokens":0,"next_token":[{"has_next_token":true,"has_new_line":false,"n_remain":-1,"n_decoded":0}]}]"#;

    #[test]
    fn the_model_a_server_holds_is_named_by_its_file() {
        // Without `--metrics` it answers 501, which leaves the speed unsaid.
        let (model, file) = read(MODELS, Some(PROPS), Some(SLOTS), None).unwrap();
        assert_eq!((model.name.as_str(), model.context), ("bge-m3-F16", 4096));
        assert_eq!(
            model.speed,
            Speed {
                answering: Some(0),
                ..Speed::default()
            }
        );
        assert_eq!(file.as_deref(), Some("/home/u/models/bge-m3-F16.gguf"));
        // With `--alias`, the alias is its name; `--no-slots` and no `/props` say less.
        let alias = r#"{"object":"list","data":[{"id":"qwen3-8b","object":"model","meta":{"n_ctx":8192}}]}"#;
        let (model, file) = read(alias, None, None, None).unwrap();
        assert_eq!((model.name.as_str(), model.context, file), ("qwen3-8b", 8192, None));
        assert_eq!(model.speed, Speed::default());
        assert!(read(r#"{"object":"list","data":[]}"#, None, None, None).is_err());
    }

    #[test]
    fn with_metrics_a_server_tells_how_fast_it_writes() {
        // Named as llama.cpp's server-task.cpp names them (never seen live: the server here has
        // no `--metrics`).
        let metrics = "\
# HELP llamacpp:prompt_tokens_total Number of prompt tokens processed, excluding cached tokens
# TYPE llamacpp:prompt_tokens_total counter
llamacpp:prompt_tokens_total 2048
# HELP llamacpp:tokens_predicted_total Number of generation tokens processed
# TYPE llamacpp:tokens_predicted_total counter
llamacpp:tokens_predicted_total 4100
# HELP llamacpp:tokens_predicted_seconds_total Total time spent generating tokens
# TYPE llamacpp:tokens_predicted_seconds_total counter
llamacpp:tokens_predicted_seconds_total 100.5
# HELP llamacpp:predicted_tokens_seconds Average generation throughput in tokens/s
# TYPE llamacpp:predicted_tokens_seconds gauge
llamacpp:predicted_tokens_seconds 0
# HELP llamacpp:requests_processing Number of requests processing
# TYPE llamacpp:requests_processing gauge
llamacpp:requests_processing 1
# HELP llamacpp:requests_deferred Number of requests deferred
# TYPE llamacpp:requests_deferred gauge
llamacpp:requests_deferred 2
";
        let speed = speed(Some(SLOTS), Some(metrics));
        assert_eq!(
            speed,
            Speed {
                tokens_per_second: Some(41),
                answering: Some(1),
                waiting: Some(2)
            }
        );
        assert_eq!(
            speed.words(),
            [
                "answering 1 request, 2 waiting",
                "about 41 tokens a second when it answers"
            ]
        );
        // Before it has written anything, no speed.
        let fresh = "llamacpp:tokens_predicted_total 0\nllamacpp:tokens_predicted_seconds_total 0\n";
        assert_eq!(speed_of(fresh), None);
    }

    fn speed_of(metrics: &str) -> Option<u32> {
        speed(None, Some(metrics)).tokens_per_second
    }

    /// A GGUF header: its architecture, a list of tokens to read past, and its layers.
    fn gguf(layers: u32) -> Vec<u8> {
        let mut file = b"GGUF".to_vec();
        file.extend(3u32.to_le_bytes());
        file.extend(0u64.to_le_bytes());
        file.extend(3u64.to_le_bytes());
        let text = |file: &mut Vec<u8>, text: &str| {
            file.extend((text.len() as u64).to_le_bytes());
            file.extend(text.as_bytes());
        };
        text(&mut file, "general.architecture");
        file.extend(8u32.to_le_bytes());
        text(&mut file, "qwen3");
        text(&mut file, "tokenizer.ggml.tokens");
        file.extend(9u32.to_le_bytes());
        file.extend(8u32.to_le_bytes());
        file.extend(2u64.to_le_bytes());
        text(&mut file, "<s>");
        text(&mut file, "hello");
        text(&mut file, "qwen3.block_count");
        file.extend(4u32.to_le_bytes());
        file.extend(layers.to_le_bytes());
        file
    }

    #[test]
    fn the_layers_of_a_model_are_read_from_its_files_header() {
        assert_eq!(read_layers(&mut gguf(36).as_slice()), Some(36));
        assert_eq!(read_layers(&mut &b"GGML not a gguf file"[..]), None);
        // Cut off before it says.
        let whole = gguf(36);
        assert_eq!(read_layers(&mut &whole[..whole.len() - 6]), None);
    }

    #[test]
    fn a_server_told_to_keep_layers_off_the_card_has_that_share_in_the_pcs_memory() {
        let folder = heron_core::test_tmp().join(format!("heron-gguf-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let file = folder.join("qwen3-8b.gguf");
        std::fs::write(&file, gguf(36)).unwrap();
        let file = file.to_str().unwrap();
        let command =
            |layers: &str| -> Vec<String> { ["llama-server", "-m", file, "-ngl", layers].map(str::to_owned).into() };
        // 36 layers and the output layer: 18 of 37 on the card leaves 19 in the PC's memory.
        assert_eq!(in_ram(&command("18"), Some(file)), Some(51));
        assert_eq!(in_ram(&command("99"), Some(file)), Some(0));
        assert_eq!(in_ram(&command("0"), Some(file)), Some(100));
        // Told no number of layers, or "auto": llama.cpp decides, and only its log tells.
        assert_eq!(in_ram(&command("auto"), Some(file)), None);
        assert_eq!(in_ram(&["llama-server".to_owned()], Some(file)), None);
        // A file named from another folder than this program's is not guessed at.
        assert_eq!(in_ram(&command("18"), Some("models/qwen3-8b.gguf")), None);
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn router_mode_skips_unloaded_models_and_deep_gguf_arrays_do_not_overflow() {
        let models = r#"{"data":[
            {"id":"first.gguf","status":{"value":"unloaded"}},
            {"id":"second.gguf","status":{"value":"loaded"}}
        ]}"#;
        let (model, _) = read(models, None, None, None).unwrap();
        assert_eq!(model.name, "second");
        // A corrupt GGUF with nested arrays past MAX_DEPTH is refused without recursing deep.
        let mut hostile = Vec::from(*b"GGUF");
        hostile.extend(3u32.to_le_bytes());
        hostile.extend(0u64.to_le_bytes());
        hostile.extend(1u64.to_le_bytes());
        hostile.extend(1u64.to_le_bytes());
        hostile.push(b'a');
        hostile.extend(9u32.to_le_bytes());
        for _ in 0..32 {
            hostile.extend(9u32.to_le_bytes());
            hostile.extend(1u64.to_le_bytes());
        }
        assert_eq!(read_layers(&mut hostile.as_slice()), None);
    }

    #[test]
    fn negative_zero_and_excessive_block_counts_are_rejected() {
        let with_block_count = |kind: u32, payload: &[u8]| {
            let mut file = b"GGUF".to_vec();
            file.extend(3u32.to_le_bytes());
            file.extend(0u64.to_le_bytes());
            file.extend(1u64.to_le_bytes());
            let key = "qwen3.block_count";
            file.extend((key.len() as u64).to_le_bytes());
            file.extend(key.as_bytes());
            file.extend(kind.to_le_bytes());
            file.extend(payload);
            file
        };
        assert_eq!(
            read_layers(&mut with_block_count(5, &u32::MAX.to_le_bytes()).as_slice()),
            None
        );
        assert_eq!(
            read_layers(&mut with_block_count(5, &0i32.to_le_bytes()).as_slice()),
            None
        );
        assert_eq!(
            read_layers(&mut with_block_count(5, &32i32.to_le_bytes()).as_slice()),
            Some(32)
        );
        assert_eq!(
            read_layers(&mut with_block_count(4, &0u32.to_le_bytes()).as_slice()),
            None
        );
        assert_eq!(
            read_layers(&mut with_block_count(4, &100_001u32.to_le_bytes()).as_slice()),
            None
        );
        assert_eq!(
            read_layers(&mut with_block_count(11, &(-1i64).to_le_bytes()).as_slice()),
            None
        );
        assert_eq!(
            read_layers(&mut with_block_count(11, &40i64.to_le_bytes()).as_slice()),
            Some(40)
        );
        assert_eq!(
            read_layers(&mut with_block_count(10, &0u64.to_le_bytes()).as_slice()),
            None
        );
        assert_eq!(
            read_layers(&mut with_block_count(10, &100_001u64.to_le_bytes()).as_slice()),
            None
        );
    }
}
