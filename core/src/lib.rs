//! What the MCP server and the dashboard share.

pub mod asks;
pub mod audit;
pub mod config;
pub mod incus;
pub mod rules;

use std::path::PathBuf;

use anyhow::{Context, Result};

/// Where Heron keeps what it writes down: `~/.local/state/heron`, or under `$XDG_STATE_HOME`.
pub fn state_dir() -> Result<PathBuf> {
    let state_dir = match std::env::var_os("XDG_STATE_HOME").filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".local/state"),
    };
    Ok(state_dir.join("heron"))
}

/// Where the user's settings for Heron live: `~/.config/heron`, or under `$XDG_CONFIG_HOME`.
pub fn config_dir() -> Result<PathBuf> {
    let config_dir = match std::env::var_os("XDG_CONFIG_HOME").filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".config"),
    };
    Ok(config_dir.join("heron"))
}

/// `len` random hexadecimal digits (at most 12) from the kernel.
pub fn random_hex(len: usize) -> Result<String> {
    // The first 12 hex digits of a version 4 UUID are all random.
    let uuid = std::fs::read_to_string("/proc/sys/kernel/random/uuid")
        .context("could not get random bytes from the kernel")?;
    Ok(uuid.chars().filter(char::is_ascii_hexdigit).take(len).collect())
}

/// Where tests make their folders and files: the user's own runtime folder (`$XDG_RUNTIME_DIR`),
/// which no other user can write to, or the temporary folder where there is none. Tests run git
/// hooks and stand-in programs from these folders, and a program started from `/tmp` is what a
/// security monitor reports. A test about the shared temporary folder itself asks for that one.
pub fn test_tmp() -> PathBuf {
    match std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
        Some(dir) if dir.is_dir() => dir,
        _ => std::env::temp_dir(),
    }
}
