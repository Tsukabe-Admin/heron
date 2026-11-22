#!/usr/bin/env bash
# Build and install the server, the timer that deletes expired sandboxes, and the dashboard
# with its entry in the application launcher. No sudo needed.
# Run it again after changing the code or config.toml.
# The machine itself is prepared once by setup-incus.sh (that one needs sudo).
set -euo pipefail
cd "$(dirname "$0")"

cargo install --path server --locked
cargo install --path dashboard --locked

units=~/.config/systemd/user
mkdir -p "$units"
cp systemd/heron-reap.service systemd/heron-reap.timer "$units/"
systemctl --user daemon-reload
systemctl --user enable --now heron-reap.timer

data=${XDG_DATA_HOME:-$HOME/.local/share}
mkdir -p "$data/applications" "$data/icons/hicolor/scalable/apps"
cp assets/logo/heron-icon.svg "$data/icons/hicolor/scalable/apps/heron.svg"
sed "s|@BIN@|$HOME/.cargo/bin/heron|" dashboard/assets/heron.desktop > "$data/applications/heron.desktop"

echo "Installed ~/.cargo/bin/heron-server; expired sandboxes are checked every minute."
echo "Installed the dashboard: \"Heron\" in the launcher, or ~/.cargo/bin/heron"
