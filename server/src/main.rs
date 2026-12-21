mod authority;
mod proxy;
mod server;

use std::{collections::HashSet, time::Instant};

use anyhow::{Result, bail, ensure};
use heron_core::{
    audit,
    config::Config,
    incus::{self, Rest},
};
use rmcp::serde_json::{Map, Value};

/// What the reap timer's own entries in the action log go by, where an agent's go by its program.
const REAPER: &str = "heron reap timer";

const USAGE: &str = "\
heron-server: throwaway Incus sandboxes for AI agents

  heron-server               the MCP server, speaking to an agent over standard input and
  heron-server serve         output; an agent's settings start it, not a person
  heron-server reap          delete sandboxes past their time limit and stop unused ones
                             (the timer heron-reap.timer runs this every minute)
  heron-server proxy         the site filter of sites-only sandboxes
                             (the service heron-proxy.service runs this)
  heron-server --help, --version

Settings: what agents may do is in ~/.config/heron/rules.toml, read again whenever it changes.
Limits and templates are in config.toml beside the source, built into the program: run
./install.sh again after changing it. The README says how to set it up.
";

#[tokio::main]
async fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        None | Some("serve") => server::serve().await,
        Some("reap") => reap().await,
        Some("proxy") => proxy::run().await,
        Some("--help" | "-h" | "help") => {
            print!("{USAGE}");
            Ok(())
        }
        Some("--version" | "-V") => {
            println!("heron-server {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some(other) => bail!("unknown command {other:?}; `heron-server --help` lists them"),
    }
}

/// Delete every sandbox whose time limit has passed, and stop every one nothing has used for
/// as long as `config.toml` says.
///
/// A systemd timer runs this every minute, so the limit holds even when no MCP server is
/// running: an agent that forgets to call `destroy`, or crashes, cannot leave a sandbox behind.
async fn reap() -> Result<()> {
    if !incus::project_exists().await? {
        return Ok(());
    }
    let now = incus::now();
    let mut failures = 0;
    let mut left = Vec::new();
    for instance in incus::list().await? {
        let Some(expires_at) = instance.expires_at().filter(|&at| at <= now) else {
            left.push(instance);
            continue;
        };
        let overdue_secs = now - expires_at;
        match incus::delete(&instance.name).await {
            Ok(()) => {
                eprintln!("deleted {} ({overdue_secs}s past its time limit)", instance.name);
                // The sandbox is gone either way; a log that cannot be written must not keep it alive.
                if let Err(error) = audit::reaped(&instance.name, overdue_secs) {
                    eprintln!("{error:#}");
                }
            }
            Err(error) => {
                eprintln!("{error:#}");
                failures += 1;
            }
        }
    }
    // Unused sandboxes are stopped even when an expired one could not be deleted.
    let minutes = Config::load()?.idle.stop_after_minutes;
    let stopped = match minutes {
        0 => Ok(()),
        _ => stop_unused(&left, minutes, now).await,
    };
    ensure!(failures == 0, "{failures} expired sandboxes could not be deleted");
    stopped
}

/// Whether `instance` is a candidate for idle-stopping at `now`.
fn is_unused_candidate(instance: &incus::Instance, minutes: u32, now: u64) -> bool {
    instance.is_running()
        && instance.template().is_some()
        && instance.used_at().is_some_and(|at| now >= at + 60 * u64::from(minutes))
}

/// Pure decision helper: whether `instance` should be stopped for inactivity right now.
fn should_stop_unused(instance: &incus::Instance, running_commands: &HashSet<String>, minutes: u32, now: u64) -> bool {
    is_unused_candidate(instance, minutes, now) && !running_commands.contains(&instance.name)
}

/// Stops each running sandbox of `instances` that nothing has used for `minutes` by `now`: no
/// tool call on it, and no command running in it. Stopping gives its memory back to this PC;
/// its files stay, and the agent's next call starts it again and says so. Pausing would free
/// nothing: a paused sandbox keeps all its memory. One made before Heron noted when a sandbox
/// is used is left alone.
async fn stop_unused(instances: &[incus::Instance], minutes: u32, now: u64) -> Result<()> {
    let candidates: Vec<&str> = instances
        .iter()
        .filter(|instance| is_unused_candidate(instance, minutes, now))
        .map(|instance| instance.name.as_str())
        .collect();
    if candidates.is_empty() {
        return Ok(());
    }
    let running = incus::running_commands().await?;
    let mut failures = 0;
    for name in candidates.into_iter().filter(|name| !running.contains(*name)) {
        // Re-fetch right before stopping to close the TOCTOU window against concurrent tool calls.
        let fresh = match incus::instance(name).await {
            Ok(instance) => instance,
            Err(error) => {
                eprintln!("{error:#}");
                failures += 1;
                continue;
            }
        };
        // One sandbox Incus does not answer about must not keep the others running.
        let fresh_running = match incus::running_commands().await {
            Ok(running) => running,
            Err(error) => {
                eprintln!("{error:#}");
                failures += 1;
                continue;
            }
        };
        if !should_stop_unused(&fresh, &fresh_running, minutes, incus::now()) {
            continue;
        }
        if let Err(error) = logged_stop(name, minutes).await {
            eprintln!("{error:#}");
            failures += 1;
        }
    }
    ensure!(failures == 0, "{failures} unused sandboxes could not be stopped");
    Ok(())
}

/// Stops the sandbox `name`, unused for `minutes`, and writes it into the action log before
/// and after, as the window does what it does. Nothing is done when the log cannot be written.
async fn logged_stop(name: &str, minutes: u32) -> Result<()> {
    let tool = incus::IDLE_STOP;
    let arguments = Map::from_iter([
        ("env_id".to_owned(), Value::from(name)),
        ("minutes".to_owned(), Value::from(minutes)),
    ]);
    let call_id = audit::call("reaper", Some(REAPER), tool, Some(&arguments))?;
    let started = Instant::now();
    let stopped = incus::stop(name, Rest::Idle(minutes)).await;
    let summary = match &stopped {
        Ok(()) => format!("stopped after {minutes} minutes without use"),
        Err(error) => format!("{error:#}"),
    };
    eprintln!("{name}: {summary}");
    let millis = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    // The sandbox is stopped either way; a log that took the call but not the result shows it
    // as never answered, which is the truth about the log.
    if let Err(error) = audit::result(&call_id, tool, Some(name), stopped.is_ok(), millis, &summary) {
        eprintln!("{error:#}");
    }
    stopped
}

#[cfg(test)]
mod tests {
    use rmcp::serde_json::{self, json};

    use super::*;

    fn instance(name: &str, status: &str, template: Option<&str>, used_at: Option<u64>) -> incus::Instance {
        let mut config = serde_json::Map::new();
        if let Some(template) = template {
            config.insert("user.heron.template".into(), json!(template));
        }
        if let Some(at) = used_at {
            config.insert("user.heron.used_at".into(), json!(at.to_string()));
        }
        serde_json::from_value(json!({
            "name": name,
            "status": status,
            "config": config,
        }))
        .unwrap()
    }

    #[test]
    fn should_stop_unused_checks_all_conditions() {
        let now = 10_000;
        let minutes = 10;
        let template = Some("debian-13");
        let idle = instance("debian-13-aa11bb", "Running", template, Some(now - 600));
        assert!(should_stop_unused(&idle, &HashSet::new(), minutes, now));

        // Active command running blocks stopping even if used_at is old.
        let busy = HashSet::from(["debian-13-aa11bb".to_owned()]);
        assert!(!should_stop_unused(&idle, &busy, minutes, now));

        // Recently refreshed used_at (e.g. concurrent tool call during TOCTOU window) blocks stopping.
        let refreshed = instance("debian-13-aa11bb", "Running", template, Some(now - 599));
        assert!(!should_stop_unused(&refreshed, &HashSet::new(), minutes, now));

        // One that does not run (stopped or paused) is never stopped.
        let stopped = instance("debian-13-aa11bb", "Stopped", template, Some(now - 1000));
        assert!(!should_stop_unused(&stopped, &HashSet::new(), minutes, now));

        let paused = instance("debian-13-aa11bb", "Frozen", template, Some(now - 1000));
        assert!(!should_stop_unused(&paused, &HashSet::new(), minutes, now));

        // One made before Heron noted when a sandbox is used, or not made by Heron, is left alone.
        let untracked = instance("debian-13-aa11bb", "Running", template, None);
        assert!(!should_stop_unused(&untracked, &HashSet::new(), minutes, now));
        let not_herons = instance("something-else", "Running", None, Some(now - 1000));
        assert!(!should_stop_unused(&not_herons, &HashSet::new(), minutes, now));
    }
}
