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
#
# Run it again after changing the code or config.toml: it updates what is installed, and the
# sandbox server too once it was installed with --sandboxes.
# ./uninstall.sh takes it all away again.
set -euo pipefail
cd "$(dirname "$0")"

units=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user
data=${XDG_DATA_HOME:-$HOME/.local/share}
bin=${CARGO_HOME:-$HOME/.cargo}/bin

sandboxes=false
case "${1:-}" in
  --sandboxes) sandboxes=true ;;
  "") if [[ -e "$units/heron-reap.timer" ]]; then sandboxes=true; fi ;;
  *) awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "$0"; exit 2 ;;
esac

command -v cargo >/dev/null || {
  echo "Heron is built with Rust's cargo, which is not on this PC: see https://rustup.rs" >&2
  exit 1
}

cargo install --path dashboard --locked
mkdir -p "$units" "$data/applications" "$data/icons/hicolor/scalable/apps"
cp systemd/heron-sample.service systemd/heron-sample.timer "$units/"
cp assets/logo/heron-icon.svg "$data/icons/hicolor/scalable/apps/heron.svg"

# The path of `heron` as the launcher entry takes it (the Desktop Entry Specification). In Exec:
# in double quotes when it holds a character the specification reserves, a space among them,
# with `"`, `` ` ``, `$` and `\` escaped inside them; then `\` escaped once more, as in any value,
# and `%` written `%%`. TryExec takes it unquoted, with only `\` escaped. Put in place without
# sed, which would read `&`, `|` and `\` in the path as its own.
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

if $sandboxes; then
  cargo install --path server --locked
  cp systemd/heron-reap.service systemd/heron-reap.timer systemd/heron-proxy.service "$units/"
fi

systemctl --user daemon-reload
systemctl --user enable --now heron-sample.timer
if $sandboxes; then
  systemctl --user enable --now heron-reap.timer
  # Started again, so that it runs the program just installed.
  systemctl --user enable heron-proxy.service
  systemctl --user restart heron-proxy.service
fi

echo
echo "Installed the window: \"Heron\" in the launcher, or $bin/heron"
echo "How busy this PC is gets written down every minute, for the panel's longer spans."
if $sandboxes; then
  echo "Installed the sandbox server $bin/heron-server; expired sandboxes are checked every minute."
  echo "Heron's site filter runs as heron-proxy. Incus must be prepared once: sudo bash ./setup-incus.sh"
else
  echo "For sandboxes for AI agents: ./install.sh --sandboxes (needs Incus; see setup-incus.sh)."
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
