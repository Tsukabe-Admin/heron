#!/usr/bin/env bash
# Build and install the server, the timer that deletes expired sandboxes, Heron's site filter
# (the only way out of a sites-only sandbox), the dashboard with its entry in the application
# launcher, and the timer that writes down how busy the PC was each minute while the dashboard
# is closed. No sudo needed.
# Run it again after changing the code or config.toml.
# The machine itself is prepared once by setup-incus.sh (that one needs sudo).
set -euo pipefail
cd "$(dirname "$0")"

cargo install --path server --locked
cargo install --path dashboard --locked

units=~/.config/systemd/user
mkdir -p "$units"
cp systemd/heron-reap.service systemd/heron-reap.timer systemd/heron-sample.service systemd/heron-sample.timer \
  systemd/heron-proxy.service "$units/"
systemctl --user daemon-reload
systemctl --user enable --now heron-reap.timer heron-sample.timer
# Started again, so that it runs the program just installed.
systemctl --user enable heron-proxy.service
systemctl --user restart heron-proxy.service

data=${XDG_DATA_HOME:-$HOME/.local/share}
mkdir -p "$data/applications" "$data/icons/hicolor/scalable/apps"
cp assets/logo/heron-icon.svg "$data/icons/hicolor/scalable/apps/heron.svg"
sed "s|@BIN@|$HOME/.cargo/bin/heron|" dashboard/assets/heron.desktop > "$data/applications/heron.desktop"

echo "Installed ~/.cargo/bin/heron-server; expired sandboxes are checked every minute."
echo "Heron's site filter runs as heron-proxy; sites-only sandboxes also need setup-incus.sh step 8c."
echo "Installed the dashboard: \"Heron\" in the launcher, or ~/.cargo/bin/heron"
echo "How busy the PC is gets written down every minute, for the panel's longer spans."
