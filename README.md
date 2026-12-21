# Heron

One window that shows everything on your Linux PC that runs AI or is run by one: coding agents,
the programs that hold language models, Docker containers, Incus sandboxes and virtual machines,
and how busy the processor, memory and NVIDIA graphics cards are. When an agent stops to ask you
something, Heron turns its card yellow and tells your desktop.

![Heron's wall: agents at work, one asking a question at the top](screenshots/wall-day.png)

## What you get

- **The wall.** A card for each agent (OMP, Claude Code, Codex, OpenCode, Antigravity), coloured
  by what it is doing: green at work, yellow asks you, pink waits for you, teal runs. Questions go
  to the top. Press `n` (or Alt+N anywhere in the window) to jump to the next agent that needs
  you.
- **Give an agent a task.** Start OMP, Claude Code, Codex or OpenCode in a folder from the
  window, then follow and answer it there.
- **Containers and VMs.** Docker containers and Incus machines, with what each may use. Change
  what a sandbox or container may use; pause, stop or snapshot a sandbox; open a shell in a
  running Incus machine.
- **This PC.** Live graphs and dials for the processor, memory and each graphics card, with 5
  minutes to 7 days of history, and which model runtimes (Ollama, llama.cpp, llama-swap, LM
  Studio, vLLM) hold which models.
- **History.** Every past OMP, Claude Code and Antigravity session, searchable, with what it cost
  in tokens. Pick one up again in a terminal.
- **Studio.** The same agents as clay mascots at desks, one for each agent (crabs, a whale, a
  llama and more), in a room that fills the window.
- **Sandboxes for agents (optional).** `heron-server` is an MCP server (the way AI agents are
  given extra tools) that hands an agent throwaway Incus machines to run code in, with no network,
  only the web sites you allow, or, after asking you, the whole internet. A container sandbox
  (`debian-13`) shares this PC's kernel. Its network is set up from outside before it starts, and
  nothing in it may configure a network or make one of its own, which could hold up this PC's own
  network settings for minutes: ping, tcpdump, arping, VPN clients and Docker do not work there,
  and Chromium needs `--no-sandbox`. For those, and for code you do not trust at all, use the
  virtual machine, `debian-13-vm`. One small way remains for every sandbox, container or virtual
  machine: joining multicast groups adds entries to a table of this PC's bridge (at 4,096 the
  kernel turns that bridge's multicast snooping off). A sandbox with only the sites you allow,
  Linux or Windows, trusts a certificate authority Heron makes for that alone (in
  `~/.local/state/heron/site-filter`, never added to this PC's own list), so that Heron reads
  each https:// request and lets it reach only the site it was opened for. One made before Heron
  did so is made to trust it at an agent's next call on it; a tool that trusts only certificates
  it carries itself fails there.

| Dark mode | A sandbox asks to reach a web site |
| --- | --- |
| ![The wall in dark mode](screenshots/wall-night.png) | ![A sandbox's view with its question](screenshots/sandbox-asks.png) |
| **This PC** | **Studio** |
| ![Graphs and dials for this PC](screenshots/this-pc.png) | ![Agents at their desks in Heron Studio](screenshots/studio.png) |

The pictures are drawn from made-up agents and containers.

## Set it up

Heron is two programs, the window (`heron`) and the sandbox server (`heron-server`). Each works
without the other. Choose what you want:

| You want | Install it with | It needs |
| --- | --- | --- |
| **The window**: agents, containers, this PC, History and Studio | `./install.sh` | A Wayland desktop with Vulkan |
| **The window and sandboxes for agents** | `sudo bash ./setup-incus.sh` once, then `./install.sh --sandboxes` | That, and Incus |
| **Only the sandboxes**, without the window | `sudo bash ./setup-incus.sh` once, then `./install.sh --sandboxes-only` | Incus, and no desktop at all |

All three are built from this one repository, and the sections below take them in that order.

### What it needs

- **Linux with a systemd user session.** `install.sh` sets up its timers and services with
  `systemctl --user`.
- **Rust 1.90 or newer** to build it ([rustup.rs](https://rustup.rs)) and a C compiler (`gcc`).
- **For the window, a Wayland desktop.** Heron is built for niri and Hyprland and has no X11
  support.
- **For the window, a graphics driver with Vulkan.** The window is drawn with Vulkan only.
- **NVIDIA cards only, for graphics card readings.** They come from `nvidia-smi`. With another
  card, or none, the rest works and the window says why the cards are missing.

Everything else is optional: Heron shows what is there. A tab says quietly when Docker, Incus,
Tern or `nvidia-smi` is not installed, and an agent or model runtime that is not there just has
no card. Desktop notices need `notify-send` (from libnotify). Sandboxes for agents need Incus,
set up by a script written for Arch-family systems with Btrfs and UFW (see below).
Without Tern, "Open a shell" and History's "Resume in a terminal" use your desktop's terminal:
the one `xdg-terminal-exec` or `$TERMINAL` names, else the first installed of kitty, foot,
alacritty, wezterm, ghostty, gnome-terminal, konsole, xfce4-terminal and xterm.

Codex started from Heron runs on one of your **Ollama** models (one that can call tools), not on
OpenAI's, so it needs Ollama.

### Install the window

```sh
git clone https://github.com/Tsukabe-Admin/heron.git
cd heron
./install.sh
```

This builds Heron (a few minutes the first time), puts `heron` in `~/.cargo/bin` (or in the `bin`
folder of `$CARGO_INSTALL_ROOT` or `$CARGO_HOME`, when you set one), adds "Heron" to
your application launcher, and starts a small timer that notes how busy the PC is each minute for
the longer graphs. No `sudo`. Run `./install.sh` again after pulling new code.

Start it from the launcher, or run `heron`. `heron --json` prints what it sees without opening a
window.

### Add sandboxes for agents (optional)

The sandbox setup script is written for **Arch Linux and the systems built on it**: it installs
Incus with `pacman`, keeps Incus's data in a **Btrfs** subvolume, and fences the sandboxes off
with **UFW** firewall rules. It checks for these first and stops, with nothing changed, when one
is missing. On another system, read `setup-incus.sh` first and do its steps your own way.

```sh
sudo bash ./setup-incus.sh      # once; then restart the PC
./install.sh --sandboxes
```

Restart rather than log out and in: the services Heron runs as you keep the groups they started
with, and they outlive a logout while any session of yours stays open.

Virtual-machine sandboxes need KVM (`/dev/kvm`): virtualization turned on in the firmware, or
nested virtualization when the PC is itself a virtual machine. Without it the setup skips its
virtual-machine test, and only container sandboxes work.

Before it changes anything, `setup-incus.sh` lists what this run will change on your PC, read
from the PC itself, and waits for Enter. Without a terminal it stops instead; to agree ahead,
run `sudo HERON_YES=1 bash ./setup-incus.sh`. Only what applies is listed. All of it is:

- the Btrfs subvolume `/var/lib/incus`, and the packages `incus`, `lvm2`, `cdrtools` and `jq`;
- sub-user and sub-group IDs for root (so that root in a container is nobody on this PC), and
  you in the group `incus-admin`, which controls Incus and so is as powerful as root;
- with Docker: `"ip-forward-no-drop": true` in `/etc/docker/daemon.json`, and a restart of
  Docker, which stops its running containers (those without a restart policy stay stopped);
- a restart of Incus when its daemon is older than its program, which stops and starts again
  every running Incus machine;
- on a new Incus: a storage pool in a sparse 200 GiB file (it takes space only as it fills), the
  bridge `incusbr0` and the default profile;
- on `incusbr0`, for your own Incus machines on it too: IPv6 turned off; the ACL `no-private` (a
  list of firewall rules Incus applies) added to its ACLs, so no machine there reaches a private
  address such as the LAN, Docker or Tailscale, or anything over IPv6, while traffic no ACL names
  passes; and port isolation in the default profile, so the machines using it cannot reach each
  other;
- a second bridge `heronbr1` with the ACL `heron-sites`, UFW rules for both bridges, and the
  system service `heron-redirect` with an nftables table of its own;
- test machines made from Debian 13 images and deleted again: `smoke-ct`, `smoke-vm` (with KVM
  only), `smoke-sites` and `smoke-web`.

`./uninstall.sh` prints the commands that undo these.

Then give your agent the server. For Claude Code:

```sh
claude mcp add --scope user sandbox -- ~/.cargo/bin/heron-server
```

For another agent, add an MCP server of type `stdio` whose command is
`~/.cargo/bin/heron-server` (or the path `./install.sh --sandboxes` printed). Allow its calls a
long timeout (about an hour): a command can run that long, and some calls wait while you answer
in Heron's window.

### Only the sandboxes, without the window

```sh
sudo bash ./setup-incus.sh      # once; then restart the PC
./install.sh --sandboxes-only
```

This builds and installs `heron-server` alone, with its timer and site filter: under half of
the packages the window needs, none of them for graphics, so it suits a PC without a desktop.
Give your agent the server as above. `./install.sh` again later updates just the server;
`./install.sh --sandboxes` adds the window.

**Decide ahead what would be asked.** Heron's window is where a question is shown and answered.
Without it, a call that a rule says to `"ask"` about makes the agent wait 10 minutes and is then
refused. By default three things ask: a sandbox with the whole internet (`internet`), a new
sandbox that names a site not on your list (`new_sites`), and an agent using a sandbox another
one made (`made_by_another`, in the `[sandboxes]` table at the end of the rules file, which is
commented out: take the leading `#` off the `[sandboxes]` and `made_by_another` lines). Write
the rules out once, unless the file is there already, and set each of the three to `"allow"`
or `"deny"`. Set `blocked` to `"deny"`, the only other value it takes: a running sandbox that
tries a site it was not given is blocked at once either way, and `"ask"` only adds a question
that nothing can answer.

```sh
mkdir -p ~/.config/heron
[ -e ~/.config/heron/rules.toml ] || cp core/src/rules.default.toml ~/.config/heron/rules.toml
```

The server reads that file again whenever it changes; there is nothing to restart.

### Limits you should know

- **Without the window, nothing shows a question.** A call that a rule says to ask about is
  refused after its wait. "Only the sandboxes" above says which rules to set.
- **Snapshots take disk space that no limit counts.** A sandbox may have 5 snapshots (set by
  `max_per_sandbox` under `[snapshots]` in `config.toml`), but the space they keep counts toward
  no limit, so an agent that rewrites its disk between snapshots can fill the storage pool all
  sandboxes share.
- **Any program running as you can answer a sandbox's question.** The answer is not tied to
  Heron's window; such a program could already change Heron's settings in `~/.config/heron`.
- **Giving an agent its own copy of a project runs that project's git hooks.** The copy is made
  with `git worktree add`, as your own git would make it, so a `post-checkout` hook or a filter
  set in the project's `.git/config` runs as you. Start agents only in projects whose `.git`
  folder you trust, as you would before running `git checkout` there yourself.

Found a way around a sandbox's fence or the site filter? [SECURITY.md](SECURITY.md) says how to
report it.

### Take it away

```sh
./uninstall.sh               # the programs, timers and launcher entry; keeps your settings
./uninstall.sh --everything  # also ~/.config/heron, ~/.local/state/heron and ~/.cache/heron
```

It prints what `setup-incus.sh` left on the PC, as the commands that remove it, in an order that
works. It runs none of them: your own Incus machines, Docker and firewall may rely on some of it.

Agents' copies of your projects, in `~/.local/share/heron/copies`, are never deleted: they may
hold work you have not brought in. While any is there, `--everything` keeps Heron's records of
them, and both print how to remove each copy with `git worktree unlock` and `git worktree
remove`. git refuses to remove a copy with changes not committed; files your project ignores
go with the copy, so look first if the agent may have left something there.

## Make it yours

- **Light or dark:** the switch at the bottom right. Heron remembers it in `~/.config/heron/look`.
- **Notifications and keeping the PC awake:** "Notify me" and "Keep awake" at the bottom. Both
  start on; what you turn off is remembered.
- **Your terminal:** set `TERMINAL` (for example `TERMINAL=foot`) when you have no Tern.
- **Sandbox limits and templates:** `config.toml`, then `./install.sh` again. It sets how many
  sandboxes may run and how much processor, memory and disk they may use together, when an
  unused one is stopped, and which machines an agent may ask for.

## What's inside

| Folder | What it is |
| --- | --- |
| `dashboard/` | The window, `heron`, built with [Iced](https://iced.rs). `dashboard/LOOK.md` describes how it should look. |
| `server/` | `heron-server`: the MCP server for sandboxes, the timer that deletes old ones, and the site filter. |
| `core/` | What both share: settings, talking to Incus, and the log of what agents did in sandboxes. |
| `systemd/` | The user timers and services that `install.sh` installs. |
| `windows/` | Building the Windows 11 sandbox image. |
| `config.toml` | Sandbox limits and templates. |

Run the tests with `cargo test`.

## If it misbehaves

- **The window does not open:** Heron needs Vulkan and a Wayland session. Check that
  `vulkaninfo --summary` lists your card and that `echo $WAYLAND_DISPLAY` prints a name.
- **No graphics cards on This PC:** only NVIDIA cards are read, through `nvidia-smi`.
- **A tab says "Docker did not answer" or "Incus did not answer":** the reason follows. For
  "permission denied", add yourself to its group (`docker`, `incus-admin`) and log in again.
- **"no terminal was found to open it in":** install a terminal or set `TERMINAL`.
- **Known advisory:** `cargo audit` reports
  [RUSTSEC-2026-0253](https://rustsec.org/advisories/RUSTSEC-2026-0253.html) for `lru` 0.16.4,
  which Iced 0.14 uses to cache text. It is marked unsound, not a vulnerability, and is fixed in
  `lru` 0.18.2; Heron will take it with the next Iced release.

## License

Heron is free software under the [GNU General Public License, version 3 or later](LICENSE). The
fonts in `dashboard/assets/fonts/` keep their own SIL Open Font License, beside each font.
