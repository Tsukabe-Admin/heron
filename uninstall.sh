#!/usr/bin/env bash
# Takes away what ./install.sh put on this PC. No sudo.
#
#   ./uninstall.sh               the programs `heron` and `heron-server`, their timers and the
#                                site filter's service, the launcher entry and the icon. Keeps
#                                your settings, History's index and what was written down
#   ./uninstall.sh --everything  that too: ~/.config/heron, ~/.local/state/heron (the log of
#                                what agents did in sandboxes, and how busy this PC was) and
#                                ~/.cache/heron (History's index)
#
# It ends no agent, window or sandbox, and leaves what `sudo bash setup-incus.sh` set up on this
# PC: what is left is printed at the end, with how to take it away.
set -euo pipefail

units=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user
data=${XDG_DATA_HOME:-$HOME/.local/share}
# Where ./install.sh had cargo put the programs.
root=$(realpath -ms -- "${CARGO_INSTALL_ROOT:-${CARGO_HOME:-$HOME/.cargo}}")
bin=$root/bin
kept=(
  "${XDG_CONFIG_HOME:-$HOME/.config}/heron"
  "${XDG_STATE_HOME:-$HOME/.local/state}/heron"
  "${XDG_CACHE_HOME:-$HOME/.cache}/heron"
)

everything=false
case "${1:-}" in
  --everything) everything=true ;;
  "") ;;
  *) awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "$0"; exit 2 ;;
esac

timers=(heron-sample.timer heron-reap.timer heron-proxy.service)
services=(heron-sample.service heron-reap.service)
for unit in "${timers[@]}"; do
  if [[ -e "$units/$unit" ]]; then
    systemctl --user disable --now "$unit" || true
  fi
done
for unit in "${timers[@]}" "${services[@]}"; do
  systemctl --user stop "$unit" 2>/dev/null || true
  rm -f "$units/$unit"
done
# Without a user bus (su, cron, some ssh logins) it fails: the rest is taken away all the same.
systemctl --user daemon-reload || true
systemctl --user reset-failed "${timers[@]}" "${services[@]}" 2>/dev/null || true

had_server=false
[[ -e "$bin/heron-server" ]] && had_server=true
for program in heron heron-server; do
  [[ -e "$bin/$program" ]] || continue
  if command -v cargo >/dev/null; then
    cargo uninstall --root "$root" "$program" 2>/dev/null || rm -f "$bin/$program"
  else
    rm -f "$bin/$program"
  fi
done
rm -f "$data/applications/heron.desktop" "$data/icons/hicolor/scalable/apps/heron.svg"

if $everything; then
  rm -rf "${kept[@]}"
fi

echo "Heron's programs, timers, services, launcher entry and icon are gone."
present=()
for folder in "${kept[@]}"; do
  if [[ -e "$folder" ]]; then present+=("$folder"); fi
done
if [[ ${#present[@]} -gt 0 ]]; then
  echo "Kept, for when it comes back (./uninstall.sh --everything takes them away too):"
  printf '  %s\n' "${present[@]}"
fi
if pgrep -x heron >/dev/null; then
  echo "A Heron window, or an agent Heron started, still runs: it goes on until it is closed or ends."
fi
if command -v incus >/dev/null && incus project show ai-sandbox >/dev/null 2>&1; then
  echo "Sandboxes are kept in the Incus project ai-sandbox: incus list --project ai-sandbox"
  echo "  Nothing deletes them by their time any more; delete each with: incus delete -f --project ai-sandbox <name>"
fi
if [[ -e /etc/heron/redirect.nft ]]; then
  echo "setup-incus.sh set up this PC for Heron's sites-only sandboxes. To take that away:"
  echo "  sudo systemctl disable --now heron-redirect.service"
  echo "  sudo rm /etc/systemd/system/heron-redirect.service /etc/heron/redirect.nft"
  echo "  incus network delete heronbr1; incus network acl delete heron-sites"
  echo "  It also opened UFW for the bridges incusbr0 and heronbr1 (sudo ufw status numbered)."
fi
if $had_server; then
  echo "An agent harness that was told of the sandbox server (OMP's ~/.omp/agent/mcp.json, for"
  echo "one) still names heron-server: take that entry out there."
fi
if $had_server && [[ $(loginctl show-user "$(id -un)" --property=Linger --value 2>/dev/null) == yes ]]; then
  echo "Your services run while you are logged out (lingering, which ./install.sh --sandboxes"
  echo "suggests). If that was only for Heron: loginctl disable-linger $(id -un)"
fi
