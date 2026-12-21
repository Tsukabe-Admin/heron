#!/usr/bin/env bash
# Builds and installs Heron for this user. No sudo.
#
#   ./install.sh              the window: `heron`, "Heron" in the application launcher, and a
#                             timer that writes down each minute how busy this PC was while the
#                             window is closed (for the panel's longer spans; 60 ms a minute)
#   ./install.sh --sandboxes  also the sandbox server `heron-server`, which gives AI agents
#                             throwaway Incus machines; the timer that deletes those past their
#                             time; and Heron's site filter, the only way out of a sites-only
#                             sandbox. They need Incus, prepared once by `sudo bash setup-incus.sh`.
#   ./install.sh --sandboxes-only
#                             the sandbox server and its timer and site filter, without the
#                             window: nothing of it needs a desktop. Nothing then shows an
#                             agent's question, so set the rules that say "ask" (see the end
#                             of this script's output).
#
# Run it again after changing the code or config.toml: without an option it updates what is
# installed, be that the window, the sandbox server or both.
# ./uninstall.sh takes it all away again.
set -euo pipefail
# Where `cargo install` puts the programs, found as cargo finds it (a relative one from here), and
# passed to it with --root so that its own config's install.root cannot send them elsewhere.
root=$(realpath -ms -- "${CARGO_INSTALL_ROOT:-${CARGO_HOME:-$HOME/.cargo}}")
bin=$root/bin
cd "$(dirname "$0")"

# Units go where systemd's user manager reads them, under its own XDG_CONFIG_HOME: one set only in
# this shell (in ~/.bashrc, say) does not reach it. Asked of the manager; without an answer, as
# this shell would have it.
shell_units=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user
units=$shell_units
manager_paths=" $(systemctl --user show --property=UnitPath --value 2>/dev/null) " || manager_paths=
for dir in "$shell_units" "$HOME/.config/systemd/user"; do
  if [[ $manager_paths == *" $dir "* ]]; then
    units=$dir
    break
  fi
done
data=${XDG_DATA_HOME:-$HOME/.local/share}

window=true
sandboxes=false
case "${1:-}" in
  --sandboxes) sandboxes=true ;;
  --sandboxes-only) sandboxes=true window=false ;;
  "")
    # An install before the units went where the manager reads them put them in this shell's place.
    if [[ -e "$units/heron-reap.timer" || -e "$shell_units/heron-reap.timer" ]]; then
      sandboxes=true
      # The sandbox server alone was installed: the window's launcher entry is not there.
      [[ -e "$data/applications/heron.desktop" ]] || window=false
    fi
    ;;
  *) awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "$0"; exit 2 ;;
esac

command -v cargo >/dev/null || {
  echo "Heron is built with Rust's cargo, which is not on this PC: see https://rustup.rs" >&2
  exit 1
}

# systemd refuses a program whose path holds a quote, a backslash or a control character.
case $bin in
  *[\"\'\\[:cntrl:]]*)
    echo "systemd cannot run programs from $bin: its path holds a quote, a backslash or a control character. Set CARGO_INSTALL_ROOT to another folder." >&2
    exit 1
    ;;
esac

# A unit as systemd takes the program's path in ExecStart: in double quotes, for spaces, and with
# `%`, which starts one of systemd's specifiers, written `%%`.
unit_bin=${bin//"%"/"%%"}
install_units() {
  local unit line rest program
  for unit in "$@"; do
    while IFS= read -r line; do
      case $line in
        ExecStart=@BIN@/*)
          rest=${line#ExecStart=@BIN@/}
          program=${rest%% *}
          line="ExecStart=\"$unit_bin/$program\"${rest#"$program"}"
          ;;
      esac
      printf '%s\n' "$line"
    done < "systemd/$unit" > "$units/$unit"
  done
}
installed() {
  [[ -x $bin/$1 ]] || {
    echo "cargo install finished, but $bin/$1 is not there to run, so its services could not start it." >&2
    exit 1
  }
}

# The window: the program, the timer's service, the icon and the launcher entry.
install_window() {
  local program slash exec_path special try_exec line
  cargo install --root "$root" --path dashboard --locked
  installed heron
  mkdir -p "$data/applications" "$data/icons/hicolor/scalable/apps"
  install_units heron-sample.service
  cp systemd/heron-sample.timer "$units/"
  cp assets/logo/heron-icon.svg "$data/icons/hicolor/scalable/apps/heron.svg"

  # The path of `heron` as the launcher entry takes it (the Desktop Entry Specification). In
  # Exec: in double quotes when it holds a character the specification reserves, a space among
  # them, with `"`, `` ` ``, `$` and `\` escaped inside them; then `\` escaped once more, as in
  # any value, and `%` written `%%`. TryExec takes it unquoted, with only `\` escaped. Put in
  # place without sed, which would read `&`, `|` and `\` in the path as its own.
  program=$bin/heron
  slash="\\"
  exec_path=$program
  case $program in
    *[[:space:]\"\'\\\<\>~\|\&\;\$\*\?\#\(\)\`]*)
      for special in "$slash" '"' '`' '$'; do
        exec_path=${exec_path//"$special"/"$slash$special"}
      done
      exec_path="\"$exec_path\""
      ;;
  esac
  exec_path=${exec_path//"$slash"/"$slash$slash"}
  exec_path=${exec_path//"%"/"%%"}
  try_exec=${program//"$slash"/"$slash$slash"}
  while IFS= read -r line; do
    case $line in
      Exec=@BIN@*) line="Exec=$exec_path${line#Exec=@BIN@}" ;;
      TryExec=@BIN@*) line="TryExec=$try_exec${line#TryExec=@BIN@}" ;;
    esac
    printf '%s\n' "$line"
  done < dashboard/assets/heron.desktop > "$data/applications/heron.desktop"
}

mkdir -p "$units"
if $window; then
  install_window
fi

if $sandboxes; then
  cargo install --root "$root" --path server --locked
  installed heron-server
  install_units heron-reap.service heron-proxy.service
  cp systemd/heron-reap.timer "$units/"
fi

systemctl --user daemon-reload
if $window; then
  systemctl --user enable --now heron-sample.timer
fi
if $sandboxes; then
  systemctl --user enable --now heron-reap.timer
  # Started again, so that it runs the program just installed.
  systemctl --user enable heron-proxy.service
  systemctl --user restart heron-proxy.service
fi

echo
if $window; then
  echo "Installed the window: \"Heron\" in the launcher, or $bin/heron"
  echo "How busy this PC is gets written down every minute, for the panel's longer spans."
fi
if $sandboxes; then
  echo "Installed the sandbox server $bin/heron-server; expired sandboxes are checked every minute."
  echo "Heron's site filter runs as heron-proxy. Incus must be prepared once: sudo bash ./setup-incus.sh"
else
  echo "For sandboxes for AI agents: ./install.sh --sandboxes (needs Incus; see setup-incus.sh)."
fi
# Questions are shown and answered in the window. Without it a call that a rule says to ask
# about waits its time out and is refused, so the user is told how to decide ahead.
if ! $window && [[ ! -e "$data/applications/heron.desktop" ]]; then
  rules=${XDG_CONFIG_HOME:-$HOME/.config}/heron/rules.toml
  echo
  echo "The window was not installed (for it too: ./install.sh --sandboxes). Without it nothing"
  echo "shows an agent's question: what a rule says to \"ask\" about waits 10 minutes (wait_minutes"
  echo "in the rules) and is then refused. By default that is the whole internet for a sandbox, a"
  echo "site that is not on your list, and another agent's sandbox. To decide ahead, change each"
  echo "\"ask\" in the rules to \"allow\" or \"deny\" (\"blocked\" takes only \"deny\"; the README's"
  echo "\"Only the sandboxes\" says more):"
  if [[ -e $rules ]]; then
    echo "  $rules"
  else
    printf '  mkdir -p %q && cp %q %q\n' "${rules%/*}" "$PWD/core/src/rules.default.toml" "$rules"
  fi
fi
# Without lingering, systemd stops a user's services when they log out and starts them at the
# next login, also after a restart: the timer that deletes sandboxes past their time and the site
# filter stop with them. A sandbox runs on meanwhile; a sites-only one reaches no site.
if $sandboxes && [[ $(loginctl show-user "$(id -un)" --property=Linger --value 2>/dev/null) != yes ]]; then
  echo
  echo "While you are logged out, sandboxes outlive their time limit until you log in again, and"
  echo "sites-only sandboxes reach no site: systemd stops your services then, Heron's among them."
  echo "To keep them running while you are away (no sudo needed for yourself):"
  echo "  loginctl enable-linger $(id -un)"
fi
# Heron's services have only the groups of systemd's user manager, which runs them, and it keeps
# the ones it started with: if that was before setup-incus.sh added the user to incus-admin, they
# cannot reach Incus, while a new login shell can.
if $sandboxes && gid=$(getent group incus-admin | cut -d: -f3) && [[ -n $gid ]]; then
  manager=$(systemctl show --property=MainPID --value "user@$(id -u).service" 2>/dev/null) || manager=
  [[ $manager =~ ^[1-9][0-9]*$ ]] || manager=$(pgrep -u "$(id -u)" -xo systemd) || manager=
  if [[ -n $manager && -r /proc/$manager/status ]]; then
    manager_groups=$(sed -n 's/^Groups:[[:space:]]*//p' "/proc/$manager/status")
    if [[ " $manager_groups " != *" $gid "* ]]; then
      echo
      if [[ " $(id -nG "$(id -un)") " == *" incus-admin "* ]]; then
        echo "Warning: Heron's sandbox services cannot reach Incus yet. systemd's user manager, which"
        echo "runs them, started before you joined the group incus-admin and keeps the groups it"
        echo "started with: until it starts again, sandboxes are not deleted past their time limit and"
        echo "sites-only sandboxes reach no site. Restart the PC (logging out is not enough while any"
        echo "session of yours stays open)."
      else
        echo "Warning: Heron's sandbox services cannot reach Incus: you are not in the group"
        echo "incus-admin. Run sudo bash ./setup-incus.sh, then restart the PC."
      fi
    fi
  fi
fi
