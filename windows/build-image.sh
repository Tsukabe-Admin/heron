#!/usr/bin/env bash
# Build the Windows 11 image that the windows-11 template starts sandboxes from.
#
#   windows/build-image.sh <Windows 11 ISO> [<virtio-win ISO>]
#
# No sudo and nobody at the keyboard. Run it again for a newer Windows: it starts over and
# replaces the image.
#
# How it works: an empty VM boots Microsoft's ISO. autounattend.xml answers the installer.
# At the first log-on heron-setup.ps1 sets the clock, installs the drivers and the Incus agent
# and powers the machine off. Its disk is then published as the Incus image "heron-win11".
#
# Run it again after moving this machine to another time zone: Windows gets the zone of the
# machine it is built on, and with the wrong one the Incus agent cannot be reached.
#
# To watch: incus console heron-win11-build --type=vga
set -euo pipefail

ISO=${1:?usage: build-image.sh <Windows 11 ISO> [<virtio-win ISO>]}
VIRTIO=${2:-$(dirname "$ISO")/virtio-win.iso}
VM=heron-win11-build
ALIAS=heron-win11
here=$(cd "$(dirname "$0")" && pwd)
step() { printf '\n==> %s  [%s]\n' "$*" "$(date +%T)"; }
state() { incus list --project default --format csv --columns ns | awk -F, -v vm="$VM" '$1 == vm { print $2 }'; }

work=""
vm_created=0
preserve_vm=0
cleanup() {
  local rc=$?
  if [[ -n $work ]]; then
    rm -rf "$work"
  fi
  if [[ $vm_created -eq 1 && $preserve_vm -eq 0 ]]; then
    incus delete --project default --force "$VM" >/dev/null 2>&1 || true
  elif [[ $vm_created -eq 1 && $rc -ne 0 ]]; then
    echo "Kept the machine $VM to look at: incus console --project default $VM --type=vga"
    echo "Delete it with: incus delete --project default --force $VM"
  fi
  exit "$rc"
}
trap cleanup EXIT
trap 'preserve_vm=0; exit 130' INT
trap 'preserve_vm=0; exit 143' TERM

[[ -r $ISO ]] || { echo "cannot read $ISO"; exit 1; }
[[ -r $VIRTIO ]] || {
  echo "cannot read $VIRTIO"
  echo "get it from https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/stable-virtio/virtio-win.iso"
  exit 1
}
# xorriso makes the answer disc here; Incus itself calls mkisofs for the agent's disc.
for tool in xorriso mkisofs; do
  command -v "$tool" >/dev/null || {
    echo "$tool is missing: sudo pacman -S --needed libisoburn cdrtools"
    exit 1
  }
done

step "1. Answer disc: the answer file, the scripts, and this machine's time zone"
work=$(mktemp -d)
timedatectl show --property Timezone --value >"$work/host-timezone.txt"
xorriso -as mkisofs -quiet -J -r -V HERON-ANSWER -o "$work/answer.iso" \
  "$here/autounattend.xml" "$here/heron-setup.ps1" "$here/run.ps1" "$here/agent-on-one-cpu.ps1" \
  "$work/host-timezone.txt"

step "2. An empty machine with the discs in it"
incus delete --project default --force "$VM" 2>/dev/null || true
# The installer has drivers for an NVMe disk and for USB disc drives, but none for the
# virtio kinds Incus uses by default.
incus init --project default "$VM" --empty --vm --quiet -c limits.cpu=4 -c limits.memory=8GiB -c image.os="Windows 11" \
  -d root,size=64GiB -d root,io.bus=nvme
vm_created=1
incus config device add --project default "$VM" eth0 none # no network while it is built
incus config device add --project default "$VM" install disk source="$ISO" io.bus=usb boot.priority=10
incus config device add --project default "$VM" drivers disk source="$VIRTIO" io.bus=usb
incus config device add --project default "$VM" answer disk source="$work/answer.iso" io.bus=usb
incus config device add --project default "$VM" agent disk source=agent:config

step "3. Start; press a key when the disc asks for one"
incus start --project default "$VM"
# "Press any key to boot from CD or DVD" waits five seconds, then gives up. The machine's
# serial console counts as its keyboard at that point.
(for _ in $(seq 100); do printf '\r'; sleep 0.2; done) |
  timeout 25 script --quiet --return --command "incus console --project default $VM" /dev/null >/dev/null 2>&1 || true

step "4. Windows installs itself; the machine powers off when it is done (about 20 minutes)"
for ((waited = 0; waited < 3600; waited += 10)); do
  [[ $(state) == STOPPED ]] && break
  sleep 10
done
# From here on Windows is installed: a failure keeps the machine, which took twenty minutes
# to make and is the only place to see why its agent does not answer.
preserve_vm=1
[[ $(state) == STOPPED ]] || {
  echo "not finished after an hour: Windows setup most likely failed. heron-setup.ps1 writes what it"
  echo "did, and why it stopped, to C:\\heron\\setup.log in the machine. To read it, open its screen with"
  echo "  incus console --project default $VM --type=vga"
  echo "then press Win+R in Windows and run: notepad C:\\heron\\setup.log"
  exit 1
}

step "5. Take the discs out and start it again: does the agent answer?"
for disc in install drivers answer; do incus config device remove --project default "$VM" "$disc"; done
rm -rf "$work"
work=""
incus start --project default "$VM"
for ((waited = 0; waited < 600; waited += 5)); do
  incus exec --project default "$VM" -- cmd.exe /c ver >/dev/null 2>&1 && break
  sleep 5
done
incus exec --project default "$VM" -- cmd.exe /c ver
encoded() { printf '%s' "$1" | iconv --to-code UTF-16LE | base64 --wrap 0; }
incus exec --project default "$VM" -- powershell.exe -NoProfile -ExecutionPolicy Bypass -File 'C:\heron\run.ps1' 60 \
  "$(encoded 'Get-Content C:\heron\setup.log | Select-Object -Last 12')"
# Commands arriving side by side made the agent go deaf before agent-on-one-cpu.ps1.
for _ in $(seq 10); do
  pids=()
  for _ in 1 2 3 4; do
    incus exec --project default "$VM" -- cmd.exe /c exit 0 &
    pids+=("$!")
  done
  for pid in "${pids[@]}"; do
    wait "$pid"
  done
done
incus exec --project default "$VM" -- cmd.exe /c echo the agent still answers
# Windows compiles parts of .NET in the background after an installation. Finish that now,
# or every sandbox would spend its first minutes on it. $env:windir is PowerShell's, for Windows.
# shellcheck disable=SC2016
incus exec --project default "$VM" -- powershell.exe -NoProfile -ExecutionPolicy Bypass -File 'C:\heron\run.ps1' 1800 \
  "$(encoded '& "$env:windir\Microsoft.NET\Framework64\v4.0.30319\ngen.exe" executeQueuedItems | Select-Object -Last 2')"
incus exec --project default "$VM" -- shutdown.exe /s /t 0 /f
for ((waited = 0; waited < 300; waited += 5)); do
  [[ $(state) == STOPPED ]] && break
  sleep 5
done
[[ $(state) == STOPPED ]] || incus stop --project default --force "$VM"

step "6. Publish the disk as the image $ALIAS"
incus publish --project default "$VM" --alias "$ALIAS" --reuse --compression zstd os="Windows 11" \
  description="Windows 11 Pro for sandboxes, built $(date +%F)"
incus delete --project default "$VM"
vm_created=0
incus image list --project default "$ALIAS" --format csv --columns ldsu

step "Done"
