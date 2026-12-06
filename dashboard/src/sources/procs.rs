//! The programs that are running, read from `/proc`. Linux has no feed that tells an
//! ordinary user when a program starts, so this is looked at again every few seconds.
//! One look reads one small file per process.

use std::{
    collections::{HashMap, HashSet},
    fs,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    os::unix::fs::MetadataExt,
    time::Instant,
};

pub struct Proc {
    pub pid: u32,
    pub parent: u32,
    /// The kernel's short name for it, at most 15 characters: `omp`, `llama-server`.
    pub name: String,
    /// It was started in a terminal: a person or an agent types into it.
    pub has_terminal: bool,
    pub memory_kib: u64,
    /// Processor time used since the look before, in clock ticks.
    pub cpu_ticks: u64,
    /// When it started, in clock ticks since boot. With the pid it names one process for good.
    pub started: u64,
    cpu_total: u64,
}

/// What `/proc` says about one process beyond its name. Read only for the few that matter.
#[derive(Clone, Default)]
pub struct About {
    pub command: Vec<String>,
    /// The group the system files it under: this names its systemd service or container.
    pub cgroup: String,
    /// The Tern pane it was started in. Only readable for the user's own programs.
    pub pane: Option<u64>,
    pub folder: Option<String>,
    /// The user it runs as; `None` once it has ended.
    pub uid: Option<u32>,
}

/// One look at the process table.
#[derive(Default)]
pub struct Procs {
    by_pid: HashMap<u32, Proc>,
    children: HashMap<u32, Vec<u32>>,
    /// Seconds since the look before; `None` for the first one, which cannot tell how busy
    /// anything is.
    pub interval: Option<f64>,
    /// The user this program runs as.
    pub user: Option<u32>,
    /// For tests: what `about` answers instead of reading `/proc`.
    told: Option<HashMap<u32, About>>,
}

impl Procs {
    pub fn all(&self) -> impl Iterator<Item = &Proc> {
        self.by_pid.values()
    }

    pub fn get(&self, pid: u32) -> Option<&Proc> {
        self.by_pid.get(&pid)
    }

    pub fn children(&self, pid: u32) -> impl Iterator<Item = &Proc> {
        let pids = self.children.get(&pid).map_or(&[][..], Vec::as_slice);
        pids.iter().filter_map(|pid| self.by_pid.get(pid))
    }

    /// The process and everything it started that is still running.
    pub fn tree(&self, pid: u32) -> Vec<&Proc> {
        let mut found = Vec::new();
        let mut seen = HashSet::new();
        let mut todo = vec![pid];
        while let Some(pid) = todo.pop() {
            if !seen.insert(pid) {
                continue;
            }
            if let Some(proc) = self.by_pid.get(&pid) {
                found.push(proc);
                todo.extend(self.children.get(&pid).into_iter().flatten());
            }
        }
        found
    }

    /// The programs above `pid`, nearest first.
    pub fn ancestors(&self, pid: u32) -> impl Iterator<Item = &Proc> {
        let mut seen = HashSet::from([pid]);
        let mut next = self.by_pid.get(&pid).map(|proc| proc.parent);
        std::iter::from_fn(move || {
            let pid = next?;
            if !seen.insert(pid) {
                next = None;
                return None;
            }
            let proc = self.by_pid.get(&pid)?;
            next = Some(proc.parent);
            Some(proc)
        })
    }

    pub fn about(&self, pid: u32) -> About {
        match &self.told {
            Some(told) => told.get(&pid).cloned().unwrap_or_default(),
            None => read_about(pid),
        }
    }

    /// The processes in control group `cgroup`, as `About::cgroup` names it.
    pub fn group(&self, cgroup: &str) -> Vec<u32> {
        match &self.told {
            Some(told) => told
                .iter()
                .filter(|(_, about)| about.cgroup == cgroup)
                .map(|(pid, _)| *pid)
                .collect(),
            None => fs::read_to_string(format!("/sys/fs/cgroup{cgroup}/cgroup.procs"))
                .unwrap_or_default()
                .lines()
                .filter_map(|pid| pid.parse().ok())
                .collect(),
        }
    }

    #[cfg(test)]
    pub fn told(procs: Vec<(u32, u32, &str, bool, About)>) -> Self {
        let mut look = Self {
            interval: Some(5.0),
            user: Some(1000),
            told: Some(HashMap::new()),
            ..Self::default()
        };
        for (pid, parent, name, has_terminal, about) in procs {
            look.children.entry(parent).or_default().push(pid);
            look.told.as_mut().unwrap().insert(pid, about);
            let proc = Proc {
                pid,
                parent,
                name: name.to_owned(),
                has_terminal,
                memory_kib: 100 * 1024,
                cpu_ticks: 0,
                started: 0,
                cpu_total: 0,
            };
            look.by_pid.insert(pid, proc);
        }
        look
    }
}

/// Looks at the kernel's own threads again only this often: they are two thirds of
/// everything in the table and never what this program looks for.
const KERNEL_EVERY: u32 = 30;

/// Remembers the look before, so that each new one can say how busy every process was.
#[derive(Default)]
pub struct Scanner {
    /// Per pid: when it started and how much processor time it had used.
    before: HashMap<u32, (u64, u64)>,
    at: Option<Instant>,
    /// The kernel's threads, which are skipped. Forgotten now and then, because a number
    /// that is free again may be given to a program.
    kernel: HashSet<u32>,
    looks: u32,
}

impl Scanner {
    pub fn look(&mut self) -> Procs {
        let now = Instant::now();
        let page_kib = page_kib();
        let mut look = Procs {
            interval: self.at.map(|at| now.duration_since(at).as_secs_f64()),
            user: fs::metadata("/proc/self").ok().map(|about| about.uid()),
            ..Procs::default()
        };
        if self.looks.is_multiple_of(KERNEL_EVERY) {
            self.kernel.clear();
        }
        self.looks += 1;
        let entries = fs::read_dir("/proc").into_iter().flatten().flatten();
        for pid in entries.filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok()) {
            if self.kernel.contains(&pid) {
                continue;
            }
            // A process can end between the listing and the read: it is simply not there.
            let Some(mut proc) = fs::read_to_string(format!("/proc/{pid}/stat"))
                .ok()
                .and_then(|stat| parse(&stat))
            else {
                continue;
            };
            // Process 2 is the parent of every kernel thread.
            if pid == 2 || proc.parent == 2 {
                self.kernel.insert(pid);
                continue;
            }
            proc.memory_kib *= page_kib;
            // All the time of a process that is new since the last look was used since then.
            let used_before = match self.before.get(&pid) {
                Some(&(started, total)) if started == proc.started => total,
                _ => 0,
            };
            proc.cpu_ticks = proc.cpu_total.saturating_sub(used_before);
            look.children.entry(proc.parent).or_default().push(pid);
            look.by_pid.insert(pid, proc);
        }
        self.before = look
            .by_pid
            .values()
            .map(|proc| (proc.pid, (proc.started, proc.cpu_total)))
            .collect();
        self.at = Some(now);
        look
    }
}

/// How many clock ticks make a second.
pub fn ticks_per_second() -> u64 {
    sysconf(libc::_SC_CLK_TCK)
}

fn sysconf(name: libc::c_int) -> u64 {
    // SAFETY: sysconf only reads a number from the C library; it takes no pointers.
    let value = unsafe { libc::sysconf(name) };
    u64::try_from(value).ok().filter(|value| *value > 0).unwrap_or(1)
}

/// How much memory this PC has and how much of it is in use, in MiB: `(in use, all)`. In
/// use is what a program could not get if it asked now. What the system holds only to be
/// faster (files it has read before) is not in use: it gives that up when asked.
pub fn memory() -> Option<(u64, u64)> {
    parse_memory(&fs::read_to_string("/proc/meminfo").ok()?)
}

/// Lines of "MemTotal:       31727008 kB".
fn parse_memory(meminfo: &str) -> Option<(u64, u64)> {
    let kib = |name: &str| {
        let rest = meminfo
            .lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))?;
        rest.split_whitespace().next()?.parse::<u64>().ok()
    };
    let (all, available) = (kib("MemTotal")?, kib("MemAvailable")?);
    Some((all.saturating_sub(available) >> 10, all >> 10))
}

/// Processor time spent working and in all since boot, in clock ticks, for all processors:
/// `(working, all)`. How busy the processor was between two readings is the share of the
/// time between them that it worked.
pub fn processor() -> Option<(u64, u64)> {
    parse_processor(&fs::read_to_string("/proc/stat").ok()?)
}

/// The first line of `/proc/stat`: "cpu  user nice system idle iowait irq softirq steal …".
/// Waiting for a disk is not working. The fields after `steal` are already counted in `user`.
fn parse_processor(stat: &str) -> Option<(u64, u64)> {
    let line = stat.lines().next()?.strip_prefix("cpu ")?;
    let ticks: Vec<u64> = line
        .split_whitespace()
        .take(8)
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    let all: u64 = ticks.iter().sum();
    let resting = ticks.get(3)? + ticks.get(4)?;
    Some((all - resting, all))
}

/// When process `pid` started, in clock ticks since boot; `None` when there is no such process.
pub fn started(pid: u32) -> Option<u64> {
    read(pid).map(|proc| proc.started)
}

/// Whether process `pid`, which started at `started`, still runs and is what its terminal
/// shows: its group is the one that what is typed there goes to.
pub fn in_front(pid: u32, started: u64) -> bool {
    fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| shown(&stat, started))
}

/// One line of `/proc/<pid>/stat`, "pid (name) state parent group session terminal front …":
/// the process started at `started`, has a terminal, and its group is the terminal's `front`.
fn shown(stat: &str, started: u64) -> bool {
    let Some((_, tail)) = stat.rsplit_once(')') else {
        return false;
    };
    // `fields[0]` is the third field of the line, as in `parse`.
    let fields: Vec<&str> = tail.split_whitespace().collect();
    let field = |n: usize| fields.get(n - 3).copied();
    let (group, terminal, front) = (field(5), field(7), field(8));
    field(22).and_then(|at| at.parse().ok()) == Some(started)
        && terminal.is_some_and(|terminal| terminal != "0")
        && group.is_some()
        && group == front
}

/// What `/proc/<pid>/stat` says about one process; its `memory_kib` is still in pages there.
pub fn read(pid: u32) -> Option<Proc> {
    parse(&fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

/// How many KiB make a page of memory.
pub fn page_kib() -> u64 {
    sysconf(libc::_SC_PAGESIZE) / 1024
}

/// How process `pid` was started, its words joined by spaces; `None` for the kernel's own.
pub fn command_line(pid: u32) -> Option<String> {
    let words = command(pid);
    (!words.is_empty()).then(|| words.join(" "))
}

/// The words process `pid` was started with; none for one that has ended or for the kernel's own.
pub fn command(pid: u32) -> Vec<String> {
    words(&fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default())
}

/// What the variable `name` was when process `pid` was started. Only the user's own processes
/// tell.
pub fn variable(pid: u32, name: &str) -> Option<String> {
    let environment = fs::read(format!("/proc/{pid}/environ")).ok()?;
    words(&environment)
        .iter()
        .find_map(|variable| Some(variable.strip_prefix(name)?.strip_prefix('=')?.to_owned()))
}

/// Whether process `pid` runs as the user this program runs as.
pub fn ours(pid: u32) -> bool {
    let owner = |process: &str| fs::metadata(format!("/proc/{process}")).map(|about| about.uid());
    owner(&pid.to_string()).is_ok_and(|uid| owner("self").is_ok_and(|own| own == uid))
}

/// Process `pid` and every process under it, `pid` first. Each thread of a program can start
/// processes and the kernel lists a thread's own, so every thread's are read.
pub fn family(pid: u32) -> Vec<u32> {
    let mut found = vec![pid];
    let mut next = 0;
    while let Some(&parent) = found.get(next) {
        next += 1;
        let threads = fs::read_dir(format!("/proc/{parent}/task"))
            .into_iter()
            .flatten()
            .flatten();
        let children: Vec<u32> = threads
            .filter_map(|thread| fs::read_to_string(thread.path().join("children")).ok())
            .flat_map(|list| {
                list.split_whitespace()
                    .filter_map(|pid| pid.parse().ok())
                    .collect::<Vec<u32>>()
            })
            .collect();
        for child in children {
            if !found.contains(&child) {
                found.push(child);
            }
        }
    }
    found
}

/// Where the processes `pids` wait for connections, the lowest port first: the address a
/// program that listens on every address (`0.0.0.0`) is reached at from this PC. Only the user's
/// own processes tell which sockets they hold.
pub fn listening(pids: &[u32]) -> Vec<SocketAddr> {
    let fds = pids
        .iter()
        .flat_map(|pid| fs::read_dir(format!("/proc/{pid}/fd")).into_iter().flatten().flatten());
    let sockets: HashSet<u64> = fds
        .filter_map(|fd| {
            let link = fs::read_link(fd.path()).ok()?;
            link.to_str()?.strip_prefix("socket:[")?.strip_suffix(']')?.parse().ok()
        })
        .collect();
    if sockets.is_empty() {
        return Vec::new();
    }
    let mut found: Vec<SocketAddr> = ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .flat_map(|table| parse_listening(&fs::read_to_string(table).unwrap_or_default(), &sockets))
        .collect();
    found.sort_by_key(|address| (address.port(), address.is_ipv6()));
    found.dedup_by_key(|address| address.port());
    found
}

/// The lines of `/proc/net/tcp` or `tcp6` that are one of `sockets` and listen (state `0A`):
/// "sl local_address rem_address st … uid timeout inode", an address being the IP as the
/// kernel keeps it in memory, in hexadecimal, a colon and the port.
fn parse_listening(table: &str, sockets: &HashSet<u64>) -> Vec<SocketAddr> {
    table
        .lines()
        .skip(1)
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let (local, state, inode) = (fields.get(1)?, fields.get(3)?, fields.get(9)?.parse().ok()?);
            if *state != "0A" || !sockets.contains(&inode) {
                return None;
            }
            let (ip, port) = local.split_once(':')?;
            let port = u16::from_str_radix(port, 16).ok()?;
            // Each group of four bytes as the processor keeps a number: last byte first here.
            let mut bytes = Vec::with_capacity(16);
            for group in 0..ip.len() / 8 {
                let word = u32::from_str_radix(ip.get(group * 8..group * 8 + 8)?, 16).ok()?;
                bytes.extend(word.to_le_bytes());
            }
            let ip = match bytes.len() {
                4 => IpAddr::from(<[u8; 4]>::try_from(bytes).ok()?),
                16 => IpAddr::from(<[u8; 16]>::try_from(bytes).ok()?),
                _ => return None,
            };
            let ip = match ip {
                IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
                ip => ip,
            };
            Some(SocketAddr::new(ip, port))
        })
        .collect()
}

/// The words of a file of `/proc` that keeps them apart with NUL bytes.
fn words(bytes: &[u8]) -> Vec<String> {
    let parts = bytes.split(|byte| *byte == 0).filter(|part| !part.is_empty());
    parts.map(|part| String::from_utf8_lossy(part).into_owned()).collect()
}

/// One line of `/proc/<pid>/stat`: "pid (name) state parent group session terminal …".
fn parse(stat: &str) -> Option<Proc> {
    // The name may itself hold spaces and brackets, so it ends at the last bracket.
    let (head, tail) = stat.rsplit_once(')')?;
    let (pid, name) = head.split_once(" (")?;
    let fields: Vec<&str> = tail.split_whitespace().collect();
    // `fields[0]` is the third field of the line, so field N of proc(5) is `fields[N - 3]`.
    let field = |n: usize| fields.get(n - 3)?.parse::<u64>().ok();
    Some(Proc {
        pid: pid.parse().ok()?,
        parent: field(4)? as u32,
        name: name.to_owned(),
        has_terminal: fields.get(7 - 3)? != &"0",
        memory_kib: field(24)?,
        cpu_ticks: 0,
        started: field(22)?,
        cpu_total: field(14)? + field(15)?,
    })
}

fn read_about(pid: u32) -> About {
    let read = |file: &str| fs::read(format!("/proc/{pid}/{file}")).unwrap_or_default();
    let pane = words(&read("environ"))
        .iter()
        .find_map(|variable| variable.strip_prefix("TERN_PANE=")?.parse().ok());
    About {
        command: words(&read("cmdline")),
        // "0::/system.slice/ollama.service": the path after the last colon.
        cgroup: String::from_utf8_lossy(&read("cgroup"))
            .lines()
            .last()
            .and_then(|line| line.rsplit(':').next())
            .unwrap_or("")
            .to_owned(),
        pane,
        folder: fs::read_link(format!("/proc/{pid}/cwd"))
            .ok()
            .map(|path| path.to_string_lossy().into_owned()),
        uid: fs::metadata(format!("/proc/{pid}")).ok().map(|about| about.uid()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_with_spaces_and_brackets_is_read_whole() {
        let stat = "501186 (node (Main) Thread) S 501120 501120 501120 34816 0 0 0 0 0 0 250 30 0 0 20 0 11 0 5025000 1200000 23000 18446744073709551615 0 0";
        let proc = parse(stat).unwrap();
        assert_eq!(
            (proc.pid, proc.parent, proc.name.as_str()),
            (501186, 501120, "node (Main) Thread")
        );
        assert!(proc.has_terminal);
        assert_eq!((proc.cpu_total, proc.started, proc.memory_kib), (280, 5025000, 23000));
    }

    #[test]
    fn memory_in_use_is_what_no_program_could_get() {
        let meminfo = "\
MemTotal:       31727008 kB
MemFree:         5143612 kB
MemAvailable:   20356992 kB
Buffers:             172 kB
Cached:         11798736 kB
";
        // The 11 GB of cached files are not in use: programs get them when they ask.
        assert_eq!(parse_memory(meminfo), Some((11103, 30983)));
        assert_eq!(parse_memory("MemTotal:       31727008 kB\n"), None);
    }

    #[test]
    fn the_tree_and_the_ancestors_follow_the_parent_links() {
        let look = Procs::told(vec![
            (10, 1, "tern", false, About::default()),
            (20, 10, "omp", true, About::default()),
            (30, 20, "python3", false, About::default()),
            (40, 30, "cargo", false, About::default()),
            (50, 1, "ollama", false, About::default()),
        ]);
        let mut tree: Vec<u32> = look.tree(20).iter().map(|proc| proc.pid).collect();
        tree.sort_unstable();
        assert_eq!(tree, [20, 30, 40]);
        assert_eq!(
            look.ancestors(40).map(|proc| proc.pid).collect::<Vec<_>>(),
            [30, 20, 10]
        );

        let cyclic = Procs::told(vec![
            (10, 20, "a", false, About::default()),
            (20, 10, "b", false, About::default()),
        ]);
        let mut cycle_tree: Vec<u32> = cyclic.tree(10).iter().map(|proc| proc.pid).collect();
        cycle_tree.sort_unstable();
        assert_eq!(cycle_tree, [10, 20]);
        assert_eq!(cyclic.ancestors(10).map(|proc| proc.pid).collect::<Vec<_>>(), [20]);
    }

    #[test]
    fn the_processor_works_when_it_is_neither_idle_nor_waiting_for_a_disk() {
        let stat = "cpu  100 10 50 800 40 0 0 0 7 0\ncpu0 50 5 25 400 20 0 0 0 0 0\n";
        assert_eq!(parse_processor(stat), Some((160, 1000)));
        assert_eq!(parse_processor("intr 5 6 7\n"), None);
    }

    #[test]
    fn the_addresses_a_program_listens_on_are_read_from_the_kernels_table() {
        // As this PC's kernel prints them.
        let tcp = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 3500007F:0035 00000000:0000 0A 00000000:00000000 00:00000000 00000000   974        0 12631 1 0000000000000000 100 0 0 10 5
   2: 0100007F:193F 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 110818 1 0000000000000000 100 0 0 10 0
   3: 00000000:2EE0 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 220 1 0000000000000000 100 0 0 10 0
   4: 0100007F:A1B2 0100007F:2EE0 01 00000000:00000000 00:00000000 00000000  1000        0 221 1 0000000000000000 100 0 0 10 0
";
        let tcp6 = "\
  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000000000000000000000000000:14EB 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000   974        0 12624 1 0000000000000000 100 0 0 10 5
   2: 00000000000000000000000001000000:2ED3 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 23341 1 0000000000000000 100 0 0 10 0
";
        let mine: HashSet<u64> = [110818, 220, 221, 23341].into();
        let address = |text: &str| text.parse::<SocketAddr>().unwrap();
        // Another's socket is left out, and so is one that is connected rather than listening.
        // One that listens on every address is reached at this PC's own.
        assert_eq!(
            parse_listening(tcp, &mine),
            [address("127.0.0.1:6463"), address("127.0.0.1:12000")]
        );
        assert_eq!(parse_listening(tcp6, &mine), [address("[::1]:11987")]);
    }

    /// As this PC's kernel printed them on 2026-12-06 for two OMP sessions in Tern: one in the
    /// group of the shell that started it, one in a group of its own.
    #[test]
    fn a_program_is_in_front_while_its_terminal_types_to_its_group() {
        let in_shells_group = "18058 (omp) S 18034 18034 18034 34820 18034 4194560 411622 33946 399086 38 18228 1270 119 6 20 0 72 0 78244754 12493545472 19085 18446744073709551615";
        let own_group = "18109 (omp) S 18014 18109 18014 34817 18109 4194560 4516460 8070888 723547 9338 29483 1974 28709 11006 20 0 75 0 78244757 13655486464 26472 18446744073709551615";
        assert!(shown(in_shells_group, 78244754));
        assert!(shown(own_group, 78244757));
        // Another program that was given the number since.
        assert!(!shown(in_shells_group, 78244753));
        // Stopped, or put in the background: the shell is in front again.
        let behind = own_group.replace(" 34817 18109 ", " 34817 18014 ");
        assert!(!shown(&behind, 78244757));
        // No terminal at all.
        let detached = "31357 (omp) S 19024 31357 31357 0 -1 4194560 1 0 0 0 1 1 0 0 20 0 9 0 80000000 1000 10 18446744073709551615";
        assert!(!shown(detached, 80000000));
    }
}
