//! llama-swap: a server in front of other servers. It starts the server of a model when a
//! request names that model, and stops it again after a while or for another model.
//!
//! `/running` says which models run, each with the command that started its server and where
//! that server listens; that server, mostly llama.cpp's, is then asked as `llama_server` asks
//! one. `/api/metrics/stats` gives the middle speed of its answers so far. `/v1/models` lists
//! every model of its config; the config file names each one's GGUF file, whose size tells
//! whether it would fit. Its `GET /unload` stops every model: it is never asked here.

use std::{
    collections::HashMap,
    fs,
    io::Read,
    net::SocketAddr,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::{
    model::{Loaded, rate},
    sources::{
        gpu, http, llama_server, open_plain, procs,
        runtimes::{self, Installed, Report},
    },
};

/// Where llama-swap listens unless it is told otherwise (`--listen`).
pub const PORT: u16 = 8080;
const WHO: &str = "llama-swap";
/// The most of a config file that is read. llama-swap's own configs stay far below it.
const MOST_CONFIG: u64 = 1 << 20;

/// One model that runs, as `/running` lists it.
#[derive(Deserialize, Default)]
struct Running {
    #[serde(default)]
    model: String,
    /// The command that started its server, with llama-swap's macros put in.
    #[serde(default)]
    cmd: String,
    /// Where llama-swap sends its requests: "http://127.0.0.1:5800".
    #[serde(default)]
    proxy: String,
}

/// What the llama-swap at `address`, process `root` started with `command`, whose processes
/// are `family`, holds and has.
pub fn report(
    address: SocketAddr,
    root: u32,
    command: &[String],
    family: &[u32],
    held: &[gpu::Held],
) -> Result<Report> {
    let folder = fs::read_link(format!("/proc/{root}/cwd")).unwrap_or_default();
    let config = runtimes::flag(command, &["--config", "-config"]).unwrap_or("config.yaml");
    let config = config_text(&folder.join(config));
    // A key out of a file is shown to the user's own llama-swap only: another user's could name
    // a config of this user's and so be handed the key in it.
    let key = procs::ours(root)
        .then(|| key_in(&config, |name| procs::variable(root, name)))
        .flatten();
    let key = key.as_deref();
    let running = running(&http::get_with(WHO, address, "/running", key)?)?;
    let mut loaded = Vec::new();
    for model in &running {
        let words: Vec<String> = model
            .cmd
            .split_whitespace()
            .map(|word| word.trim_matches(['"', '\'']).to_owned())
            .collect();
        let server = runtimes::listen_address(&model.proxy);
        // Its server is the process of llama-swap's that listens where the requests go.
        let port = server.map(|server| server.port().to_string());
        let process = family
            .iter()
            .skip(1)
            .copied()
            .find(|&pid| port.is_some() && runtimes::flag(&procs::command(pid), &["--port"]) == port.as_deref());
        let its_key = process.and_then(llama_server::key);
        // Its own server says the most; one that is not llama.cpp's, or still starting, less.
        let mut this = server
            .and_then(|server| llama_server::loaded(server, &words, its_key.as_deref()).ok())
            .unwrap_or_else(|| Loaded {
                in_ram_percent: llama_server::in_ram(&words, runtimes::flag(&words, &["-m", "--model"])),
                ..Loaded::default()
            });
        this.name = model.model.clone();
        if let Some(pid) = process {
            this.cards = runtimes::cards_of(&procs::family(pid), held);
        }
        if this.speed.tokens_per_second.is_none() {
            this.speed.tokens_per_second = middle_speed(address, &model.model, key);
        }
        loaded.push(this);
    }
    let files = files(&folder, &config);
    let listed = http::get_with(WHO, address, "/v1/models", key)
        .and_then(|body| listed(&body))
        .unwrap_or_default();
    let installed = listed
        .into_iter()
        .filter(|name| !running.iter().any(|model| model.model == *name))
        .map(|name| Installed {
            mib: files.get(&name).and_then(|file| file_mib(file)),
            name,
        })
        .collect();
    Ok(Report {
        loaded,
        installed,
        ..Report::default()
    })
}

/// What `/running` answers: `{"running": [{"model": …, "state": …, "cmd": …, "proxy": …}]}`.
/// Older versions listed the names alone.
fn running(body: &str) -> Result<Vec<Running>> {
    #[derive(Deserialize)]
    struct List {
        running: Vec<Entry>,
    }
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Entry {
        Full(Running),
        Name(String),
    }
    let list: List = serde_json::from_str(body).context("unexpected answer from llama-swap")?;
    let running = list.running.into_iter().map(|entry| match entry {
        Entry::Full(running) => running,
        Entry::Name(model) => Running {
            model,
            ..Running::default()
        },
    });
    Ok(running.filter(|model| !model.model.is_empty()).collect())
}

/// The names in what `/v1/models` answers.
fn listed(body: &str) -> Result<Vec<String>> {
    #[derive(Deserialize)]
    struct List {
        data: Vec<Model>,
    }
    #[derive(Deserialize)]
    struct Model {
        id: String,
    }
    let list: List = serde_json::from_str(body).context("unexpected list of models from llama-swap")?;
    Ok(list.data.into_iter().map(|model| model.id).collect())
}

/// The middle speed of llama-swap's answers with `model` so far, in tokens a second; `None`
/// before it has answered with it, or from a llama-swap too old to keep its answers.
fn middle_speed(address: SocketAddr, model: &str, key: Option<&str>) -> Option<u32> {
    let path = format!("/api/metrics/stats?model={}", encoded(model));
    let body = http::get_with(WHO, address, &path, key).ok()?;
    speed_of(&body)
}

/// `p50` of `gen_histogram` in what `/api/metrics/stats` answers.
fn speed_of(body: &str) -> Option<u32> {
    #[derive(Deserialize)]
    struct Stats {
        gen_histogram: Option<Histogram>,
    }
    #[derive(Deserialize)]
    struct Histogram {
        p50: f64,
    }
    rate(serde_json::from_str::<Stats>(body).ok()?.gen_histogram?.p50)
}

/// `text` as it may stand in a web address: every byte but letters, digits and `-._~` as `%XX`.
fn encoded(text: &str) -> String {
    text.bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => (byte as char).to_string(),
            byte => format!("%{byte:02X}"),
        })
        .collect()
}

/// The GGUF file each model of a llama-swap config loads, by model. The config is the file
/// `--config` names, else "config.yaml", in llama-swap's own folder `folder`; a file it names
/// from that folder is found there.
fn files(folder: &Path, config: &str) -> HashMap<String, PathBuf> {
    models_and_files(config)
        .into_iter()
        .map(|(model, file)| (model, folder.join(file)))
        .collect()
}

/// The first key under `apiKeys:` of a llama-swap config, which every request must then show.
/// One written `${env.NAME}` is what `variable` says of `NAME`. `None` when it asks for no key,
/// or writes its first another way (one of its own `macros`).
fn key_in(config: &str, variable: impl Fn(&str) -> Option<String>) -> Option<String> {
    let mut lines = config
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'));
    let rest = lines.by_ref().find_map(|line| line.strip_prefix("apiKeys:"))?;
    // On the line itself (`apiKeys: ["a", "b"]`), else the first of the list under it.
    let first = match rest.trim().strip_prefix('[') {
        Some(list) => list.split([',', ']']).next()?,
        None => lines.next()?.trim_start().strip_prefix('-')?,
    };
    let key = first.trim().trim_matches(['"', '\'']);
    match key.strip_prefix("${env.").and_then(|name| name.strip_suffix('}')) {
        Some(name) => variable(name),
        None => (!key.is_empty() && !key.contains("${")).then(|| key.to_owned()),
    }
}

/// What a config file says, `MOST_CONFIG` bytes of it at most, and nothing when it is not a
/// plain file: its path comes from another program's command, and a device there never ends
/// ("/dev/zero" filled the memory of the PC) while a pipe never answers. A link is followed, as
/// configs are often linked from a folder of their own.
fn config_text(file: &Path) -> String {
    let read = || {
        let mut text = String::new();
        let (opened, _) = open_plain(file, true)?;
        opened.take(MOST_CONFIG).read_to_string(&mut text).ok()?;
        Some(text)
    };
    read().unwrap_or_default()
}

/// Each model under `models:` of a llama-swap config, with the GGUF file its `cmd` loads
/// (`-m`, `--model`), the config's `macros` put in. Read line by line, by how far each is
/// indented: a model whose file is named another way is left out.
fn models_and_files(config: &str) -> Vec<(String, String)> {
    let unquote = |text: &str| text.trim().trim_matches(['"', '\'']).to_owned();
    let mut macros: Vec<(String, String)> = Vec::new();
    let mut found: Vec<(String, String)> = Vec::new();
    let mut section = String::new();
    let mut entries = None;
    let mut model: Option<String> = None;
    for line in config.lines() {
        let text = line.trim();
        if text.is_empty() || text.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent == 0 {
            section = text.split(':').next().unwrap_or_default().to_owned();
            (entries, model) = (None, None);
            continue;
        }
        let entries = *entries.get_or_insert(indent);
        match section.as_str() {
            "macros" if indent == entries => {
                if let Some((name, value)) = text.split_once(':') {
                    macros.push((unquote(name), unquote(value)));
                }
            }
            "models" if indent == entries => model = Some(unquote(text.trim_end_matches(':'))),
            "models" => {
                let Some(model) = model.as_ref().filter(|model| !found.iter().any(|(of, _)| of == *model)) else {
                    continue;
                };
                let words: Vec<&str> = text.split_whitespace().collect();
                let file = words
                    .windows(2)
                    .find(|pair| pair[0] == "-m" || pair[0] == "--model")
                    .map(|pair| pair[1])
                    .or_else(|| words.iter().find_map(|word| word.strip_prefix("--model=")));
                if let Some(file) = file {
                    let mut file = unquote(file);
                    for (name, value) in &macros {
                        file = file.replace(&format!("${{{name}}}"), value);
                    }
                    if file.ends_with(".gguf") && !file.contains("${") {
                        found.push((model.clone(), file));
                    }
                }
            }
            _ => {}
        }
    }
    found
}

/// The size of a model's file: of all its parts together when it is split in several
/// ("qwen-00001-of-00003.gguf"), which llama.cpp loads from the first.
fn file_mib(path: &Path) -> Option<u64> {
    let name = path.file_name()?.to_str()?;
    let split = name.strip_suffix(".gguf").and_then(|stem| {
        let (head, count) = stem.rsplit_once("-of-")?;
        let (base, first) = head.rsplit_once('-')?;
        let digits = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
        (digits(first) && digits(count)).then_some((base, first.len(), count))
    });
    let bytes = match split {
        Some((base, width, count)) => (1..=count.parse::<u32>().ok()?)
            .map(|part| {
                let part = path.with_file_name(format!("{base}-{part:0width$}-of-{count}.gguf"));
                fs::metadata(part).ok().map(|about| about.len())
            })
            .sum::<Option<u64>>()?,
        None => fs::metadata(path).ok()?.len(),
    };
    Some(bytes >> 20)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_models_that_run_are_read_with_their_command_and_server() {
        // As llama-swap's internal/server/api.go writes it (never seen live: llama-swap does
        // not run on this PC).
        let body = r#"{"running":[{"model":"qwen3-8b","state":"ready","cmd":"/usr/bin/llama-server --port 5800 -m /models/qwen3-8b-q4.gguf -ngl 20","proxy":"http://127.0.0.1:5800","ttl":300,"name":"Qwen 3 8B","description":""}]}"#;
        let qwen = &running(body).unwrap()[0];
        assert_eq!(qwen.model, "qwen3-8b");
        assert_eq!(
            runtimes::listen_address(&qwen.proxy),
            Some("127.0.0.1:5800".parse().unwrap())
        );
        assert_eq!(runtimes::listen_address("http://198.51.100.10:5800"), None);
        assert!(qwen.cmd.contains("-ngl 20"));
        // Older versions listed the names alone; nothing runs is an empty list.
        assert_eq!(running(r#"{"running":["llama3"]}"#).unwrap()[0].model, "llama3");
        assert!(running(r#"{"running":[]}"#).unwrap().is_empty());
        assert_eq!(
            listed(r#"{"object":"list","data":[{"id":"qwen3-8b","object":"model","owned_by":"llama-swap"},{"id":"gemma"}]}"#)
                .unwrap(),
            ["qwen3-8b", "gemma"]
        );
    }

    #[test]
    fn the_middle_speed_of_its_answers_is_read_from_its_activity() {
        // As internal/store/activity.go names the fields.
        let body = r#"{"total_requests":12,"total_input_tokens":5200,"total_output_tokens":3100,"total_cache_tokens":0,
            "prompt_histogram":{"bins":[3,9],"min":410.0,"max":980.5,"binSize":285.25,"p50":700.2,"p95":960.0,"p99":978.1},
            "gen_histogram":{"bins":[2,10],"min":30.1,"max":44.9,"binSize":7.4,"p50":41.3,"p95":44.0,"p99":44.8}}"#;
        assert_eq!(speed_of(body), Some(41));
        // Before its first answer.
        assert_eq!(
            speed_of(r#"{"total_requests":0,"prompt_histogram":null,"gen_histogram":null}"#),
            None
        );
        assert_eq!(encoded("qwen/qwen3:8b q4"), "qwen%2Fqwen3%3A8b%20q4");
    }

    #[test]
    fn the_file_of_each_model_is_read_from_the_config() {
        let config = r#"
# llama-swap's config, as its README writes one.
healthCheckTimeout: 500
macros:
  "models": "/srv/models"
  latest: llama-server --port ${PORT}

models:
  "qwen3-8b":
    cmd: |
      ${latest}
      -m ${models}/qwen3-8b-q4.gguf
      -ngl 99
    ttl: 300
  gemma:
    cmd: llama-server --port ${PORT} --model=/srv/other/gemma-3-12b.gguf
  from-hf:
    cmd: llama-server --port ${PORT} -hf unsloth/gemma-3-4b-it-GGUF
  "vllm-qwen":
    cmd: docker run vllm/vllm-openai --model Qwen/Qwen2.5-1.5B
groups:
  one:
    members: ["qwen3-8b"]
"#;
        assert_eq!(
            models_and_files(config),
            [
                ("qwen3-8b".to_owned(), "/srv/models/qwen3-8b-q4.gguf".to_owned()),
                ("gemma".to_owned(), "/srv/other/gemma-3-12b.gguf".to_owned()),
            ]
        );
    }

    #[test]
    fn a_config_that_never_ends_or_is_too_long_is_not_read_whole() {
        assert_eq!(config_text(Path::new("/dev/zero")), "");
        let file = heron_core::test_tmp().join(format!("heron-config-{}.yaml", std::process::id()));
        fs::write(&file, vec![b'#'; MOST_CONFIG as usize + 5]).unwrap();
        assert_eq!(config_text(&file).len() as u64, MOST_CONFIG);
        // A config linked from elsewhere is read; a pipe is not waited on.
        let link = file.with_extension("link");
        let _ = fs::remove_file(&link);
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert_eq!(config_text(&link).len() as u64, MOST_CONFIG);
        let pipe = file.with_extension("pipe");
        let _ = fs::remove_file(&pipe);
        crate::sources::tests::pipe_at(&pipe);
        let read = pipe.clone();
        assert_eq!(crate::sources::tests::promptly(move || config_text(&read)), "");
        for made in [&link, &pipe, &file] {
            fs::remove_file(made).unwrap();
        }
    }

    #[test]
    fn the_key_it_asks_for_is_read_from_the_config() {
        let told = |name: &str| (name == "LLAMA_API_KEY").then(|| "sk-from-env".to_owned());
        let under =
            "healthCheckTimeout: 300\n# the key\napiKeys:\n  - \"${env.LLAMA_API_KEY}\"\n  - \"sk-second\"\nmodels:\n";
        assert_eq!(key_in(under, told).as_deref(), Some("sk-from-env"));
        assert_eq!(key_in("apiKeys:\n- 'sk-plain'\n", told).as_deref(), Some("sk-plain"));
        assert_eq!(
            key_in("apiKeys: [\"sk-on-the-line\", \"sk-other\"]\n", told).as_deref(),
            Some("sk-on-the-line")
        );
        // None asked for, an empty list, a variable that is not set, one of its own macros.
        assert_eq!(key_in("models:\n  apiKeys:\n    - \"sk-of-a-model\"\n", told), None);
        assert_eq!(key_in("apiKeys: []\n", told), None);
        assert_eq!(key_in("apiKeys:\n  - \"${env.OTHER}\"\n", told), None);
        assert_eq!(key_in("apiKeys:\n  - \"${my_key}\"\n", told), None);
    }

    #[test]
    fn a_model_split_in_parts_is_as_big_as_its_parts_together() {
        let folder = heron_core::test_tmp().join(format!("heron-split-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        for part in 1..=3 {
            let file = folder.join(format!("big-0000{part}-of-00003.gguf"));
            fs::write(file, vec![0; 1 << 20]).unwrap();
        }
        fs::write(folder.join("small.gguf"), vec![0; 2 << 20]).unwrap();
        assert_eq!(file_mib(&folder.join("big-00001-of-00003.gguf")), Some(3));
        assert_eq!(file_mib(&folder.join("small.gguf")), Some(2));
        // A part that is missing leaves the size unknown rather than too small.
        fs::remove_file(folder.join("big-00002-of-00003.gguf")).unwrap();
        assert_eq!(file_mib(&folder.join("big-00001-of-00003.gguf")), None);
        fs::remove_dir_all(&folder).unwrap();
    }
}
