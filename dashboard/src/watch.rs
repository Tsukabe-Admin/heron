//! The watcher: a thread that looks at Incus and at the action log, and tells the window only
//! when something has changed. Every message redraws the window, so "nothing new" says nothing.

use std::{
    collections::HashMap,
    thread,
    time::{Duration, Instant},
};

use acs_core::{
    audit,
    config::Config,
    incus::{self, Usage},
};
use iced::futures::channel::mpsc;

use crate::look;

/// How often the log is checked for new lines. Costs one `stat` call.
const LOG_EVERY: Duration = Duration::from_millis(500);
/// How often Incus is asked while sandboxes exist, for their CPU and memory meters.
const LOOK_BUSY: Duration = Duration::from_secs(2);
/// How often Incus is asked while there are none. A new one is noticed sooner than this,
/// because making it writes to the log first.
const LOOK_IDLE: Duration = Duration::from_secs(10);
/// How much of the end of the log is read when the window opens.
const BACKLOG_BYTES: u64 = 512 * 1024;

#[derive(Clone, PartialEq)]
pub struct Sandbox {
    pub name: String,
    pub template: Option<String>,
    pub running: bool,
    pub status: String,
    pub internet: bool,
    pub task: Option<String>,
    /// Unix time at which the timer deletes it.
    pub expires_at: Option<u64>,
    pub snapshots: Vec<String>,
    /// Meter cells, so that a change too small to see does not redraw the window.
    pub cpu_cells: Option<usize>,
    pub memory_cells: Option<usize>,
}

#[derive(Clone, PartialEq)]
pub struct Fleet {
    pub sandboxes: Vec<Sandbox>,
    pub usage: Usage,
}

#[derive(Clone)]
pub enum Update {
    /// The sandboxes as they are now, or why Incus could not be asked.
    Fleet(Result<Fleet, String>),
    Log(Vec<audit::Entry>),
}

/// Builds the stream for `Subscription::run_with`. The thread ends when the window closes.
pub fn start(_: &()) -> mpsc::UnboundedReceiver<Update> {
    let (sender, receiver) = mpsc::unbounded();
    thread::spawn(move || run(&sender));
    receiver
}

fn run(sender: &mpsc::UnboundedSender<Update>) {
    let setup = || -> anyhow::Result<_> {
        Ok((
            tokio::runtime::Builder::new_current_thread().enable_all().build()?,
            Config::load()?,
            audit::Tail::of_log(BACKLOG_BYTES)?,
        ))
    };
    let (runtime, config, mut tail) = match setup() {
        Ok(parts) => parts,
        Err(error) => {
            let _ = sender.unbounded_send(Update::Fleet(Err(format!("{error:#}"))));
            return;
        }
    };

    let mut seen = Seen::default();
    let mut shown = None;
    let mut look_at = Instant::now();
    while !sender.is_closed() {
        // A log that cannot be read is tried again on the next round.
        let news = tail.read_new().unwrap_or_default();
        let something_happened = !news.is_empty();
        if something_happened && sender.unbounded_send(Update::Log(news)).is_err() {
            return;
        }
        if something_happened || Instant::now() >= look_at {
            let fleet = runtime
                .block_on(look(&config, &mut seen))
                .map_err(|error| format!("{error:#}"));
            let busy = fleet.as_ref().is_ok_and(|fleet| !fleet.sandboxes.is_empty());
            look_at = Instant::now() + if busy { LOOK_BUSY } else { LOOK_IDLE };
            if shown.as_ref() != Some(&fleet) {
                shown = Some(fleet.clone());
                if sender.unbounded_send(Update::Fleet(fleet)).is_err() {
                    return;
                }
            }
        }
        thread::sleep(LOG_EVERY);
    }
}

/// What the last look found, kept so that the next one has less to ask Incus.
#[derive(Default)]
struct Seen {
    /// CPU time each sandbox had used, and when that was read.
    cpu: HashMap<String, (u64, Instant)>,
    /// The budget in use and the sandboxes it was counted for: it changes only when they do.
    names: Vec<String>,
    usage: Usage,
}

async fn look(config: &Config, seen: &mut Seen) -> anyhow::Result<Fleet> {
    let instances = match incus::list().await {
        Ok(instances) => instances,
        // Until the first spawn on this machine the project does not exist, which is no fault.
        Err(_) if !incus::project_exists().await? => Vec::new(),
        Err(error) => return Err(error),
    };
    let names: Vec<String> = instances.iter().map(|instance| instance.name.clone()).collect();
    if names != seen.names {
        seen.usage = if names.is_empty() {
            Usage::default()
        } else {
            incus::usage().await?
        };
        seen.names = names;
    }
    let now = Instant::now();
    let sandboxes = instances
        .iter()
        .map(|instance| {
            let limits = instance.template().and_then(|name| config.template(name));
            let cpu_now = instance.cpu_nanos();
            let cpu_cells = match (cpu_now, seen.cpu.get(&instance.name), limits) {
                (Some(nanos), Some(&(before, then)), Some(limits)) if nanos >= before => {
                    let allowed = now.duration_since(then).as_nanos() as u64 * u64::from(limits.cpus);
                    Some(look::nearest_cells(nanos - before, allowed))
                }
                _ => None,
            };
            let memory_cells = instance
                .memory_bytes()
                .zip(limits)
                .map(|(bytes, limits)| look::cells(bytes >> 20, limits.memory_mib.into()));
            Sandbox {
                name: instance.name.clone(),
                template: instance.template().map(str::to_owned),
                running: instance.is_running(),
                status: instance.status.to_lowercase(),
                internet: instance.internet(),
                task: instance.task().map(str::to_owned),
                expires_at: instance.expires_at(),
                snapshots: instance.snapshots().map(str::to_owned).collect(),
                cpu_cells,
                memory_cells,
            }
        })
        .collect();
    seen.cpu = instances
        .iter()
        .filter_map(|instance| Some((instance.name.clone(), (instance.cpu_nanos()?, now))))
        .collect();
    Ok(Fleet {
        sandboxes,
        usage: seen.usage.clone(),
    })
}
