//! Changing what a sandbox or a Docker container may use, and deleting one, from the window;
//! stopping, starting, pausing and resuming a sandbox; taking, restoring and deleting its
//! snapshots; copying a file out of it; opening a shell in a machine. The window asks first
//! where something is lost; this only does it, and writes each into the action log, so that
//! "What agents did in sandboxes" also says what was done from the window.

use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use heron_core::{
    audit,
    config::Config,
    incus::{self, Rest},
};
use serde_json::{Map, Value, json};

use crate::{look, sight, sources::workers, terminal};

/// What the window's own entries in the action log go by, where an agent's go by its program.
pub const CLIENT: &str = "heron window";

/// A change made from the window, to one thing.
#[derive(Clone, PartialEq, Debug)]
pub enum Edit {
    Sandbox {
        name: String,
        change: incus::Change,
    },
    /// `id`: Docker's full id for the container, which `docker` is given; `name`: what it is
    /// called, which the action log goes by.
    Container {
        id: String,
        name: String,
        change: DockerChange,
    },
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

/// What a Docker container may use now: `None` where it has no limit. And whether it removes
/// itself once stopped, which changes how it is deleted.
#[derive(serde::Serialize, Clone, PartialEq, Default, Debug)]
pub struct DockerLimits {
    pub cpus: Option<f64>,
    pub memory_mib: Option<u64>,
    pub restart: String,
    /// Made with `--rm` and running (a paused one too): once it stops, Docker removes it by
    /// itself, its unnamed volumes too. The same fact `remove` goes by.
    pub removes_itself: bool,
}

/// Reads what the container `id` may use, from `docker inspect`.
pub fn docker_limits(id: &str) -> Result<DockerLimits> {
    let container = inspect(&mut docker, id, ".")?;
    Ok(DockerLimits {
        removes_itself: removes_itself(&container),
        ..limits_of(&container["HostConfig"])
    })
}

/// `part` of what `docker inspect` says about the container `id`: `.` for all of it. `docker`
/// runs the command line.
fn inspect(docker: &mut impl FnMut(&[String]) -> Result<Vec<u8>>, id: &str, part: &str) -> Result<Value> {
    let format = format!("{{{{json {part}}}}}");
    let line = ["inspect", "--format", &format, id].map(String::from);
    serde_json::from_slice(&docker(&line)?).context("unexpected `docker inspect` output")
}

/// What a container may use, from its `HostConfig`. Docker says 0 for no limit.
fn limits_of(config: &Value) -> DockerLimits {
    let number = |key: &str| config.get(key).and_then(Value::as_u64).filter(|value| *value > 0);
    DockerLimits {
        cpus: number("NanoCpus").map(|nanos| nanos as f64 / 1e9),
        memory_mib: number("Memory").map(|bytes| bytes >> 20),
        restart: config
            .pointer("/RestartPolicy/Name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .unwrap_or("no")
            .to_owned(),
        removes_itself: false,
    }
}

/// How much swap a container may use on top of its memory.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Swap {
    /// None was ever set, as for a container with no memory limit.
    Unset,
    /// As much as there is.
    Unlimited,
    /// This many MiB; 0 for none.
    Mib(u64),
}

/// How much swap a container may use, from its `HostConfig`. Docker counts memory and swap
/// together in `MemorySwap`: 0 when it was never set, -1 for no limit on swap.
fn swap_of(config: &Value) -> Swap {
    let number = |key: &str| config.get(key).and_then(Value::as_i64).unwrap_or(0);
    match (number("Memory"), number("MemorySwap")) {
        (_, -1) => Swap::Unlimited,
        (memory, together) if memory > 0 && together >= memory => Swap::Mib((together - memory).unsigned_abs() >> 20),
        _ => Swap::Unset,
    }
}

/// The whole `docker` command line that makes `change` to the container `id`, which may use
/// `swap` now. A new memory limit keeps the swap the container has on top of its memory: none
/// stays none, unlimited stays unlimited, 512 MB stays 512 MB. Docker counts memory and swap
/// together; given only the memory, it keeps that sum, which changes the swap, or refuses a
/// memory above it. So the sum always comes with the memory. A container that never had swap
/// set gets twice the memory, which is what `docker run --memory` gives when nothing else is said.
pub fn update_line(id: &str, change: &DockerChange, swap: Swap) -> Vec<String> {
    let mut line = vec!["update".to_owned()];
    if let Some(cpus) = change.cpus {
        line.extend(["--cpus".to_owned(), format!("{cpus}")]);
    }
    if let Some(mib) = change.memory_mib {
        let together = match swap {
            Swap::Unset => format!("{}m", 2 * mib),
            Swap::Unlimited => "-1".to_owned(),
            Swap::Mib(swap) => format!("{}m", mib + swap),
        };
        line.extend(["--memory".to_owned(), format!("{mib}m")]);
        line.extend(["--memory-swap".to_owned(), together]);
    }
    if let Some(restart) = &change.restart {
        line.extend(["--restart".to_owned(), restart.clone()]);
    }
    line.push(id.to_owned());
    line
}

/// The whole `docker` command lines that remove the container `id`: one that stops it, and
/// one that removes it after. It is stopped the way `docker stop` does it, with its own stop
/// signal and only killed when it has not ended in its own stop time (10 seconds unless it was
/// made with another), so that it can write down what it holds. Never with `--volumes`: what
/// it kept in volumes stays. One that `removes_itself` once stopped would take its unnamed
/// volumes with it; it gets one line, `rm --force`, which kills it at once but marks it as
/// being removed first, so that Docker leaves its volumes alone.
pub fn remove_lines(id: &str, removes_itself: bool) -> (Vec<String>, Option<Vec<String>>) {
    match removes_itself {
        true => (["rm", "--force", id].map(String::from).to_vec(), None),
        false => (
            ["stop", id].map(String::from).to_vec(),
            Some(["rm", id].map(String::from).to_vec()),
        ),
    }
}

/// Whether Docker removes a container by itself once it is stopped, from all that `docker
/// inspect` says about it: it was made with `--rm` and it runs. Docker says a paused one runs:
/// stopped, it too goes by itself. Stopping one that does not run does nothing, so that one is
/// removed like any other.
fn removes_itself(container: &Value) -> bool {
    let yes = |path| container.pointer(path).and_then(Value::as_bool) == Some(true);
    yes("/HostConfig/AutoRemove") && yes("/State/Running")
}

/// Makes `edit` and says in a few words what was done.
pub fn apply(edit: &Edit) -> Result<String> {
    match edit {
        Edit::Sandbox { name, change } => logged("edit", name, &words(edit), || {
            runtime()?.block_on(incus::change(name, change))?;
            Ok("Changed.".to_owned())
        }),
        Edit::Container { id, name, change } => logged("edit", &sight::docker_item_id(name), &words(edit), || {
            update(id, change, &mut docker)
        }),
    }
}

/// Makes `change` to the container `id`, by the command lines `docker` runs.
fn update(id: &str, change: &DockerChange, docker: &mut impl FnMut(&[String]) -> Result<Vec<u8>>) -> Result<String> {
    let swap = swap_of(&inspect(docker, id, ".HostConfig")?);
    docker(&update_line(id, change, swap))?;
    Ok("Changed.".to_owned())
}

/// Deletes the sandbox `name`, its snapshots with it.
pub fn delete_sandbox(name: &str) -> Result<String> {
    logged("delete", name, "delete the sandbox", || {
        runtime()?.block_on(incus::delete(name))?;
        Ok("Deleted.".to_owned())
    })
}

/// Removes the Docker container `id`, called `name`; its volumes stay.
pub fn remove_container(id: &str, name: &str) -> Result<String> {
    logged(
        "delete",
        &sight::docker_item_id(name),
        "delete the container, not its volumes",
        || remove(id, &mut docker),
    )
}

/// Removes the container `id`, by the command lines `docker` runs.
fn remove(id: &str, docker: &mut impl FnMut(&[String]) -> Result<Vec<u8>>) -> Result<String> {
    let (first, then) = remove_lines(id, removes_itself(&inspect(docker, id, ".")?));
    docker(&first)?;
    if let Some(after) = then {
        docker(&after).context("Docker stopped it, but did not remove it")?;
    }
    Ok("Deleted. Its volumes are still there.".to_owned())
}

/// Something done to one snapshot of a sandbox from the window, by the snapshot's name.
#[derive(Clone, PartialEq, Debug)]
pub enum Snapshot {
    Take(String),
    Restore(String),
    Delete(String),
}

/// Does `deed` to a snapshot of the sandbox `sandbox` and says in a few words what was done.
/// A snapshot is taken the way the sandbox server takes one, and a restore keeps the time limit
/// the sandbox has now.
pub fn snapshot(sandbox: &str, deed: &Snapshot) -> Result<String> {
    match deed {
        Snapshot::Take(name) => logged("snapshot", sandbox, &format!("take the snapshot {name}"), || {
            let config = Config::load()?;
            runtime()?.block_on(async {
                let instance = incus::instance(sandbox).await?;
                let template = instance
                    .template()
                    .and_then(|template| config.template(template))
                    .context("Heron no longer knows the template it was made from")?;
                incus::snapshot_save(&instance, template, name).await
            })?;
            Ok(format!("Took the snapshot {name}."))
        }),
        Snapshot::Restore(name) => logged("restore", sandbox, &format!("restore the snapshot {name}"), || {
            runtime()?.block_on(incus::snapshot_restore(sandbox, name))?;
            Ok(format!("Restored {name}."))
        }),
        Snapshot::Delete(name) => logged(
            "delete_snapshot",
            sandbox,
            &format!("delete the snapshot {name}"),
            || {
                runtime()?.block_on(incus::snapshot_delete(sandbox, name))?;
                Ok(format!("Deleted the snapshot {name}."))
            },
        ),
    }
}

/// What is done to a whole sandbox from the window. Stop is asked about first; the others lose
/// nothing.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Power {
    /// What runs in it ends, its files stay; it stays stopped until someone starts it.
    Stop,
    Start,
    /// Everything in it stops where it is, and it keeps its memory.
    Pause,
    Resume,
}

/// Does `power` to the sandbox `sandbox` and says in a few words what was done.
pub fn power(sandbox: &str, power: Power) -> Result<String> {
    let (tool, what) = match power {
        Power::Stop => ("stop", "stop the sandbox"),
        Power::Start => ("start", "start the sandbox"),
        Power::Pause => ("pause", "pause the sandbox"),
        Power::Resume => ("resume", "resume the sandbox"),
    };
    logged(tool, sandbox, what, || {
        let runtime = runtime()?;
        let done = match power {
            Power::Stop => {
                runtime.block_on(incus::stop(sandbox, Rest::ByYou))?;
                "Stopped. Its files are kept, and it stays stopped until you start it."
            }
            Power::Start => {
                runtime.block_on(incus::start(sandbox))?;
                "Started."
            }
            Power::Pause => {
                runtime.block_on(incus::pause(sandbox))?;
                "Paused. It still holds its memory; an agent's next call resumes it."
            }
            Power::Resume => {
                runtime.block_on(incus::resume(sandbox))?;
                "Resumed."
            }
        };
        Ok(done.to_owned())
    })
}

/// Copies the file `path` of the sandbox `sandbox` into `~/Downloads/heron/<sandbox>/`, never
/// over a file there, and says where it went.
pub fn copy_out(sandbox: &str, path: &str) -> Result<String> {
    logged("copy_out", sandbox, &format!("copy {path} to Downloads"), || {
        let home = std::env::var_os("HOME").context("HOME is not set")?;
        let folder = PathBuf::from(home).join("Downloads/heron").join(sandbox);
        let placed = copy_to(&folder, path, |to| {
            let to = to.to_str().context("the Downloads folder's path is not text")?;
            let out = Command::new("incus")
                .args(incus::pull_line(sandbox, path, to)?)
                .stdin(Stdio::null())
                .output()
                .context("could not run `incus`")?;
            if !out.status.success() {
                let said = String::from_utf8_lossy(&out.stderr);
                bail!("{}", said.trim().trim_start_matches("Error: "));
            }
            Ok(())
        })?;
        Ok(format!("Copied to {}.", look::short_path(&placed.to_string_lossy())))
    })
}

/// Puts the file `pull` writes into `folder`, by the last part of `path`, never over a file that
/// is there: `notes.txt`, else `notes (2).txt`, `notes (3).txt`… It is pulled to a hidden name
/// first and then linked to the first free name, which fails rather than replace anything.
fn copy_to(folder: &Path, path: &str, pull: impl FnOnce(&Path) -> Result<()>) -> Result<PathBuf> {
    // A Linux name may hold a backslash; only a Windows path is split at one.
    let mut parts = match path.starts_with('/') {
        true => path.rsplit(['/'].as_slice()),
        false => path.rsplit(['/', '\\'].as_slice()),
    };
    let name = parts
        .next()
        .filter(|name| !matches!(*name, "" | "." | ".."))
        .context("that is not the path of a file")?;
    fs::create_dir_all(folder).with_context(|| format!("could not make {}", folder.display()))?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let part = folder.join(format!(".{name}.{}-{stamp}.part", std::process::id()));
    if let Err(error) = pull(&part) {
        let _ = fs::remove_file(&part);
        return Err(error);
    }
    let mut number = 1;
    let placed = loop {
        let candidate = folder.join(numbered(name, number));
        match fs::hard_link(&part, &candidate) {
            Ok(()) => break Ok(candidate),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => number += 1,
            Err(error) => break Err(error),
        }
    };
    let _ = fs::remove_file(&part);
    placed.with_context(|| format!("could not put the copy in {}", folder.display()))
}

/// `name` with `number` before its extension, from 2 on: `notes (2).txt`, `.bashrc (2)`.
fn numbered(name: &str, number: u32) -> String {
    match (number, name.rfind('.').filter(|&dot| dot > 0)) {
        (1, _) => name.to_owned(),
        (_, Some(dot)) => format!("{} ({number}){}", &name[..dot], &name[dot..]),
        (_, None) => format!("{name} ({number})"),
    }
}

/// Opens a shell in the machine `name` of the Incus project `project`, in Tern, else in the
/// desktop's terminal, and says where.
pub fn open_shell(project: &str, name: &str) -> Result<String> {
    logged("shell", name, "open a shell", || {
        let os = runtime()?.block_on(incus::guest_os(project, name))?;
        let line = incus::shell_line(project, name, &os);
        if !terminal::has_tern() {
            let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
            let command: Vec<String> = std::iter::once("incus".to_owned()).chain(line).collect();
            let opened = terminal::open(&home, &command)?;
            return Ok(format!("Opened a shell in a new {opened} window."));
        }
        let window_runs = tern_window_runs();
        let mut tern = Command::new("tern");
        tern.args(tern_line(&line, window_runs)).stdin(Stdio::null());
        if window_runs {
            let out = tern.output().context("could not run `tern`")?;
            if !out.status.success() {
                bail!(
                    "Tern could not open a tab: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            return Ok("Opened a shell in a new Tern tab.".to_owned());
        }
        start_tern_window(tern)?;
        Ok("Opened a shell in a new Tern window.".to_owned())
    })
}

/// Whether a Tern window is open, as `tern inspect --json` says: a new tab is seen only there.
pub fn tern_window_runs() -> bool {
    Command::new("tern")
        .args(["inspect", "--json"])
        .output()
        .is_ok_and(|out| out.status.success() && shows_a_window(&out.stdout))
}

/// Starts `tern`, which opens a window of its own, in a session of its own, so that the window
/// outlives this one.
pub fn start_tern_window(mut tern: Command) -> Result<()> {
    tern.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    workers::on_its_own(&mut tern);
    let mut window = tern.spawn().context("could not start Tern")?;
    // Waited for here, so that it does not linger as a zombie when it is closed while this
    // window is open.
    thread::spawn(move || window.wait());
    Ok(())
}

/// The whole `tern` command line that runs `incus` with `line`: in a new tab of the Tern window
/// that runs, when one does; else in a Tern window of its own. Either outlives this window: Tern's
/// session daemon runs the tab, and the new window is started in a session of its own.
fn tern_line(line: &[String], window_runs: bool) -> Vec<String> {
    let start: &[&str] = match window_runs {
        true => &["new", "tab", "--", "incus"],
        // `-e` must come first.
        false => &["-e", "incus"],
    };
    start
        .iter()
        .map(|word| (*word).to_owned())
        .chain(line.iter().cloned())
        .collect()
}

/// Whether what `tern inspect --json` says names a Tern window. Tern's session daemon also
/// runs with none, and then keeps a new tab where nobody sees it.
fn shows_a_window(inspect: &[u8]) -> bool {
    let inspect: Value = serde_json::from_slice(inspect).unwrap_or_default();
    inspect["clients"]
        .as_array()
        .is_some_and(|clients| clients.iter().any(|client| client["kind"] == "window"))
}

/// What `edit` changes, in words: "2 processors, 4 GB of memory".
pub fn words(edit: &Edit) -> String {
    let parts: Vec<String> = match edit {
        Edit::Sandbox { change, .. } => [
            change.cpus.map(|cpus| plural(cpus, "processor")),
            change.memory_mib.map(|mib| format!("{} GB of memory", gb(mib))),
            change.disk_gib.map(|gib| format!("a {gib} GB disk")),
            change.expires_at.map(|at| {
                // To the nearest minute: the time asked for was counted from a moment ago.
                let left = (at.saturating_sub(incus::now()) + 30) / 60;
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

/// Writes the action into the action log, under `env_id`, before it is done and how it went
/// after, the way the sandbox server does for its tool calls. Nothing is done when the log
/// cannot be written.
fn logged(tool: &str, env_id: &str, what: &str, work: impl FnOnce() -> Result<String>) -> Result<String> {
    let arguments = json!({"env_id": env_id, "what": what});
    let arguments: Map<String, Value> = arguments.as_object().cloned().unwrap_or_default();
    let session = format!("window-{}", std::process::id());
    let call_id = audit::call(&session, Some(CLIENT), tool, Some(&arguments))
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
    let _ = audit::result(&call_id, tool, Some(env_id), done.is_ok(), millis, &summary);
    done
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("could not start the part that talks to Incus")
}

/// Runs `docker` with `line`: what it printed, or Docker's own words when it refuses.
fn docker(line: &[String]) -> Result<Vec<u8>> {
    let out = Command::new("docker")
        .args(line)
        .output()
        .context("could not run `docker`")?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        bail!("{}", said.trim().trim_start_matches("Error response from daemon: "));
    }
    Ok(out.stdout)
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
            update_line("heron-test", &change, Swap::Unset),
            line("update --cpus 0.5 --memory 64m --memory-swap 128m --restart unless-stopped heron-test")
        );
        let only_cpus = DockerChange {
            cpus: Some(2.0),
            ..DockerChange::default()
        };
        assert_eq!(update_line("x", &only_cpus, Swap::Mib(0)), line("update --cpus 2 x"));
        // Stopped first, with its own stop signal and time; never `--volumes`: what the
        // container kept in volumes stays.
        assert_eq!(
            remove_lines("heron-test", false),
            (line("stop heron-test"), Some(line("rm heron-test")))
        );
        // Made with --rm and running: stopped, Docker would take its unnamed volumes with it.
        assert_eq!(remove_lines("heron-test", true), (line("rm --force heron-test"), None));
    }

    /// Every `docker` command line names the container by its full id, never by its name: a
    /// name that is gone would be taken for the start of another container's id. What `docker
    /// inspect` says decides how it is removed.
    #[test]
    fn a_container_is_inspected_changed_and_removed_by_its_full_id() {
        let id = "0123456789abcdef".repeat(4);
        let run = |container: Value, removing: bool| {
            let mut lines = Vec::new();
            // A stand-in for `docker`: `inspect` says the part of `container` it is asked for.
            let mut docker = |line: &[String]| -> Result<Vec<u8>> {
                lines.push(line.join(" "));
                let answer = match line[0].as_str() {
                    "inspect" => match line[2].as_str() {
                        "{{json .}}" => container.to_string(),
                        _ => container["HostConfig"].to_string(),
                    },
                    _ => String::new(),
                };
                Ok(answer.into_bytes())
            };
            let cpus = DockerChange {
                cpus: Some(2.0),
                ..DockerChange::default()
            };
            let said = match removing {
                true => remove(&id, &mut docker),
                false => update(&id, &cpus, &mut docker),
            };
            (said.unwrap(), lines)
        };
        let container = |auto_remove: bool, running: bool| json!({"HostConfig": {"AutoRemove": auto_remove, "Memory": 0, "MemorySwap": 0}, "State": {"Running": running}});
        let deleted = "Deleted. Its volumes are still there.".to_owned();
        let inspected = format!("inspect --format {{{{json .}}}} {id}");
        assert_eq!(
            run(container(false, true), false),
            (
                "Changed.".to_owned(),
                vec![
                    format!("inspect --format {{{{json .HostConfig}}}} {id}"),
                    format!("update --cpus 2 {id}")
                ]
            )
        );
        for (auto_remove, running) in [(false, true), (true, false)] {
            assert_eq!(
                run(container(auto_remove, running), true),
                (
                    deleted.clone(),
                    vec![inspected.clone(), format!("stop {id}"), format!("rm {id}")]
                )
            );
        }
        assert_eq!(
            run(container(true, true), true),
            (deleted, vec![inspected, format!("rm --force {id}")])
        );
    }

    #[test]
    fn a_new_memory_limit_keeps_the_swap_the_container_has() {
        let mib: i64 = 1 << 20;
        let one_gb = DockerChange {
            memory_mib: Some(1024),
            ..DockerChange::default()
        };
        let memory_line = |host_config: Value| update_line("x", &one_gb, swap_of(&host_config));
        // No limit yet: what `docker run --memory 1g` gives.
        assert_eq!(
            memory_line(json!({"Memory": 0, "MemorySwap": 0})),
            line("update --memory 1024m --memory-swap 2048m x")
        );
        assert_eq!(
            memory_line(json!({"Memory": 512 * mib, "MemorySwap": -1})),
            line("update --memory 1024m --memory-swap -1 x")
        );
        // 512 MB of memory and 1.5 GB of swap: the swap stays 1.5 GB.
        assert_eq!(
            memory_line(json!({"Memory": 512 * mib, "MemorySwap": 2048 * mib})),
            line("update --memory 1024m --memory-swap 2560m x")
        );
        // No swap: none after either, though the sum it had is below the new memory.
        assert_eq!(
            memory_line(json!({"Memory": 512 * mib, "MemorySwap": 512 * mib})),
            line("update --memory 1024m --memory-swap 1024m x")
        );
    }

    #[test]
    fn only_a_running_container_made_with_rm_is_removed_by_docker_itself() {
        let container = |auto_remove: bool, running: bool| json!({"HostConfig": {"AutoRemove": auto_remove}, "State": {"Running": running}});
        assert!(removes_itself(&container(true, true)));
        assert!(!removes_itself(&container(true, false)));
        assert!(!removes_itself(&container(false, true)));
        let paused = json!({"HostConfig": {"AutoRemove": true}, "State": {"Running": true, "Paused": true}});
        assert!(removes_itself(&paused));
    }

    #[test]
    fn minutes_left_are_counted_to_the_nearest_minute() {
        // 30 minutes asked for a second or two ago.
        let thirty = Edit::Sandbox {
            name: "x".to_owned(),
            change: incus::Change {
                expires_at: Some(incus::now() + 30 * 60 - 2),
                ..incus::Change::default()
            },
        };
        assert_eq!(words(&thirty), "30 minutes left");
    }

    /// The log's folder would be under a file, so it cannot be made. Where the log is comes
    /// from the environment, which other tests read while this one runs, so the check runs in
    /// a test program of its own, started here with that environment.
    #[test]
    fn nothing_is_done_when_the_action_log_cannot_be_written() {
        const ALONE: &str = "HERON_TEST_UNWRITABLE_LOG";
        if std::env::var_os(ALONE).is_some() {
            let mut done = false;
            let outcome = logged("edit", "heron-test", "nothing", || {
                done = true;
                Ok("Changed.".to_owned())
            });
            assert!(!done, "it was done with no record in the action log");
            let error = format!("{:#}", outcome.unwrap_err());
            assert!(
                error.starts_with("nothing was done: the action log could not be written"),
                "{error}"
            );
            return;
        }
        let file = std::env::temp_dir().join(format!("heron-change-test-{}", std::process::id()));
        std::fs::write(&file, "").unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "change::tests::nothing_is_done_when_the_action_log_cannot_be_written",
            ])
            .env(ALONE, "1")
            .env("XDG_STATE_HOME", &file)
            .output()
            .unwrap();
        std::fs::remove_file(&file).unwrap();
        let said = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && said.contains("1 passed"), "{said}");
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
            id: "0123456789ab".to_owned(),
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

    #[test]
    fn a_shell_opens_in_a_tab_of_the_tern_window_that_runs_or_in_a_window_of_its_own() {
        let shell = incus::shell_line("ai-sandbox", "debian-13-ab12cd", "Debian");
        assert_eq!(
            tern_line(&shell, true),
            line("new tab -- incus exec debian-13-ab12cd --project ai-sandbox -- bash -l")
        );
        assert_eq!(
            tern_line(&shell, false),
            line("-e incus exec debian-13-ab12cd --project ai-sandbox -- bash -l")
        );
        // As `tern inspect --json` says it: a window, and the command that asked.
        let open = br#"{"clients": [{"conn": 1, "kind": "window", "window": ""}, {"conn": 7, "kind": "cli"}], "sessions": []}"#;
        assert!(shows_a_window(open));
        // Only the session daemon, keeping sessions that no window shows.
        let none = br#"{"clients": [{"conn": 7, "kind": "script"}], "sessions": [{"name": "test"}]}"#;
        assert!(!shows_a_window(none));
        assert!(!shows_a_window(b"tern inspect: no Tern is running"));
    }

    /// A copy out of a sandbox goes in by its own name, or with a number when that name is
    /// taken; nothing in the folder is ever written over, and a failed pull leaves nothing.
    #[test]
    fn a_copy_never_writes_over_a_file_and_takes_the_next_free_number() {
        let folder = std::env::temp_dir().join(format!("heron-copy-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let pulled = |text: &'static str| move |to: &Path| Ok(fs::write(to, text)?);
        let first = copy_to(&folder, "/root/notes.txt", pulled("one")).unwrap();
        let second = copy_to(&folder, "/root/notes.txt", pulled("two")).unwrap();
        let third = copy_to(&folder, r"C:\out\notes.txt", pulled("three")).unwrap();
        assert_eq!(
            [&first, &second, &third].map(|path| path.file_name().unwrap().to_string_lossy().into_owned()),
            ["notes.txt", "notes (2).txt", "notes (3).txt"]
        );
        assert_eq!(fs::read_to_string(&first).unwrap(), "one");
        assert_eq!(fs::read_to_string(&third).unwrap(), "three");
        // A backslash is part of a Linux name.
        let odd = copy_to(&folder, r"/tmp/odd\name", pulled("odd")).unwrap();
        assert_eq!(odd.file_name().unwrap(), r"odd\name");
        let failed = copy_to(&folder, "/root/gone.txt", |_| bail!("no such file"));
        assert_eq!(failed.unwrap_err().to_string(), "no such file");
        assert!(copy_to(&folder, "/root/", pulled("x")).is_err());
        let mut left: Vec<String> = fs::read_dir(&folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["notes (2).txt", "notes (3).txt", "notes.txt", r"odd\name"]);
        fs::remove_dir_all(&folder).unwrap();
        assert_eq!(numbered(".bashrc", 2), ".bashrc (2)");
        assert_eq!(numbered("Makefile", 3), "Makefile (3)");
        assert_eq!(numbered("a.tar.gz", 2), "a.tar (2).gz");
    }
}
