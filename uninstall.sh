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
# Agents' copies of your projects in ~/.local/share/heron/copies are never deleted, and while
# any is there, its record in ~/.local/state/heron/copies stays too: how to remove each is printed.
#
# It ends no agent, window or sandbox, and leaves what `sudo bash setup-incus.sh` set up on this
# PC: what is left is printed at the end, with how to take it away.
set -euo pipefail

# Where systemd's user manager reads units, as ./install.sh finds it, and where an install from
# before that put them: under this shell's XDG_CONFIG_HOME.
shell_units=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user
units=$shell_units
manager_paths=" $(systemctl --user show --property=UnitPath --value 2>/dev/null) " || manager_paths=
for dir in "$shell_units" "$HOME/.config/systemd/user"; do
  if [[ $manager_paths == *" $dir "* ]]; then
    units=$dir
    break
  fi
done
unit_dirs=("$units")
[[ $shell_units == "$units" ]] || unit_dirs+=("$shell_units")
data=${XDG_DATA_HOME:-$HOME/.local/share}
# Where ./install.sh had cargo put the programs.
root=$(realpath -ms -- "${CARGO_INSTALL_ROOT:-${CARGO_HOME:-$HOME/.cargo}}")
bin=$root/bin
state=${XDG_STATE_HOME:-$HOME/.local/state}/heron
kept=(
  "${XDG_CONFIG_HOME:-$HOME/.config}/heron"
  "$state"
  "${XDG_CACHE_HOME:-$HOME/.cache}/heron"
)
# The worktrees agents worked in (dashboard/src/copy.rs), and Heron's records of them.
copies=$data/heron/copies
records=$state/copies
copy_dirs=()
if [[ -d $copies ]]; then
  while IFS= read -r -d '' dir; do
    copy_dirs+=("$dir")
  done < <(find "$copies" -mindepth 1 -maxdepth 1 -print0 | sort -z)
fi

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
  for dir in "${unit_dirs[@]}"; do
    rm -f "$dir/$unit"
  done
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
  if [[ ${#copy_dirs[@]} -gt 0 && -d $state ]]; then
    # Without its record a Heron installed again could not list a copy, nor bring its work in.
    rm -rf "${kept[0]}" "${kept[2]}"
    find "$state" -mindepth 1 -maxdepth 1 ! -name copies -exec rm -rf {} +
  else
    rm -rf "${kept[@]}"
  fi
fi

echo "Heron's programs, timers, services, launcher entry and icon are gone."
present=()
for folder in "${kept[@]}"; do
  if [[ -e "$folder" ]]; then present+=("$folder"); fi
done
if ! $everything && [[ ${#present[@]} -gt 0 ]]; then
  echo "Kept, for when it comes back (./uninstall.sh --everything takes them away too):"
  printf '  %s\n' "${present[@]}"
fi
if [[ ${#copy_dirs[@]} -gt 0 ]]; then
  echo
  echo "Agents' copies of your projects stay, each a git worktree of one of your projects on a"
  echo "branch of its own, with what the agent did there:"
  echo "  $copies"
  if $everything && [[ -d $records ]]; then
    echo "Heron's records of them stay too, so that a Heron installed again lists them:"
    echo "  $records"
  fi
  echo "Heron locks each copy in git so that nothing prunes it. To remove one once you no longer"
  echo "need it, unlock it, then remove it (its branch stays in your project until git branch -D):"
  for dir in "${copy_dirs[@]}"; do
    # The copy's .git file names its project's git folder: read, not asked of git, which would
    # read the project's config. With worktree.useRelativePaths it is relative to the copy.
    line=
    [[ ! -f $dir/.git ]] || read -r line <"$dir/.git" || true
    if [[ $line == "gitdir: "*/worktrees/* ]]; then
      project=${line#gitdir: }
      [[ $project == /* ]] || project=$(realpath -ms -- "$dir/$project")
      project=${project%/worktrees/*}
      # `;`, not `&&`: run again after git refused, the copy is no longer locked.
      printf '  git -C %q worktree unlock %q; git -C %q worktree remove %q\n' \
        "${project%/.git}" "$dir" "${project%/.git}" "$dir"
    else
      printf '  %q   (not a git worktree: delete it yourself once nothing in it is needed)\n' "$dir"
    fi
  done
  echo "git refuses to remove a copy with changes not committed: commit them in the copy (or bring"
  echo "them into your project), or delete them there if you want none, then run its line again."
  echo "Files your project ignores (.gitignore) go with the copy without a word: look first if the"
  echo "agent may have left something there."
fi
if pgrep -x heron >/dev/null; then
  echo "A Heron window, or an agent Heron started, still runs: it goes on until it is closed or ends."
fi
if command -v incus >/dev/null && incus project show ai-sandbox >/dev/null 2>&1; then
  echo "Sandboxes are kept in the Incus project ai-sandbox: incus list --project ai-sandbox"
  echo "  Nothing deletes them by their time any more; delete each with: incus delete -f --project ai-sandbox <name>"
fi
# What `sudo bash setup-incus.sh` (and building the Windows image) left, as the commands that take
# it away, in an order Incus accepts: a project's machines and profiles before the bridge they use,
# a bridge before its ACL. Printed only: much of it may serve the user's own machines too.
incus_ok=false
command -v incus >/dev/null && incus info >/dev/null 2>&1 && incus_ok=true
# The list is for a PC that setup-incus.sh ran on: one that has what only it makes. A PC with
# Incus and Docker of its own, and no Heron sandboxes ever, is told nothing about undoing them.
setup_ran=false
if [[ -e /etc/heron/redirect.nft || -e /etc/systemd/system/heron-redirect.service ]]; then
  setup_ran=true
elif $incus_ok && { incus project show ai-sandbox || incus network show heronbr1 || incus network acl show heron-sites; } >/dev/null 2>&1; then
  setup_ran=true
fi
undo=()
if $incus_ok; then
  if incus project show ai-sandbox >/dev/null 2>&1; then
    while IFS= read -r name; do
      undo+=("incus delete -f --project ai-sandbox $name")
    done < <(incus list --project ai-sandbox --format csv --columns n)
    while IFS= read -r name; do
      [[ $name == default ]] || undo+=("incus profile delete --project ai-sandbox $name")
    done < <(incus profile list --project ai-sandbox --format csv --columns n)
    undo+=("incus project delete ai-sandbox")
  fi
  if incus image show --project default heron-win11 >/dev/null 2>&1; then
    undo+=("incus image delete --project default heron-win11   # the Windows 11 image windows/build-image.sh made")
  fi
  if incus network show heronbr1 >/dev/null 2>&1; then undo+=("incus network delete heronbr1"); fi
  if incus network acl show heron-sites >/dev/null 2>&1; then undo+=("incus network acl delete heron-sites"); fi
  if incus network show incusbr0 >/dev/null 2>&1; then
    acls=$(incus network get incusbr0 security.acls)
    if [[ ,$acls, == *,no-private,* ]]; then
      rest=,$acls,
      rest=${rest//,no-private,/,}
      rest=${rest#,}
      rest=${rest%,}
      if [[ -n $rest ]]; then
        undo+=("incus network set incusbr0 security.acls=$rest")
        undo+=("incus network unset incusbr0 security.acls.default.egress.action    # setup set both to allow: unset them")
        undo+=("incus network unset incusbr0 security.acls.default.ingress.action   # if your own ACLs count on the default (reject)")
      else
        undo+=("incus network unset incusbr0 security.acls")
        undo+=("incus network unset incusbr0 security.acls.default.egress.action")
        undo+=("incus network unset incusbr0 security.acls.default.ingress.action")
      fi
    fi
    if [[ $(incus network get incusbr0 ipv6.address) == none ]]; then
      undo+=("incus network set incusbr0 ipv6.address=auto   # IPv6 back, if your machines had it")
    fi
  fi
  if incus network acl show no-private >/dev/null 2>&1; then undo+=("incus network acl delete no-private"); fi
  if [[ $(incus profile device get --project default default eth0 security.port_isolation 2>/dev/null) == true ]]; then
    undo+=("incus profile device unset --project default default eth0 security.port_isolation   # your machines on incusbr0 reach each other again")
  fi
elif [[ -e /etc/heron/redirect.nft ]]; then
  echo "Incus did not answer, so its part of what setup-incus.sh left is not listed: run ./uninstall.sh"
  echo "again once \`incus list\` works for you (after logging in again, if you just joined incus-admin)."
fi
if [[ -e /etc/systemd/system/heron-redirect.service || -e /etc/heron/redirect.nft ]]; then
  undo+=("sudo systemctl disable --now heron-redirect.service")
  undo+=("sudo rm -f /etc/systemd/system/heron-redirect.service /etc/heron/redirect.nft")
  undo+=("sudo systemctl daemon-reload")
fi
if [[ ${#undo[@]} -gt 0 ]]; then
  if $incus_ok && gw4=$(incus network get incusbr0 ipv4.address 2>/dev/null) && [[ -n $gw4 ]]; then
    undo+=("sudo ufw delete allow in on incusbr0 to any port 67 proto udp")
    undo+=("sudo ufw delete allow in on incusbr0 to ${gw4%/*} port 53")
    undo+=("sudo ufw route delete allow in on incusbr0 from ${gw4%.*}.0/${gw4#*/}")
  fi
  undo+=("sudo ufw delete allow in on heronbr1 to any port 67 proto udp")
  undo+=("sudo ufw delete allow in on heronbr1 to 10.43.84.1 port 53")
  undo+=("sudo ufw delete allow in on heronbr1 to 10.43.84.1 port 8143,8180 proto tcp")
fi
if grep -Eq '"ip-forward-no-drop"[[:space:]]*:[[:space:]]*true' /etc/docker/daemon.json 2>/dev/null; then
  undo+=("sudo sh -c 'new=\$(jq \"del(.[\\\"ip-forward-no-drop\\\"])\" /etc/docker/daemon.json) && printf \"%s\\n\" \"\$new\" > /etc/docker/daemon.json'")
  undo+=("sudo systemctl restart docker   # stops its running containers")
fi
if grep -q '^root:1000000:1000000000$' /etc/subuid 2>/dev/null; then
  undo+=("sudo usermod --del-subuids 1000000-1000999999 --del-subgids 1000000-1000999999 root   # unprivileged containers need these")
fi
if [[ ${#undo[@]} -gt 0 && " $(id -nG) " == *" incus-admin "* ]]; then
  undo+=("sudo gpasswd -d $(id -un) incus-admin   # last: it ends your use of Incus")
fi
if $setup_ran && [[ ${#undo[@]} -gt 0 ]]; then
  echo
  echo "setup-incus.sh changed this PC for Heron's sandboxes, and that is all still there. You may"
  echo "want to keep some of it: your own Incus machines, Docker and firewall can rely on it. To take"
  echo "it away, run what you choose of this, in this order (a firewall rule that is not there is"
  echo "only reported):"
  printf '  %s\n' "${undo[@]}"
  echo "Incus itself (with lvm2 and cdrtools) and its data in /var/lib/incus stay: they hold your"
  echo "own machines too."
fi
if $had_server; then
  echo "An agent harness that was told of the sandbox server (OMP's ~/.omp/agent/mcp.json, for"
  echo "one) still names heron-server: take that entry out there."
fi
if $had_server && [[ $(loginctl show-user "$(id -un)" --property=Linger --value 2>/dev/null) == yes ]]; then
  echo "Your services run while you are logged out (lingering, which ./install.sh --sandboxes"
  echo "suggests). If that was only for Heron: loginctl disable-linger $(id -un)"
fi
