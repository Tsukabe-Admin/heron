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
- **Studio.** The same agents as little pixel people at desks in an office.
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
| ![Graphs and dials for this PC](screenshots/this-pc.png) | ![Agents at desks in the pixel-art studio](screenshots/studio.png) |

The pictures are drawn from made-up agents and containers.

## Set it up

### What it needs

- **Linux with a Wayland desktop.** Heron is built for niri and Hyprland and has no X11 support.
- **A graphics driver with Vulkan.** The window is drawn with Vulkan only.
- **Rust** to build it ([rustup.rs](https://rustup.rs)) and a C compiler (`gcc`).
- **NVIDIA cards only, for graphics card readings.** They come from `nvidia-smi`. With another
  card, or none, the rest works and the window says why the cards are missing.

Everything else is optional: Heron shows what is there. A tab says quietly when Docker, Incus,
Tern or `nvidia-smi` is not installed, and an agent or model runtime that is not there just has
no card.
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

This builds Heron (a few minutes the first time), puts `heron` in `~/.cargo/bin`, adds "Heron" to
your application launcher, and starts a small timer that notes how busy the PC is each minute for
the longer graphs. No `sudo`. Run `./install.sh` again after pulling new code.

Start it from the launcher, or run `heron`. `heron --json` prints what it sees without opening a
window.

### Add sandboxes for agents (optional)

The sandbox setup script is written for **Arch Linux**: it installs Incus with `pacman`, keeps
Incus's data in a **Btrfs** subvolume, and fences the sandboxes off with **UFW** firewall rules.
On another system, read `setup-incus.sh` first and do its steps your own way.

```sh
sudo bash ./setup-incus.sh      # once; then log out and back in
./install.sh --sandboxes
```

Then give your agent the server. For Claude Code:

```sh
claude mcp add --scope user sandbox -- ~/.cargo/bin/heron-server
```

For another agent, add an MCP server of type `stdio` whose command is
`~/.cargo/bin/heron-server`. Allow its calls a long timeout (about an hour): a command can run
that long, and some calls wait while you answer in Heron's window.

### Take it away

```sh
./uninstall.sh               # the programs, timers and launcher entry; keeps your settings
./uninstall.sh --everything  # also ~/.config/heron, ~/.local/state/heron and ~/.cache/heron
```

It prints what `setup-incus.sh` left on the PC and how to remove that.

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
