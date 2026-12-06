//! Puts what the sources say together into one list of items: who is an agent, what runs
//! language models, which containers and virtual machines exist, who started what, and how
//! the window can end each.

use std::collections::{HashMap, HashSet};

use heron_core::{
    asks::Question,
    incus::{self, Instance},
};

use crate::{
    harness::Harness,
    model::{
        Ask, Detail, Ending, Helper, Isolation, Item, Kind, Limits, Loaded, NetworkUse, Source, Uses, Worker, plain,
        two_digits,
    },
    sources::{
        antigravity, asks, claude,
        docker::{self, Container},
        gpu,
        omp::Deed,
        procs::{About, Proc, Procs, ticks_per_second},
        tern::Pane,
    },
    worker::{Phase, Report},
};

/// Programs that are an agent's own harness. A session of one is an agent when it runs in
/// a terminal; their background helpers do not.
const HARNESSES: [&str; 5] = ["omp", "claude", "codex", "opencode", "agy"];
/// Programs that run language models, and what to call them. Anything else that only
/// computes on a graphics card is taken for one as well. `vllm` is `vllm serve`; llama-swap
/// starts the servers of its models, so it is one runtime with them.
const RUNTIMES: [(&str, &str); 6] = [
    ("ollama", "Ollama"),
    ("llama-server", "llama.cpp"),
    ("llama-swap", "llama-swap"),
    ("llmster", "LM Studio"),
    ("lm-studio", "LM Studio"),
    ("vllm", "vLLM"),
];
/// A model runtime that uses at least this much of one core is answering right now.
const BUSY_PERCENT: u32 = 5;
/// What the id of a Docker container's item starts with.
const DOCKER: &str = "docker:";

/// How busy and how big a container or a virtual machine is.
#[derive(Clone, Copy, Default)]
pub struct Load {
    pub cpu_percent: Option<u32>,
    pub memory_mib: Option<u64>,
}

/// What the sources said the last time each was asked. A source that could not answer
/// holds the reason instead.
pub struct Facts {
    pub procs: Procs,
    pub panes: Result<Vec<Pane>, String>,
    pub instances: Result<Vec<Instance>, String>,
    pub containers: Result<Vec<Container>, String>,
    pub loaded: Result<Vec<Loaded>, String>,
    pub gpu: Result<Vec<gpu::App>, String>,
    /// By item id, for Incus instances and Docker containers.
    pub load: HashMap<String, Load>,
    /// The last thing each OMP session did, by session file.
    pub deeds: HashMap<String, Deed>,
    /// The question each OMP session in Tern waits on an answer to, by session file.
    pub questions: HashMap<String, Ask>,
    /// What each session of Claude Code says it is doing, by its process.
    pub claude: HashMap<u32, claude::State>,
    /// The agents Heron started, as their keepers report them.
    pub workers: Vec<Report>,
    /// Live or recently active conversations of the Antigravity desktop app.
    pub antigravity: Vec<antigravity::Conversation>,
    /// Heron's own questions: what its sandbox server and its site filter ask.
    pub rule_asks: Vec<Question>,
}

impl Default for Facts {
    fn default() -> Self {
        fn not_asked<T>() -> Result<T, String> {
            Err("not asked yet".to_owned())
        }
        Self {
            procs: Procs::default(),
            panes: not_asked(),
            instances: not_asked(),
            containers: not_asked(),
            loaded: not_asked(),
            gpu: not_asked(),
            load: HashMap::new(),
            deeds: HashMap::new(),
            questions: HashMap::new(),
            claude: HashMap::new(),
            workers: Vec::new(),
            antigravity: Vec::new(),
            rule_asks: Vec::new(),
        }
    }
}

fn answer<T>(source: &Result<Vec<T>, String>) -> &[T] {
    source.as_deref().unwrap_or(&[])
}

pub fn incus_id(instance: &Instance) -> String {
    format!("incus:{}/{}", instance.project, instance.name)
}

pub fn docker_id(container: &Container) -> String {
    docker_item_id(&container.name)
}

/// The id of the item of the Docker container called `name`. What the window does to the
/// container is filed under it in the action log: a sandbox's calls are filed under its bare
/// name, which an Incus machine can share with a container, and no Incus name has a colon.
pub fn docker_item_id(name: &str) -> String {
    format!("{DOCKER}{name}")
}

/// The name of the Docker container whose item has the id `id`.
pub fn docker_name(id: &str) -> Option<&str> {
    id.strip_prefix(DOCKER)
}

/// The processes that run language models: each is the topmost of its family, so that
/// `ollama serve` and the `llama-server` it starts are one runtime.
pub fn runtime_roots(procs: &Procs, gpu: &[gpu::App]) -> Vec<u32> {
    let computing: HashSet<u32> = gpu.iter().filter(|app| app.computes_only).map(|app| app.pid).collect();
    let is_runtime = |proc: &Proc| {
        (RUNTIMES.iter().any(|(name, _)| *name == proc.name) || computing.contains(&proc.pid)) && !is_agent(proc)
    };
    let mut roots: Vec<u32> = procs
        .all()
        .filter(|proc| is_runtime(proc) && !procs.ancestors(proc.pid).any(is_runtime))
        .map(|proc| proc.pid)
        .collect();
    roots.sort_unstable();
    roots
}

pub(crate) fn is_agent(proc: &Proc) -> bool {
    proc.has_terminal && HARNESSES.contains(&proc.name.as_str())
}

/// Whether `proc` is a session of Claude Code in a terminal, which writes down what it does.
pub(crate) fn is_claude(proc: &Proc) -> bool {
    is_agent(proc) && proc.name == "claude"
}

/// Whether the Antigravity desktop application (or its standalone desktop language server) is
/// running on this PC.
pub(crate) fn antigravity_running(procs: &Procs) -> bool {
    procs.all().any(|proc| {
        proc.name == "antigravity"
            || (proc.name == "language_server"
                && procs
                    .about(proc.pid)
                    .command
                    .iter()
                    .any(|arg| arg == "antigravity" || arg.contains("/Antigravity/")))
    })
}

pub fn assemble(facts: &Facts) -> Vec<Item> {
    let procs = &facts.procs;
    let panes = answer(&facts.panes);
    let containers = answer(&facts.containers);
    let gpu_of = |tree: &[&Proc]| {
        let apps = answer(&facts.gpu).iter().filter(|app| app.computes_only);
        let held: u64 = apps
            .filter(|app| tree.iter().any(|proc| proc.pid == app.pid))
            .map(|app| app.mib)
            .sum();
        (held > 0).then(|| two_digits(held))
    };
    let uses_of = |tree: &[&Proc], network: bool| Uses {
        cpu_percent: procs.interval.map(|seconds| {
            let ticks: u64 = tree.iter().map(|proc| proc.cpu_ticks).sum();
            rounded_percent((ticks as f64 * 100.0 / (ticks_per_second() as f64 * seconds)) as u32)
        }),
        memory_mib: Some(two_digits(tree.iter().map(|proc| proc.memory_kib).sum::<u64>() >> 10)),
        gpu_mib: gpu_of(tree),
        network: Some(if network { NetworkUse::Full } else { NetworkUse::None }),
    };

    let helpers_of = |pid: u32| -> Vec<Helper> {
        let helper = |child: &Proc| {
            let command = procs.about(child.pid).command.join(" ");
            Helper {
                command: if command.is_empty() {
                    child.name.clone()
                } else {
                    command
                },
                ending: Ending::Process {
                    pid: child.pid,
                    started: child.started,
                },
            }
        };
        procs.children(pid).map(helper).collect()
    };

    let mut items = Vec::new();

    // Agents first: the other items are told which of them started them.
    let mut agent_procs: Vec<&Proc> = procs.all().filter(|proc| is_agent(proc)).collect();
    agent_procs.sort_unstable_by_key(|proc| proc.pid);
    for proc in agent_procs {
        let about = procs.about(proc.pid);
        let pane = about.pane.and_then(|id| panes.iter().find(|pane| pane.id == id));
        let folder = pane
            .map(|pane| pane.folder.clone())
            .filter(|folder| !folder.is_empty())
            .or(about.folder);
        let title = pane.map(|pane| plain(&pane.title)).filter(|title| !title.is_empty());
        let session_file = pane.and_then(|pane| pane.session_file.clone()).or_else(|| {
            let restored = about.command.iter().skip_while(|word| *word != "--restore").nth(1);
            restored.cloned()
        });
        let tree = procs.tree(proc.pid);
        let deed = session_file.as_ref().and_then(|file| facts.deeds.get(file));
        // Claude Code says itself what it does, in whatever terminal.
        let claude = facts.claude.get(&proc.pid).filter(|_| is_claude(proc));
        let question = session_file
            .as_ref()
            .and_then(|file| facts.questions.get(file))
            .cloned()
            .or_else(|| claude.and_then(claude::State::ask));
        let uses = uses_of(&tree, true);
        // Elsewhere, outside Tern nobody says whether the agent is at work; a busy processor
        // has to do. One that waits on an answer is not at work, whatever its terminal says.
        let active = question.is_none()
            && match (claude, pane) {
                (Some(state), _) => state.status == claude::Status::Busy,
                (None, Some(pane)) => pane.working,
                (None, None) => uses.cpu_percent.is_some_and(|percent| percent >= BUSY_PERCENT),
            };
        let says = pane.is_some() || claude.is_some();
        items.push(Item {
            id: format!("process:{}", proc.pid),
            source: Source::Process,
            kind: Kind::Agent,
            isolation: Isolation::Process,
            name: title.unwrap_or_else(|| match &folder {
                Some(folder) => format!("{} in {}", proc.name, last_part(folder)),
                None => proc.name.clone(),
            }),
            running: true,
            started_by: match pane {
                Some(Pane { tab: Some(tab), .. }) => format!("Tern, tab {tab}"),
                Some(_) => "Tern".to_owned(),
                None => "a terminal".to_owned(),
            },
            owner: None,
            uses,
            now: match (&question, active, says) {
                (Some(_), ..) => "asks you something".to_owned(),
                (None, true, _) => "working".to_owned(),
                (None, false, true) => "waiting for you".to_owned(),
                (None, false, false) => "quiet".to_owned(),
            },
            active,
            since: question
                .as_ref()
                .map(|ask| ask.at)
                .or(claude.map(|state| state.since))
                .or(pane.map(|pane| pane.last_output))
                .or(deed.map(|deed| deed.at)),
            detail: Detail::Agent {
                harness: proc.name.clone(),
                pid: proc.pid,
                folder,
                pane: pane.map(|pane| pane.id),
                state_file: claude.map(|state| state.file.to_string_lossy().into_owned()),
                session_file,
                last_deed: deed.map(|deed| format!("{} {}", deed.tool, deed.what)),
                helpers: helpers_of(proc.pid),
                asks: question.into_iter().collect(),
                worker: None,
            },
            ending: Some(Ending::Process {
                pid: proc.pid,
                started: proc.started,
            }),
        });
    }

    // The agents Heron started. Their harness runs without a terminal, so it is not found above.
    for report in &facts.workers {
        let running = report.phase != Phase::Ended;
        let harness = report.pid.filter(|_| running).and_then(|pid| procs.get(pid));
        let tree = harness.map(|proc| procs.tree(proc.pid)).unwrap_or_default();
        // The window reads a session file the way OMP writes one: another harness's transcript
        // is not passed on.
        let session_file = report.session_file.clone().filter(|_| report.harness == Harness::Omp);
        let deed = session_file.as_ref().and_then(|file| facts.deeds.get(file));
        let asking = !report.asks.is_empty();
        items.push(Item {
            id: format!("worker:{}", report.id),
            source: Source::Process,
            kind: Kind::Agent,
            isolation: Isolation::Process,
            name: task_name(&report.task),
            running,
            started_by: "Heron".to_owned(),
            owner: None,
            uses: match harness {
                Some(_) => uses_of(&tree, true),
                None => Uses::default(),
            },
            now: match (report.phase, asking) {
                (Phase::Ended, _) => "ended".to_owned(),
                (_, true) => "asks you something".to_owned(),
                (Phase::Starting, false) => "starting".to_owned(),
                (Phase::Working, false) => "working".to_owned(),
                (Phase::Waiting, false) => "waiting for you".to_owned(),
            },
            active: matches!(report.phase, Phase::Starting | Phase::Working) && !asking,
            since: Some(report.asks.first().map_or(report.since, |ask| ask.at)),
            detail: Detail::Agent {
                state_file: None,
                harness: report.harness.key().to_owned(),
                pid: report.pid.unwrap_or(0),
                folder: Some(report.folder.clone()),
                pane: None,
                session_file,
                last_deed: deed.map(|deed| format!("{} {}", deed.tool, deed.what)),
                helpers: harness.map(|proc| helpers_of(proc.pid)).unwrap_or_default(),
                asks: report.asks.clone(),
                worker: Some(Worker {
                    id: report.id.clone(),
                    model: report.model.clone(),
                    task: report.task.clone(),
                    said: report.said.clone(),
                    ended: report.ended.clone(),
                }),
            },
            ending: Some(Ending::Worker { id: report.id.clone() }),
        });
    }

    // Antigravity desktop conversations: shown read-only while the desktop app runs.
    if antigravity_running(procs) {
        for conv in &facts.antigravity {
            let deed = conv.session_file.as_ref().and_then(|file| facts.deeds.get(file));
            let question = conv.session_file.as_ref().and_then(|file| facts.questions.get(file));
            let active = question.is_none() && conv.active;
            let title = plain(&conv.title);
            let name = if !title.is_empty() {
                title
            } else {
                match &conv.folder {
                    Some(folder) => format!("Antigravity in {}", last_part(folder)),
                    None => "Antigravity".to_owned(),
                }
            };
            items.push(Item {
                id: format!("antigravity:{}", conv.id),
                source: Source::Process,
                kind: Kind::Agent,
                isolation: Isolation::Process,
                name,
                running: true,
                started_by: "Antigravity".to_owned(),
                owner: None,
                uses: Uses {
                    network: Some(NetworkUse::Full),
                    ..Uses::default()
                },
                now: match (question, active) {
                    (Some(_), _) => "asks you something".to_owned(),
                    (None, true) => "working".to_owned(),
                    (None, false) => "waiting for you".to_owned(),
                },
                active,
                since: question
                    .map(|ask| ask.at)
                    .or((conv.last_modified > 0).then_some(conv.last_modified)),
                detail: Detail::Agent {
                    state_file: None,
                    harness: "antigravity".to_owned(),
                    pid: 0,
                    folder: conv.folder.clone(),
                    pane: None,
                    session_file: conv.session_file.clone(),
                    last_deed: deed.map(|deed| format!("{} {}", deed.tool, deed.what)),
                    helpers: Vec::new(),
                    asks: question.cloned().into_iter().collect(),
                    worker: None,
                },
                ending: None,
            });
        }
    }
    let agents: Vec<(u32, Option<u64>, String, String)> = items
        .iter()
        .filter_map(|item| match &item.detail {
            Detail::Agent { pid, pane, .. } if item.running && *pid != 0 => {
                Some((*pid, *pane, item.id.clone(), item.name.clone()))
            }
            _ => None,
        })
        .collect();

    // What the Ollama at its usual address holds is one program's, so it goes on one card: a copy
    // on each program called `ollama` would let anyone who names programs so fill the window's
    // memory. Another user's program is the one answering there only when neither the system's
    // Ollama, nor the user's own, nor a container's given out at its port runs: theirs come last.
    let mut holder: Option<(usize, bool)> = None;
    for root in runtime_roots(procs, answer(&facts.gpu)) {
        let Some(proc) = procs.get(root) else { continue };
        let about = procs.about(root);
        let tree = procs.tree(root);
        let service = service(procs, root, &tree, &about);
        let known = RUNTIMES
            .iter()
            .find(|(name, _)| *name == proc.name)
            .map(|(_, label)| *label);
        let container = docker::container_of(&about.cgroup, containers);
        // Told by the control group alone: while Docker does not answer, what runs in its
        // containers is no less kept apart.
        let in_container = docker::is_inside(&about.cgroup) || about.cgroup.contains("lxc.payload");
        let runtime_key = known.map_or_else(|| proc.name.clone(), |label| label.to_lowercase().replace(' ', "-"));
        // A runtime kept apart is asked only where this PC reaches it for certain: in a Docker
        // container that gives the runtime's port out under the same number (`-p 11434:11434`).
        // Otherwise anything may listen at that port of this PC, and asking there would show
        // another program's models as this one's.
        let reached = !in_container
            || container.is_some_and(|container| {
                let runtime = crate::sources::runtimes::Runtime::of(&runtime_key);
                let port = runtime.and_then(|runtime| runtime.port(&about.command));
                port.is_some_and(|port| container.publishes(port))
            });
        if proc.name == "ollama" && reached {
            let likely = in_container || about.uid == procs.user || matches!(service, Some(Service::System(_)));
            if holder.is_none_or(|(_, was)| likely && !was) {
                holder = Some((items.len(), likely));
            }
        }
        let owner = procs
            .ancestors(root)
            .find_map(|above| agents.iter().find(|(pid, ..)| *pid == above.pid));
        let uses = uses_of(&tree, container.is_none_or(Container::has_network));
        items.push(Item {
            id: format!("process:{root}"),
            source: Source::Process,
            kind: Kind::Model,
            isolation: if in_container {
                Isolation::Container
            } else {
                Isolation::Process
            },
            name: known.map_or_else(|| program_name(&about.command, &proc.name), str::to_owned),
            running: true,
            started_by: match (owner, container) {
                (Some((.., name)), _) => name.clone(),
                (None, Some(container)) => format!("Docker container {}", container.name),
                (None, None) => starter(service, &about, procs.user, panes),
            },
            owner: owner.map(|(_, _, id, _)| id.clone()),
            now: runtime_now(&[], uses.gpu_mib),
            active: uses.cpu_percent.is_some_and(|percent| percent >= BUSY_PERCENT),
            uses,
            since: None,
            detail: Detail::Model {
                // One that cannot be asked is named so that `Want::Runtime` is not made for it.
                runtime: if reached {
                    runtime_key
                } else {
                    format!("container:{runtime_key}")
                },
                pid: root,
                loaded: Vec::new(),
            },
            ending: runtime_ending(proc, &about.cgroup, service, container.is_some()),
        });
    }
    if let Some((at, _)) = holder {
        let item = &mut items[at];
        if let Detail::Model { loaded, .. } = &mut item.detail {
            *loaded = answer(&facts.loaded).to_vec();
            item.now = runtime_now(loaded, item.uses.gpu_mib);
        }
    }

    for instance in answer(&facts.instances) {
        let id = incus_id(instance);
        let load = facts.load.get(&id).copied().unwrap_or_default();
        let by_pane = instance
            .tern_pane()
            .and_then(|pane| agents.iter().find(|(_, of, ..)| *of == Some(pane)));
        let owner = by_pane.or_else(|| {
            let mut above = instance.started_by();
            above.find_map(|(pid, name)| {
                agents
                    .iter()
                    .find(|(agent, ..)| *agent == pid && HARNESSES.contains(&name))
            })
        });
        let harness = instance
            .started_by()
            .map(|(_, name)| name)
            .find(|name| HARNESSES.contains(name));
        items.push(Item {
            source: Source::Incus,
            kind: Kind::Machine,
            isolation: if instance.is_vm() {
                Isolation::Vm
            } else {
                Isolation::Container
            },
            name: instance.name.clone(),
            running: instance.is_running(),
            started_by: match (owner, harness, instance.template()) {
                (Some((.., name)), ..) => name.clone(),
                (None, Some(harness), _) => format!("a session of {harness} that has ended"),
                (None, None, Some(_)) => "the sandbox server".to_owned(),
                (None, None, None) => "incus launch".to_owned(),
            },
            owner: owner.map(|(_, _, id, _)| id.clone()),
            uses: Uses {
                cpu_percent: load.cpu_percent.map(rounded_percent),
                memory_mib: load.memory_mib.map(two_digits),
                gpu_mib: None,
                network: instance.template().map(|_| network_use(instance)),
            },
            now: instance.status.to_lowercase(),
            // A sandbox is in use while a command runs in it, which the action log says; any
            // other machine while it is busy, as a model runtime is.
            active: instance.template().is_none()
                && instance.is_running()
                && load.cpu_percent.is_some_and(|percent| percent >= BUSY_PERCENT),
            since: None,
            detail: Detail::Incus {
                project: instance.project.clone(),
                template: instance.template().map(str::to_owned),
                task: instance.task().map(str::to_owned),
                expires_at: instance.expires_at(),
                snapshots: instance.snapshots().map(str::to_owned).collect(),
                limits: Limits {
                    cpus: instance.cpus(),
                    memory_mib: instance.memory_mib(),
                    disk_gib: instance.disk_gib(),
                },
                asks: Vec::new(),
            },
            id,
            // Only the sandboxes of Heron's own project are the window's to delete.
            ending: (instance.project == incus::PROJECT && instance.template().is_some()).then(|| Ending::Sandbox {
                name: instance.name.clone(),
            }),
        });
    }

    for container in containers {
        let id = docker_id(container);
        let load = facts.load.get(&id).copied().unwrap_or_default();
        items.push(Item {
            source: Source::Docker,
            kind: Kind::Machine,
            isolation: Isolation::Container,
            name: container.name.clone(),
            running: container.is_running(),
            started_by: match container.compose_project() {
                Some(project) => format!("docker compose, project {project}"),
                None => "docker run".to_owned(),
            },
            owner: None,
            uses: Uses {
                cpu_percent: load.cpu_percent.map(rounded_percent),
                memory_mib: load.memory_mib.map(two_digits),
                gpu_mib: None,
                network: Some(if container.has_network() {
                    NetworkUse::Full
                } else {
                    NetworkUse::None
                }),
            },
            now: container.status.clone(),
            active: container.is_running() && load.cpu_percent.is_some_and(|percent| percent >= BUSY_PERCENT),
            since: None,
            detail: Detail::Docker {
                container_id: container.id.clone(),
                image: container.image.clone(),
                ports: container.ports.clone(),
            },
            id,
            ending: Some(Ending::Container {
                id: container.id.clone(),
                name: container.name.clone(),
                compose: container.compose_project().map(str::to_owned),
            }),
        });
    }

    asks::attach(&mut items, &facts.rule_asks);
    // The order of the wall: least kept apart first; in each group what runs before what
    // does not, agents before models before machines.
    items.sort_by(|a, b| (a.isolation, !a.running, a.kind, &a.name).cmp(&(b.isolation, !b.running, b.kind, &b.name)));
    items
}

/// What network a sandbox the server made was given: "sites" counts what it was given.
fn network_use(instance: &Instance) -> NetworkUse {
    match instance.network() {
        incus::Network::None => NetworkUse::None,
        incus::Network::Sites => NetworkUse::Sites(u32::try_from(instance.sites().len()).unwrap_or(u32::MAX)),
        incus::Network::Internet => NetworkUse::Full,
    }
}

/// Small loads are shown as they are; large ones in steps, so that the last digit of a busy
/// program does not redraw the window every few seconds.
fn rounded_percent(percent: u32) -> u32 {
    match percent {
        0..10 => percent,
        10..100 => (percent + 2) / 5 * 5,
        _ => (percent + 5) / 10 * 10,
    }
}

/// What to call an agent Heron started: the first line of its task.
fn task_name(task: &str) -> String {
    const LONGEST: usize = 60;
    let line = task
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("a task");
    match line.char_indices().nth(LONGEST) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line.to_owned(),
    }
}

/// What a model runtime holding `loaded` does, as its card says it.
fn runtime_now(loaded: &[Loaded], gpu_mib: Option<u64>) -> String {
    match (loaded, gpu_mib) {
        ([], Some(_)) => "holds memory on a graphics card".to_owned(),
        ([], None) => "no model loaded".to_owned(),
        ([one], _) => format!("{} loaded", one.name),
        (many, _) => format!("{} models loaded", many.len()),
    }
}

/// How a model runtime is ended. One that a systemd service keeps running is ended by
/// stopping the service, or it would only be started again; any other is ended itself. A
/// program in a container belongs to the container, which the window does not end.
fn runtime_ending(proc: &Proc, cgroup: &str, service: Option<Service>, in_docker: bool) -> Option<Ending> {
    if in_docker || cgroup.contains("lxc.payload") {
        return None;
    }
    Some(match service {
        Some(Service::Own(unit)) => Ending::UserService { unit: unit.to_owned() },
        Some(Service::System(unit)) => Ending::SystemService { unit: unit.to_owned() },
        None => Ending::Process {
            pid: proc.pid,
            started: proc.started,
        },
    })
}

/// A systemd service that keeps a model runtime running, by its unit's name.
#[derive(Clone, Copy)]
enum Service<'a> {
    /// One of the system's, which only root stops.
    System(&'a str),
    /// One of the user's own.
    Own(&'a str),
}

/// The systemd service that keeps the runtime `root`, whose processes are `tree`, running, from
/// the group the system files it under: "/system.slice/ollama.service", or
/// "/user.slice/user-1000.slice/user@1000.service/app.slice/llama-swap.service". `None` for one
/// started in a terminal pane, which is the pane's own even if Tern runs as a service.
///
/// The unit's name goes to `systemctl`, which takes a name with `*`, `?` or `[` in it for every
/// unit that matches it, so only a group that systemd makes for a service counts (in slices, not
/// below another group), with a name that has none of those. A service of the user's is the
/// runtime's only when the program is the user's and runs in it alone: one started in Tern with
/// `sudo`, or with its environment cleared, which hides its pane, sits in Tern's own service,
/// and stopping that would end every pane, agent and shell in Tern.
fn service<'a>(procs: &Procs, root: u32, tree: &[&Proc], about: &'a About) -> Option<Service<'a>> {
    let (path, unit) = about.cgroup.rsplit_once('/')?;
    let name = unit.strip_suffix(".service")?;
    if about.pane.is_some() || name.is_empty() || name.contains(['*', '?', '[']) {
        return None;
    }
    let in_slices = |path: &str| {
        let mut parts = path.split('/');
        parts.next() == Some("") && parts.all(|part| part.ends_with(".slice"))
    };
    let manager = procs
        .user
        .map(|uid| format!("/user.slice/user-{uid}.slice/user@{uid}.service"));
    match manager.as_deref().and_then(|manager| path.strip_prefix(manager)) {
        Some(slices) => {
            let alone = || {
                let group = procs.group(&about.cgroup);
                group.contains(&root) && group.iter().all(|pid| tree.iter().any(|proc| proc.pid == *pid))
            };
            (in_slices(slices) && about.uid == procs.user && alone()).then_some(Service::Own(unit))
        }
        None => {
            // A guest's own services are filed under its Incus container.
            let guests = path
                .strip_prefix("/lxc.payload.")
                .map(|guest| guest.find('/').map_or("", |at| &guest[at..]));
            in_slices(guests.unwrap_or(path)).then_some(Service::System(unit))
        }
    }
}

fn last_part(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or(path)
}

/// What to call a program nobody has a name for: the script an interpreter runs, with the
/// folder it is in ("notes-rerank/serve.py"), else the program's own name.
fn program_name(command: &[String], fallback: &str) -> String {
    let script = command
        .iter()
        .skip(1)
        .find(|word| !word.starts_with('-') && word.contains('.'));
    match (command.first(), script) {
        (Some(program), Some(script)) if last_part(program).starts_with("python") || last_part(program) == "node" => {
            let mut parts = script.rsplit('/');
            match (parts.next(), parts.next()) {
                (Some(file), Some(folder)) if !folder.is_empty() => format!("{folder}/{file}"),
                _ => script.clone(),
            }
        }
        _ => fallback.to_owned(),
    }
}

/// Who started a program that no agent started: the systemd service that keeps it running,
/// the terminal pane it runs in, or else the user it runs as, `user` being this program's.
fn starter(service: Option<Service>, about: &About, user: Option<u32>, panes: &[Pane]) -> String {
    let name = |unit: &str| unit.strip_suffix(".service").unwrap_or(unit).to_owned();
    match (
        service,
        about.pane.and_then(|id| panes.iter().find(|pane| pane.id == id)),
    ) {
        (Some(Service::Own(unit)), _) => format!("your systemd service {}", name(unit)),
        (Some(Service::System(unit)), _) => format!("systemd service {}", name(unit)),
        (None, Some(Pane { tab: Some(tab), .. })) => format!("Tern, tab {tab}"),
        (None, Some(_)) => "Tern".to_owned(),
        (None, None) => match about.uid {
            Some(0) if user != Some(0) => "root".to_owned(),
            Some(uid) if user != Some(uid) => "another user".to_owned(),
            _ => "you, by hand".to_owned(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn about(command: &str, cgroup: &str, pane: Option<u64>) -> About {
        About {
            command: command.split(' ').map(str::to_owned).collect(),
            cgroup: cgroup.to_owned(),
            pane,
            folder: Some("/home/u/work".to_owned()),
            uid: Some(1000),
        }
    }

    fn pane(id: u64, tab: u32, title: &str, working: bool) -> Pane {
        Pane {
            id,
            tab: Some(tab),
            title: title.to_owned(),
            folder: "/home/u/project".to_owned(),
            session_file: Some(format!("/sessions/{id}.jsonl")),
            working,
            last_output: 910,
        }
    }

    fn instance(json: serde_json::Value) -> Instance {
        serde_json::from_value(json).unwrap()
    }

    /// Two agents in Tern, their helpers, Ollama with its worker, and a script on a card.
    fn machine() -> Facts {
        let scope = "/user.slice/user-1000.slice/user@1000.service/app.slice/app-niri.scope";
        Facts {
            procs: Procs::told(vec![
                (10, 1, "tern", false, About::default()),
                (20, 10, "omp", true, about("omp", scope, Some(7))),
                (
                    21,
                    20,
                    "heron-server",
                    false,
                    about("/home/u/.cargo/bin/heron-server", scope, Some(7)),
                ),
                (
                    30,
                    10,
                    "omp",
                    true,
                    about("omp --restore /sessions/old.jsonl", scope, Some(8)),
                ),
                (31, 30, "python3", false, about("python3 train.py", scope, Some(8))),
                (
                    40,
                    1,
                    "omp",
                    false,
                    about("omp daemon __omp_worker_daemon", scope, None),
                ),
                (
                    50,
                    1,
                    "ollama",
                    false,
                    about("/usr/local/bin/ollama serve", "/system.slice/ollama.service", None),
                ),
                (
                    51,
                    50,
                    "llama-server",
                    false,
                    about("llama-server --model x", "/system.slice/ollama.service", None),
                ),
                (
                    60,
                    1,
                    "python",
                    false,
                    about(
                        "/venv/bin/python /home/u/.local/share/notes-rerank/serve.py",
                        "/user.slice/user-1000.slice/user@1000.service/app.slice/notes-rerank.service",
                        None,
                    ),
                ),
                (70, 10, "tern", false, About::default()),
            ]),
            panes: Ok(vec![
                pane(7, 4, "\u{f03d7} MCP: Test the sandbox tools", false),
                pane(8, 2, "TRAIN: sixth run", true),
            ]),
            instances: Ok(Vec::new()),
            containers: Ok(Vec::new()),
            loaded: Ok(vec![Loaded {
                name: "bge-m3-vault".to_owned(),
                memory_mib: 657,
                gpu_mib: 657,
                context: 4096,
                ..Loaded::default()
            }]),
            gpu: Ok(vec![
                gpu::App {
                    pid: 60,
                    mib: 1296,
                    computes_only: true,
                },
                gpu::App {
                    pid: 51,
                    mib: 868,
                    computes_only: true,
                },
                gpu::App {
                    pid: 70,
                    mib: 696,
                    computes_only: false,
                },
            ]),
            load: HashMap::new(),
            deeds: HashMap::new(),
            questions: HashMap::new(),
            claude: HashMap::new(),
            workers: Vec::new(),
            antigravity: Vec::new(),
            rule_asks: Vec::new(),
        }
    }

    fn named<'a>(items: &'a [Item], name: &str) -> &'a Item {
        items
            .iter()
            .find(|item| item.name == name)
            .unwrap_or_else(|| panic!("no item called {name}"))
    }

    #[test]
    fn agents_and_model_runtimes_are_found_among_the_processes() {
        let items = assemble(&machine());
        let names: Vec<&str> = items.iter().map(|item| item.name.as_str()).collect();
        // The worker daemon has no terminal, and Tern only draws with its card.
        assert_eq!(
            names,
            [
                "MCP: Test the sandbox tools",
                "TRAIN: sixth run",
                "Ollama",
                "notes-rerank/serve.py"
            ]
        );

        let waiting = named(&items, "MCP: Test the sandbox tools");
        assert_eq!(
            (waiting.kind, waiting.started_by.as_str(), waiting.active),
            (Kind::Agent, "Tern, tab 4", false)
        );
        assert_eq!(waiting.since, Some(910));
        let Detail::Agent { helpers, folder, .. } = &waiting.detail else {
            panic!()
        };
        let helpers: Vec<&str> = helpers.iter().map(|helper| helper.command.as_str()).collect();
        assert_eq!(helpers, ["/home/u/.cargo/bin/heron-server"]);
        assert_eq!(folder.as_deref(), Some("/home/u/project"));
        assert!(named(&items, "TRAIN: sixth run").active);

        let ollama = named(&items, "Ollama");
        assert_eq!(
            (ollama.kind, ollama.started_by.as_str()),
            (Kind::Model, "systemd service ollama")
        );
        // Its worker's memory on the card counts as its own.
        assert_eq!(
            (ollama.uses.gpu_mib, ollama.now.as_str()),
            (Some(870), "bge-m3-vault loaded")
        );
        let script = named(&items, "notes-rerank/serve.py");
        assert_eq!(script.started_by, "your systemd service notes-rerank");
        assert_eq!(
            (script.uses.gpu_mib, script.now.as_str()),
            (Some(1300), "holds memory on a graphics card")
        );
        // A runtime a service keeps running is ended by stopping the service, and only root
        // can stop one of the system's.
        assert_eq!(
            ollama.ending,
            Some(Ending::SystemService {
                unit: "ollama.service".to_owned()
            })
        );
        assert_eq!(
            script.ending,
            Some(Ending::UserService {
                unit: "notes-rerank.service".to_owned()
            })
        );
    }

    /// "End" stops a service of the user's only when the service is the runtime's own. Its name
    /// goes to `systemctl`, which takes `*.service` for every service; another user's service,
    /// a group someone made below one of their own, and Tern's service, which every pane runs
    /// in, are not the runtime's to stop: the program itself is ended.
    #[test]
    fn a_runtime_is_ended_by_its_service_only_when_the_service_is_the_users_and_runs_it_alone() {
        let manager = "/user.slice/user-1000.slice/user@1000.service";
        let tern = format!("{manager}/app.slice/tern-remote.service");
        let swap = format!("{manager}/app.slice/llama-swap.service");
        let scope = format!("{manager}/app.slice/run-p5-i6.scope");
        let run = |uid, command: &str, cgroup: &str| About {
            uid: Some(uid),
            ..about(command, cgroup, None)
        };
        let facts = Facts {
            procs: Procs::told(vec![
                // Another user's program called as a runtime, in a service of theirs named as
                // one of this user's.
                (
                    10,
                    1,
                    "ollama",
                    false,
                    run(
                        1001,
                        "ollama serve",
                        "/user.slice/user-1001.slice/user@1001.service/app.slice/tern-remote.service",
                    ),
                ),
                // In groups made below a scope of the user's, or named for many services.
                (
                    20,
                    1,
                    "vllm",
                    false,
                    run(1000, "vllm serve", &format!("{scope}/*.service")),
                ),
                (
                    21,
                    1,
                    "llama-server",
                    false,
                    run(1000, "llama-server", &format!("{scope}/tern-remote.service")),
                ),
                (
                    22,
                    1,
                    "ollama",
                    false,
                    run(
                        1000,
                        "ollama serve",
                        &format!("{manager}/app.slice/ollama-[0-9].service"),
                    ),
                ),
                // In a Tern pane, started with sudo and with its environment cleared: neither
                // tells its pane, and both sit in Tern's own service.
                (30, 1, "tern", false, run(1000, "tern daemon", &tern)),
                (31, 30, "fish", true, run(1000, "fish", &tern)),
                (32, 31, "sudo", true, run(0, "sudo llama-server -m a.gguf", &tern)),
                (33, 32, "llama-server", true, run(0, "llama-server -m a.gguf", &tern)),
                (34, 31, "llama-server", true, run(1000, "llama-server -m b.gguf", &tern)),
                // The user's own services: one with the server it started, and one whose name
                // systemd wrote with escapes, as this PC has one.
                (40, 1, "llama-swap", false, run(1000, "llama-swap", &swap)),
                (
                    41,
                    40,
                    "llama-server",
                    false,
                    run(1000, "llama-server -m c.gguf", &swap),
                ),
                (
                    50,
                    1,
                    "ollama",
                    false,
                    run(
                        1000,
                        "ollama serve",
                        &format!("{manager}/app.slice/app-limine\\x2dsnapper\\x2dnotify@autostart.service"),
                    ),
                ),
            ]),
            panes: Ok(Vec::new()),
            ..Facts::default()
        };
        let items = assemble(&facts);
        let card = |pid: u32| {
            let item = items.iter().find(|item| item.id == format!("process:{pid}")).unwrap();
            (item.ending.clone(), item.started_by.as_str())
        };
        let itself = |pid| Some(Ending::Process { pid, started: 0 });
        assert_eq!(card(10), (itself(10), "another user"));
        for pid in [20, 21, 22, 34] {
            assert_eq!(card(pid), (itself(pid), "you, by hand"), "process {pid}");
        }
        assert_eq!(card(33), (itself(33), "root"));
        assert_eq!(
            card(40),
            (
                Some(Ending::UserService {
                    unit: "llama-swap.service".to_owned()
                }),
                "your systemd service llama-swap"
            )
        );
        assert_eq!(
            card(50),
            (
                Some(Ending::UserService {
                    unit: "app-limine\\x2dsnapper\\x2dnotify@autostart.service".to_owned()
                }),
                "your systemd service app-limine\\x2dsnapper\\x2dnotify@autostart"
            )
        );
    }

    /// What the Ollama at its usual address holds is shown on one card: a copy for every
    /// program called `ollama` would let anyone who names programs so fill the window's memory.
    /// It goes to the one that can be answering there, the system's or the user's own, before
    /// another user's, however much older theirs is.
    #[test]
    fn the_models_ollama_holds_are_shown_on_one_card_only() {
        let mut facts = machine();
        let other = "/user.slice/user-1001.slice/user@1001.service/app.slice/x.service";
        let copies = || {
            (20..24).map(|pid| {
                let about = About {
                    uid: Some(1001),
                    ..about("ollama", other, None)
                };
                (pid, 1, "ollama", false, about)
            })
        };
        let system = About {
            uid: Some(974),
            ..about("/usr/local/bin/ollama serve", "/system.slice/ollama.service", None)
        };
        let holding = |facts: &Facts| -> Vec<(String, String)> {
            let items = assemble(facts);
            let holds = |item: &&Item| matches!(&item.detail, Detail::Model { loaded, .. } if !loaded.is_empty());
            items
                .iter()
                .filter(holds)
                .map(|item| (item.id.clone(), item.now.clone()))
                .collect()
        };
        facts.procs = Procs::told(copies().chain([(50, 1, "ollama", false, system)]).collect());
        let held = vec![("process:50".to_owned(), "bge-m3-vault loaded".to_owned())];
        assert_eq!(holding(&facts), held);
        // With none of those, it may be another user's that answers.
        facts.procs = Procs::told(copies().collect());
        let held = vec![("process:20".to_owned(), "bge-m3-vault loaded".to_owned())];
        assert_eq!(holding(&facts), held);
    }

    #[test]
    fn an_agent_that_waits_on_an_answer_says_so_and_is_not_at_work() {
        use crate::model::{Ask, Prompt};
        let ask = |id: Option<&str>| Ask {
            id: id.map(str::to_owned),
            at: 950,
            prompt: Prompt::Form {
                html: "<form><legend>Red or blue?</legend></form>".to_owned(),
            },
        };
        let mut facts = machine();
        // Tern says the agent in pane 8 works, but its session waits on a question.
        facts.questions.insert("/sessions/8.jsonl".to_owned(), ask(None));
        facts.workers.push(Report {
            id: "ab12".to_owned(),
            keeper: 80,
            pid: Some(81),
            folder: "/home/u/work".to_owned(),
            task: "\n  Pick a colour for the logo\nthen draw it".to_owned(),
            harness: crate::harness::Harness::Omp,
            model: Some("openai/b".to_owned()),
            started_at: 900,
            session_file: Some("/sessions/w.jsonl".to_owned()),
            phase: Phase::Working,
            since: 900,
            asks: vec![ask(Some("f1"))],
            said: None,
            ended: None,
        });
        let items = assemble(&facts);

        let in_tern = named(&items, "TRAIN: sixth run");
        assert_eq!(
            (in_tern.now.as_str(), in_tern.active, in_tern.since),
            ("asks you something", false, Some(950))
        );
        let worker = named(&items, "Pick a colour for the logo");
        assert_eq!(
            (
                worker.id.as_str(),
                worker.started_by.as_str(),
                worker.now.as_str(),
                worker.active
            ),
            ("worker:ab12", "Heron", "asks you something", false)
        );
        assert_eq!(worker.ending, Some(Ending::Worker { id: "ab12".to_owned() }));
    }

    /// Claude Code says itself, in any terminal, whether it works, waits for you or asks. Of one
    /// whose state cannot be read only its processor tells, as of any agent outside Tern.
    #[test]
    fn claude_code_in_any_terminal_says_whether_it_works_waits_or_asks() {
        use crate::{
            model::Prompt,
            sources::claude::{State, Status},
        };
        let scope = "/user.slice/user-1000.slice/user@1000.service/app.slice/app-kitty.scope";
        let claude = |pid| (pid, 1, "claude", true, about("claude", scope, None));
        let mut facts = Facts {
            procs: Procs::told(vec![claude(40), claude(41), claude(42), claude(43)]),
            ..Facts::default()
        };
        let state = |status, waiting_for: Option<&str>| State {
            status,
            waiting_for: waiting_for.map(str::to_owned),
            since: 940,
            file: std::path::PathBuf::from("/home/u/.claude/sessions/40.json"),
        };
        facts.claude.insert(40, state(Status::Busy, None));
        facts.claude.insert(41, state(Status::Idle, None));
        facts.claude.insert(42, state(Status::Asks, Some("permission prompt")));
        let items = assemble(&facts);
        let by = |pid: u32| {
            let id = format!("process:{pid}");
            items.iter().find(|item| item.id == id).expect("the agent")
        };
        let seen = |pid| {
            let item = by(pid);
            (item.now.as_str(), item.active, item.knows_waiting(), item.since)
        };
        assert_eq!(seen(40), ("working", true, true, Some(940)));
        assert_eq!(seen(41), ("waiting for you", false, true, Some(940)));
        assert_eq!(seen(42), ("asks you something", false, true, Some(940)));
        assert_eq!(seen(43), ("quiet", false, false, None));
        let Detail::Agent { asks, .. } = &by(42).detail else {
            panic!("an agent");
        };
        assert!(matches!(
            &asks[..],
            [Ask { id: None, at: 940, prompt: Prompt::Confirm { title, .. } }] if title == "It asks for your permission"
        ));
        assert_eq!(by(42).started_by, "a terminal");
    }

    /// A Claude Code agent Heron started is named by its program, and its transcript is not
    /// passed on to be read as an OMP session.
    #[test]
    fn an_agent_heron_started_is_known_by_its_program() {
        let mut facts = machine();
        facts.workers.push(Report {
            id: "cd34".to_owned(),
            keeper: 80,
            pid: Some(81),
            folder: "/home/u/work".to_owned(),
            task: "Say hi".to_owned(),
            harness: Harness::Claude,
            model: None,
            started_at: 900,
            session_file: Some("/home/u/.claude/projects/-home-u-work/u-1.jsonl".to_owned()),
            phase: Phase::Waiting,
            since: 900,
            asks: Vec::new(),
            said: None,
            ended: None,
        });
        let items = assemble(&facts);
        let Detail::Agent {
            harness,
            pid,
            session_file,
            ..
        } = &named(&items, "Say hi").detail
        else {
            panic!("not an agent");
        };
        assert_eq!((harness.as_str(), *pid, session_file), ("claude", 81, &None));
    }

    #[test]
    fn a_sandbox_names_the_agent_whose_server_made_it() {
        let sandbox = |name: &str, config: serde_json::Value| {
            instance(
                serde_json::json!({"name": name, "status": "Running", "project": "ai-sandbox", "type": "container", "config": config}),
            )
        };
        let mut facts = machine();
        facts.instances = Ok(vec![
            // Made by the server under the agent in pane 7.
            sandbox(
                "by-pane",
                serde_json::json!({"user.heron.template": "debian-13", "user.heron.network": "none",
                "user.heron.tern_pane": "7", "user.heron.started_by": "999:sh,20:omp"}),
            ),
            // No pane recorded (not in Tern): the harness above the server tells.
            sandbox(
                "by-parent",
                serde_json::json!({"user.heron.template": "debian-13", "user.heron.started_by": "5:sh,30:omp,10:tern"}),
            ),
            // Its agent is gone, and process 20 is now something else's number.
            sandbox(
                "orphan",
                serde_json::json!({"user.heron.template": "debian-13", "user.heron.started_by": "4444:claude,1:systemd"}),
            ),
            sandbox("by-hand", serde_json::json!({})),
        ]);
        facts.instances.as_mut().unwrap().push(instance(
            serde_json::json!({"name": "win", "status": "Stopped", "project": "ai-sandbox", "type": "virtual-machine",
                "config": {"user.heron.template": "windows-11", "user.heron.network": "internet"}}),
        ));
        let items = assemble(&facts);

        let by_pane = named(&items, "by-pane");
        assert_eq!(by_pane.started_by, "MCP: Test the sandbox tools");
        assert_eq!(by_pane.owner.as_deref(), Some("process:20"));
        assert_eq!(
            (by_pane.isolation, by_pane.uses.network),
            (Isolation::Container, Some(NetworkUse::None))
        );
        assert_eq!(named(&items, "by-parent").owner.as_deref(), Some("process:30"));
        assert_eq!(named(&items, "orphan").started_by, "a session of claude that has ended");
        assert_eq!(
            (
                named(&items, "by-hand").started_by.as_str(),
                named(&items, "by-hand").uses.network
            ),
            ("incus launch", None)
        );
        let vm = named(&items, "win");
        assert_eq!(
            (vm.isolation, vm.running, vm.started_by.as_str()),
            (Isolation::Vm, false, "the sandbox server")
        );
        // Grouped by how far apart things are kept, and what runs comes before what does not.
        let order: Vec<Isolation> = items.iter().map(|item| item.isolation).collect();
        assert!(order.is_sorted());
        assert_eq!(items.last().unwrap().name, "win");
    }

    #[test]
    fn a_source_that_cannot_answer_leaves_only_its_own_part_empty() {
        let mut facts = machine();
        facts.panes = Err("could not run `tern`".to_owned());
        facts.gpu = Err("no NVIDIA graphics card tool".to_owned());
        facts.loaded = Err("Ollama does not answer".to_owned());
        let items = assemble(&facts);
        // Without Tern the agents have no titles, and without the card tool the script on
        // the card is not known to be a runtime. Ollama is still known by its name.
        let names: Vec<&str> = items.iter().map(|item| item.name.as_str()).collect();
        assert_eq!(names, ["omp in work", "omp in work", "Ollama"]);
        assert_eq!(named(&items, "Ollama").now, "no model loaded");
        assert_eq!(items[0].started_by, "a terminal");
    }

    #[test]
    fn a_model_runtime_inside_a_container_is_shown_as_kept_apart() {
        let mut facts = machine();
        let container: Container = serde_json::from_value(
            serde_json::json!({"ID": "abc123", "Names": "ollama", "Image": "ollama/ollama",
            "State": "running", "Status": "Up 2 minutes", "Networks": "none"}),
        )
        .unwrap();
        facts.procs = Procs::told(vec![(
            80,
            1,
            "ollama",
            false,
            about("ollama serve", "/system.slice/docker-abc123.scope", None),
        )]);
        facts.containers = Ok(vec![container]);
        let items = assemble(&facts);
        let runtime = named(&items, "Ollama");
        assert_eq!(
            (runtime.isolation, runtime.started_by.as_str()),
            (Isolation::Container, "Docker container ollama")
        );
        assert_eq!(runtime.uses.network, Some(NetworkUse::None));
        assert_eq!(runtime.now, "no model loaded");
        assert!(matches!(&runtime.detail, Detail::Model { loaded, .. } if loaded.is_empty()));
        assert!(
            !crate::view::Want::of(runtime)
                .iter()
                .any(|want| matches!(want, crate::view::Want::Runtime { .. })),
            "containerized runtime must not be probed on host loopback"
        );
        let machine = items.iter().find(|item| item.id == "docker:ollama").unwrap();
        assert_eq!(
            (machine.kind, machine.running, machine.started_by.as_str()),
            (Kind::Machine, true, "docker run")
        );

        // The usual way to run it, `docker run -p 11434:11434 ollama/ollama`: this PC reaches it
        // at its own port of that number, so it is asked and its models are shown.
        let published: Container = serde_json::from_value(
            serde_json::json!({"ID": "abc123", "Names": "ollama", "Image": "ollama/ollama",
            "State": "running", "Status": "Up 2 minutes", "Networks": "bridge",
            "Ports": "0.0.0.0:11434->11434/tcp, [::]:11434->11434/tcp"}),
        )
        .unwrap();
        facts.containers = Ok(vec![published]);
        let items = assemble(&facts);
        let runtime = named(&items, "Ollama");
        assert_eq!(runtime.isolation, Isolation::Container);
        assert!(matches!(&runtime.detail, Detail::Model { loaded, .. } if !loaded.is_empty()));
        assert!(
            runtime.now.ends_with("loaded") && runtime.now != "no model loaded",
            "{}",
            runtime.now
        );
        assert!(
            crate::view::Want::of(runtime)
                .iter()
                .any(|want| matches!(want, crate::view::Want::Runtime { .. }))
        );

        // While Docker does not answer, the runtime is still kept apart, and not asked: the
        // models of an Ollama on this PC itself would be shown as its own.
        facts.containers = Err("Docker did not answer".to_owned());
        let items = assemble(&facts);
        let runtime = named(&items, "Ollama");
        assert_eq!(
            (runtime.isolation, runtime.now.as_str()),
            (Isolation::Container, "no model loaded")
        );

        // Incus container runtimes are likewise suppressed from host probing and host loaded models.
        let incus_facts = machine_with_lxc_ollama(&facts);
        let incus_items = assemble(&incus_facts);
        let incus_runtime = named(&incus_items, "Ollama");
        assert_eq!(incus_runtime.isolation, Isolation::Container);
        assert_eq!(incus_runtime.now, "no model loaded");
        assert!(
            !crate::view::Want::of(incus_runtime)
                .iter()
                .any(|want| matches!(want, crate::view::Want::Runtime { .. }))
        );
    }

    fn machine_with_lxc_ollama(base: &Facts) -> Facts {
        Facts {
            procs: Procs::told(vec![(
                90,
                1,
                "ollama",
                false,
                about(
                    "ollama serve",
                    "/lxc.payload.debian-13/system.slice/ollama.service",
                    None,
                ),
            )]),
            loaded: base.loaded.clone(),
            ..Facts::default()
        }
    }

    #[test]
    fn an_ended_worker_sharing_a_pid_with_a_live_process_does_not_claim_sandboxes() {
        let mut facts = machine();
        facts.workers.push(Report {
            id: "dead".to_owned(),
            keeper: 80,
            pid: Some(20),
            folder: "/home/u/work".to_owned(),
            task: "Old task".to_owned(),
            harness: Harness::Omp,
            model: None,
            started_at: 100,
            session_file: None,
            phase: Phase::Ended,
            since: 101,
            asks: Vec::new(),
            said: None,
            ended: Some("done".to_owned()),
        });
        facts.instances = Ok(vec![instance(serde_json::json!({
            "name": "s1",
            "status": "Running",
            "project": "ai-sandbox",
            "type": "container",
            "config": {"user.heron.template": "debian-13", "user.heron.started_by": "999:sh,20:omp"}
        }))]);
        let items = assemble(&facts);
        let sandbox = named(&items, "s1");
        assert_eq!(sandbox.owner.as_deref(), Some("process:20"));
        assert_eq!(sandbox.started_by, "MCP: Test the sandbox tools");

        // An ended worker whose PID has no live agent leaves the sandbox unowned rather than claiming it.
        facts.procs = Procs::told(vec![(20, 1, "omp", false, About::default())]);
        facts.instances = Ok(vec![instance(serde_json::json!({
            "name": "s2",
            "status": "Running",
            "project": "ai-sandbox",
            "type": "container",
            "config": {"user.heron.template": "debian-13", "user.heron.started_by": "999:sh,20:omp"}
        }))]);
        let items = assemble(&facts);
        let orphan = named(&items, "s2");
        assert_eq!(orphan.owner, None);
        assert_eq!(orphan.started_by, "a session of omp that has ended");
    }

    #[test]
    fn antigravity_cli_and_desktop_conversations_appear_as_agents() {
        let mut facts = Facts {
            procs: Procs::told(vec![
                (
                    100,
                    1,
                    "agy",
                    true,
                    About {
                        folder: Some("/home/u/heron".to_owned()),
                        ..About::default()
                    },
                ),
                (200, 1, "antigravity", false, About::default()),
            ]),
            antigravity: vec![
                antigravity::Conversation {
                    id: "conv-work".to_owned(),
                    title: "Adding Antigrav Support".to_owned(),
                    folder: Some("/home/u/heron".to_owned()),
                    session_file: Some("/b/conv-work/.system_generated/logs/transcript.jsonl".to_owned()),
                    active: true,
                    last_modified: 500,
                },
                antigravity::Conversation {
                    id: "conv-wait".to_owned(),
                    title: String::new(),
                    folder: Some("/home/u/notes".to_owned()),
                    session_file: None,
                    active: false,
                    last_modified: 400,
                },
            ],
            ..Facts::default()
        };
        facts.deeds.insert(
            "/b/conv-work/.system_generated/logs/transcript.jsonl".to_owned(),
            Deed {
                at: 500,
                tool: "bash".to_owned(),
                what: "cargo test".to_owned(),
                took_ms: None,
            },
        );
        let items = assemble(&facts);
        let cli = named(&items, "agy in heron");
        assert_eq!(cli.kind, Kind::Agent);
        assert!(matches!(&cli.detail, Detail::Agent { harness, .. } if harness == "agy"));

        let working = named(&items, "Adding Antigrav Support");
        assert_eq!(
            (
                working.active,
                working.now.as_str(),
                working.started_by.as_str(),
                &working.ending
            ),
            (true, "working", "Antigravity", &None)
        );
        assert!(working.knows_waiting());
        assert!(matches!(
            &working.detail,
            Detail::Agent {
                harness,
                last_deed: Some(deed),
                ..
            } if harness == "antigravity" && deed == "bash cargo test"
        ));

        let waiting = named(&items, "Antigravity in notes");
        assert_eq!((waiting.active, waiting.now.as_str()), (false, "waiting for you"));

        // When the Antigravity desktop app is not running, desktop conversations stay off the wall.
        facts.procs = Procs::told(vec![]);
        assert!(assemble(&facts).is_empty());
    }
}
