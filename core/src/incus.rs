//! Thin wrapper around the `incus` command line client.
//!
//! Everything that makes or changes something is confined to one Incus project, so this
//! program can never touch instances outside it. Only `list_everything` and `guest_os` look
//! further, to read, and `shell_line` opens a shell for a person in any machine. Arguments are
//! always passed as a list, never through a shell.

use std::{
    collections::{BTreeMap, HashSet, VecDeque},
    ffi::OsStr,
    fmt::Write as _,
    io::Write,
    path::Path,
    process::Stdio,
    task::Poll,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
};

use crate::config::{Budget, Kind, Template};

pub const PROJECT: &str = "ai-sandbox";
const INTERNET_PROFILE: &str = "internet";
const SITES_PROFILE: &str = "sites";
const AGENT_DISC_PROFILE: &str = "agent-disc";
const OFFLINE_CONTAINER_PROFILE: &str = "offline-container";
/// The bridge of "sites" sandboxes, whose only way out is Heron's site filter. `setup-incus.sh`
/// makes it, with sudo; until then a "sites" sandbox cannot be made.
pub const SITES_BRIDGE: &str = "heronbr1";

const KEY_TEMPLATE: &str = "user.heron.template";
const KEY_EXPIRES_AT: &str = "user.heron.expires_at";
const KEY_NETWORK: &str = "user.heron.network";
/// What a "sites" sandbox was given, as given: `python,github,example.org`. Lists are looked up
/// when a connection is decided, so that a list changed in the rules applies to it at once.
const KEY_SITES: &str = "user.heron.sites";
const KEY_TASK: &str = "user.heron.task";
const KEY_STARTED_BY: &str = "user.heron.started_by";
const KEY_TERN_PANE: &str = "user.heron.tern_pane";
const KEY_USED_AT: &str = "user.heron.used_at";
const KEY_REST: &str = "user.heron.rest";
/// Whether the site filter reads the sandbox's HTTPS: see [`Https`]. A guest cannot write a
/// `user.*` key of its own instance (and `security.guestapi` is off).
const KEY_HTTPS: &str = "user.heron.tls";
/// Where a Linux guest keeps Heron's certificate authority among those it trusts, and the
/// bundle of all of them that Debian's `update-ca-certificates` writes from that folder.
const GUEST_AUTHORITY: &str = "/usr/local/share/ca-certificates/heron-site-filter.crt";
const GUEST_BUNDLE: &str = "/etc/ssl/certs/ca-certificates.crt";
/// What points the tools of the lists Heron offers at that bundle, in each command Heron runs in
/// the guest (Incus sets `environment.*` for `incus exec`): those that carry a list of their own
/// would else not trust Heron's authority. OpenSSL and so Python's `ssl`, uv, rustup and Go
/// read `SSL_CERT_FILE`; requests (and Poetry) `REQUESTS_CA_BUNDLE`; pip `PIP_CERT`; curl
/// `CURL_CA_BUNDLE`; git `GIT_SSL_CAINFO`; Node, and so npm, pnpm, yarn and bun,
/// `NODE_EXTRA_CA_CERTS`; cargo `CARGO_HTTP_CAINFO`.
const BUNDLE_VARIABLES: [&str; 7] = [
    "SSL_CERT_FILE",
    "REQUESTS_CA_BUNDLE",
    "PIP_CERT",
    "CURL_CA_BUNDLE",
    "GIT_SSL_CAINFO",
    "NODE_EXTRA_CA_CERTS",
    "CARGO_HTTP_CAINFO",
];
/// Run in the guest once Heron's certificate is in `$1`: adds it to the bundle `$2`, by
/// `update-ca-certificates` or, in an image without the `ca-certificates` package, by hand
/// (nothing is fetched). Every program by its full path, under `GUEST_PATH`: whatever else is
/// on the guest's own path (`/usr/local/bin`) does not take part. Whether the bundle then holds
/// the certificate is checked from this PC, not by the guest's own tools.
const TRUST_SCRIPT: &str = r#"set -e
if [ -x /usr/sbin/update-ca-certificates ]; then
    /usr/sbin/update-ca-certificates >/dev/null
else
    /bin/mkdir -p "${2%/*}"
    /bin/cat "$1" >> "$2"
fi"#;
const GUEST_PATH: &str = "PATH=/usr/sbin:/usr/bin:/sbin:/bin";
/// What the action log calls the reap timer's stop of a sandbox nothing used.
pub const IDLE_STOP: &str = "idle_stop";

/// Profiles are rewritten from these on every spawn, so this file is their single source.
/// A sandbox gets `default` only (no network card at all) unless it asked for a network:
/// `internet` for the whole internet, `sites` for named sites through Heron's site filter.
/// It gets `agent-disc` when its template says the guest takes the Incus agent from a disc,
/// and `offline-container` when it is a container with no network.
///
/// `default` gives the guest no Incus API (`/dev/incus`): Heron uses nothing from it, and
/// through it the guest's root could read what Heron notes on the sandbox (who started it, the
/// task, the Tern pane) and call itself "Ready", which Incus then says in place of "Running".
/// In a virtual machine the key only tells the Incus agent not to serve it; commands, files and
/// state go over the agent's own channel.
const DEFAULT_PROFILE_YAML: &str = "\
description: Managed by Heron. Root disk only, no network.
config:
  security.guestapi: \"false\"
devices:
  root:
    path: /
    pool: default
    type: disk
";
const INTERNET_PROFILE_YAML: &str = "\
description: Managed by Heron. Internet only; the LAN and other sandboxes are blocked.
devices:
  eth0:
    name: eth0
    network: incusbr0
    type: nic
    security.port_isolation: \"true\"
";
const SITES_PROFILE_YAML: &str = "\
description: Managed by Heron. Only the sites it was given, through Heron's site filter.
devices:
  eth0:
    name: eth0
    network: heronbr1
    type: nic
    security.port_isolation: \"true\"
    security.ipv4_filtering: \"true\"
";
const AGENT_DISC_PROFILE_YAML: &str = "\
description: Managed by Heron. The disc a Windows guest loads the Incus agent from at every start.
devices:
  agent:
    source: agent:config
    type: disk
";
/// A container shares this PC's kernel, and in it the one lock that every change to any
/// network takes, the host's own included. With power over its own network (`net_admin`), a
/// guest that gives itself a hundred thousand addresses holds that lock for minutes: `ip`,
/// NetworkManager and Incus wait on it, and go on waiting for minutes after the sandbox is
/// deleted. A container with no network needs no such power, so it has none (`net_raw` with
/// it), and cannot make a new network of its own either, where a new user namespace would give
/// that power back: `unshare` and `clone` with `CLONE_NEWNET` (0x40000000) and `setns` into a
/// network namespace (or into a namespace of any kind, 0) are refused; `clone3`, whose flags
/// sit where the filter cannot look, says it does not exist, so that the C library falls back
/// to `clone`. Without the power the guest's systemd cannot bring up its loopback either, so
/// LXC does, before the power is taken (the `empty` network; 99 stays clear of the numbers
/// Incus gives network cards). A container with a network keeps its power, which it needs to
/// take its address by DHCP; only a virtual machine, with a kernel of its own, takes that lock
/// away from the host.
const OFFLINE_CONTAINER_PROFILE_YAML: &str = "\
description: Managed by Heron. A container with no network; no power over networks.
config:
  raw.lxc: |
    lxc.net.99.type = empty
    lxc.net.99.name = lo
    lxc.net.99.flags = up
    lxc.cap.drop = net_admin net_raw
  security.syscalls.deny: |
    unshare errno 1 [0,1073741824,SCMP_CMP_MASKED_EQ,1073741824]
    clone errno 1 [0,1073741824,SCMP_CMP_MASKED_EQ,1073741824]
    clone3 errno 38
    setns errno 1 [1,1073741824,SCMP_CMP_MASKED_EQ,1073741824]
    setns errno 1 [1,0,SCMP_CMP_EQ]
";
const PROFILES: [(&str, &str); 4] = [
    ("default", DEFAULT_PROFILE_YAML),
    (INTERNET_PROFILE, INTERNET_PROFILE_YAML),
    (AGENT_DISC_PROFILE, AGENT_DISC_PROFILE_YAML),
    (OFFLINE_CONTAINER_PROFILE, OFFLINE_CONTAINER_PROFILE_YAML),
];

/// The profiles to write: the `sites` one only when its bridge exists, since a profile that
/// names a missing network would make Incus refuse every spawn.
fn profiles(sites_bridge: bool) -> Vec<(&'static str, &'static str)> {
    let sites = sites_bridge.then_some((SITES_PROFILE, SITES_PROFILE_YAML));
    PROFILES.into_iter().chain(sites).collect()
}

/// What network a sandbox has.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Network {
    /// No network card at all.
    #[default]
    None,
    /// The web, to the sites it was given only, through Heron's site filter.
    Sites,
    /// The whole internet, but not the local network or other sandboxes.
    Internet,
}

impl Network {
    pub fn word(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Sites => "sites",
            Self::Internet => "internet",
        }
    }
}

/// What the site filter does with a "sites" sandbox's HTTPS.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Https {
    /// Passed through unread, deciding by the name the connection opens with: a sandbox made
    /// before Heron read HTTPS, one running Windows, or one made while the rules said not to.
    #[default]
    Passed,
    /// Refused, while Heron's certificate authority is put into the new sandbox: a connection
    /// then must not pass unread for want of the filter having heard that it is done.
    Pending,
    /// Read: the sandbox trusts Heron's authority, and each request must be for the site its
    /// connection was opened for.
    Read,
}

impl Https {
    fn parse(value: &str) -> Self {
        match value {
            "pending" => Self::Pending,
            "read" => Self::Read,
            _ => Self::Passed,
        }
    }
}

const SHORT: Duration = Duration::from_secs(60);
/// The first launch of a template downloads its image.
const LAUNCH: Duration = Duration::from_secs(600);
/// How long past a command's own time limit the client keeps waiting for the sandbox to kill it.
pub const EXEC_GRACE: Duration = Duration::from_secs(15);
/// How long a sandbox has to write out what it holds before a snapshot is taken.
const FLUSH_SECS: u32 = 60;
/// How long a sandbox has to shut down by itself when it is stopped, before Incus makes it:
/// Windows takes a while, and a guest that is still starting up may not listen at all. Under
/// `SHORT`, so that the client waits for Incus's own answer.
const STOP_SECS: u64 = 45;
/// What a Windows guest runs first in a shell opened for a person: the Incus agent, which
/// starts it, is kept on one processor (`windows/agent-on-one-cpu.ps1` says why) and a
/// program inherits that, so the shell takes every processor back, as `run.ps1` does for an
/// agent's commands; and it starts at the top of drive C:, not in the system's own folder.
const WINDOWS_SHELL_START: &str = r"[Diagnostics.Process]::GetCurrentProcess().ProcessorAffinity = [IntPtr]((1L -shl [Environment]::ProcessorCount) - 1); Set-Location C:\";

#[derive(Clone, Copy)]
struct Limits {
    head: usize,
    tail: usize,
    /// Stop reading stdout once it exceeds `head + tail`, which ends the command.
    stop_when_full: bool,
}

/// Management commands print little, except `list` whose JSON must arrive whole.
const ADMIN: Limits = Limits {
    head: 16 * 1024 * 1024,
    tail: 0,
    stop_when_full: false,
};
/// What one running instance says of itself (`/1.0/instances/<name>/state`): a few KiB, more
/// for a guest with many network cards. The guest decides how long it is, so it is read for
/// that instance alone and no further than this.
const STATE: Limits = Limits {
    head: 1024 * 1024,
    tail: 0,
    stop_when_full: true,
};
/// Build logs put the error at the end, so most of the budget goes to the tail.
const EXEC: Limits = Limits {
    head: 16 * 1024,
    tail: 48 * 1024,
    stop_when_full: false,
};
/// Making a guest trust Heron's authority reads its whole bundle back, about 220 KB in Debian.
const TRUST: Limits = Limits {
    head: 4 * 1024 * 1024,
    tail: 0,
    stop_when_full: true,
};

/// Output of a command with a size cap: the first `head` bytes and the last `tail` bytes.
pub struct Capped {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    limits: Limits,
    total: u64,
}

impl Capped {
    fn new(limits: Limits) -> Self {
        Self {
            head: Vec::new(),
            tail: VecDeque::new(),
            limits,
            total: 0,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        self.total += chunk.len() as u64;
        let room = self.limits.head - self.head.len();
        let (for_head, rest) = chunk.split_at(room.min(chunk.len()));
        self.head.extend_from_slice(for_head);
        if rest.len() >= self.limits.tail {
            self.tail.clear();
            self.tail.extend(&rest[rest.len() - self.limits.tail..]);
        } else {
            let overflow = (self.tail.len() + rest.len()).saturating_sub(self.limits.tail);
            self.tail.drain(..overflow);
            self.tail.extend(rest);
        }
    }

    fn omitted(&self) -> u64 {
        self.total - (self.head.len() + self.tail.len()) as u64
    }

    pub fn is_empty(&self) -> bool {
        self.total == 0
    }

    pub fn into_text(mut self) -> String {
        let omitted = self.omitted();
        if omitted == 0 {
            // Join before decoding: a character may straddle the head/tail boundary.
            self.head.extend(self.tail);
            return String::from_utf8_lossy(&self.head).into_owned();
        }
        format!(
            "{}\n[... {omitted} bytes omitted ...]\n{}",
            String::from_utf8_lossy(&self.head),
            String::from_utf8_lossy(self.tail.make_contiguous())
        )
    }
}

pub struct Output {
    /// `None` when the client was killed by a signal.
    pub code: Option<i32>,
    pub stdout: Capped,
    pub stderr: Capped,
    /// The client was still running at the deadline and was killed.
    pub deadline_hit: bool,
}

async fn collect(pipe: Option<impl AsyncRead + Unpin>, limits: Limits) -> Capped {
    let mut out = Capped::new(limits);
    let Some(mut pipe) = pipe else { return out };
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        match pipe.read(&mut buf).await {
            Ok(0) | Err(_) => return out,
            Ok(n) => out.push(&buf[..n]),
        }
        if limits.stop_when_full && out.omitted() > 0 {
            return out;
        }
    }
}

async fn run<S: AsRef<OsStr>>(args: &[S], stdin: Option<&[u8]>, deadline: Duration, limits: Limits) -> Result<Output> {
    run_in(&["--project", PROJECT], args, stdin, deadline, limits).await
}

/// `scope`: the client's own arguments that say which project the command works in.
async fn run_in<S: AsRef<OsStr>>(
    scope: &[&str],
    args: &[S],
    stdin: Option<&[u8]>,
    deadline: Duration,
    limits: Limits,
) -> Result<Output> {
    let mut child = Command::new("incus")
        .args(scope)
        .args(args)
        .stdin(if stdin.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("could not run the `incus` command; is Incus installed?")?;

    let (stdin_pipe, stdout_pipe, stderr_pipe) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let feed = async {
        if let (Some(mut pipe), Some(data)) = (stdin_pipe, stdin) {
            // A failed write means the client already exited; its exit code tells the story.
            let _ = pipe.write_all(data).await;
        }
    };
    let io = async {
        tokio::join!(
            feed,
            collect(stdout_pipe, limits),
            collect(
                stderr_pipe,
                Limits {
                    stop_when_full: false,
                    ..limits
                }
            )
        )
    };
    tokio::pin!(io);
    let (deadline_hit, (_, stdout, stderr)) = match tokio::time::timeout(deadline, &mut io).await {
        Ok(done) => (false, done),
        Err(_) => {
            // Killing the client closes its pipes, so the readers finish with what arrived so far.
            let _ = child.start_kill();
            (true, io.await)
        }
    };
    // Both pipes are closed, so the client is exiting; the timeout covers one that closed them early.
    let status = match tokio::time::timeout(Duration::from_secs(5), child.wait()).await {
        Ok(status) => status,
        Err(_) => {
            let _ = child.start_kill();
            child.wait().await
        }
    }
    .context("could not wait for the `incus` command")?;
    Ok(Output {
        code: status.code(),
        stdout,
        stderr,
        deadline_hit,
    })
}

fn failure(out: Output, what: &str) -> anyhow::Error {
    if out.deadline_hit {
        return anyhow::anyhow!("{what}: Incus did not answer in time");
    }
    let message = out.stderr.into_text();
    anyhow::anyhow!("{what}: {}", message.trim().trim_start_matches("Error: "))
}

/// Run a management command in `scope`; its stdout on success, Incus's own error message otherwise.
async fn admin_in<S: AsRef<OsStr>>(
    scope: &[&str],
    args: &[S],
    stdin: Option<&[u8]>,
    deadline: Duration,
    what: &str,
) -> Result<String> {
    let out = run_in(scope, args, stdin, deadline, ADMIN).await?;
    if out.code != Some(0) || out.deadline_hit {
        return Err(failure(out, what));
    }
    Ok(out.stdout.into_text())
}

/// Run a management command; its stdout on success, Incus's own error message otherwise.
async fn admin<S: AsRef<OsStr>>(args: &[S], stdin: Option<&[u8]>, deadline: Duration, what: &str) -> Result<String> {
    admin_in(&["--project", PROJECT], args, stdin, deadline, what).await
}

const DEFAULT_SCOPE: [&str; 2] = ["--project", "default"];
const NETWORK_LIST_ARGS: [&str; 4] = ["network", "list", "--format", "json"];
const NETWORK_GET_IPV4_ARGS: [&str; 4] = ["network", "get", SITES_BRIDGE, "ipv4.address"];
const NETWORK_LEASES_ARGS: [&str; 5] = ["network", "list-leases", SITES_BRIDGE, "--format", "json"];

#[derive(Clone, Deserialize)]
struct Named {
    name: String,
}

async fn names(kind: &str) -> Result<Vec<String>> {
    let json = admin(
        &[kind, "list", "--format", "json"],
        None,
        SHORT,
        "could not reach Incus",
    )
    .await?;
    let items: Vec<Named> =
        serde_json::from_str(&json).with_context(|| format!("unexpected `incus {kind} list` output"))?;
    Ok(items.into_iter().map(|item| item.name).collect())
}

pub async fn project_exists() -> Result<bool> {
    Ok(names("project").await?.iter().any(|name| name == PROJECT))
}

/// Whether the bridge of "sites" sandboxes exists: `setup-incus.sh` makes it, with sudo.
pub async fn sites_bridge_exists() -> Result<bool> {
    let json = admin_in(&DEFAULT_SCOPE, &NETWORK_LIST_ARGS, None, SHORT, "could not reach Incus").await?;
    let items: Vec<Named> = serde_json::from_str(&json).context("unexpected `incus network list` output")?;
    Ok(items.iter().any(|item| item.name == SITES_BRIDGE))
}

/// The address of the bridge of "sites" sandboxes, `10.43.84.1`; `None` while it does not exist.
pub async fn sites_bridge_address() -> Result<Option<std::net::IpAddr>> {
    if !sites_bridge_exists().await? {
        return Ok(None);
    }
    let cidr = admin_in(
        &DEFAULT_SCOPE,
        &NETWORK_GET_IPV4_ARGS,
        None,
        SHORT,
        "could not read the bridge's address",
    )
    .await?;
    let address = cidr.trim().split('/').next().unwrap_or("");
    let address = address
        .parse()
        .with_context(|| format!("the bridge {SITES_BRIDGE} has no IPv4 address ({:?})", cidr.trim()))?;
    Ok(Some(address))
}

/// A DHCP lease held by the `sites` bridge.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lease {
    pub hostname: String,
    pub address: std::net::IpAddr,
    pub hwaddr: String,
}

fn parse_leases(json: &str) -> Result<Vec<Lease>> {
    #[derive(Deserialize)]
    struct RawLease {
        #[serde(default)]
        hostname: String,
        #[serde(default)]
        hwaddr: String,
        address: String,
        #[serde(rename = "type", default)]
        kind: String,
    }
    let raw: Vec<RawLease> = serde_json::from_str(json).context("unexpected `incus network list-leases` output")?;
    raw.into_iter()
        .filter(|entry| entry.kind != "gateway")
        .map(|entry| {
            let address = entry
                .address
                .parse()
                .with_context(|| format!("unexpected lease address {:?}", entry.address))?;
            Ok(Lease {
                hostname: entry.hostname,
                address,
                hwaddr: entry.hwaddr,
            })
        })
        .collect()
}

/// Leases on the `sites` bridge, skipping gateway entries. Incus lists only the leases of
/// instances in the project asked, so this asks in the sandboxes' project, not `default`
/// where the bridge itself lives.
pub async fn sites_leases() -> Result<Vec<Lease>> {
    let json = admin(&NETWORK_LEASES_ARGS, None, SHORT, "could not read network leases").await?;
    parse_leases(&json)
}

/// Create the project and its profiles if missing, and reset the project's limits and the
/// profiles to what this program defines. The `sites` profile is written only once its bridge
/// exists.
pub async fn ensure_project(budget: &Budget) -> Result<()> {
    if !project_exists().await? {
        // Shares the image cache of the default project, but keeps its own profiles.
        let args = [
            "project",
            "create",
            PROJECT,
            "--config",
            "features.images=false",
            "--config",
            "features.profiles=true",
        ];
        admin(&args, None, SHORT, "could not create the Incus project").await?;
    }
    // Incus adds up what each instance is allowed to use and refuses a launch that would pass these.
    let limits = [
        format!("limits.instances={}", budget.max_sandboxes),
        format!("limits.cpu={}", budget.max_cpus),
        format!("limits.memory={}MiB", budget.max_memory_mib),
        format!("limits.disk={}GiB", budget.max_disk_gib),
    ];
    let mut args = vec!["project", "set", PROJECT];
    args.extend(limits.iter().map(String::as_str));
    admin(&args, None, SHORT, "could not apply the budget to the Incus project").await?;
    let existing = names("profile").await?;
    for (profile, yaml) in profiles(sites_bridge_exists().await?) {
        if !existing.iter().any(|name| name == profile) {
            admin(
                &["profile", "create", profile],
                None,
                SHORT,
                "could not create a profile",
            )
            .await?;
        }
        admin(
            &["profile", "edit", profile],
            Some(yaml.as_bytes()),
            SHORT,
            "could not configure a profile",
        )
        .await?;
    }
    Ok(())
}

/// What the sandboxes that exist are allowed to use, as counted by Incus.
#[derive(Clone, PartialEq, Default, Debug, serde::Serialize)]
pub struct Usage {
    pub sandboxes: u64,
    pub cpus: u64,
    pub memory_mib: u64,
    pub disk_gib: u64,
}

pub async fn usage() -> Result<Usage> {
    #[derive(Deserialize)]
    struct Info {
        resources: Resources,
    }
    #[derive(Deserialize)]
    struct Resources {
        instances: Counter,
        cpu: Counter,
        memory: Counter,
        disk: Counter,
    }
    #[derive(Deserialize)]
    struct Counter {
        #[serde(rename = "Usage")]
        usage: u64,
    }
    let json = admin(
        &["project", "info", PROJECT, "--format", "json"],
        None,
        SHORT,
        "could not read the budget in use",
    )
    .await?;
    let Info { resources } = serde_json::from_str(&json).context("unexpected `incus project info` output")?;
    Ok(Usage {
        sandboxes: resources.instances.usage,
        cpus: resources.cpu.usage,
        memory_mib: resources.memory.usage >> 20,
        disk_gib: resources.disk.usage >> 30,
    })
}

#[derive(Deserialize)]
pub struct Instance {
    pub name: String,
    pub status: String,
    #[serde(default)]
    pub project: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    config: BTreeMap<String, String>,
    /// The instance's own devices (not those of its profiles): a sandbox has its root disk
    /// here, with its size.
    #[serde(default)]
    devices: BTreeMap<String, BTreeMap<String, String>>,
    /// What a running guest says of itself: its network cards and addresses, its processor
    /// time and memory. Only `list_everything` and `wait_ready` read it, for each instance
    /// alone (see `list`).
    state: Option<State>,
    /// Only `list_everything` and `list_with_snapshots` read them.
    snapshots: Option<Vec<Named>>,
}

#[derive(Deserialize)]
struct State {
    network: Option<BTreeMap<String, Nic>>,
    cpu: Option<Counter>,
    memory: Option<Counter>,
}

#[derive(Deserialize)]
struct Counter {
    /// Incus reports a negative number when it does not know.
    usage: i64,
}

#[derive(Deserialize)]
struct Nic {
    #[serde(default)]
    hwaddr: Option<String>,
    #[serde(default)]
    addresses: Vec<Address>,
}

fn global_ipv4(nic: &Nic) -> Option<&str> {
    nic.addresses
        .iter()
        .find(|address| address.family == "inet" && address.scope == "global")
        .map(|address| address.address.as_str())
}

#[derive(Deserialize)]
struct Address {
    family: String,
    scope: String,
    #[serde(default)]
    address: String,
}

/// Why Heron stopped a sandbox. Kept on it while it is stopped, so that the window can say so
/// and the server knows whether an agent's call may start it again.
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize)]
pub enum Rest {
    /// From the window: it stays stopped until someone starts it again.
    ByYou,
    /// By the reap timer, after this many minutes in which nothing used it.
    Idle(u32),
}

impl Rest {
    fn value(self) -> String {
        match self {
            Self::ByYou => "you".to_owned(),
            Self::Idle(minutes) => format!("idle:{minutes}"),
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value.split_once(':') {
            None if value == "you" => Some(Self::ByYou),
            Some(("idle", minutes)) => minutes.parse().ok().map(Self::Idle),
            _ => None,
        }
    }
}

impl Instance {
    pub fn template(&self) -> Option<&str> {
        self.config.get(KEY_TEMPLATE).map(String::as_str)
    }

    /// Unix time after which the reaper deletes this sandbox; `None` for instances made by hand.
    pub fn expires_at(&self) -> Option<u64> {
        self.config.get(KEY_EXPIRES_AT)?.parse().ok()
    }

    /// What network it was given when it was made.
    pub fn network(&self) -> Network {
        match self.config.get(KEY_NETWORK).map(String::as_str) {
            Some("internet") => Network::Internet,
            Some("sites") => Network::Sites,
            _ => Network::None,
        }
    }

    /// What a "sites" sandbox was given, as given: list names and sites.
    pub fn sites(&self) -> Vec<&str> {
        let given = self.config.get(KEY_SITES).map_or("", String::as_str);
        given.split(',').filter(|entry| !entry.is_empty()).collect()
    }

    pub fn task(&self) -> Option<&str> {
        self.config.get(KEY_TASK).map(String::as_str)
    }

    /// Running, or "Ready", which Incus says in its place once the guest calls itself so.
    pub fn is_running(&self) -> bool {
        matches!(self.status.as_str(), "Running" | "Ready")
    }

    /// Paused, which Incus calls frozen: nothing in it runs, and it keeps its memory.
    pub fn is_paused(&self) -> bool {
        self.status == "Frozen"
    }

    /// Why Heron stopped it, while it is stopped.
    pub fn rest(&self) -> Option<Rest> {
        if self.status != "Stopped" {
            return None;
        }
        Rest::parse(self.config.get(KEY_REST)?)
    }

    /// When it was last used, in seconds since 1970: an agent's tool call on it, or a start
    /// from the window. `None` for one made before Heron counted that.
    pub fn used_at(&self) -> Option<u64> {
        self.config.get(KEY_USED_AT)?.parse().ok()
    }

    /// Its image says it runs Windows.
    pub fn is_windows(&self) -> bool {
        self.config.get("image.os").is_some_and(|os| is_windows(os))
    }

    /// What the site filter does with its HTTPS.
    pub fn https(&self) -> Https {
        self.config
            .get(KEY_HTTPS)
            .map_or(Https::Passed, |value| Https::parse(value))
    }

    pub fn snapshots(&self) -> impl Iterator<Item = &str> {
        self.snapshots.iter().flatten().map(|snapshot| snapshot.name.as_str())
    }

    /// CPU time used since the sandbox started, in nanoseconds.
    pub fn cpu_nanos(&self) -> Option<u64> {
        self.state.as_ref()?.cpu.as_ref()?.usage.try_into().ok()
    }

    pub fn memory_bytes(&self) -> Option<u64> {
        self.state.as_ref()?.memory.as_ref()?.usage.try_into().ok()
    }

    /// The MAC address Incus gave the primary `eth0` card, if any.
    pub fn eth0_hwaddr(&self) -> Option<&str> {
        self.config.get("volatile.eth0.hwaddr").map(String::as_str)
    }

    /// Its IPv4 address on a network of its own, not its loopback: where this PC reaches it.
    /// A sandbox made with no network has none, whatever its guest gives itself.
    pub fn address(&self) -> Option<&str> {
        if self
            .config
            .get(KEY_NETWORK)
            .is_some_and(|word| word == Network::None.word())
        {
            return None;
        }
        let nics = self.state.as_ref()?.network.as_ref()?;
        let by_hwaddr = self.eth0_hwaddr().filter(|mac| !mac.is_empty()).and_then(|mac| {
            nics.iter()
                .filter(|(name, _)| *name != "lo")
                .filter(|(_, nic)| nic.hwaddr.as_deref().is_some_and(|hw| hw.eq_ignore_ascii_case(mac)))
                .find_map(|(_, nic)| global_ipv4(nic))
        });
        by_hwaddr
            .or_else(|| nics.get("eth0").and_then(global_ipv4))
            .or_else(|| {
                nics.iter()
                    .filter(|(name, _)| *name != "lo")
                    .find_map(|(_, nic)| global_ipv4(nic))
            })
    }

    pub fn is_vm(&self) -> bool {
        self.kind == "virtual-machine"
    }

    /// The programs that were above the server when it made this sandbox, nearest first.
    pub fn started_by(&self) -> impl Iterator<Item = (u32, &str)> {
        let entries = self
            .config
            .get(KEY_STARTED_BY)
            .into_iter()
            .flat_map(|list| list.split(','));
        entries.filter_map(|entry| {
            let (pid, name) = entry.split_once(':')?;
            Some((pid.parse().ok()?, name))
        })
    }

    /// The Tern pane the server that made this sandbox ran in.
    pub fn tern_pane(&self) -> Option<u64> {
        self.config.get(KEY_TERN_PANE)?.parse().ok()
    }

    /// How many processors it may use.
    pub fn cpus(&self) -> Option<u32> {
        self.config.get("limits.cpu")?.parse().ok()
    }

    /// How much memory it may use, in MiB.
    pub fn memory_mib(&self) -> Option<u64> {
        mib(self.config.get("limits.memory")?)
    }

    /// How large its root disk is, in GiB.
    pub fn disk_gib(&self) -> Option<u64> {
        mib(self.devices.get("root")?.get("size")?).map(|mib| mib >> 10)
    }
}

/// A size as Incus writes it, `2048MiB` or `10GiB`, in MiB.
fn mib(size: &str) -> Option<u64> {
    let (number, unit) = size.split_at(size.find(|c: char| !c.is_ascii_digit())?);
    let number: u64 = number.parse().ok()?;
    match unit {
        "MiB" => Some(number),
        "GiB" => Some(number << 10),
        _ => None,
    }
}

/// What a person changes about a sandbox: each part that is `Some` is set.
#[derive(Clone, PartialEq, Default, Debug)]
pub struct Change {
    pub cpus: Option<u32>,
    pub memory_mib: Option<u64>,
    /// A root disk only grows: the caller checks that it is larger than before.
    pub disk_gib: Option<u64>,
    /// When the timer deletes it, in seconds since 1970.
    pub expires_at: Option<u64>,
}

/// The settings `change` sets on a sandbox, as keys and values, in the order they are set.
fn settings(change: &Change) -> Vec<(&'static str, String)> {
    [
        change.cpus.map(|cpus| ("limits.cpu", cpus.to_string())),
        change.memory_mib.map(|mib| ("limits.memory", format!("{mib}MiB"))),
        change.expires_at.map(|at| (KEY_EXPIRES_AT, at.to_string())),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The whole `incus` command line that sets `settings` on the sandbox `id`. A setting set empty
/// is taken away.
fn set_line(id: &str, settings: &[(&str, String)]) -> Vec<String> {
    let settings = settings.iter().map(|(key, value)| format!("{key}={value}"));
    scoped(["config", "set", id].into_iter().map(String::from).chain(settings))
}

/// The whole `incus` command lines that make `change` to the sandbox `id`, in the order they
/// run: its settings at once, then its root disk. Each is confined to the sandboxes' project.
fn change_lines(id: &str, change: &Change) -> Vec<Vec<String>> {
    let settings = settings(change);
    let mut lines = Vec::new();
    if !settings.is_empty() {
        lines.push(set_line(id, &settings));
    }
    if let Some(gib) = change.disk_gib {
        let disk = ["config", "device", "set", id, "root"].map(String::from);
        lines.push(scoped(disk.into_iter().chain([format!("size={gib}GiB")])));
    }
    lines
}

/// The whole `incus` command line that deletes the sandbox `id`, snapshots and all.
fn delete_line(id: &str) -> Vec<String> {
    scoped(["delete", "--force", id].map(String::from))
}

/// The whole `incus` command line that deletes the snapshot `name` of the sandbox `id`.
fn snapshot_delete_line(id: &str, name: &str) -> Vec<String> {
    scoped(["snapshot", "delete", id, name].map(String::from))
}

/// The whole `incus` command lines that stop the sandbox `id` for `rest`, in the order they
/// run: why is kept on it first, so that no call finds it stopped without a reason; then it is
/// asked to shut down, with `STOP_SECS` to do so; and only when it has not, it is made to.
fn stop_lines(id: &str, rest: Rest) -> [Vec<String>; 3] {
    [
        set_line(id, &[(KEY_REST, rest.value())]),
        scoped(["stop", id, "--timeout", &STOP_SECS.to_string()].map(String::from)),
        scoped(["stop", "--force", id].map(String::from)),
    ]
}

/// The whole `incus` command line that notes on the sandbox `id` that it was used at `at`, and
/// forgets why it was stopped: a sandbox that runs again rests for no reason.
fn used_line(id: &str, at: u64) -> Vec<String> {
    set_line(id, &[(KEY_USED_AT, at.to_string()), (KEY_REST, String::new())])
}

/// The whole `incus` command line that lists the folder `path` of the sandbox `id`, which runs
/// Windows when `windows` says so. Each entry comes out as its kind (`d` for a folder), its
/// size in bytes, when it last changed in seconds since 1970 and its name, apart by tabs and
/// ended by a NUL. The path reaches the guest as one argument, never as code: to `find` on
/// Linux (which follows it when it is a link), and on Windows in a variable PowerShell reads.
pub fn folder_line(id: &str, path: &str, windows: bool) -> Result<Vec<String>> {
    check_env_id(id)?;
    ensure!(
        is_absolute(path) && !path.contains('\0'),
        "a folder must be an absolute path, like /root or C:\\"
    );
    let mut line: Vec<String> = ["exec", id, "--force-noninteractive", "--disable-stdin"]
        .map(String::from)
        .to_vec();
    let command: Vec<String> = match windows {
        true => {
            line.extend(["--env".to_owned(), format!("HERON_FOLDER={path}")]);
            ["powershell.exe", "-NoProfile", "-NonInteractive", "-EncodedCommand"]
                .iter()
                .map(|word| (*word).to_owned())
                .chain([crate::config::powershell_encoded(WINDOWS_LIST)])
                .collect()
        }
        false => [
            "find",
            "-H",
            path,
            "-mindepth",
            "1",
            "-maxdepth",
            "1",
            "-printf",
            r"%Y\t%s\t%T@\t%f\0",
        ]
        .map(String::from)
        .to_vec(),
    };
    line.push("--".to_owned());
    line.extend(command);
    Ok(scoped(line))
}

/// What lists a folder of a Windows guest, as `folder_line` says: the folder is in the variable
/// `HERON_FOLDER`, and the names go out as UTF-8. A failure is said in plain words: through
/// PowerShell's own streams it would arrive wrapped in XML.
const WINDOWS_LIST: &str = r#"[Console]::OutputEncoding = [Text.Encoding]::UTF8
$ProgressPreference = 'SilentlyContinue'
try {
  Get-ChildItem -LiteralPath $env:HERON_FOLDER -Force -ErrorAction Stop | ForEach-Object {
    $kind = if ($_.PSIsContainer) { 'd' } else { 'f' }
    $size = if ($_.PSIsContainer) { 0 } else { $_.Length }
    $at = [DateTimeOffset]::new($_.LastWriteTimeUtc).ToUnixTimeSeconds()
    [Console]::Out.Write("$kind`t$size`t$at`t$($_.Name)`0")
  }
} catch {
  [Console]::Error.Write($_.Exception.Message)
  exit 1
}"#;

/// The whole `incus` command line that copies the file `path` of the sandbox `id` to `to` on
/// this PC; `-` writes it to the command's output.
pub fn pull_line(id: &str, path: &str, to: &str) -> Result<Vec<String>> {
    let target = file_target(id, path)?;
    Ok(scoped(["file", "pull", "--quiet", &target, to].map(String::from)))
}

/// The whole `incus` command line that lists the TCP ports the Linux sandbox `id` listens on,
/// as `ss -ltnH` prints them.
pub fn listening_line(id: &str) -> Result<Vec<String>> {
    check_env_id(id)?;
    let line = [
        "exec",
        id,
        "--force-noninteractive",
        "--disable-stdin",
        "--",
        "ss",
        "-ltnH",
    ];
    Ok(scoped(line.map(String::from)))
}

/// Whether `os`, what an image says it runs (`image.os`), is Windows: "Windows 11".
fn is_windows(os: &str) -> bool {
    os.to_lowercase().contains("windows")
}

/// The whole `incus` command line that opens a shell for a person in the machine `name` of
/// `project`, which runs `os` (what its image says, `image.os`). Windows gets PowerShell, the
/// shell an agent's commands run in there, as the SYSTEM account and with every processor;
/// any other a login shell. The shell takes a terminal, which `incus exec` hands it when it is
/// run in one.
pub fn shell_line(project: &str, name: &str, os: &str) -> Vec<String> {
    let shell: &[&str] = match is_windows(os) {
        true => &[
            "powershell.exe",
            "-NoLogo",
            "-NoExit",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            WINDOWS_SHELL_START,
        ],
        false => &["bash", "-l"],
    };
    ["exec", name, "--project", project, "--"]
        .iter()
        .chain(shell)
        .map(|word| (*word).to_owned())
        .collect()
}

/// What the machine `name` of `project` runs, as its image says (`image.os`): "Debian",
/// "Windows 11"; empty when the image does not say. Read only, in any project.
pub async fn guest_os(project: &str, name: &str) -> Result<String> {
    let get = ["config", "get", name, "image.os"];
    let out = run_in(&["--project", project], &get, None, SHORT, ADMIN).await?;
    if out.code != Some(0) || out.deadline_hit {
        return Err(failure(out, "could not read what the machine runs"));
    }
    Ok(out.stdout.into_text().trim().to_owned())
}

fn scoped(args: impl IntoIterator<Item = String>) -> Vec<String> {
    ["--project", PROJECT]
        .map(String::from)
        .into_iter()
        .chain(args)
        .collect()
}

/// Runs a whole command line made by this module; Incus's own words when it refuses.
async fn admin_line(line: &[String], what: &str) -> Result<()> {
    let out = run_in(&[], line, None, SHORT, ADMIN).await?;
    if out.code != Some(0) || out.deadline_hit {
        return Err(failure(out, what));
    }
    Ok(())
}

/// Makes `change` to the sandbox `id`, all of it or none of it.
pub async fn change(id: &str, change: &Change) -> Result<()> {
    check_env_id(id)?;
    // Incus takes the settings and the root disk in two steps. For the settings to be put back
    // when it refuses the disk, what they are now is read first.
    let before = match (settings(change).is_empty(), change.disk_gib) {
        (false, Some(_)) => Some(instance(id).await?),
        _ => None,
    };
    let run = async |line: &[String], what: &str| admin_line(line, what).await;
    change_with(id, change, before.as_ref(), run).await
}

/// Makes `change` to the sandbox `id` with `run`, which runs one whole `incus` command line and
/// says `what` when Incus refuses it. When Incus refuses the disk after it took the settings,
/// they are put back to what they are in `before`, the sandbox as it was; when it refuses that
/// too, the error says which settings are left changed.
async fn change_with(
    id: &str,
    change: &Change,
    before: Option<&Instance>,
    mut run: impl AsyncFnMut(&[String], &str) -> Result<()>,
) -> Result<()> {
    for (step, line) in change_lines(id, change).iter().enumerate() {
        let Err(refused) = run(line, "Incus did not make the change").await else {
            continue;
        };
        // Only the disk comes after the settings, and only then is anything already changed.
        let Some(before) = before.filter(|_| step > 0) else {
            return Err(refused);
        };
        let made = settings(change);
        let back: Vec<_> = made
            .iter()
            .map(|(key, _)| (*key, before.config.get(*key).cloned().unwrap_or_default()))
            .collect();
        let Err(stuck) = run(&set_line(id, &back), "could not put them back").await else {
            return Err(refused);
        };
        let made: Vec<String> = made.iter().map(|(key, value)| format!("{key}={value}")).collect();
        return Err(anyhow::anyhow!(
            "{refused:#}. It had already set {}, and {stuck:#}",
            made.join(" ")
        ));
    }
    Ok(())
}

/// The sandboxes, as Incus keeps them: name, status, settings and devices. Without what each
/// guest says of itself, which grows with every address the guest gives itself (about 75 bytes
/// each): with it, one guest could make the whole list too long to read, and with it every
/// sandbox lost to the reaper, the tools and the window. `--columns n` leaves it out.
pub async fn list() -> Result<Vec<Instance>> {
    let args = ["list", "--format", "json", "--columns", "n"];
    let json = admin(&args, None, SHORT, "could not list sandboxes").await?;
    serde_json::from_str(&json).context("unexpected `incus list` output")
}

/// The sandboxes as `list` gives them, each with its snapshots, for list_envs. One whose
/// snapshots cannot be read, such as one deleted meanwhile, is listed without them.
pub async fn list_with_snapshots() -> Result<Vec<Instance>> {
    let mut sandboxes = list().await?;
    read_parts(&mut sandboxes, false, &answer).await;
    Ok(sandboxes)
}

/// The snapshots of `sandbox`, read on their own. An error when they cannot be read, where
/// `list_with_snapshots` lists a sandbox without them: what counts them must not take that for none.
pub async fn snapshots_of(sandbox: &Instance) -> Result<Vec<Snapshot>> {
    let json = answer(&part_line(sandbox, "snapshots?recursion=1"), ADMIN, PART_TIME).await?;
    serde_json::from_str(&json).context("unexpected list of snapshots from Incus")
}

/// Every instance in every Incus project, for the dashboard. Read only. One that is in `known`,
/// an earlier list, keeps the snapshots it had there; those of the others are read.
pub async fn list_everything(known: &[Instance]) -> Result<Vec<Instance>> {
    everything_with(known, &answer).await
}

/// `list_everything` with `ask`, which runs one whole `incus` command line within a deadline,
/// with its output kept to limits, and returns what it printed. The list leaves out what each
/// guest says of itself (see `list`) and the snapshots: `read_parts` reads them.
async fn everything_with(
    known: &[Instance],
    ask: &impl AsyncFn(&[String], Limits, Duration) -> Result<String>,
) -> Result<Vec<Instance>> {
    let list = ["list", "--all-projects", "--format", "json", "--columns", "n"].map(String::from);
    let json = ask(&list, ADMIN, SHORT)
        .await
        .context("could not list the Incus instances")?;
    let mut instances: Vec<Instance> = serde_json::from_str(&json).context("unexpected `incus list` output")?;
    for instance in &mut instances {
        let before = known
            .iter()
            .find(|before| before.project == instance.project && before.name == instance.name);
        instance.snapshots = before.and_then(|before| before.snapshots.clone());
    }
    read_parts(&mut instances, true, ask).await;
    Ok(instances)
}

/// How long Incus has to answer for one part of one instance. What a virtual machine says of
/// itself comes from its own agent, which may never answer: that instance is left without it,
/// and holds up no other for long.
const PART_TIME: Duration = Duration::from_secs(5);
/// How many instances' parts are asked for at once.
const PARTS_AT_ONCE: usize = 4;

/// Reads, with `ask` (see `everything_with`), what a list leaves out: the snapshots of each
/// instance whose snapshots are not known, and with `state` what each running one says of
/// itself. Each instance alone, `PARTS_AT_ONCE` at a time and each part within `PART_TIME`, so
/// that the whole takes a few such turns at most. A part that cannot be read is left out, of
/// that instance alone.
async fn read_parts(
    instances: &mut [Instance],
    state: bool,
    ask: &impl AsyncFn(&[String], Limits, Duration) -> Result<String>,
) {
    // Made all before any is awaited, each by a function of its own: a future that holds a
    // closure over borrowed instances cannot be shown to be `Send`, which the server's tools need.
    let reads: Vec<_> = instances
        .iter()
        .map(|instance| parts_of(instance, state, ask))
        .collect();
    let parts = together(reads, PARTS_AT_ONCE).await;
    for (instance, (snapshots, said)) in instances.iter_mut().zip(parts) {
        if let Some(json) = snapshots {
            instance.snapshots = serde_json::from_str(&json).ok();
        }
        instance.state = said.and_then(|json| serde_json::from_str(&json).ok());
    }
}

/// What `read_parts` asks Incus of `instance`: its snapshots, when they are not known, and with
/// `state` what it says of itself, when it runs. Each as Incus answered, if it did.
async fn parts_of(
    instance: &Instance,
    state: bool,
    ask: &impl AsyncFn(&[String], Limits, Duration) -> Result<String>,
) -> (Option<String>, Option<String>) {
    let snapshots = match instance.snapshots {
        Some(_) => None,
        None => ask(&part_line(instance, "snapshots?recursion=1"), ADMIN, PART_TIME)
            .await
            .ok(),
    };
    let said = match state && instance.is_running() {
        true => ask(&part_line(instance, "state"), STATE, PART_TIME).await.ok(),
        false => None,
    };
    (snapshots, said)
}

/// Runs `jobs`, no more than `width` at a time (one at least), and gives what each came to, in
/// their order.
async fn together<F: Future>(jobs: Vec<F>, width: usize) -> Vec<F::Output> {
    let width = width.max(1);
    let mut waiting = jobs.into_iter().enumerate();
    let mut running = Vec::new();
    let mut done = Vec::new();
    std::future::poll_fn(|context| {
        loop {
            let room = width - running.len();
            running.extend(waiting.by_ref().take(room).map(|(at, job)| (at, Box::pin(job))));
            if running.is_empty() {
                return Poll::Ready(());
            }
            let before = running.len();
            running.retain_mut(|(at, job)| match job.as_mut().poll(context) {
                Poll::Ready(out) => {
                    done.push((*at, out));
                    false
                }
                Poll::Pending => true,
            });
            if running.len() == before {
                return Poll::Pending;
            }
        }
    })
    .await;
    done.sort_by_key(|(at, _)| *at);
    done.into_iter().map(|(_, out)| out).collect()
}

/// The whole `incus` command line that asks Incus for `part` of `instance`, `state` or
/// `snapshots?recursion=1`, in its own project.
fn part_line(instance: &Instance, part: &str) -> Vec<String> {
    let joint = if part.contains('?') { '&' } else { '?' };
    let (name, project) = (escaped(&instance.name), escaped(&instance.project));
    vec![
        "query".to_owned(),
        format!("/1.0/instances/{name}/{part}{joint}project={project}"),
    ]
}

/// `text` as one part of a URL, a path segment or a query value: every byte but ASCII letters,
/// digits and `-._~` as `%XX`. Incus allows `&`, `#`, `?` and spaces in a project's name: as
/// they are, `dev&ci` would ask for project `dev`.
pub fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(char::from(byte)),
            _ => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

/// Runs a whole command line within `deadline`, its output kept to `limits`: what it printed, or
/// why not. Output past `limits` is refused, not cut: cut JSON says nothing.
async fn answer(line: &[String], limits: Limits, deadline: Duration) -> Result<String> {
    let out = run_in(&[], line, None, deadline, limits).await?;
    ensure!(
        out.stdout.omitted() == 0,
        "Incus's answer is too long: more than {} KiB",
        limits.head / 1024
    );
    if out.code != Some(0) || out.deadline_hit {
        return Err(failure(out, "could not ask Incus"));
    }
    Ok(out.stdout.into_text())
}

/// Where a request for a sandbox comes from, as far as this process can tell: the programs
/// above it (the nearest is usually the agent's harness) and the Tern pane it runs in.
/// Kept on the sandbox, so that the dashboard can say which agent made it.
pub struct Origin {
    ancestors: String,
    tern_pane: Option<String>,
}

impl Origin {
    /// How many programs above this one are remembered: enough to get past wrappers such as
    /// a shell or `npx` between the harness and the server.
    const DEPTH: usize = 6;

    pub fn of_this_process() -> Self {
        let mut ancestors = Vec::new();
        let mut pid = std::os::unix::process::parent_id();
        while pid > 1 && ancestors.len() < Self::DEPTH {
            let Some((name, parent)) = name_and_parent(pid) else {
                break;
            };
            ancestors.push(format!("{pid}:{name}"));
            pid = parent;
        }
        let tern_pane = std::env::var("TERN_PANE").ok();
        Self {
            ancestors: ancestors.join(","),
            tern_pane: tern_pane.filter(|pane| !pane.is_empty() && pane.bytes().all(|byte| byte.is_ascii_digit())),
        }
    }

    /// The programs above, nearest first: `40001:omp,39990:bash`.
    pub fn ancestors(&self) -> &str {
        &self.ancestors
    }

    pub fn tern_pane(&self) -> Option<&str> {
        self.tern_pane.as_deref()
    }
}

/// A process's name and its parent, from `/proc/<pid>/stat`: "pid (name) state parent …".
fn name_and_parent(pid: u32) -> Option<(String, u32)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name may itself hold spaces and brackets, so it ends at the last bracket.
    let (head, tail) = stat.rsplit_once(')')?;
    let name = head.split_once('(')?.1.replace([',', ':'], "_");
    let parent = tail.split_whitespace().nth(1)?.parse().ok()?;
    Some((name, parent))
}

/// An env_id is used as a command line argument and as the start of `name/path` file targets,
/// so only names this program could have generated are accepted.
fn check_env_id(id: &str) -> Result<()> {
    let valid = id.len() <= 63
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    ensure!(valid, "{id:?} is not a valid env_id");
    Ok(())
}

/// What a snapshot may be called, whoever names it: it is a command line argument too.
pub fn check_snapshot_name(name: &str) -> Result<()> {
    let valid = (1..=40).contains(&name.len())
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    ensure!(
        valid,
        "snapshot name must be 1 to 40 lowercase letters, digits or hyphens, and not start with a hyphen"
    );
    Ok(())
}

pub async fn instance(id: &str) -> Result<Instance> {
    check_env_id(id)?;
    let found = list().await?.into_iter().find(|instance| instance.name == id);
    found.with_context(|| format!("no sandbox named {id}; it may have expired (see list_envs)"))
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

pub fn new_env_id(template_name: &str) -> Result<String> {
    Ok(format!("{template_name}-{}", crate::random_hex(6)?))
}

/// What a new sandbox is made from and given.
pub struct Making<'a> {
    pub template_name: &'a str,
    pub template: &'a Template,
    pub network: Network,
    /// For a "sites" sandbox: the list names and sites it may reach.
    pub sites: &'a [String],
    /// When the timer deletes it, in seconds since 1970.
    pub expires_at: u64,
    pub task: Option<&'a str>,
    pub origin: &'a Origin,
    /// For a "sites" sandbox: its HTTPS is to be read. It is made `Https::Pending`, and
    /// `trust_site_filter` makes it `Https::Read` once it trusts Heron's authority.
    pub reads_https: bool,
}

pub async fn launch(id: &str, making: &Making<'_>) -> Result<()> {
    admin(
        &launch_args(id, making, now()),
        None,
        LAUNCH,
        "could not start the sandbox",
    )
    .await?;
    Ok(())
}

/// The arguments of `incus launch` that make the sandbox `id`, used from `now` on.
fn launch_args(id: &str, making: &Making<'_>, now: u64) -> Vec<String> {
    let template = making.template;
    let mut args: Vec<String> = ["launch", &template.image, id, "--quiet", "--profile", "default"]
        .map(String::from)
        .to_vec();
    if template.kind == Kind::Vm {
        args.push("--vm".into());
    }
    if template.agent_disc {
        args.extend(["--profile".into(), AGENT_DISC_PROFILE.into()]);
    }
    match making.network {
        Network::None if template.kind == Kind::Container => {
            args.extend(["--profile".into(), OFFLINE_CONTAINER_PROFILE.into()]);
        }
        Network::None => {}
        Network::Sites => args.extend(["--profile".into(), SITES_PROFILE.into()]),
        Network::Internet => args.extend(["--profile".into(), INTERNET_PROFILE.into()]),
    }
    let config = [
        ("limits.cpu", template.cpus.to_string()),
        ("limits.memory", format!("{}MiB", template.memory_mib)),
        (KEY_TEMPLATE, making.template_name.to_owned()),
        (KEY_EXPIRES_AT, making.expires_at.to_string()),
        (KEY_NETWORK, making.network.word().to_owned()),
        (KEY_USED_AT, now.to_string()),
    ];
    let sites = making.sites.join(",");
    let origin = making.origin;
    let optional = [
        (
            KEY_STARTED_BY,
            Some(origin.ancestors.as_str()).filter(|list| !list.is_empty()),
        ),
        (KEY_TERN_PANE, origin.tern_pane.as_deref()),
        (KEY_TASK, making.task),
        (KEY_SITES, (making.network == Network::Sites).then_some(sites.as_str())),
        (
            KEY_HTTPS,
            (making.network == Network::Sites && making.reads_https).then_some("pending"),
        ),
    ];
    let config = config.iter().map(|(key, value)| (*key, value.as_str()));
    for (key, value) in config.chain(optional.into_iter().filter_map(|(key, value)| Some((key, value?)))) {
        args.extend(["--config".into(), format!("{key}={value}")]);
    }
    args.extend(["--device".into(), format!("root,size={}GiB", template.disk_gib)]);
    if let Some(bus) = &template.root_bus {
        args.extend(["--device".into(), format!("root,io.bus={bus}")]);
    }
    args
}

/// Wait until the template's `ready` command succeeds and, if it was given a network, an IPv4
/// address is assigned. The shell answering is not enough: a VM's agent is up seconds before
/// start-up jobs such as growing the root disk have finished.
pub async fn wait_ready(id: &str, template: &Template, network: Network) -> Result<()> {
    let give_up = Instant::now() + Duration::from_secs(template.boot_timeout_secs);
    let probe = template.command_line(template.ready.clone(), 10);
    loop {
        let started = exec(id, &probe, None, Duration::from_secs(15))
            .await
            .is_ok_and(|out| out.code == Some(0));
        if started && (network == Network::None || has_address(id).await?) {
            return Ok(());
        }
        ensure!(
            Instant::now() < give_up,
            "the sandbox was not ready after {}s",
            template.boot_timeout_secs
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Whether the sandbox `id` has an address of its own yet. Its addresses are in what it says of
/// itself, read for it alone: only it can make that too long to read.
async fn has_address(id: &str) -> Result<bool> {
    let mut sandbox = instance(id).await?;
    let state = answer(&part_line(&sandbox, "state"), STATE, SHORT).await?;
    sandbox.state = Some(serde_json::from_str(&state).context("unexpected `incus query` output")?);
    Ok(sandbox.address().is_some())
}

/// Run `argv` inside the sandbox. `deadline` only stops the local client: the command itself
/// keeps running in the sandbox unless `argv` enforces its own limit (see `Template::command_line`).
pub async fn exec(id: &str, argv: &[String], cwd: Option<&str>, deadline: Duration) -> Result<Output> {
    check_env_id(id)?;
    let mut args = vec!["exec", id, "--force-noninteractive", "--disable-stdin"];
    if let Some(cwd) = cwd {
        args.extend(["--cwd", cwd]);
    }
    args.push("--");
    args.extend(argv.iter().map(String::as_str));
    run(&args, None, deadline, EXEC).await
}

/// Whether `path` is absolute for a Linux guest (`/root/notes`) or a Windows one (`C:\notes`).
pub fn is_absolute(path: &str) -> bool {
    path.starts_with('/') || is_drive_path(path)
}

fn is_drive_path(path: &str) -> bool {
    matches!(path.as_bytes(), [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic())
}

/// `<sandbox>/<path>`, the way `incus file` names a file. A Windows guest serves its drive
/// C: as `/`, so `C:\notes\a.txt` is `<sandbox>/notes/a.txt`. Other drives are refused:
/// Incus cannot create folders on them.
fn file_target(id: &str, path: &str) -> Result<String> {
    check_env_id(id)?;
    ensure!(
        is_absolute(path),
        "path must be absolute, like /root/notes.txt or C:\\notes.txt"
    );
    if !is_drive_path(path) {
        return Ok(format!("{id}{path}"));
    }
    ensure!(
        path.starts_with(['C', 'c']),
        "only drive C: of a Windows sandbox can be read and written"
    );
    Ok(format!("{id}{}", path[2..].replace('\\', "/")))
}

/// Up to `max_bytes` of a file as text, and whether the file was longer than that.
pub async fn file_pull(id: &str, path: &str, max_bytes: usize) -> Result<(String, bool)> {
    let target = file_target(id, path)?;
    let limits = Limits {
        head: max_bytes,
        tail: 0,
        stop_when_full: true,
    };
    let out = run(&["file", "pull", "--quiet", &target, "-"], None, SHORT, limits).await?;
    let truncated = out.stdout.omitted() > 0;
    // Cutting a long file short kills the client, so its exit code only counts for whole files.
    if !truncated && (out.code != Some(0) || out.deadline_hit) {
        return Err(failure(out, "could not read the file"));
    }
    Ok((String::from_utf8_lossy(&out.stdout.head).into_owned(), truncated))
}

pub async fn file_push(id: &str, path: &str, content: &[u8]) -> Result<()> {
    let target = file_target(id, path)?;
    let args = ["file", "push", "--quiet", "--create-dirs", "-", &target];
    admin(&args, Some(content), SHORT, "could not write the file").await?;
    Ok(())
}

/// The whole `incus` command lines that make the Linux sandbox `id` trust Heron's certificate
/// authority, in the order they run: the certificate goes in; the guest adds it to its bundle;
/// the bundle is read back; and, once it holds the certificate, the guest's commands are
/// pointed at the bundle and the sandbox marked `Https::Read`, in one step.
fn trust_lines(id: &str) -> [Vec<String>; 4] {
    let push = ["file", "push", "--quiet", "--create-dirs", "--mode", "0644", "-"];
    let push = push
        .map(String::from)
        .into_iter()
        .chain([format!("{id}{GUEST_AUTHORITY}")]);
    let exec = [
        "exec",
        id,
        "--force-noninteractive",
        "--disable-stdin",
        "--env",
        GUEST_PATH,
        "--",
        "/bin/sh",
        "-c",
        TRUST_SCRIPT,
        "heron",
        GUEST_AUTHORITY,
        GUEST_BUNDLE,
    ];
    let pull = ["file", "pull", "--quiet"].map(String::from).into_iter();
    let pull = pull.chain([format!("{id}{GUEST_BUNDLE}"), "-".to_owned()]);
    let variables: Vec<String> = BUNDLE_VARIABLES.map(|name| format!("environment.{name}")).to_vec();
    let mut settings: Vec<(&str, String)> = variables
        .iter()
        .map(|key| (key.as_str(), GUEST_BUNDLE.to_owned()))
        .collect();
    settings.push((KEY_HTTPS, "read".to_owned()));
    [
        scoped(push),
        scoped(exec.map(String::from)),
        scoped(pull),
        set_line(id, &settings),
    ]
}

/// Makes the Linux sandbox `id`, made `Https::Pending`, trust Heron's certificate authority
/// `certificate` (PEM), and marks it `Https::Read`: from then on the site filter reads its
/// HTTPS. When that fails it stays pending, its HTTPS refused, and the caller deletes it: one
/// whose HTTPS is to be read is never left with it passing unread.
pub async fn trust_site_filter(id: &str, certificate: &str) -> Result<()> {
    check_env_id(id)?;
    let run = async |line: &[String], stdin: Option<&[u8]>, what: &str| {
        let out = run_in(&[], line, stdin, SHORT, TRUST).await?;
        if out.code != Some(0) || out.deadline_hit || out.stdout.omitted() > 0 {
            return Err(failure(out, what));
        }
        Ok(out.stdout.into_text())
    };
    trust_with(id, certificate, run).await
}

/// What `trust_site_filter` does, with `run`, which runs one whole `incus` command line, fed
/// what it is given, and gives back what it printed, or says `what` when Incus refuses it.
async fn trust_with(
    id: &str,
    certificate: &str,
    mut run: impl AsyncFnMut(&[String], Option<&[u8]>, &str) -> Result<String>,
) -> Result<()> {
    let whole = certificate.trim();
    ensure!(
        whole.starts_with("-----BEGIN CERTIFICATE-----") && whole.ends_with("-----END CERTIFICATE-----"),
        "Heron's certificate is not in PEM"
    );
    let [push, exec, pull, mark] = trust_lines(id);
    run(
        &push,
        Some(certificate.as_bytes()),
        "could not put Heron's certificate into it",
    )
    .await?;
    run(&exec, None, "it did not take Heron's certificate").await?;
    let bundle = run(&pull, None, "could not read back its list of trusted authorities").await?;
    ensure!(
        bundle.replace('\r', "").contains(whole),
        "its list of trusted authorities ({GUEST_BUNDLE}) does not hold Heron's certificate"
    );
    run(&mark, None, "could not mark it").await?;
    Ok(())
}

/// How fast a copy out of a sandbox is counted on to arrive, in MiB a second, for its time
/// limit; a virtual machine's agent is well above it. And the least time any copy is given.
const COPY_MIB_PER_SEC: u64 = 20;
const COPY_TIME_LEAST: Duration = Duration::from_secs(300);

/// Copies the file `path` of the sandbox `id` into `to`, a new file on this PC, within
/// `copy_limit`, else it is refused, and what arrived is left in `to` for the caller to remove.
pub async fn file_copy(id: &str, path: &str, to: &Path) -> Result<()> {
    let target = file_target(id, path)?;
    let (max_mib, deadline) = copy_limit(&instance(id).await?)?;
    let mut file = std::fs::File::create_new(to).with_context(|| format!("could not create {}", to.display()))?;
    let mut incus = Command::new("incus");
    incus.args(scoped(["file", "pull", "--quiet", &target, "-"].map(String::from)));
    save_output(incus, &mut file, max_mib, deadline).await
}

/// The most a copy out of `sandbox` may hold, in MiB, and how long it may take. The guest
/// decides what the file is: no real one is larger than its disk, but a sparse one can say it
/// holds terabytes and a pipe never ends, and either would fill this PC's disk. So a copy holds
/// no more than the sandbox's disk, and takes no longer than that would at `COPY_MIB_PER_SEC`.
fn copy_limit(sandbox: &Instance) -> Result<(u64, Duration)> {
    let disk_mib = sandbox.devices.get("root").and_then(|root| mib(root.get("size")?));
    // Heron gives every sandbox its own disk size; one made otherwise is held to the budget,
    // which Incus holds every disk in the project to.
    let max_mib = match disk_mib {
        Some(disk) => disk,
        None => u64::from(crate::config::Config::load()?.budget.max_disk_gib) << 10,
    };
    let deadline = COPY_TIME_LEAST.max(Duration::from_secs(max_mib / COPY_MIB_PER_SEC));
    Ok((max_mib, deadline))
}

/// Runs `command` and saves what it prints into `to`: no more than `max_mib` MiB, and only
/// while it ends within `deadline`. A command that fails is said in its own words.
async fn save_output(mut command: Command, to: &mut impl Write, max_mib: u64, deadline: Duration) -> Result<()> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("could not run the `incus` command; is Incus installed?")?;
    let (output, errors) = (child.stdout.take().context("no output to read")?, child.stderr.take());
    // A refused copy drops the output, which ends the client when it writes again.
    let copy = async { tokio::join!(save_capped(output, to, max_mib), collect(errors, ADMIN)) };
    let Ok((saved, said)) = tokio::time::timeout(deadline, copy).await else {
        let _ = child.start_kill();
        let _ = child.wait().await;
        anyhow::bail!(
            "the file did not arrive whole within {} seconds, so the copy was stopped",
            deadline.as_secs()
        );
    };
    let status = child.wait().await.context("could not wait for the `incus` command")?;
    saved?;
    ensure!(
        status.success(),
        "{}",
        said.into_text().trim().trim_start_matches("Error: ")
    );
    Ok(())
}

/// Copies what `from` gives into `to`, and refuses it once it passes `max_mib` MiB.
async fn save_capped(from: impl AsyncRead + Unpin, to: &mut impl Write, max_mib: u64) -> Result<()> {
    let max = max_mib << 20;
    let mut from = from.take(max + 1);
    let mut buf = vec![0u8; 64 * 1024];
    let mut saved = 0;
    loop {
        let read = from.read(&mut buf).await.context("could not read the file")?;
        if read == 0 {
            return Ok(());
        }
        saved += read as u64;
        ensure!(
            saved <= max,
            "the file is larger than {}, more than the sandbox's disk can hold, so it was not copied",
            size_words(max_mib)
        );
        to.write_all(&buf[..read]).context("could not write the copy")?;
    }
}

/// `mib` in words: `10 GiB`, `1536 MiB`.
fn size_words(mib: u64) -> String {
    match mib % 1024 {
        0 => format!("{} GiB", mib >> 10),
        _ => format!("{mib} MiB"),
    }
}

/// One snapshot of a sandbox, as Incus describes it.
#[derive(Deserialize, serde::Serialize, Clone, PartialEq, Debug)]
pub struct Snapshot {
    pub name: String,
    /// When it was taken, as Incus writes it: RFC 3339, in UTC.
    pub created_at: String,
}

impl Snapshot {
    /// When it was taken, in seconds since 1970.
    pub fn taken(&self) -> Option<u64> {
        let at = humantime::parse_rfc3339(&self.created_at).ok()?;
        Some(at.duration_since(UNIX_EPOCH).ok()?.as_secs())
    }
}

/// Takes the snapshot `name` of `sandbox`, made from `template`. A running one first writes
/// out what it has not yet (the template's `before_snapshot`): a virtual machine's snapshot
/// copies its disk as it is at that moment.
pub async fn snapshot_save(sandbox: &Instance, template: &Template, name: &str) -> Result<()> {
    check_snapshot_name(name)?;
    let id = &sandbox.name;
    check_env_id(id)?;
    if let Some(flush) = template.before_snapshot.as_ref().filter(|_| sandbox.is_running()) {
        let line = template.command_line(flush.clone(), FLUSH_SECS);
        let out = exec(id, &line, None, Duration::from_secs(FLUSH_SECS.into()) + EXEC_GRACE).await?;
        ensure!(
            out.code == Some(0),
            "could not get the sandbox ready for a snapshot: `{flush}` failed in it"
        );
    }
    admin(
        &["snapshot", "create", id, name],
        None,
        SHORT,
        "could not create the snapshot",
    )
    .await?;
    Ok(())
}

/// Restores a snapshot. A snapshot holds the sandbox's settings as they were, its time limit
/// and the sites it may reach among them; what it has now is put back afterwards: going back
/// in time gives it no more or less time, and takes back no site the user allowed it since.
pub async fn snapshot_restore(id: &str, name: &str) -> Result<()> {
    check_env_id(id)?;
    check_snapshot_name(name)?;
    let before = instance(id).await?;
    let run = async |line: &[String], what: &str| admin_line(line, what).await;
    restore_with(id, name, &before, now(), run).await
}

/// Restores the snapshot `name` of the sandbox `id` with `run` (see `change_with`), then puts
/// back the current settings (`expires_at`, `sites`, `used_at`, `rest`, `limits.*`) from `before`.
async fn restore_with(
    id: &str,
    name: &str,
    before: &Instance,
    now: u64,
    mut run: impl AsyncFnMut(&[String], &str) -> Result<()>,
) -> Result<()> {
    let restore = scoped(["snapshot", "restore", id, name].map(String::from));
    run(&restore, "could not restore the snapshot").await?;
    let used_at = if before.is_running() {
        Some(now.to_string())
    } else {
        before.config.get(KEY_USED_AT).cloned()
    };
    let rest = before.config.get(KEY_REST).cloned().unwrap_or_default();
    let keep: Vec<(&str, String)> = [
        before.expires_at().map(|at| (KEY_EXPIRES_AT, at.to_string())),
        before.config.get(KEY_SITES).map(|sites| (KEY_SITES, sites.clone())),
        used_at.map(|at| (KEY_USED_AT, at)),
        Some((KEY_REST, rest)),
        before.config.get("limits.cpu").map(|cpu| ("limits.cpu", cpu.clone())),
        before
            .config
            .get("limits.memory")
            .map(|mem| ("limits.memory", mem.clone())),
    ]
    .into_iter()
    .flatten()
    .collect();
    run(&set_line(id, &keep), "Incus did not make the change")
        .await
        .context("restored, but could not put its settings back")
}

/// Gives the "sites" sandbox `id` the sites `sites`, list names and sites, in place of those it
/// had: the site filter reads them at its next look.
pub async fn set_sites(id: &str, sites: &[String]) -> Result<()> {
    check_env_id(id)?;
    admin_line(
        &set_line(id, &[(KEY_SITES, sites.join(","))]),
        "could not give it the site",
    )
    .await
}

pub async fn delete(id: &str) -> Result<()> {
    check_env_id(id)?;
    admin_line(&delete_line(id), "could not delete the sandbox").await
}

/// Deletes the snapshot `name` of the sandbox `id`.
pub async fn snapshot_delete(id: &str, name: &str) -> Result<()> {
    check_env_id(id)?;
    check_snapshot_name(name)?;
    admin_line(&snapshot_delete_line(id, name), "could not delete the snapshot").await
}

/// Stops the sandbox `id` for `rest`: what runs in it ends, its files stay. A paused one is
/// resumed first: Incus cannot shut down a frozen container, and leaves it frozen while it says
/// it runs. One that has not shut down by itself in `STOP_SECS` is made to.
pub async fn stop(id: &str, rest: Rest) -> Result<()> {
    let before = instance(id).await?;
    let paused = before.is_paused();
    let before_rest = before.config.get(KEY_REST).cloned();
    let run = async |line: &[String], what: &str| admin_line(line, what).await;
    let is_stopped = async || Ok(!instance(id).await?.is_running());
    stop_with(id, rest, paused, before_rest.as_deref(), run, is_stopped).await
}

/// Stops the sandbox `id`, `paused` or not, for `rest`, with `run` (see `change_with`).
async fn stop_with(
    id: &str,
    rest: Rest,
    paused: bool,
    before_rest: Option<&str>,
    mut run: impl AsyncFnMut(&[String], &str) -> Result<()>,
    mut is_stopped: impl AsyncFnMut() -> Result<bool>,
) -> Result<()> {
    if paused {
        let resume = scoped(["resume", id].map(String::from));
        run(&resume, "could not resume it, which it must be to stop").await?;
    }
    let [reason, stop, force] = stop_lines(id, rest);
    run(&reason, "could not note why it is stopped").await?;
    if run(&stop, "it did not shut down").await.is_err()
        && let Err(err) = run(&force, "could not stop the sandbox").await
    {
        if is_stopped().await.is_ok_and(|stopped| stopped) {
            return Ok(());
        }
        let _ = run(
            &set_line(id, &[(KEY_REST, before_rest.unwrap_or_default().to_owned())]),
            "could not put rest reason back",
        )
        .await;
        return Err(err);
    }
    Ok(())
}

/// Starts the stopped sandbox `id`. It counts as used from now, so that the timer does not stop
/// it again at once, and why it was stopped is forgotten.
pub async fn start(id: &str) -> Result<()> {
    check_env_id(id)?;
    admin(&["start", id], None, SHORT, "could not start the sandbox").await?;
    admin_line(&used_line(id, now()), "started, but could not note it").await
}

/// Pauses the sandbox `id`: everything in it stops where it is, and it keeps its memory.
pub async fn pause(id: &str) -> Result<()> {
    check_env_id(id)?;
    admin(&["pause", id], None, SHORT, "could not pause the sandbox").await?;
    Ok(())
}

/// Resumes the paused sandbox `id`: what runs in it carries on where it was. It counts as used
/// from now.
pub async fn resume(id: &str) -> Result<()> {
    check_env_id(id)?;
    admin(&["resume", id], None, SHORT, "could not resume the sandbox").await?;
    admin_line(&used_line(id, now()), "resumed, but could not note it").await
}

/// Notes on the sandbox `id` that it is used now: the reap timer stops one nothing uses.
pub async fn mark_used(id: &str) -> Result<()> {
    check_env_id(id)?;
    admin_line(&used_line(id, now()), "could not note that the sandbox is in use").await
}

/// The sandboxes a command runs in right now, by name. Incus keeps an operation for every
/// `incus exec` for as long as it runs: an agent's command, and a shell opened for a person,
/// alike.
pub async fn running_commands() -> Result<HashSet<String>> {
    let args = ["operation", "list", "--format", "json"];
    let json = admin(&args, None, SHORT, "could not ask Incus what it is doing").await?;
    commands_in(&json)
}

/// The sandboxes a command runs in, by what `incus operation list --format json` says.
fn commands_in(json: &str) -> Result<HashSet<String>> {
    #[derive(Deserialize)]
    struct Operation {
        description: String,
        status: String,
        #[serde(default)]
        resources: Option<BTreeMap<String, Vec<String>>>,
    }
    let operations: Vec<Operation> = serde_json::from_str(json).context("unexpected `incus operation list` output")?;
    let running = operations
        .into_iter()
        .filter(|operation| operation.status == "Running" && operation.description == "Executing command");
    let instances =
        running.flat_map(|operation| operation.resources.and_then(|mut by_kind| by_kind.remove("instances")));
    Ok(instances
        .flatten()
        .filter_map(|url| {
            let name = url.strip_prefix("/1.0/instances/")?;
            Some(name.split('?').next().unwrap_or(name).to_owned())
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capped(head: usize, tail: usize, chunks: &[&str]) -> String {
        let mut out = Capped::new(Limits {
            head,
            tail,
            stop_when_full: false,
        });
        for chunk in chunks {
            out.push(chunk.as_bytes());
        }
        out.into_text()
    }

    #[test]
    fn output_within_the_cap_is_returned_whole() {
        assert_eq!(capped(4, 4, &["abc", "def", "gh"]), "abcdefgh");
        // "é" is two bytes and lands across the head/tail boundary.
        assert_eq!(capped(4, 4, &["abcé", "x"]), "abcéx");
    }

    #[test]
    fn long_output_keeps_the_start_and_the_end() {
        assert_eq!(
            capped(4, 4, &["abcdef", "ghij", "klmnopqrstuvwxyz"]),
            "abcd\n[... 18 bytes omitted ...]\nwxyz"
        );
        assert_eq!(
            capped(4, 4, &["abcdefghijklmnopqrstuvwxy", "z"]),
            "abcd\n[... 18 bytes omitted ...]\nwxyz"
        );
        assert_eq!(capped(4, 0, &["abcdef", "gh"]), "abcd\n[... 4 bytes omitted ...]\n");
    }

    #[test]
    fn a_file_is_named_the_way_incus_reaches_it() {
        let target = |path| file_target("win-1", path).map_err(|error| error.to_string());
        assert_eq!(target("/root/a b.txt").unwrap(), "win-1/root/a b.txt");
        assert_eq!(target(r"C:\work\deep\a.txt").unwrap(), "win-1/work/deep/a.txt");
        assert_eq!(target("c:/work/a.txt").unwrap(), "win-1/work/a.txt");
        // A backslash is an ordinary character in a Linux file name.
        assert_eq!(target(r"/tmp/odd\name").unwrap(), r"win-1/tmp/odd\name");
        assert!(target(r"D:\data\a.txt").unwrap_err().contains("only drive C:"));
        assert!(target(r"work\a.txt").unwrap_err().contains("must be absolute"));
    }

    #[test]
    fn a_change_and_a_delete_are_whole_command_lines_in_the_sandboxes_project() {
        let line = |words: &str| words.split(' ').map(String::from).collect::<Vec<_>>();
        let change = Change {
            cpus: Some(2),
            memory_mib: Some(4096),
            disk_gib: Some(14),
            expires_at: Some(1_795_400_000),
        };
        assert_eq!(
            change_lines("debian-13-ab12cd", &change),
            [
                line(
                    "--project ai-sandbox config set debian-13-ab12cd limits.cpu=2 limits.memory=4096MiB user.heron.expires_at=1795400000"
                ),
                line("--project ai-sandbox config device set debian-13-ab12cd root size=14GiB"),
            ]
        );
        let only_disk = Change {
            disk_gib: Some(12),
            ..Change::default()
        };
        assert_eq!(
            change_lines("x", &only_disk),
            [line("--project ai-sandbox config device set x root size=12GiB")]
        );
        assert!(change_lines("x", &Change::default()).is_empty());
        assert_eq!(
            delete_line("debian-13-ab12cd"),
            line("--project ai-sandbox delete --force debian-13-ab12cd")
        );
        assert_eq!(mib("2048MiB"), Some(2048));
        assert_eq!(mib("10GiB"), Some(10_240));
        assert_eq!(mib("10GB"), None);
    }

    /// Runs `work`, which never waits: the Incus in these tests answers at once.
    fn at_once<T>(work: impl Future<Output = T>) -> T {
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        match std::pin::pin!(work).poll(&mut context) {
            std::task::Poll::Ready(done) => done,
            std::task::Poll::Pending => panic!("it waited for something"),
        }
    }

    /// A stand-in for Incus: writes down each line it is given, and refuses the ones with a
    /// word that starts with one of `refused`.
    async fn fake_incus(ran: &mut Vec<String>, refused: &[&str], line: &[String], what: &str) -> Result<()> {
        ran.push(line.join(" "));
        match line
            .iter()
            .any(|word| refused.iter().any(|start| word.starts_with(start)))
        {
            true => Err(anyhow::anyhow!("{what}: refused {}", line[line.len() - 1])),
            false => Ok(()),
        }
    }

    fn sandbox(config: serde_json::Value) -> Instance {
        let instance = serde_json::json!({"name": "debian-13-ab12cd", "status": "Running", "config": config});
        serde_json::from_value(instance).unwrap()
    }

    #[test]
    fn a_change_incus_refuses_halfway_is_put_back_or_said_exactly() {
        let before = sandbox(serde_json::json!({"limits.cpu": "2", "limits.memory": "2GiB"}));
        let asked = Change {
            cpus: Some(4),
            memory_mib: Some(8192),
            disk_gib: Some(200),
            expires_at: Some(1_795_400_000),
        };
        let made = |refused: &[&str]| {
            let mut ran = Vec::new();
            let run = async |line: &[String], what: &str| fake_incus(&mut ran, refused, line, what).await;
            let outcome = at_once(change_with("debian-13-ab12cd", &asked, Some(&before), run));
            (outcome.map_err(|error| format!("{error:#}")), ran)
        };
        let settings = "--project ai-sandbox config set debian-13-ab12cd \
                        limits.cpu=4 limits.memory=8192MiB user.heron.expires_at=1795400000";
        let disk = "--project ai-sandbox config device set debian-13-ab12cd root size=200GiB";
        // What was not set before is taken away again.
        let back = "--project ai-sandbox config set debian-13-ab12cd \
                    limits.cpu=2 limits.memory=2GiB user.heron.expires_at=";

        assert_eq!(made(&[]), (Ok(()), vec![settings.to_owned(), disk.to_owned()]));
        // Over the budget: the settings go back, so nothing is changed, as the error says.
        assert_eq!(
            made(&["size="]),
            (
                Err("Incus did not make the change: refused size=200GiB".to_owned()),
                vec![settings.to_owned(), disk.to_owned(), back.to_owned()]
            )
        );
        let (stuck, ran) = made(&["size=", "limits.cpu=2"]);
        assert_eq!(ran, [settings, disk, back]);
        assert_eq!(
            stuck.unwrap_err(),
            "Incus did not make the change: refused size=200GiB. It had already set limits.cpu=4 \
             limits.memory=8192MiB user.heron.expires_at=1795400000, and could not put them back: \
             refused user.heron.expires_at="
        );
        // Settings refused: nothing was changed, and the disk is not tried.
        let (refused, ran) = made(&["limits.cpu=4"]);
        assert!(refused.is_err());
        assert_eq!(ran, [settings]);
    }

    #[test]
    fn a_restored_snapshot_keeps_the_time_limit_and_the_sites_the_sandbox_has_now() {
        let restored = |status: &str, config: serde_json::Value, refused: &[&str]| {
            let instance = serde_json::json!({"name": "debian-13-ab12cd", "status": status, "config": config});
            let before: Instance = serde_json::from_value(instance).unwrap();
            let mut ran = Vec::new();
            let run = async |line: &[String], what: &str| fake_incus(&mut ran, refused, line, what).await;
            let outcome = at_once(restore_with(
                "debian-13-ab12cd",
                "before-upgrade",
                &before,
                1_795_400_500,
                run,
            ));
            (outcome.map_err(|error| format!("{error:#}")), ran)
        };
        let timed = serde_json::json!({"user.heron.expires_at": "1795400000"});
        let restore = "--project ai-sandbox snapshot restore debian-13-ab12cd before-upgrade";
        let keep = "--project ai-sandbox config set debian-13-ab12cd user.heron.expires_at=1795400000 \
                    user.heron.used_at=1795400500 user.heron.rest=";
        assert_eq!(
            restored("Running", timed.clone(), &[]),
            (Ok(()), vec![restore.to_owned(), keep.to_owned()])
        );
        let (outcome, ran) = restored("Running", timed, &["user.heron"]);
        assert_eq!(ran, [restore, keep]);
        assert!(
            outcome
                .unwrap_err()
                .starts_with("restored, but could not put its settings back")
        );
        // A site the user allowed after the snapshot, and edited limits, stay; a running sandbox refreshes used_at and clears rest.
        let granted = serde_json::json!({
            "user.heron.expires_at": "1795400000",
            "user.heron.network": "sites",
            "user.heron.sites": "python,example.org",
            "user.heron.used_at": "1795399000",
            "limits.cpu": "4",
            "limits.memory": "4096MiB",
        });
        let keep_all = "--project ai-sandbox config set debian-13-ab12cd user.heron.expires_at=1795400000 \
                        user.heron.sites=python,example.org user.heron.used_at=1795400500 user.heron.rest= \
                        limits.cpu=4 limits.memory=4096MiB";
        assert_eq!(
            restored("Running", granted, &[]),
            (Ok(()), vec![restore.to_owned(), keep_all.to_owned()])
        );
        // A stopped sandbox keeps its own used_at and rest.
        let stopped = serde_json::json!({
            "user.heron.used_at": "1795399000",
            "user.heron.rest": "idle:30",
        });
        let keep_stopped = "--project ai-sandbox config set debian-13-ab12cd \
                            user.heron.used_at=1795399000 user.heron.rest=idle:30";
        assert_eq!(
            restored("Stopped", stopped, &[]),
            (Ok(()), vec![restore.to_owned(), keep_stopped.to_owned()])
        );
        // Even a stopped sandbox with no rest clears any stale snapshot user.heron.rest.
        assert_eq!(
            restored("Stopped", serde_json::json!({}), &[]),
            (
                Ok(()),
                vec![
                    restore.to_owned(),
                    "--project ai-sandbox config set debian-13-ab12cd user.heron.rest=".to_owned()
                ]
            )
        );
    }

    /// A profile that names a missing network makes Incus refuse every spawn, so the `sites`
    /// profile is written only once its bridge exists.
    #[test]
    fn the_sites_profile_is_written_only_when_its_bridge_exists() {
        let names = |bridge| profiles(bridge).into_iter().map(|(name, _)| name).collect::<Vec<_>>();
        assert_eq!(names(false), ["default", "internet", "agent-disc", "offline-container"]);
        assert_eq!(
            names(true),
            ["default", "internet", "agent-disc", "offline-container", "sites"]
        );
        assert!(SITES_PROFILE_YAML.contains(&format!("network: {SITES_BRIDGE}")));
        assert!(SITES_PROFILE_YAML.contains("security.ipv4_filtering: \"true\""));
    }

    /// The lines of a profile's `config:` under `key`, as Incus reads them: the one line of a
    /// plain value, else each line of a `|` block.
    fn setting<'a>(yaml: &'a str, key: &str) -> Vec<&'a str> {
        let config = yaml.lines().skip_while(|line| *line != "config:").skip(1);
        let mut under = config.take_while(|line| line.starts_with("  "));
        let Some(head) = under.find(|line| line.trim_start().starts_with(&format!("{key}: "))) else {
            return Vec::new();
        };
        match head.split_once(": ").map(|(_, value)| value) {
            Some("|") => under
                .take_while(|line| line.starts_with("    "))
                .map(str::trim)
                .collect(),
            value => value.into_iter().collect(),
        }
    }

    /// What keeps a guest from Heron's notes, and a container with no network from the host's
    /// network lock, is only in the profiles' words, and only a real sandbox would show one
    /// missing: each must stay where Incus reads it.
    #[test]
    fn the_profiles_keep_every_setting_that_fences_the_guest_in() {
        assert_eq!(setting(DEFAULT_PROFILE_YAML, "security.guestapi"), ["\"false\""]);
        assert_eq!(
            setting(OFFLINE_CONTAINER_PROFILE_YAML, "raw.lxc"),
            [
                "lxc.net.99.type = empty",
                "lxc.net.99.name = lo",
                "lxc.net.99.flags = up",
                "lxc.cap.drop = net_admin net_raw"
            ]
        );
        assert_eq!(
            setting(OFFLINE_CONTAINER_PROFILE_YAML, "security.syscalls.deny"),
            [
                "unshare errno 1 [0,1073741824,SCMP_CMP_MASKED_EQ,1073741824]",
                "clone errno 1 [0,1073741824,SCMP_CMP_MASKED_EQ,1073741824]",
                "clone3 errno 38",
                "setns errno 1 [1,1073741824,SCMP_CMP_MASKED_EQ,1073741824]",
                "setns errno 1 [1,0,SCMP_CMP_EQ]"
            ]
        );
    }

    /// Only a container with no network is made without power over networks: one with a network
    /// needs it for DHCP, and a virtual machine's power stays in its own kernel.
    #[test]
    fn only_a_container_with_no_network_is_made_without_power_over_networks() {
        let config = crate::config::Config::load().unwrap();
        let origin = Origin {
            ancestors: String::new(),
            tern_pane: None,
        };
        let profiles = |template_name: &str, network| {
            let making = Making {
                template_name,
                template: config.template(template_name).unwrap(),
                network,
                sites: &[],
                expires_at: 1_795_400_000,
                task: None,
                origin: &origin,
                reads_https: false,
            };
            let args = launch_args("debian-13-ab12cd", &making, 1_795_399_000);
            let named = args.windows(2).filter(|pair| pair[0] == "--profile");
            named.map(|pair| pair[1].clone()).collect::<Vec<_>>()
        };
        assert_eq!(profiles("debian-13", Network::None), ["default", "offline-container"]);
        assert_eq!(profiles("debian-13", Network::Sites), ["default", "sites"]);
        assert_eq!(profiles("debian-13", Network::Internet), ["default", "internet"]);
        assert_eq!(profiles("debian-13-vm", Network::None), ["default"]);
    }

    #[test]
    fn a_sites_sandbox_is_made_with_its_profile_and_keeps_what_it_was_given() {
        let config = crate::config::Config::load().unwrap();
        let origin = Origin {
            ancestors: "40001:omp".to_owned(),
            tern_pane: None,
        };
        let sites = ["python".to_owned(), "example.org".to_owned()];
        let args = |network| {
            let making = Making {
                template_name: "debian-13",
                template: config.template("debian-13").unwrap(),
                network,
                sites: &sites,
                expires_at: 1_795_400_000,
                task: None,
                origin: &origin,
                reads_https: false,
            };
            launch_args("debian-13-ab12cd", &making, 1_795_399_000).join(" ")
        };
        let with_sites = args(Network::Sites);
        assert!(with_sites.contains("--profile default --profile sites --config"));
        assert!(with_sites.contains("--config user.heron.network=sites"));
        assert!(with_sites.contains("--config user.heron.sites=python,example.org"));
        let internet = args(Network::Internet);
        assert!(internet.contains("--profile internet") && !internet.contains("user.heron.sites"));
        assert!(!args(Network::None).contains("--profile internet"));
        let made =
            sandbox(serde_json::json!({"user.heron.network": "sites", "user.heron.sites": "python,example.org"}));
        assert_eq!(
            (made.network(), made.sites()),
            (Network::Sites, vec!["python", "example.org"])
        );
        assert_eq!(sandbox(serde_json::json!({})).network(), Network::None);
        assert!(
            sandbox(serde_json::json!({"user.heron.network": "internet"}))
                .sites()
                .is_empty()
        );
    }

    /// A "sites" sandbox whose HTTPS is to be read is made pending: until it trusts Heron's
    /// authority the filter refuses its HTTPS rather than pass it unread.
    #[test]
    fn a_sites_sandbox_whose_https_is_read_is_made_pending_and_no_other() {
        let config = crate::config::Config::load().unwrap();
        let origin = Origin {
            ancestors: String::new(),
            tern_pane: None,
        };
        let args = |network, reads_https| {
            let making = Making {
                template_name: "debian-13",
                template: config.template("debian-13").unwrap(),
                network,
                sites: &[],
                expires_at: 1_795_400_000,
                task: None,
                origin: &origin,
                reads_https,
            };
            launch_args("debian-13-ab12cd", &making, 1_795_399_000).join(" ")
        };
        assert!(args(Network::Sites, true).contains("--config user.heron.tls=pending"));
        assert!(!args(Network::Sites, false).contains("user.heron.tls"));
        assert!(!args(Network::Internet, true).contains("user.heron.tls"));
        assert!(!args(Network::None, true).contains("user.heron.tls"));
        let https = |value: serde_json::Value| sandbox(serde_json::json!({ "user.heron.tls": value })).https();
        assert_eq!(https("read".into()), Https::Read);
        assert_eq!(https("pending".into()), Https::Pending);
        assert_eq!(https("".into()), Https::Passed);
        assert_eq!(https("READ".into()), Https::Passed);
        assert_eq!(sandbox(serde_json::json!({})).https(), Https::Passed);
    }

    /// The certificate goes in, and the guest's bundle is read back here and must hold it,
    /// before the sandbox is marked. Whatever fails, nothing unmarks it: it stays pending, its
    /// HTTPS refused, for the caller to delete; never passing unread.
    #[test]
    fn heron_s_authority_goes_into_the_guest_before_the_mark_and_a_failure_leaves_it_pending() {
        let certificate = "-----BEGIN CERTIFICATE-----\nMIIBszCCAVmgAwIBAgIUQ2Vy\nAbC=\n-----END CERTIFICATE-----\n";
        let others = "-----BEGIN CERTIFICATE-----\nMIIFsomeoneelse\n-----END CERTIFICATE-----\n";
        // `refused`: Incus refuses a line with a word that starts with one of them; `bundle`:
        // what the guest's bundle holds when it is read back.
        let made = |refused: &[&str], bundle: &str| {
            let mut ran: Vec<(String, Option<Vec<u8>>)> = Vec::new();
            let run = async |line: &[String], stdin: Option<&[u8]>, what: &str| {
                ran.push((line.join(" "), stdin.map(<[u8]>::to_vec)));
                match line
                    .iter()
                    .any(|word| refused.iter().any(|start| word.starts_with(start)))
                {
                    true => Err(anyhow::anyhow!("{what}: refused")),
                    false => Ok(bundle.to_owned()),
                }
            };
            let outcome = at_once(trust_with("debian-13-ab12cd", certificate, run));
            let lines: Vec<String> = ran.iter().map(|(line, _)| line.clone()).collect();
            (outcome.map_err(|error| format!("{error:#}")), lines, ran)
        };
        let push = "--project ai-sandbox file push --quiet --create-dirs --mode 0644 - \
                    debian-13-ab12cd/usr/local/share/ca-certificates/heron-site-filter.crt";
        let exec = format!(
            "--project ai-sandbox exec debian-13-ab12cd --force-noninteractive --disable-stdin \
             --env PATH=/usr/sbin:/usr/bin:/sbin:/bin -- /bin/sh -c {TRUST_SCRIPT} heron \
             /usr/local/share/ca-certificates/heron-site-filter.crt /etc/ssl/certs/ca-certificates.crt"
        );
        let pull = "--project ai-sandbox file pull --quiet debian-13-ab12cd/etc/ssl/certs/ca-certificates.crt -";
        let bundle = "/etc/ssl/certs/ca-certificates.crt";
        let mark = format!(
            "--project ai-sandbox config set debian-13-ab12cd environment.SSL_CERT_FILE={bundle} \
             environment.REQUESTS_CA_BUNDLE={bundle} environment.PIP_CERT={bundle} \
             environment.CURL_CA_BUNDLE={bundle} environment.GIT_SSL_CAINFO={bundle} \
             environment.NODE_EXTRA_CA_CERTS={bundle} environment.CARGO_HTTP_CAINFO={bundle} user.heron.tls=read"
        );
        let holding = format!("{others}{}", certificate.replace('\n', "\r\n"));

        let (outcome, lines, ran) = made(&[], &holding);
        assert_eq!(outcome, Ok(()));
        assert_eq!(lines, [push.to_owned(), exec.clone(), pull.to_owned(), mark.clone()]);
        assert_eq!(
            ran[0].1.as_deref(),
            Some(certificate.as_bytes()),
            "the certificate is fed to the push"
        );
        assert!(ran[1..].iter().all(|(_, stdin)| stdin.is_none()));

        // The guest says it took it, but its bundle does not hold it (a planted tool, or an odd
        // image): never marked.
        let (outcome, lines, _) = made(&[], others);
        assert_eq!(
            outcome,
            Err(
                "its list of trusted authorities (/etc/ssl/certs/ca-certificates.crt) does not hold Heron's \
                 certificate"
                    .to_owned()
            )
        );
        assert_eq!(lines, [push.to_owned(), exec.clone(), pull.to_owned()]);
        let (outcome, lines, _) = made(&["/bin/sh"], &holding);
        assert_eq!(outcome, Err("it did not take Heron's certificate: refused".to_owned()));
        assert_eq!(lines, [push.to_owned(), exec.clone()]);
        let (outcome, lines, _) = made(&["file"], &holding);
        assert_eq!(
            outcome,
            Err("could not put Heron's certificate into it: refused".to_owned())
        );
        assert_eq!(lines, [push.to_owned()]);
        let (outcome, lines, _) = made(&["environment."], &holding);
        assert_eq!(outcome, Err("could not mark it: refused".to_owned()));
        assert_eq!(lines, [push.to_owned(), exec, pull.to_owned(), mark]);
        assert!(
            at_once(trust_with(
                "debian-13-ab12cd",
                "not a certificate",
                async |_: &[String], _: Option<&[u8]>, _: &str| { Ok(String::new()) }
            ))
            .is_err()
        );
    }

    #[test]
    fn a_snapshot_name_is_what_an_agent_may_type_and_never_an_option() {
        for good in ["before-build", "0", "snap1", &"x".repeat(40)] {
            assert!(check_snapshot_name(good).is_ok(), "{good:?} was refused");
        }
        for bad in ["", "-x", "--force", "Before", "before build", "a/b", &"x".repeat(41)] {
            let refused = check_snapshot_name(bad).expect_err(bad).to_string();
            assert_eq!(
                refused,
                "snapshot name must be 1 to 40 lowercase letters, digits or hyphens, and not start with a hyphen"
            );
        }
        assert_eq!(
            snapshot_delete_line("debian-13-ab12cd", "before-build").join(" "),
            "--project ai-sandbox snapshot delete debian-13-ab12cd before-build"
        );
    }

    #[test]
    fn a_shell_is_powershell_with_every_processor_in_windows_and_a_login_shell_elsewhere() {
        assert_eq!(
            shell_line("ai-sandbox", "debian-13-ab12cd", "Debian").join(" "),
            "exec debian-13-ab12cd --project ai-sandbox -- bash -l"
        );
        // A machine whose image does not say what it runs is taken for Linux, as every container is.
        assert_eq!(
            shell_line("lab", "box", "").join(" "),
            "exec box --project lab -- bash -l"
        );
        assert_eq!(
            shell_line("ai-sandbox", "windows-11-ab12cd", "Windows 11"),
            [
                "exec",
                "windows-11-ab12cd",
                "--project",
                "ai-sandbox",
                "--",
                "powershell.exe",
                "-NoLogo",
                "-NoExit",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                WINDOWS_SHELL_START
            ]
        );
        assert!(WINDOWS_SHELL_START.contains("ProcessorAffinity"));
    }

    #[test]
    fn a_snapshot_is_dated_from_what_incus_says() {
        let snapshot: Snapshot = serde_json::from_value(serde_json::json!({
            "name": "before-build",
            "created_at": "2026-11-23T21:45:17.668115171Z",
            "stateful": false
        }))
        .unwrap();
        assert_eq!(snapshot.taken(), Some(1_795_470_317));
        let odd = Snapshot {
            created_at: "yesterday".to_owned(),
            ..snapshot
        };
        assert_eq!(odd.taken(), None);
    }

    /// A stop keeps why on the sandbox before it stops it, resumes a paused one first (Incus
    /// cannot shut down a frozen container), and makes it stop only when it did not by itself.
    #[test]
    fn a_stop_says_why_first_resumes_a_paused_sandbox_and_forces_only_when_asked_in_vain() {
        let stopped = |rest: Rest, paused: bool, before_rest: Option<&str>, refused: &[&str], now_stopped: bool| {
            let mut ran = Vec::new();
            let run = async |line: &[String], what: &str| fake_incus(&mut ran, refused, line, what).await;
            let is_stopped = async || Ok(now_stopped);
            let outcome = at_once(stop_with(
                "debian-13-ab12cd",
                rest,
                paused,
                before_rest,
                run,
                is_stopped,
            ));
            (outcome.map_err(|error| format!("{error:#}")), ran)
        };
        let why = |value: &str| format!("--project ai-sandbox config set debian-13-ab12cd user.heron.rest={value}");
        let stop = "--project ai-sandbox stop debian-13-ab12cd --timeout 45".to_owned();
        let force = "--project ai-sandbox stop --force debian-13-ab12cd".to_owned();
        let resume = "--project ai-sandbox resume debian-13-ab12cd".to_owned();

        assert_eq!(
            stopped(Rest::ByYou, false, None, &[], false),
            (Ok(()), vec![why("you"), stop.clone()])
        );
        assert_eq!(
            stopped(Rest::Idle(30), true, None, &[], false),
            (Ok(()), vec![resume.clone(), why("idle:30"), stop.clone()])
        );
        // It did not shut down in time: it is made to.
        assert_eq!(
            stopped(Rest::ByYou, false, None, &["--timeout"], false),
            (Ok(()), vec![why("you"), stop.clone(), force.clone()])
        );
        // Both stop and stop --force fail while still running: roll back rest to before_rest.
        assert_eq!(
            stopped(Rest::Idle(30), false, Some("you"), &["stop"], false),
            (
                Err("could not stop the sandbox: refused debian-13-ab12cd".to_owned()),
                vec![why("idle:30"), stop.clone(), force.clone(), why("you")]
            )
        );
        assert_eq!(
            stopped(Rest::ByYou, false, None, &["stop"], false),
            (
                Err("could not stop the sandbox: refused debian-13-ab12cd".to_owned()),
                vec![why("you"), stop.clone(), force.clone(), why("")]
            )
        );
        // Both fail because it already stopped concurrently: keep rest and succeed.
        assert_eq!(
            stopped(Rest::ByYou, false, None, &["stop"], true),
            (Ok(()), vec![why("you"), stop.clone(), force.clone()])
        );
        // Without its reason kept, it is not stopped at all.
        assert_eq!(
            stopped(Rest::ByYou, false, None, &["user.heron.rest"], false),
            (
                Err("could not note why it is stopped: refused user.heron.rest=you".to_owned()),
                vec![why("you")]
            )
        );
        assert_eq!(
            stopped(Rest::Idle(30), true, None, &["resume"], false),
            (
                Err("could not resume it, which it must be to stop: refused debian-13-ab12cd".to_owned()),
                vec![resume]
            )
        );
    }

    /// Why a sandbox rests counts only while it is stopped; one Heron did not stop has none.
    #[test]
    fn why_a_sandbox_rests_is_read_back_only_while_it_is_stopped() {
        let with = |status: &str, rest: Option<&str>| {
            let mut config = serde_json::json!({"user.heron.used_at": "1795400000"});
            if let Some(rest) = rest {
                config["user.heron.rest"] = rest.into();
            }
            let instance = serde_json::json!({"name": "debian-13-ab12cd", "status": status, "config": config});
            serde_json::from_value::<Instance>(instance).unwrap()
        };
        assert_eq!(with("Stopped", Some("you")).rest(), Some(Rest::ByYou));
        assert_eq!(with("Stopped", Some("idle:30")).rest(), Some(Rest::Idle(30)));
        assert_eq!(with("Stopped", Some("idle:soon")).rest(), None);
        assert_eq!(with("Stopped", None).rest(), None);
        assert_eq!(with("Running", Some("you")).rest(), None);
        assert!(with("Frozen", None).is_paused());
        assert_eq!(with("Running", None).used_at(), Some(1_795_400_000));
        assert_eq!(
            used_line("debian-13-ab12cd", 1_795_400_060),
            [
                "--project",
                "ai-sandbox",
                "config",
                "set",
                "debian-13-ab12cd",
                "user.heron.used_at=1795400060",
                "user.heron.rest="
            ]
        );
    }

    /// A folder's path reaches the guest as one argument: to `find` on Linux, in a variable on
    /// Windows, never inside the script PowerShell runs.
    #[test]
    fn a_folder_is_listed_with_its_path_as_one_argument() {
        let linux = folder_line("debian-13-ab12cd", "/root/my files; rm -rf /", false).unwrap();
        assert_eq!(
            linux,
            [
                "--project",
                "ai-sandbox",
                "exec",
                "debian-13-ab12cd",
                "--force-noninteractive",
                "--disable-stdin",
                "--",
                "find",
                "-H",
                "/root/my files; rm -rf /",
                "-mindepth",
                "1",
                "-maxdepth",
                "1",
                "-printf",
                r"%Y\t%s\t%T@\t%f\0"
            ]
        );
        let windows = folder_line("windows-11-ab12cd", r"C:\Users\it's", true).unwrap();
        assert_eq!(windows[6..8], ["--env", r"HERON_FOLDER=C:\Users\it's"]);
        assert_eq!(
            windows[8..13],
            [
                "--",
                "powershell.exe",
                "-NoProfile",
                "-NonInteractive",
                "-EncodedCommand"
            ]
        );
        assert_eq!(windows[13], crate::config::powershell_encoded(WINDOWS_LIST));
        assert!(!WINDOWS_LIST.contains("it's"));
        // A relative path, or one with a NUL in it, never reaches the guest.
        assert!(folder_line("debian-13-ab12cd", "root", false).is_err());
        assert!(folder_line("debian-13-ab12cd", "/root\0", false).is_err());
        assert_eq!(
            pull_line("windows-11-ab12cd", r"C:\out\a b.txt", "-").unwrap(),
            [
                "--project",
                "ai-sandbox",
                "file",
                "pull",
                "--quiet",
                "windows-11-ab12cd/out/a b.txt",
                "-"
            ]
        );
    }

    /// A command runs in a sandbox while Incus has an exec running for it; one that ended does
    /// not count, nor does anything else Incus does.
    #[test]
    fn a_command_runs_in_a_sandbox_while_incus_has_an_exec_running_for_it() {
        // As `incus operation list --format json` printed it on 2026-11-23, cut down.
        let json = r#"[
            {"description": "Executing command", "status": "Running", "class": "websocket",
             "resources": {"instances": ["/1.0/instances/debian-13-ab12cd?project=ai-sandbox"]}},
            {"description": "Executing command", "status": "Success", "class": "websocket",
             "resources": {"instances": ["/1.0/instances/debian-13-ffffff?project=ai-sandbox"]}},
            {"description": "Stopping instance", "status": "Running", "class": "task",
             "resources": {"instances": ["/1.0/instances/debian-13-eeeeee?project=ai-sandbox"]}},
            {"description": "Executing command", "status": "Running", "class": "websocket", "resources": null}
        ]"#;
        assert_eq!(
            commands_in(json).unwrap(),
            HashSet::from(["debian-13-ab12cd".to_owned()])
        );
    }

    #[test]
    fn instance_address_prefers_eth0_hwaddr_then_eth0_over_docker0() {
        let with_nics = |config: serde_json::Value, network: serde_json::Value| -> Instance {
            serde_json::from_value(serde_json::json!({
                "name": "debian-13-vm-ab12cd",
                "status": "Running",
                "config": config,
                "state": { "network": network }
            }))
            .unwrap()
        };
        // docker0 sorts before eth0 alphabetically, so eth0 must win over docker0.
        let container = with_nics(
            serde_json::json!({}),
            serde_json::json!({
                "docker0": {
                    "hwaddr": "02:42:ac:11:00:01",
                    "addresses": [{"family": "inet", "scope": "global", "address": "172.17.0.1"}]
                },
                "eth0": {
                    "hwaddr": "00:16:3e:11:22:33",
                    "addresses": [{"family": "inet", "scope": "global", "address": "10.43.84.12"}]
                },
                "lo": {
                    "addresses": [{"family": "inet", "scope": "local", "address": "127.0.0.1"}]
                }
            }),
        );
        assert_eq!(container.eth0_hwaddr(), None);
        assert_eq!(container.address(), Some("10.43.84.12"));

        // A VM NIC named enp5s0 matches volatile.eth0.hwaddr case-insensitively and beats docker0.
        let vm = with_nics(
            serde_json::json!({"volatile.eth0.hwaddr": "00:16:3e:aa:bb:cc"}),
            serde_json::json!({
                "docker0": {
                    "hwaddr": "02:42:ac:11:00:01",
                    "addresses": [{"family": "inet", "scope": "global", "address": "172.17.0.1"}]
                },
                "enp5s0": {
                    "hwaddr": "00:16:3E:AA:BB:CC",
                    "addresses": [{"family": "inet", "scope": "global", "address": "10.43.84.20"}]
                }
            }),
        );
        assert_eq!(vm.eth0_hwaddr(), Some("00:16:3e:aa:bb:cc"));
        assert_eq!(vm.address(), Some("10.43.84.20"));

        // Falls back to first non-lo global IPv4 if neither hwaddr nor eth0 matches.
        let fallback = with_nics(
            serde_json::json!({"volatile.eth0.hwaddr": "00:16:3e:ff:ff:ff"}),
            serde_json::json!({
                "lo": {"addresses": [{"family": "inet", "scope": "local", "address": "127.0.0.1"}]},
                "wlan0": {"addresses": [{"family": "inet", "scope": "global", "address": "10.43.84.99"}]}
            }),
        );
        assert_eq!(fallback.address(), Some("10.43.84.99"));
    }

    /// A guest with no network has no address this PC reaches, whatever it gives itself: a link
    /// to one would open some other machine, picked by the guest. A machine Heron did not make
    /// is taken at its word.
    #[test]
    fn a_sandbox_made_without_a_network_offers_no_address() {
        let address = |config: serde_json::Value| {
            let made: Instance = serde_json::from_value(serde_json::json!({
                "name": "debian-13-vm-ab12cd",
                "status": "Running",
                "config": config,
                "state": {"network": {
                    "eth0": {"addresses": [{"family": "inet", "scope": "global", "address": "192.168.0.1"}]},
                    "lo": {"addresses": [{"family": "inet", "scope": "local", "address": "127.0.0.1"}]}
                }}
            }))
            .unwrap();
            made.address().map(str::to_owned)
        };
        assert_eq!(address(serde_json::json!({"user.heron.network": "none"})), None);
        let reached = Some("192.168.0.1".to_owned());
        assert_eq!(address(serde_json::json!({"user.heron.network": "internet"})), reached);
        assert_eq!(address(serde_json::json!({})), reached);
    }

    /// A guest's root could call its sandbox "Ready" through the Incus API older sandboxes still
    /// have: it runs all the same, so it is stopped, used and shown as running.
    #[test]
    fn a_sandbox_that_calls_itself_ready_counts_as_running() {
        let running = |status: &str| {
            let instance = serde_json::json!({"name": "debian-13-ab12cd", "status": status});
            serde_json::from_value::<Instance>(instance).unwrap().is_running()
        };
        assert_eq!(
            ["Running", "Ready", "Frozen", "Stopped"].map(running),
            [true, true, false, false]
        );
    }

    /// A guest that says too much of itself, here with the 250 000 addresses one gives itself
    /// in a few minutes, loses its own numbers and nothing else: every machine is still listed,
    /// and the others keep their numbers and snapshots. The stand-in answers as Incus does: a
    /// list carries what each guest says of itself unless only names are asked for, and an
    /// answer longer than its limit is refused.
    #[test]
    fn a_guest_that_says_too_much_of_itself_loses_only_its_own_numbers() {
        let state = |name: &str| {
            let address = r#"{"family":"inet","address":"10.99.0.1","netmask":"32","scope":"global"},"#;
            let addresses = if name == "noisy" {
                address.repeat(250_000)
            } else {
                String::new()
            };
            let lo = format!(r#"{addresses}{{"family":"inet","address":"127.0.0.1","netmask":"8","scope":"local"}}"#);
            format!(
                r#"{{"cpu":{{"usage":494613000}},"memory":{{"usage":83386368}},"network":{{"lo":{{"addresses":[{lo}]}}}}}}"#
            )
        };
        let snapshots = r#"[{"name":"before","stateful":false}]"#;
        let machine = |name: &str, names_only: bool| {
            let (state, snapshots) = match names_only {
                true => ("null".to_owned(), "null"),
                false => (state(name), snapshots),
            };
            format!(
                r#"{{"name":"{name}","status":"Running","project":"ai-sandbox","type":"container","config":{{}},"state":{state},"snapshots":{snapshots}}}"#
            )
        };
        let ask = async |line: &[String], limits: Limits, _: Duration| {
            let answer = match line[0].as_str() {
                "list" => {
                    let names_only = line.windows(2).any(|pair| pair == ["--columns", "n"]);
                    format!("[{},{}]", machine("calm", names_only), machine("noisy", names_only))
                }
                _ => {
                    let path = line[1].strip_prefix("/1.0/instances/").unwrap();
                    let (name, part) = path.split_once('/').unwrap();
                    match part.starts_with("state") {
                        true => state(name),
                        false => snapshots.to_owned(),
                    }
                }
            };
            ensure!(answer.len() <= limits.head, "Incus's answer is too long");
            Ok(answer)
        };
        let listed = at_once(everything_with(&[], &ask)).unwrap();
        let seen: Vec<_> = listed
            .iter()
            .map(|machine| {
                let snapshots: Vec<&str> = machine.snapshots().collect();
                (
                    machine.name.as_str(),
                    machine.memory_bytes(),
                    machine.cpu_nanos(),
                    snapshots,
                )
            })
            .collect();
        assert_eq!(
            seen,
            [
                ("calm", Some(83_386_368), Some(494_613_000), vec!["before"]),
                ("noisy", None, None, vec!["before"])
            ]
        );
    }

    /// A machine's snapshots are read once and kept: a later look reads those of a machine it
    /// did not know, and of none other, however often the window looks.
    #[test]
    fn snapshots_known_from_an_earlier_list_are_kept_and_not_asked_for_again() {
        let machines = std::cell::Cell::new(&["first", "second"][..]);
        let asked = std::cell::RefCell::new(Vec::new());
        let ask = async |line: &[String], _: Limits, _: Duration| {
            if line[0] == "list" {
                let listed = machines.get().iter().map(|name| {
                    format!(
                        r#"{{"name":"{name}","status":"Stopped","project":"default","state":null,"snapshots":null}}"#
                    )
                });
                return Ok(format!("[{}]", listed.collect::<Vec<_>>().join(",")));
            }
            asked.borrow_mut().push(line[1].clone());
            let name = line[1]
                .strip_prefix("/1.0/instances/")
                .unwrap()
                .split('/')
                .next()
                .unwrap();
            Ok(format!(r#"[{{"name":"{name}-before"}}]"#))
        };
        let snapshots = |listed: &[Instance]| -> Vec<Vec<String>> {
            let names = |machine: &Instance| machine.snapshots().map(str::to_owned).collect();
            listed.iter().map(names).collect()
        };
        let first = at_once(everything_with(&[], &ask)).unwrap();
        assert_eq!(snapshots(&first), [["first-before"], ["second-before"]]);
        assert_eq!(asked.take().len(), 2);

        let again = at_once(everything_with(&first, &ask)).unwrap();
        assert_eq!(snapshots(&again), snapshots(&first));
        assert!(asked.take().is_empty(), "snapshots asked for again");

        machines.set(&["first", "second", "third"]);
        let third = at_once(everything_with(&again, &ask)).unwrap();
        assert_eq!(snapshots(&third)[2], ["third-before"]);
        assert_eq!(
            asked.take(),
            ["/1.0/instances/third/snapshots?recursion=1&project=default"]
        );
    }

    /// Guests whose agents never answer hold up a look for a few seconds, not a minute each:
    /// each loses its own numbers, and a guest that answers keeps its own.
    #[tokio::test(start_paused = true)]
    async fn a_look_at_incus_takes_a_few_seconds_however_many_guests_never_answer() {
        let names = ["calm", "stuck-1", "stuck-2", "stuck-3", "stuck-4", "stuck-5", "stuck-6"];
        let ask = async |line: &[String], _: Limits, deadline: Duration| {
            if line[0] == "list" {
                let listed = names.map(|name| {
                    format!(
                        r#"{{"name":"{name}","status":"Running","project":"default","state":null,"snapshots":null}}"#
                    )
                });
                return Ok(format!("[{}]", listed.join(",")));
            }
            if line[1].contains("/snapshots") {
                return Ok("[]".to_owned());
            }
            if line[1].starts_with("/1.0/instances/stuck-") {
                tokio::time::sleep(deadline).await;
                anyhow::bail!("could not ask Incus: Incus did not answer in time");
            }
            Ok(r#"{"memory":{"usage":83386368}}"#.to_owned())
        };
        let begun = tokio::time::Instant::now();
        let listed = everything_with(&[], &ask).await.unwrap();
        assert!(begun.elapsed() <= PART_TIME * 2, "{:?}", begun.elapsed());
        let memory: Vec<_> = listed.iter().map(Instance::memory_bytes).collect();
        assert_eq!(memory, [Some(83_386_368), None, None, None, None, None, None]);
    }

    /// Jobs run together come back whole and in their order, a few at a time or, asked for
    /// none at a time, one at a time.
    #[test]
    fn jobs_run_together_all_come_back_in_their_order() {
        let jobs = || (1..=6).map(|job| async move { job * 10 }).collect::<Vec<_>>();
        assert_eq!(at_once(together(jobs(), PARTS_AT_ONCE)), [10, 20, 30, 40, 50, 60]);
        assert_eq!(at_once(together(jobs(), 0)), [10, 20, 30, 40, 50, 60]);
    }

    /// The server's tools await the lists on any of its threads, so what they await must be
    /// `Send`: this does not compile when one is not.
    #[test]
    fn the_lists_can_be_awaited_on_any_thread() {
        fn must_send<T: Send>(_: T) {}
        must_send(list());
        must_send(list_with_snapshots());
        must_send(list_everything(&[]));
    }

    /// Incus allows `&`, `#`, `?`, `%`, spaces and more in a project's name: each name reaches
    /// Incus whole, not cut at the first of them.
    #[test]
    fn names_reach_incus_whole_whatever_they_hold() {
        let instance: Instance = serde_json::from_value(serde_json::json!({
            "name": "a&b#c?d%e/f g\u{e9}",
            "status": "Running",
            "project": "dev&ci #2?x=%1/\u{e9}",
        }))
        .unwrap();
        assert_eq!(
            part_line(&instance, "state"),
            [
                "query",
                "/1.0/instances/a%26b%23c%3Fd%25e%2Ff%20g%C3%A9/state?project=dev%26ci%20%232%3Fx%3D%251%2F%C3%A9"
            ]
        );
        assert_eq!(
            part_line(&instance, "snapshots?recursion=1")[1],
            "/1.0/instances/a%26b%23c%3Fd%25e%2Ff%20g%C3%A9/snapshots?recursion=1&project=dev%26ci%20%232%3Fx%3D%251%2F%C3%A9"
        );
    }

    #[test]
    fn leases_skip_gateways_and_parse_addresses() {
        let json = r#"[
            {"hostname": "", "hwaddr": "00:16:3e:00:00:01", "address": "10.43.84.1", "type": "gateway", "location": "none"},
            {"hostname": "debian-13-vm-ab12cd", "hwaddr": "00:16:3e:aa:bb:cc", "address": "10.43.84.20", "type": "dynamic", "location": "none"}
        ]"#;
        assert_eq!(
            parse_leases(json).unwrap(),
            vec![Lease {
                hostname: "debian-13-vm-ab12cd".to_owned(),
                address: "10.43.84.20".parse().unwrap(),
                hwaddr: "00:16:3e:aa:bb:cc".to_owned(),
            }]
        );
        let bad = r#"[{"hostname": "x", "hwaddr": "aa", "address": "not-an-ip", "type": "dynamic"}]"#;
        assert!(parse_leases(bad).is_err());
    }

    /// A copy out of a sandbox takes no more than its limit: the guest decides what the file is,
    /// and a sparse file or a pipe has no end. When the client fails, its own words are said.
    #[tokio::test]
    async fn a_copy_out_of_a_sandbox_stops_at_its_limit() {
        let copy = async |script: &str| {
            let mut command = Command::new("sh");
            command.args(["-c", script]);
            let mut saved = Vec::new();
            let done = save_output(command, &mut saved, 1, Duration::from_secs(60)).await;
            (done.map_err(|error| format!("{error:#}")), saved.len())
        };
        assert_eq!(copy("head -c 1048576 /dev/zero").await, (Ok(()), 1 << 20));
        let (endless, saved) = copy("yes").await;
        assert_eq!(
            endless.unwrap_err(),
            "the file is larger than 1 MiB, more than the sandbox's disk can hold, so it was not copied"
        );
        assert!(saved <= 1 << 20);
        assert_eq!(
            copy("echo 'Error: not found' >&2; exit 1").await,
            (Err("not found".to_owned()), 0)
        );
    }

    /// A file as large as the sandbox's disk is copied, given the time that takes; never one
    /// larger, since no real file in it is. A machine with no disk size of its own is held to
    /// the budget, which holds every disk in the project.
    #[test]
    fn a_copy_out_of_a_sandbox_may_hold_as_much_as_its_disk() {
        let limit = |root: serde_json::Value| {
            let sandbox = serde_json::json!({"name": "windows-11-ab12cd", "status": "Running", "devices": root});
            copy_limit(&serde_json::from_value(sandbox).unwrap()).unwrap()
        };
        let disk =
            |size: &str| serde_json::json!({"root": {"path": "/", "pool": "default", "type": "disk", "size": size}});
        assert_eq!(limit(disk("64GiB")), (64 << 10, Duration::from_secs(3276)));
        assert_eq!(limit(disk("2048MiB")), (2048, Duration::from_secs(300)));
        let budget = crate::config::Config::load().unwrap().budget.max_disk_gib;
        assert_eq!(limit(serde_json::json!({})).0, u64::from(budget) << 10);
        assert_eq!([size_words(10 << 10), size_words(1536)], ["10 GiB", "1536 MiB"]);
    }

    /// A pipe nothing writes to never ends: the copy is stopped when its time is up.
    #[tokio::test(start_paused = true)]
    async fn a_copy_that_never_ends_is_stopped_when_its_time_is_up() {
        let mut command = Command::new("sleep");
        command.arg("600");
        let mut saved = Vec::new();
        let refused = save_output(command, &mut saved, 1, Duration::from_secs(300)).await;
        assert_eq!(
            format!("{:#}", refused.unwrap_err()),
            "the file did not arrive whole within 300 seconds, so the copy was stopped"
        );
    }
}
