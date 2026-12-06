//! Docker: the containers that exist, running or not.

use std::{collections::HashMap, fs, time::Duration};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use crate::sources::feed;

#[derive(Deserialize, Clone, PartialEq, Debug)]
pub struct Container {
    #[serde(rename = "ID")]
    pub id: String,
    #[serde(rename = "Names")]
    pub name: String,
    #[serde(rename = "Image")]
    pub image: String,
    /// `running`, `exited`, `created`, `paused`…
    #[serde(rename = "State")]
    pub state: String,
    /// In Docker's own words: "Up 3 minutes", "Exited (0) 5 months ago".
    #[serde(rename = "Status")]
    pub status: String,
    #[serde(rename = "Labels", default)]
    labels: String,
    #[serde(rename = "Networks", default)]
    networks: String,
    #[serde(rename = "Ports", default)]
    pub ports: String,
}

impl Container {
    pub fn is_running(&self) -> bool {
        self.state == "running"
    }

    /// The `docker compose` project that made it.
    pub fn compose_project(&self) -> Option<&str> {
        let labels = self.labels.split(',');
        labels
            .filter_map(|label| label.split_once('='))
            .find_map(|(key, value)| (key == "com.docker.compose.project").then_some(value))
    }

    pub fn has_network(&self) -> bool {
        !self.networks.is_empty() && self.networks != "none"
    }

    /// Whether this PC reaches the container's TCP port `port` at its own port of the same
    /// number, as after `-p 11434:11434`: given out on every address, or on this PC's own.
    pub fn publishes(&self, port: u16) -> bool {
        let wanted = format!(":{port}->{port}/tcp");
        self.ports.split(", ").any(|published| {
            let host = published.strip_suffix(wanted.as_str());
            host.is_some_and(|host| matches!(host, "0.0.0.0" | "127.0.0.1" | "[::]" | "::" | "[::1]" | "::1"))
        })
    }

    /// Processor time in microseconds and memory in bytes, from the files the kernel keeps
    /// for the container's group. `None` when it is not running.
    pub fn meters(&self) -> Option<(u64, u64)> {
        let group = format!("/sys/fs/cgroup/system.slice/docker-{}.scope", self.id);
        let cpu = fs::read_to_string(format!("{group}/cpu.stat")).ok()?;
        let micros = cpu
            .lines()
            .find_map(|line| line.strip_prefix("usage_usec ")?.parse().ok())?;
        let memory = fs::read_to_string(format!("{group}/memory.current")).ok()?;
        Some((micros, memory.trim().parse().ok()?))
    }
}

/// The name of Docker's daemon in the process table.
pub const DAEMON: &str = "dockerd";

/// Whether Docker's daemon runs, told by the process table. `docker` itself is not asked:
/// where systemd starts the daemon on demand (`docker.socket`), any `docker` command that
/// talks to it starts it, and Heron would keep a Docker running that its owner had stopped.
pub fn runs() -> bool {
    let entries = fs::read_dir("/proc").into_iter().flatten().flatten();
    entries
        .map(|entry| entry.path().join("comm"))
        .any(|name| fs::read_to_string(name).is_ok_and(|name| name.trim_end() == DAEMON))
}

/// An error while the daemon is down, for what would start it by asking.
pub fn awake() -> Result<()> {
    ensure!(runs(), "Docker is not running");
    Ok(())
}

pub fn containers() -> Result<Vec<Container>> {
    let out = feed::output_within(
        "docker",
        &["ps", "--all", "--no-trunc", "--format", "{{json .}}"],
        Duration::from_secs(10),
    )
    .context("could not run `docker`; is Docker installed?")?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr).trim().to_owned()
    );
    parse(&String::from_utf8_lossy(&out.stdout))
}

/// One JSON object per line.
fn parse(lines: &str) -> Result<Vec<Container>> {
    let lines = lines.lines().filter(|line| !line.trim().is_empty());
    lines
        .map(|line| serde_json::from_str(line).context("unexpected `docker ps` output"))
        .collect()
}

/// Whether a control group is that of a Docker container: "…/docker-<id>.scope". Told without
/// asking Docker, so it holds while Docker does not answer.
pub fn is_inside(cgroup: &str) -> bool {
    id_in(cgroup).is_some()
}

fn id_in(cgroup: &str) -> Option<&str> {
    cgroup
        .rsplit('/')
        .find_map(|part| part.strip_prefix("docker-")?.strip_suffix(".scope"))
}

/// Which container a process lives in, from its control group.
pub fn container_of<'a>(cgroup: &str, containers: &'a [Container]) -> Option<&'a Container> {
    let id = id_in(cgroup)?;
    containers.iter().find(|container| container.id == id)
}

/// Remembers each container's processor time, to say how busy it was since the last look.
#[derive(Default)]
pub struct Load {
    before: HashMap<String, (u64, std::time::Instant)>,
}

impl Load {
    /// Percent of one core and memory in MiB, for the containers that are running.
    pub fn of(&mut self, containers: &[Container]) -> HashMap<String, (Option<u32>, u64)> {
        let now = std::time::Instant::now();
        let mut load = HashMap::new();
        let mut seen = HashMap::new();
        for container in containers {
            let Some((micros, bytes)) = container.meters() else {
                continue;
            };
            let percent = self.before.get(&container.id).and_then(|&(before, then)| {
                let passed = now.duration_since(then).as_micros() as u64;
                (passed > 0 && micros >= before).then(|| ((micros - before) * 100 / passed) as u32)
            });
            load.insert(container.id.clone(), (percent, bytes >> 20));
            seen.insert(container.id.clone(), (micros, now));
        }
        self.before = seen;
        load
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: &str = r#"{"Command":"\"bash start.sh\"","CreatedAt":"2026-06-10 05:04:16 -0700 PDT","ID":"dcea73fab0df11","Image":"ghcr.io/open-webui/open-webui:main","Labels":"com.docker.compose.config-hash=b4bf,com.docker.compose.project=local-ai,org.opencontainers.image.title=Open WebUI","Names":"open-webui","Networks":"local-ai_default","Ports":"","State":"created","Status":"Created"}"#;

    #[test]
    fn a_line_of_docker_ps_becomes_a_container() {
        let containers = parse(&format!("{LINE}\n\n")).unwrap();
        let container = &containers[0];
        assert_eq!((container.name.as_str(), container.is_running()), ("open-webui", false));
        assert_eq!(container.compose_project(), Some("local-ai"));
        assert!(container.has_network());
    }

    #[test]
    fn a_process_is_found_in_its_container_by_its_control_group() {
        let containers = parse(LINE).unwrap();
        let inside = "/system.slice/docker-dcea73fab0df11.scope";
        assert_eq!(
            container_of(inside, &containers).map(|container| container.name.as_str()),
            Some("open-webui")
        );
        assert!(container_of("/system.slice/ollama.service", &containers).is_none());
        assert!(container_of("/system.slice/docker-ffff.scope", &containers).is_none());
    }

    #[test]
    fn a_port_given_out_under_its_own_number_is_reached_from_this_pc() {
        let with = |ports: &str| Container {
            ports: ports.to_owned(),
            ..parse(LINE).unwrap().remove(0)
        };
        let usual = with("0.0.0.0:11434->11434/tcp, [::]:11434->11434/tcp");
        assert!(usual.publishes(11434));
        assert!(!usual.publishes(1143));
        assert!(with("127.0.0.1:8080->8080/tcp").publishes(8080));
        // Under another number, only inside, as UDP, or on one address of the LAN: not reached
        // at this PC's own port of that number, where something else may listen.
        assert!(!with("0.0.0.0:9000->8080/tcp").publishes(8080));
        assert!(!with("8080/tcp").publishes(8080));
        assert!(!with("0.0.0.0:8080->8080/udp").publishes(8080));
        assert!(!with("192.168.1.5:8080->8080/tcp").publishes(8080));
        assert!(!with("").publishes(8080));
    }
}
