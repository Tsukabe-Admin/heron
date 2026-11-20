#!/usr/bin/env bash
# Build and install the server, plus the timer that deletes expired sandboxes. No sudo needed.
# Run it again after changing the code or templates.toml.
# The machine itself is prepared once by setup-incus.sh (that one needs sudo).
set -euo pipefail
cd "$(dirname "$0")"

cargo install --path . --locked

units=~/.config/systemd/user
mkdir -p "$units"
cp systemd/ai-container-shell-reap.service systemd/ai-container-shell-reap.timer "$units/"
systemctl --user daemon-reload
systemctl --user enable --now ai-container-shell-reap.timer

echo "Installed ~/.cargo/bin/ai-container-shell; expired sandboxes are checked every minute."
