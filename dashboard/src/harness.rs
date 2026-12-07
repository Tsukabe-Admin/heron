//! The programs that can work as an agent Heron starts ("harnesses"), and what the window
//! needs to know about each: its name, how it is started, and which models it can use.
//!
//! Each is started in the mode a program drives it in, and its keeper (`worker`) speaks that
//! mode's protocol: OMP's RPC mode, Claude Code's stream-json with the Agent SDK's control
//! protocol, Codex's app server, opencode's own web server.

use std::{
    env,
    ffi::OsStr,
    fmt, fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::worker::{
    Claude, Codex, Launch, Omp, Opencode,
    trust::{self, ClaudeStart, Homes},
};

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum Harness {
    #[default]
    Omp,
    Claude,
    Codex,
    Opencode,
}

impl Harness {
    /// Every harness the window can start, in the order it offers them.
    pub const ALL: [Harness; 4] = [Harness::Omp, Harness::Claude, Harness::Codex, Harness::Opencode];

    /// The word the keeper is given on its command line for this harness, which is also the
    /// name of its program.
    pub fn key(self) -> &'static str {
        match self {
            Harness::Omp => "omp",
            Harness::Claude => "claude",
            Harness::Codex => "codex",
            Harness::Opencode => "opencode",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|harness| harness.key() == key)
    }

    /// The harnesses whose program is installed, in the order the window offers them.
    pub fn installed() -> Vec<Harness> {
        Self::installed_on(&env::var_os("PATH").unwrap_or_default())
    }

    /// The harnesses whose program is in one of the folders of `path`, as `PATH` lists them.
    pub fn installed_on(path: &OsStr) -> Vec<Harness> {
        Self::ALL
            .into_iter()
            .filter(|harness| crate::terminal::on_path(harness.key(), path).is_some())
            .collect()
    }

    /// Codex runs on one of the user's Ollama models for now: its own choice would be one of
    /// OpenAI's, which needs a login.
    pub fn needs_model(self) -> bool {
        self == Harness::Codex
    }

    /// The command that starts it in `folder`, speaking the protocol its keeper reads, on
    /// `model` or on the one it picks itself. `note` is added to its instructions (for
    /// example telling it that it works in its own copy of a git project). `secret` is a random
    /// word of this run: Claude Code's session id, opencode's password. `trusted`: whether it
    /// already trusts the folder (`worker::trust`).
    pub fn command(
        self,
        folder: &str,
        model: Option<&str>,
        note: Option<&str>,
        secret: &str,
        trusted: bool,
    ) -> Command {
        let mut command = Command::new(self.key());
        match self {
            Harness::Omp => {
                command.args(["--mode", "rpc-ui", "--cwd", folder]);
                if let Some(model) = model {
                    command.args(["--model", model]);
                }
                if let Some(note) = note {
                    command.args(["--append-system-prompt", note]);
                }
            }
            // It has no `--cwd`: the keeper starts it in the folder.
            Harness::Claude => {
                command
                    .args(["-p", "--input-format", "stream-json", "--output-format", "stream-json"])
                    .args(["--verbose", "--permission-prompt-tool", "stdio", "--session-id", secret]);
                if let Some(model) = model {
                    command.args(["--model", model]);
                }
                if let Some(note) = note {
                    command.args(["--append-system-prompt", note]);
                }
                // `-p` never asks whether to trust the folder, and at once runs as the user the hooks, MCP
                // servers and environment the folder's own settings name. Where the user has not trusted it
                // in Claude Code's own dialog, only the user's own settings are loaded.
                if !trusted {
                    command.args(["--setting-sources", "user"]);
                }
            }
            // The model and the note go with the thread it starts.
            Harness::Codex => {
                command.args(["app-server", "--listen", "stdio://", "-c", r#"model_provider="ollama""#]);
            }
            // The model goes with the session; the note before the task.
            Harness::Opencode => {
                command
                    .args(["serve", "--stdio", "--hostname", "127.0.0.1", "--port", "0"])
                    .env("OPENCODE_SERVER_PASSWORD", secret);
            }
        }
        command
    }

    /// What the keeper needs to start it in `folder` and speak with it.
    pub fn launch(self, folder: &str, model: Option<&str>, note: Option<&str>) -> Result<Launch> {
        self.launch_with(folder, model, note, Homes::from_env)
    }

    /// `launch`, with the records of Codex and Claude Code read where `homes` says; the others
    /// do not ask for them. Claude Code and Codex ask in a terminal before they load what a
    /// folder configures for them: the answer is read from their own record, as Heron never
    /// gives it for the user.
    fn launch_with(
        self,
        folder: &str,
        model: Option<&str>,
        note: Option<&str>,
        homes: impl FnOnce() -> Result<Homes>,
    ) -> Result<Launch> {
        // A version 4 UUID, from the kernel: Claude Code takes one as a session id.
        let secret = fs::read_to_string("/proc/sys/kernel/random/uuid")
            .context("could not get random bytes from the kernel")?
            .trim()
            .to_owned();
        Ok(match self {
            Harness::Omp => Launch {
                command: self.command(folder, model, note, &secret, true),
                speaker: Box::new(Omp::default()),
                password: None,
            },
            // Read now, as it is started with only what it may load.
            Harness::Claude => {
                let homes = homes()?;
                let start = trust::claude(&homes, Path::new(folder));
                let trusted = matches!(start, ClaudeStart::Trusted { .. });
                let mut command = self.command(folder, model, note, &secret, trusted);
                // `-p` starts every server of the `.mcp.json` files at once; in a terminal it asks first
                // about each the user has not approved.
                if let ClaudeStart::Trusted { held, .. } = &start
                    && !held.is_empty()
                {
                    let held = serde_json::json!({ "disabledMcpjsonServers": held });
                    command.args(["--settings", &held.to_string()]);
                }
                Launch {
                    command,
                    speaker: Box::new(Claude::new(secret, homes.claude, &start)),
                    password: None,
                }
            }
            // Read just before its thread starts, so that what has come into the folder by then counts.
            Harness::Codex => {
                let homes = homes()?;
                let place = PathBuf::from(folder);
                let trust = Box::new(move || trust::codex(&homes.codex, &place));
                Launch {
                    command: self.command(folder, model, note, &secret, true),
                    speaker: Box::new(Codex::new(folder, model, note, trust)),
                    password: None,
                }
            }
            Harness::Opencode => Launch {
                command: self.command(folder, model, note, &secret, true),
                speaker: Box::new(Opencode::new(folder, model, note)),
                password: Some(secret),
            },
        })
    }

    /// The models it can use, each in the form it takes one. Asks the program itself, so the
    /// list is the one the user has logged in to; this can take a few seconds. Codex lists the
    /// user's Ollama models that can call tools.
    pub fn models(self) -> Result<Vec<String>> {
        match self {
            Harness::Omp => {
                let mut cmd = Command::new("omp");
                cmd.args(["models", "--json"]);
                omp_models_by(cmd, &heron_core::state_dir()?, OMP_MODELS_TIMEOUT)
            }
            Harness::Claude => crate::worker::claude_models(),
            Harness::Codex => crate::sources::ollama::tool_models(),
            Harness::Opencode => crate::worker::opencode_models(),
        }
    }
}

const OMP_MODELS_TIMEOUT: Duration = Duration::from_secs(15);

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// The models `command`, an `omp models`, lists. It runs the extensions of the folder it starts
/// in (`.omp/extensions`), so it starts in Heron's own folder for listing in `state`
/// (`worker::listing_folder`), not wherever the window was started.
fn omp_models_by(mut command: Command, state: &Path, patience: Duration) -> Result<Vec<String>> {
    let mut guard = ChildGuard(Some(
        command
            .current_dir(crate::worker::listing_folder(state)?)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("could not run omp")?,
    ));
    let child = guard.0.as_mut().expect("child present");
    let mut stdout = child.stdout.take().context("omp has no stdout")?;
    let mut stderr = child.stderr.take().context("omp has no stderr")?;
    let (out_tx, out_rx) = mpsc::channel();
    let (err_tx, err_rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        let _ = out_tx.send(buf);
    });
    thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr.read_to_end(&mut buf);
        let _ = err_tx.send(buf);
    });
    let deadline = Instant::now() + patience;
    let status = loop {
        if let Some(status) = child.try_wait().context("could not wait for omp")? {
            break status;
        }
        if Instant::now() >= deadline {
            bail!("omp models did not answer in time");
        }
        thread::sleep(Duration::from_millis(25));
    };
    let stdout = out_rx.recv_timeout(Duration::from_millis(200)).unwrap_or_default();
    let stderr = err_rx.recv_timeout(Duration::from_millis(200)).unwrap_or_default();
    if !status.success() {
        bail!("omp models failed: {}", String::from_utf8_lossy(&stderr).trim());
    }
    omp_models(&stdout)
}

impl fmt::Display for Harness {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Harness::Omp => "OMP",
            Harness::Claude => "Claude Code",
            Harness::Codex => "Codex",
            Harness::Opencode => "opencode",
        })
    }
}

/// The chat models in what `omp models --json` printed, as `provider/id`.
fn omp_models(json: &[u8]) -> Result<Vec<String>> {
    let listed: Value = serde_json::from_slice(json).context("omp models did not print JSON")?;
    let models = listed["models"].as_array().context("omp models listed no models")?;
    let mut selectors: Vec<String> = models
        .iter()
        .filter(|model| model["kind"] == "chat")
        .filter_map(|model| model["selector"].as_str().map(str::to_owned))
        .collect();
    selectors.sort();
    selectors.dedup();
    Ok(selectors)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn only_chat_models_are_offered_by_their_selector() {
        let json = br#"{"models":[
            {"provider":"openai","kind":"chat","id":"b","selector":"openai/b"},
            {"provider":"anthropic","kind":"chat","id":"a","selector":"anthropic/a"},
            {"provider":"openai","kind":"embedding","id":"e","selector":"openai/e"}]}"#;
        assert_eq!(omp_models(json).unwrap(), ["anthropic/a", "openai/b"]);
        assert!(omp_models(b"[]").is_err());
    }

    #[test]
    fn a_keeper_is_given_the_key_back() {
        for harness in Harness::ALL {
            assert_eq!(Harness::from_key(harness.key()), Some(harness));
        }
        assert_eq!(Harness::from_key("nope"), None);
    }

    fn args(command: &Command) -> Vec<String> {
        command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn a_model_is_passed_only_when_picked() {
        let omp = |model| args(&Harness::Omp.command("/w", model, None, "s", true));
        assert_eq!(omp(None), ["--mode", "rpc-ui", "--cwd", "/w"]);
        assert_eq!(
            omp(Some("openai/b")),
            ["--mode", "rpc-ui", "--cwd", "/w", "--model", "openai/b"]
        );
        let claude = args(&Harness::Claude.command("/w", Some("sonnet"), Some("a copy"), "u-1", true));
        assert_eq!(
            claude,
            [
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--permission-prompt-tool",
                "stdio",
                "--session-id",
                "u-1",
                "--model",
                "sonnet",
                "--append-system-prompt",
                "a copy"
            ]
        );
        // Codex is told its model with the thread, and runs on Ollama's.
        assert_eq!(
            args(&Harness::Codex.command("/w", Some("qwen3:8b"), None, "s", true)),
            ["app-server", "--listen", "stdio://", "-c", r#"model_provider="ollama""#]
        );
        let opencode = Harness::Opencode.command("/w", None, None, "pw", true);
        assert_eq!(
            args(&opencode),
            ["serve", "--stdio", "--hostname", "127.0.0.1", "--port", "0"]
        );
        let password = opencode
            .get_envs()
            .find(|(name, _)| *name == "OPENCODE_SERVER_PASSWORD")
            .and_then(|(_, value)| value);
        assert_eq!(password, Some(OsStr::new("pw")));
    }

    /// In a folder Claude Code does not trust, it loads only the user's own settings: none of the
    /// hooks, MCP servers, environment, skills or CLAUDE.md the folder brings. Codex is started as
    /// ever: its sandbox goes with the thread.
    #[test]
    fn in_a_folder_it_does_not_trust_claude_loads_only_the_users_settings() {
        let claude = args(&Harness::Claude.command("/w", None, None, "u-1", false));
        let at = claude.iter().position(|arg| arg == "--setting-sources");
        assert_eq!(
            at.map(|at| &claude[at + 1..]),
            Some(&["user".to_owned()][..]),
            "{claude:?}"
        );
        let trusted = args(&Harness::Claude.command("/w", None, None, "u-1", true));
        assert!(!trusted.contains(&"--setting-sources".to_owned()), "{trusted:?}");
        assert_eq!(
            args(&Harness::Codex.command("/w", None, None, "s", false)),
            args(&Harness::Codex.command("/w", None, None, "s", true))
        );
    }

    /// A launch reads Claude Code's record of the folder before it starts it, and Codex's before
    /// its thread starts: until the user said yes in their own dialogs, Claude Code loads only
    /// the user's settings and Codex works read-only. A trusted Claude Code starts none of the
    /// `.mcp.json` servers the user has not approved.
    #[test]
    fn a_launch_restricts_what_the_harness_does_not_trust_yet() {
        let root = heron_core::test_tmp().join(format!("heron-launch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("repo/.git")).unwrap();
        fs::write(root.join("repo/.git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let root = fs::canonicalize(root).unwrap();
        let repo = root.join("repo");
        let homes = || Homes {
            codex: root.join("codex"),
            claude: root.join("claude"),
            claude_file: root.join("claude/.claude.json"),
            claude_ignores_records: false,
        };
        let launched = |harness: Harness| {
            harness
                .launch_with(repo.to_str().unwrap(), Some("m"), None, || Ok(homes()))
                .unwrap()
        };
        let claude_args = || args(&launched(Harness::Claude).command);
        let sandbox = |mut launch: Launch| {
            let mut report = crate::worker::tests::report();
            launch.speaker.open("say hi", &mut report, 1);
            launch
                .speaker
                .hear(&serde_json::json!({"id": 1, "result": {}}), &mut report, 2);
            let account = serde_json::json!({"id": 2, "result": {"account": null, "requiresOpenaiAuth": false}});
            let sent = crate::worker::tests::lines(&launch.speaker.hear(&account, &mut report, 3));
            sent[0]["params"]["sandbox"].clone()
        };
        assert!(claude_args().contains(&"--setting-sources".to_owned()));
        assert_eq!(sandbox(launched(Harness::Codex)), "read-only");
        fs::create_dir_all(root.join("codex")).unwrap();
        let codex = format!("[projects.\"{}\"]\ntrust_level = \"trusted\"\n", repo.display());
        fs::write(root.join("codex/config.toml"), codex).unwrap();
        fs::create_dir_all(root.join("claude")).unwrap();
        let claude = serde_json::json!({"projects": {repo.to_str().unwrap(): {"hasTrustDialogAccepted": true}}});
        fs::write(root.join("claude/.claude.json"), claude.to_string()).unwrap();
        assert_eq!(
            claude_args().iter().filter(|arg| arg.starts_with("--setting")).count(),
            0
        );
        assert_eq!(sandbox(launched(Harness::Codex)), "workspace-write");
        // Its own `.mcp.json` server the user approved starts; the other does not.
        let servers = r#"{"mcpServers": {"db": {"command": "db"}, "web": {"command": "web"}}}"#;
        fs::write(repo.join(".mcp.json"), servers).unwrap();
        fs::write(
            root.join("claude/settings.json"),
            r#"{"enabledMcpjsonServers": ["web"]}"#,
        )
        .unwrap();
        let started = claude_args();
        let at = started
            .iter()
            .position(|arg| arg == "--settings")
            .expect("held servers");
        assert_eq!(started[at + 1], r#"{"disabledMcpjsonServers":["db"]}"#);
        assert!(!started.contains(&"--setting-sources".to_owned()));
        // Only these two read where the user's answers are kept.
        let homeless = |harness: Harness| harness.launch_with("/w", None, None, || anyhow::bail!("HOME is not set"));
        assert!(homeless(Harness::Omp).is_ok() && homeless(Harness::Opencode).is_ok());
        assert!(homeless(Harness::Claude).is_err() && homeless(Harness::Codex).is_err());
        fs::remove_dir_all(&root).unwrap();
    }

    /// The picker offers a harness only when its program can be run from a folder of `PATH`.
    #[test]
    fn only_the_programs_that_are_installed_are_offered() {
        let root = heron_core::test_tmp().join(format!("heron-path-{}", std::process::id()));
        let (bin, other) = (root.join("bin"), root.join("other"));
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(&other).unwrap();
        let program = |folder: &Path, name: &str, mode: u32| {
            let file = folder.join(name);
            fs::write(&file, "#!/bin/sh\n").unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        };
        program(&bin, "opencode", 0o755);
        program(&other, "claude", 0o755);
        // Not a program it can run, and a folder of the name.
        program(&bin, "codex", 0o644);
        fs::create_dir_all(other.join("omp")).unwrap();
        let path = env::join_paths([&bin, &other]).unwrap();
        let offered = Harness::installed_on(&path);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(offered, [Harness::Claude, Harness::Opencode]);
        assert_eq!(Harness::installed_on(OsStr::new("")), []);
    }

    #[test]
    fn omp_models_by_parses_output_reports_errors_and_times_out() {
        let state = crate::worker::tests::private_folder("omp-models");
        let mut ok_cmd = Command::new("sh");
        ok_cmd.args([
            "-c",
            r#"printf '{"models":[{"kind":"chat","selector":"openai/gpt-5"}]}'"#,
        ]);
        assert_eq!(
            omp_models_by(ok_cmd, &state, Duration::from_secs(2)).unwrap(),
            ["openai/gpt-5"]
        );

        let mut err_cmd = Command::new("sh");
        err_cmd.args(["-c", "echo 'bad flag' >&2; exit 2"]);
        let err = omp_models_by(err_cmd, &state, Duration::from_secs(2)).unwrap_err();
        assert!(format!("{err:#}").contains("bad flag"), "{err:#}");

        let mut hang_cmd = Command::new("sh");
        hang_cmd.args(["-c", "exec sleep 30"]);
        let start = Instant::now();
        let err = omp_models_by(hang_cmd, &state, Duration::from_millis(100)).unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(2), "took {:?}", start.elapsed());
        assert!(format!("{err:#}").contains("did not answer in time"), "{err:#}");
        fs::remove_dir_all(&state).unwrap();
    }

    /// `omp models` runs the extensions of the folder it starts in (`.omp/extensions`): it
    /// starts in Heron's own folder for listing, which only the user may enter, not wherever the
    /// window was started (here a stand-in that lists where it was started, and how that folder
    /// may be entered).
    #[test]
    fn omp_lists_its_models_in_heron_s_own_folder() {
        let state = crate::worker::tests::private_folder("omp-listing");
        let mut omp = Command::new("sh");
        omp.args([
            "-c",
            r#"printf '{"models":[{"kind":"chat","selector":"%s"},{"kind":"chat","selector":"%s"}]}' "$PWD" "$(stat -c %a .)""#,
        ]);
        let listed = omp_models_by(omp, &state, Duration::from_secs(5));
        fs::remove_dir_all(&state).unwrap();
        assert_eq!(listed.unwrap(), [state.join("models").to_str().unwrap(), "700"]);
    }
}
