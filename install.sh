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
sed "s|@BIN@|$bin/heron|" dashboard/assets/heron.desktop > "$data/applications/heron.desktop"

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
