//! Budget and sandbox templates, compiled in from `config.toml`.

use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use serde::Deserialize;

/// Longest template name: leaves room for the `-xxxxxx` suffix inside Incus's 63-character
/// instance name limit.
const MAX_NAME_LEN: usize = 40;

/// What all sandboxes together may be allowed to use.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    pub max_sandboxes: u32,
    pub max_cpus: u32,
    pub max_memory_mib: u32,
    pub max_disk_gib: u32,
}

/// What the reap timer does with a sandbox nobody uses.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Idle {
    /// Minutes with no tool call and no command running in it, after which a running sandbox is
    /// stopped; 0 never stops one.
    pub stop_after_minutes: u32,
}

/// How many snapshots one sandbox may have. Incus counts them toward no limit, and each keeps
/// the blocks its sandbox changes after it, in the storage pool all sandboxes share: an agent
/// that rewrote its disk between snapshots would fill the pool.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshots {
    pub max_per_sandbox: u32,
}

impl Default for Snapshots {
    fn default() -> Self {
        Self { max_per_sandbox: 5 }
    }
}

/// A container shares the host's kernel and starts in a second or two. A virtual machine runs
/// its own kernel behind the hypervisor and takes its whole memory when it starts.
#[derive(Debug, Deserialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Container,
    Vm,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Container => "container",
            Self::Vm => "virtual machine",
        }
    }
}

/// How the text of a command reaches the shell.
#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum CommandAs {
    /// As the last argument, unchanged.
    #[default]
    Plain,
    /// As base64 of UTF-16 text, the form PowerShell's `-EncodedCommand` takes. Quotes and
    /// line breaks arrive untouched, which they do not on a Windows command line.
    PowershellBase64,
}

/// Disk controllers a sandbox's own disk can sit on.
const ROOT_BUSES: [&str; 3] = ["nvme", "virtio-blk", "virtio-scsi"];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Template {
    pub description: String,
    pub kind: Kind,
    pub image: String,
    /// The command line that runs one command with a time limit: `{secs}` becomes the limit
    /// and the command is added as the last argument.
    pub shell: Vec<String>,
    #[serde(default)]
    pub command_as: CommandAs,
    /// Shell command that succeeds once the system has finished starting.
    pub ready: String,
    /// Shell command run in a running sandbox right before a snapshot is taken.
    pub before_snapshot: Option<String>,
    /// The guest gets the Incus agent from a disc that Incus attaches (Windows).
    #[serde(default)]
    pub agent_disc: bool,
    /// Controller for the sandbox's disk, when the guest cannot start from Incus's default.
    pub root_bus: Option<String>,
    pub cpus: u32,
    pub memory_mib: u32,
    pub disk_gib: u32,
    pub internet: bool,
    pub default_ttl_minutes: u32,
    pub max_ttl_minutes: u32,
    pub boot_timeout_secs: u64,
}

impl Template {
    /// The full command line that runs `command` in this template's shell with a time limit.
    pub fn command_line(&self, command: String, timeout_secs: u32) -> Vec<String> {
        let secs = timeout_secs.to_string();
        let mut argv: Vec<String> = self.shell.iter().map(|arg| arg.replace("{secs}", &secs)).collect();
        argv.push(match self.command_as {
            CommandAs::Plain => command,
            CommandAs::PowershellBase64 => powershell_encoded(&command),
        });
        argv
    }
}

/// `script` as PowerShell's `-EncodedCommand` takes it: base64 of its UTF-16 text.
pub fn powershell_encoded(script: &str) -> String {
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    BASE64.encode(utf16)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub budget: Budget,
    pub idle: Idle,
    /// `[snapshots]`, or the default when config.toml has none.
    #[serde(default)]
    pub snapshots: Snapshots,
    templates: BTreeMap<String, Template>,
}

impl Config {
    pub fn load() -> Result<Self> {
        let config: Self = toml::from_str(include_str!("../../config.toml")).context("config.toml is invalid")?;
        let budget = &config.budget;
        for (name, template) in &config.templates {
            let valid_name = name.len() <= MAX_NAME_LEN
                && name.starts_with(|c: char| c.is_ascii_lowercase())
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
            ensure!(
                valid_name,
                "template name {name:?} must be lowercase letters, digits and hyphens, start with a letter, \
                 and be at most {MAX_NAME_LEN} characters"
            );
            ensure!(
                !template.ready.trim().is_empty(),
                "template {name}: ready must not be empty"
            );
            // Stopping the Incus client does not stop a command in the guest, so the limit has to
            // be part of what runs there.
            ensure!(
                template.shell.iter().any(|arg| arg.contains("{secs}")),
                "template {name}: shell must enforce the time limit; put {{secs}} where the limit goes"
            );
            ensure!(
                template.root_bus.as_deref().is_none_or(|bus| ROOT_BUSES.contains(&bus)),
                "template {name}: root_bus must be one of {ROOT_BUSES:?}"
            );
            ensure!(
                template.cpus > 0 && template.memory_mib > 0 && template.disk_gib > 0,
                "template {name}: cpus, memory_mib and disk_gib must be above zero"
            );
            ensure!(
                (1..=template.max_ttl_minutes).contains(&template.default_ttl_minutes),
                "template {name}: default_ttl_minutes must be between 1 and max_ttl_minutes"
            );
            ensure!(
                budget.max_sandboxes > 0
                    && template.cpus <= budget.max_cpus
                    && template.memory_mib <= budget.max_memory_mib
                    && template.disk_gib <= budget.max_disk_gib,
                "template {name} is larger than the whole budget, so it could never start"
            );
        }
        Ok(config)
    }

    pub fn template(&self, name: &str) -> Option<&Template> {
        self.templates.get(name)
    }

    pub fn templates(&self) -> impl Iterator<Item = (&String, &Template)> {
        self.templates.iter()
    }

    pub fn template_names(&self) -> String {
        self.templates.keys().map(String::as_str).collect::<Vec<_>>().join(", ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn template(name: &str) -> Template {
        let mut config = Config::load().expect("config.toml is valid");
        config
            .templates
            .remove(name)
            .unwrap_or_else(|| panic!("config.toml has no template {name}"))
    }

    #[test]
    fn the_time_limit_goes_where_the_template_says() {
        let argv = template("debian-13").command_line("make test".to_owned(), 90);
        assert_eq!(argv, ["timeout", "--kill-after=5", "90", "bash", "-lc", "make test"]);
    }

    #[test]
    fn a_powershell_command_is_encoded_the_way_powershell_decodes_it() {
        let mut windows = template("debian-13");
        windows.command_as = CommandAs::PowershellBase64;
        let argv = windows.command_line("Write-Output \"hé\"\n$x = 1".to_owned(), 5);
        // From: printf 'Write-Output "hé"\n$x = 1' | iconv -t UTF-16LE | base64
        assert_eq!(
            argv.last().unwrap(),
            "VwByAGkAdABlAC0ATwB1AHQAcAB1AHQAIAAiAGgA6QAiAAoAJAB4ACAAPQAgADEA"
        );
    }
}
