//! Sandbox templates, compiled in from `templates.toml`.

use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

/// Longest template name: leaves room for the `-xxxxxx` suffix inside Incus's 63-character
/// instance name limit.
const MAX_NAME_LEN: usize = 40;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Template {
    pub description: String,
    pub image: String,
    pub shell: Vec<String>,
    #[serde(default)]
    pub timeout: Vec<String>,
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

pub struct Catalog(BTreeMap<String, Template>);

impl Catalog {
    pub fn load() -> Result<Self> {
        let templates: BTreeMap<String, Template> =
            toml::from_str(include_str!("../templates.toml")).context("templates.toml is invalid")?;
        for (name, template) in &templates {
            let valid_name = name.len() <= MAX_NAME_LEN
                && name.starts_with(|c: char| c.is_ascii_lowercase())
                && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
            ensure!(
                valid_name,
                "template name {name:?} must be lowercase letters, digits and hyphens, start with a letter, \
                 and be at most {MAX_NAME_LEN} characters"
            );
            ensure!(!template.shell.is_empty(), "template {name}: shell must not be empty");
            ensure!(
                template.cpus > 0 && template.memory_mib > 0 && template.disk_gib > 0,
                "template {name}: cpus, memory_mib and disk_gib must be above zero"
            );
            ensure!(
                (1..=template.max_ttl_minutes).contains(&template.default_ttl_minutes),
                "template {name}: default_ttl_minutes must be between 1 and max_ttl_minutes"
            );
        }
        Ok(Self(templates))
    }

    pub fn get(&self, name: &str) -> Option<&Template> {
        self.0.get(name)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Template)> {
        self.0.iter()
    }

    pub fn names(&self) -> String {
        self.0.keys().map(String::as_str).collect::<Vec<_>>().join(", ")
    }
}
