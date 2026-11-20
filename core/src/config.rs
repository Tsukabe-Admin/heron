//! Budget and sandbox templates, compiled in from `config.toml`.

use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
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

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Template {
    pub description: String,
    pub kind: Kind,
    pub image: String,
    pub shell: Vec<String>,
    #[serde(default)]
    pub timeout: Vec<String>,
    /// Shell command that succeeds once the system has finished starting.
    pub ready: String,
    /// Shell command run in a running sandbox right before a snapshot is taken.
    pub before_snapshot: Option<String>,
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
        let mut argv: Vec<String> = self.timeout.iter().map(|arg| arg.replace("{secs}", &secs)).collect();
        argv.extend(self.shell.iter().cloned());
        argv.push(command);
        argv
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub budget: Budget,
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
                !template.shell.is_empty() && !template.ready.trim().is_empty(),
                "template {name}: shell and ready must not be empty"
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
