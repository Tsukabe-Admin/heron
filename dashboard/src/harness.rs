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
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::worker::{Claude, Codex, Launch, Omp, Opencode};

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
        let runs = |file: &Path| {
            fs::metadata(file).is_ok_and(|about| about.is_file() && about.permissions().mode() & 0o111 != 0)
        };
        let folders: Vec<_> = env::split_paths(path).collect();
        Self::ALL
            .into_iter()
            .filter(|harness| folders.iter().any(|folder| runs(&folder.join(harness.key()))))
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
    /// word of this run: Claude Code's session id, opencode's password.
    pub fn command(self, folder: &str, model: Option<&str>, note: Option<&str>, secret: &str) -> Command {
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
        // A version 4 UUID, from the kernel: Claude Code takes one as a session id.
        let secret = fs::read_to_string("/proc/sys/kernel/random/uuid")
            .context("could not get random bytes from the kernel")?
            .trim()
            .to_owned();
        let command = self.command(folder, model, note, &secret);
        Ok(match self {
            Harness::Omp => Launch {
                command,
                speaker: Box::new(Omp::default()),
                password: None,
            },
            Harness::Claude => {
                let config = match env::var_os("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
                    Some(dir) => dir.into(),
                    None => Path::new(&env::var_os("HOME").context("HOME is not set")?).join(".claude"),
                };
                Launch {
                    command,
                    speaker: Box::new(Claude::new(secret, config)),
                    password: None,
                }
            }
            Harness::Codex => Launch {
                command,
                speaker: Box::new(Codex::new(folder, model, note)),
                password: None,
            },
            Harness::Opencode => Launch {
                command,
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
                omp_models_by(cmd, OMP_MODELS_TIMEOUT)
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

fn omp_models_by(mut command: Command, patience: Duration) -> Result<Vec<String>> {
    let mut guard = ChildGuard(Some(
        command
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
        let omp = |model| args(&Harness::Omp.command("/w", model, None, "s"));
        assert_eq!(omp(None), ["--mode", "rpc-ui", "--cwd", "/w"]);
        assert_eq!(
            omp(Some("openai/b")),
            ["--mode", "rpc-ui", "--cwd", "/w", "--model", "openai/b"]
        );
        let claude = args(&Harness::Claude.command("/w", Some("sonnet"), Some("a copy"), "u-1"));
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
            args(&Harness::Codex.command("/w", Some("qwen3:8b"), None, "s")),
            ["app-server", "--listen", "stdio://", "-c", r#"model_provider="ollama""#]
        );
        let opencode = Harness::Opencode.command("/w", None, None, "pw");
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

    /// The picker offers a harness only when its program can be run from a folder of `PATH`.
    #[test]
    fn only_the_programs_that_are_installed_are_offered() {
        let root = env::temp_dir().join(format!("heron-path-{}", std::process::id()));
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
        let mut ok_cmd = Command::new("sh");
        ok_cmd.args([
            "-c",
            r#"printf '{"models":[{"kind":"chat","selector":"openai/gpt-5"}]}'"#,
        ]);
        assert_eq!(omp_models_by(ok_cmd, Duration::from_secs(2)).unwrap(), ["openai/gpt-5"]);

        let mut err_cmd = Command::new("sh");
        err_cmd.args(["-c", "echo 'bad flag' >&2; exit 2"]);
        let err = omp_models_by(err_cmd, Duration::from_secs(2)).unwrap_err();
        assert!(format!("{err:#}").contains("bad flag"), "{err:#}");

        let mut hang_cmd = Command::new("sh");
        hang_cmd.args(["-c", "exec sleep 30"]);
        let start = Instant::now();
        let err = omp_models_by(hang_cmd, Duration::from_millis(100)).unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(2), "took {:?}", start.elapsed());
        assert!(format!("{err:#}").contains("did not answer in time"), "{err:#}");
    }
}
