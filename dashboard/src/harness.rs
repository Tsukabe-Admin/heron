//! The programs that can work as an agent Heron starts ("harnesses"), and what the window
//! needs to know about each: its name, how it is started, and which models it can use.
//!
//! Only OMP is here: the keeper (`worker`) speaks OMP's own protocol. A program that speaks
//! another gets its variant here and its own way of being kept there.

use std::{
    fmt,
    process::{Command, Stdio},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
#[serde(rename_all = "kebab-case")]
pub enum Harness {
    #[default]
    Omp,
}

impl Harness {
    /// Every harness the window can start, in the order it offers them.
    pub const ALL: [Harness; 1] = [Harness::Omp];

    /// The word the keeper is given on its command line for this harness.
    pub fn key(self) -> &'static str {
        match self {
            Harness::Omp => "omp",
        }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|harness| harness.key() == key)
    }

    /// The command that starts it in `folder`, speaking the protocol its keeper reads, on
    /// `model` or on the one it picks itself. `note` is appended to its system prompt (for
    /// example telling it that it works in its own copy of a git project).
    pub fn command(self, folder: &str, model: Option<&str>, note: Option<&str>) -> Command {
        match self {
            Harness::Omp => {
                let mut command = Command::new("omp");
                command.args(["--mode", "rpc-ui", "--cwd", folder]);
                if let Some(model) = model {
                    command.args(["--model", model]);
                }
                if let Some(note) = note {
                    command.args(["--append-system-prompt", note]);
                }
                command
            }
        }
    }

    /// The models it can use, each in the form its `--model` takes. Asks the program itself,
    /// so the list is the one the user has logged in to; this can take a few seconds.
    pub fn models(self) -> Result<Vec<String>> {
        match self {
            Harness::Omp => {
                let out = Command::new("omp")
                    .args(["models", "--json"])
                    .stdin(Stdio::null())
                    .output()
                    .context("could not run omp")?;
                if !out.status.success() {
                    bail!("omp models failed: {}", String::from_utf8_lossy(&out.stderr).trim());
                }
                omp_models(&out.stdout)
            }
        }
    }
}

impl fmt::Display for Harness {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Harness::Omp => "OMP",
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

    #[test]
    fn a_model_is_passed_only_when_picked() {
        let args = |model| {
            Harness::Omp
                .command("/w", model, None)
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(args(None), ["--mode", "rpc-ui", "--cwd", "/w"]);
        assert_eq!(
            args(Some("openai/b")),
            ["--mode", "rpc-ui", "--cwd", "/w", "--model", "openai/b"]
        );
    }
}
