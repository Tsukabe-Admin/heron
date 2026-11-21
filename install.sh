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
cp systemd/ai-container-shell-reap.service systemd/ai-container-shell-reap.timer "$units/"
systemctl --user daemon-reload
systemctl --user enable --now ai-container-shell-reap.timer

data=${XDG_DATA_HOME:-$HOME/.local/share}
mkdir -p "$data/applications" "$data/icons/hicolor/scalable/apps"
cp dashboard/assets/ai-container-shell-dashboard.svg "$data/icons/hicolor/scalable/apps/"
sed "s|@BIN@|$HOME/.cargo/bin/ai-container-shell-dashboard|" dashboard/assets/ai-container-shell-dashboard.desktop \
  > "$data/applications/ai-container-shell-dashboard.desktop"

echo "Installed ~/.cargo/bin/ai-container-shell; expired sandboxes are checked every minute."
echo "Installed the dashboard: \"AI on this PC\" in the launcher, or ~/.cargo/bin/ai-container-shell-dashboard"
