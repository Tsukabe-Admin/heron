//! Changing what a sandbox or a Docker container may use, and deleting one, from the window.
//! The window asks first; this only does it, and writes each into the action log, so that
//! "What agents did in sandboxes" also says what was done from the window.

use std::{process::Command, time::Instant};

use anyhow::{Context, Result, bail};
use heron_core::{audit, incus};
use serde_json::{Map, Value, json};

/// A change made from the window, to one thing.
#[derive(Clone, PartialEq, Debug)]
pub enum Edit {
    Sandbox { name: String, change: incus::Change },
    Container { name: String, change: DockerChange },
}

/// What `docker update` changes about a container: each part that is `Some` is set.
#[derive(Clone, PartialEq, Default, Debug)]
pub struct DockerChange {
    /// How many processors it may use; Docker takes hundredths.
    pub cpus: Option<f64>,
    pub memory_mib: Option<u64>,
    /// `no`, `on-failure`, `unless-stopped` or `always`.
    pub restart: Option<String>,
}

/// The restart policies Docker knows, in the order the window offers them.
pub const RESTART: [&str; 4] = ["no", "on-failure", "unless-stopped", "always"];

/// What a Docker container may use now: `None` where it has no limit.
#[derive(serde::Serialize, Clone, PartialEq, Default, Debug)]
pub struct DockerLimits {
    pub cpus: Option<f64>,
    pub memory_mib: Option<u64>,
    pub restart: String,
}

/// Reads what the container `name` may use, from `docker inspect`.
pub fn docker_limits(name: &str) -> Result<DockerLimits> {
    let out = Command::new("docker")
        .args(["inspect", "--format", "{{json .HostConfig}}", name])
        .output()
        .context("could not run `docker`")?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    limits_of(&String::from_utf8_lossy(&out.stdout))
}

/// What a container may use, from its `HostConfig` in JSON. Docker says 0 for no limit.
fn limits_of(host_config: &str) -> Result<DockerLimits> {
    let config: Value = serde_json::from_str(host_config).context("unexpected `docker inspect` output")?;
    let number = |key: &str| config.get(key).and_then(Value::as_u64).filter(|value| *value > 0);
    Ok(DockerLimits {
        cpus: number("NanoCpus").map(|nanos| nanos as f64 / 1e9),
        memory_mib: number("Memory").map(|bytes| bytes >> 20),
        restart: config
            .pointer("/RestartPolicy/Name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .unwrap_or("no")
            .to_owned(),
    })
}

/// The whole `docker` command line that makes `change` to the container `name`. Docker takes a
/// memory limit only with a limit for memory and swap together; this gives it twice the
/// memory, which is what `docker run --memory` gives when nothing else is said.
pub fn update_line(name: &str, change: &DockerChange) -> Vec<String> {
    let mut line = vec!["update".to_owned()];
    if let Some(cpus) = change.cpus {
        line.extend(["--cpus".to_owned(), format!("{cpus}")]);
    }
    if let Some(mib) = change.memory_mib {
        line.extend(["--memory".to_owned(), format!("{mib}m")]);
        line.extend(["--memory-swap".to_owned(), format!("{}m", 2 * mib)]);
    }
    if let Some(restart) = &change.restart {
        line.extend(["--restart".to_owned(), restart.clone()]);
    }
    line.push(name.to_owned());
    line
}

/// The whole `docker` command line that removes the container `name`. Never with `--volumes`:
/// what it kept in volumes stays.
pub fn remove_line(name: &str) -> Vec<String> {
    ["rm", "--force", name].map(String::from).to_vec()
}

/// Makes `edit` and says in a few words what was done.
pub fn apply(edit: &Edit) -> Result<String> {
    match edit {
        Edit::Sandbox { name, change } => logged("edit", name, &words(edit), || {
            runtime()?.block_on(incus::change(name, change))?;
            Ok("Changed.".to_owned())
        }),
        Edit::Container { name, change } => logged("edit", name, &words(edit), || {
            docker(&update_line(name, change))?;
            Ok("Changed.".to_owned())
        }),
    }
}

/// Deletes the sandbox `name`, its snapshots with it.
pub fn delete_sandbox(name: &str) -> Result<String> {
    logged("delete", name, "delete the sandbox", || {
        runtime()?.block_on(incus::delete(name))?;
        Ok("Deleted.".to_owned())
    })
}

/// Removes the Docker container `name`; its volumes stay.
pub fn remove_container(name: &str) -> Result<String> {
    logged("delete", name, "delete the container, not its volumes", || {
        docker(&remove_line(name))?;
        Ok("Deleted. Its volumes are still there.".to_owned())
    })
}

/// What `edit` changes, in words: "2 processors, 4 GB of memory".
pub fn words(edit: &Edit) -> String {
    let parts: Vec<String> = match edit {
        Edit::Sandbox { change, .. } => [
            change.cpus.map(|cpus| plural(cpus, "processor")),
            change.memory_mib.map(|mib| format!("{} GB of memory", gb(mib))),
            change.disk_gib.map(|gib| format!("a {gib} GB disk")),
            change.expires_at.map(|at| {
                let left = at.saturating_sub(incus::now()) / 60;
                format!("{} left", plural(u32::try_from(left).unwrap_or(u32::MAX), "minute"))
            }),
        ]
        .into_iter()
        .flatten()
        .collect(),
        Edit::Container { change, .. } => [
            change.cpus.map(|cpus| match cpus {
                1.0 => "1 processor".to_owned(),
                _ => format!("{cpus} processors"),
            }),
            change.memory_mib.map(|mib| format!("{} GB of memory", gb(mib))),
            change.restart.as_ref().map(|restart| format!("restart: {restart}")),
        ]
        .into_iter()
        .flatten()
        .collect(),
    };
    parts.join(", ")
}

fn plural(count: u32, word: &str) -> String {
    match count {
        1 => format!("1 {word}"),
        _ => format!("{count} {word}s"),
    }
}

/// MiB in GB, for a limit: to two decimals, without the zeros at the end ("2", "1.5", "0.25"),
/// so that a limit is said as it was typed.
pub fn gb(mib: u64) -> String {
    let gb = format!("{:.2}", mib as f64 / 1024.0);
    gb.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// Writes the action into the action log before it is done and how it went after, the way the
/// sandbox server does for its tool calls. Nothing is done when the log cannot be written.
fn logged(tool: &str, name: &str, what: &str, work: impl FnOnce() -> Result<String>) -> Result<String> {
    let arguments = json!({"env_id": name, "what": what});
    let arguments: Map<String, Value> = arguments.as_object().cloned().unwrap_or_default();
    let session = format!("window-{}", std::process::id());
    let call_id = audit::call(&session, Some("heron window"), tool, Some(&arguments))
        .context("nothing was done: the action log could not be written")?;
    let started = Instant::now();
    let done = work();
    let summary = match &done {
        Ok(words) => words.clone(),
        Err(error) => format!("{error:#}"),
    };
    let millis = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    // The change is made either way; a log that took the call but not the result shows it as
    // never answered, which is the truth about the log, not about the change.
    let _ = audit::result(&call_id, tool, Some(name), done.is_ok(), millis, &summary);
    done
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("could not start the part that talks to Incus")
}

/// Runs `docker` with `line`; Docker's own words when it refuses.
fn docker(line: &[String]) -> Result<()> {
    let out = Command::new("docker")
        .args(line)
        .output()
        .context("could not run `docker`")?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        bail!("{}", said.trim().trim_start_matches("Error response from daemon: "));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(words: &str) -> Vec<String> {
        words.split(' ').map(String::from).collect()
    }

    #[test]
    fn a_container_is_changed_and_removed_with_exactly_these_docker_lines() {
        let change = DockerChange {
            cpus: Some(0.5),
            memory_mib: Some(64),
            restart: Some("unless-stopped".to_owned()),
        };
        assert_eq!(
            update_line("heron-test", &change),
            line("update --cpus 0.5 --memory 64m --memory-swap 128m --restart unless-stopped heron-test")
        );
        let only_cpus = DockerChange {
            cpus: Some(2.0),
            ..DockerChange::default()
        };
        assert_eq!(update_line("x", &only_cpus), line("update --cpus 2 x"));
        // Never `--volumes`: what the container kept in volumes stays.
        assert_eq!(remove_line("heron-test"), line("rm --force heron-test"));
    }

    #[test]
    fn a_change_is_said_in_words() {
        let sandbox = Edit::Sandbox {
            name: "x".to_owned(),
            change: incus::Change {
                cpus: Some(1),
                memory_mib: Some(1536),
                disk_gib: Some(14),
                expires_at: None,
            },
        };
        assert_eq!(words(&sandbox), "1 processor, 1.5 GB of memory, a 14 GB disk");
        let container = Edit::Container {
            name: "x".to_owned(),
            change: DockerChange {
                memory_mib: Some(256),
                restart: Some("no".to_owned()),
                ..DockerChange::default()
            },
        };
        // Said as it was typed: 0.25, not 0.2 or 0.3.
        assert_eq!(words(&container), "0.25 GB of memory, restart: no");
    }
}
