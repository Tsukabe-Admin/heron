mod proxy;
mod server;

use std::time::Instant;

use anyhow::{Result, bail, ensure};
use heron_core::{
    audit,
    config::Config,
    incus::{self, Rest},
};
use rmcp::serde_json::{Map, Value};

/// What the reap timer's own entries in the action log go by, where an agent's go by its program.
const REAPER: &str = "heron reap timer";

#[tokio::main]
async fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        None | Some("serve") => server::serve().await,
        Some("reap") => reap().await,
        Some("proxy") => proxy::run().await,
        Some(other) => bail!("unknown command {other:?}; use `serve` (the default), `reap` or `proxy`"),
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

/// Stops each running sandbox of `instances` that nothing has used for `minutes` by `now`: no
/// tool call on it, and no command running in it. Stopping gives its memory back to this PC;
/// its files stay, and the agent's next call starts it again and says so. Pausing would free
/// nothing: a paused sandbox keeps all its memory. One made before Heron noted when a sandbox
/// is used is left alone.
async fn stop_unused(instances: &[incus::Instance], minutes: u32, now: u64) -> Result<()> {
    let unused: Vec<&incus::Instance> = instances
        .iter()
        .filter(|instance| instance.is_running() && instance.template().is_some())
        .filter(|instance| instance.used_at().is_some_and(|at| now >= at + 60 * u64::from(minutes)))
        .collect();
    if unused.is_empty() {
        return Ok(());
    }
    let running = incus::running_commands().await?;
    let mut failures = 0;
    for instance in unused.into_iter().filter(|instance| !running.contains(&instance.name)) {
        if let Err(error) = logged_stop(&instance.name, minutes).await {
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
