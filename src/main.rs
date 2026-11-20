mod catalog;
mod incus;
mod server;

use anyhow::{Result, bail, ensure};

#[tokio::main]
async fn main() -> Result<()> {
    match std::env::args().nth(1).as_deref() {
        None | Some("serve") => server::serve().await,
        Some("reap") => reap().await,
        Some(other) => bail!("unknown command {other:?}; use `serve` (the default) or `reap`"),
    }
}

/// Delete every sandbox whose time limit has passed.
///
/// A systemd timer runs this every minute, so the limit holds even when no MCP server is
/// running: an agent that forgets to call `destroy`, or crashes, cannot leave a sandbox behind.
async fn reap() -> Result<()> {
    if !incus::project_exists().await? {
        return Ok(());
    }
    let now = incus::now();
    let mut failures = 0;
    for instance in incus::list().await? {
        let Some(expires_at) = instance.expires_at().filter(|&at| at <= now) else { continue };
        match incus::delete(&instance.name).await {
            Ok(()) => eprintln!("deleted {} ({}s past its time limit)", instance.name, now - expires_at),
            Err(error) => {
                eprintln!("{error:#}");
                failures += 1;
            }
        }
    }
    ensure!(failures == 0, "{failures} expired sandboxes could not be deleted");
    Ok(())
}
