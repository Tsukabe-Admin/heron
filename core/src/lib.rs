//! What the MCP server and the dashboard share.

pub mod audit;
pub mod config;
pub mod incus;

use anyhow::{Context, Result};

/// `len` random hexadecimal digits (at most 12) from the kernel.
pub fn random_hex(len: usize) -> Result<String> {
    // The first 12 hex digits of a version 4 UUID are all random.
    let uuid = std::fs::read_to_string("/proc/sys/kernel/random/uuid")
        .context("could not get random bytes from the kernel")?;
    Ok(uuid.chars().filter(char::is_ascii_hexdigit).take(len).collect())
}
