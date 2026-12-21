#!/usr/bin/env bash
# One-time Incus setup for the AI sandbox shell.
# Run from your normal account:  sudo bash ./setup-incus.sh
set -euo pipefail
[[ $EUID -eq 0 ]] || { echo "Run with sudo."; exit 1; }
USER_NAME=${SUDO_USER:?Run via sudo from your normal account}
HERE=$(cd "$(dirname "$0")" && pwd)
step() { printf '\n==> %s\n' "$*"; }

# Written for Arch-family systems with Btrfs and UFW: check that before anything is changed,
# rather than stop half-way with a tool's own error.
missing=()
command -v pacman >/dev/null || missing+=(pacman)
command -v ufw >/dev/null || missing+=(ufw)
command -v dig >/dev/null || command -v python3 >/dev/null || missing+=("dig (or python3)")
if [[ -e /var/lib/incus ]]; then
  incus_fs=$(findmnt -no FSTYPE -T /var/lib/incus)
else
  incus_fs=$(findmnt -no FSTYPE -T /var/lib)
  [[ $incus_fs == btrfs ]] || missing+=("Btrfs under /var/lib (it is ${incus_fs:-unknown})")
  command -v btrfs >/dev/null || missing+=(btrfs-progs)
fi
[[ $incus_fs != btrfs ]] || command -v chattr >/dev/null || missing+=("chattr (e2fsprogs)")
if [[ ${#missing[@]} -gt 0 ]]; then
  list=$(printf '%s, ' "${missing[@]}")
  echo "Stopped before changing anything: setup-incus.sh is written for Arch-family systems with Btrfs and UFW, and this PC has no ${list%, }."
  exit 1
fi

cleanup_smoke() {
  rm -f /etc/docker/daemon.json.new
  if command -v incus >/dev/null 2>&1; then
    for ct in smoke-ct smoke-vm smoke-sites; do
      incus delete -f "$ct" >/dev/null 2>&1 || true
    done
    incus delete -f --project ai-sandbox smoke-web >/dev/null 2>&1 || true
  fi
}
has_docker() { command -v docker >/dev/null 2>&1 || [[ -d /etc/docker ]] || systemctl cat docker >/dev/null 2>&1; }
docker_key_set() { # jq comes with step 2; before that a plain look at the file says the same
  [[ -e /etc/docker/daemon.json ]] || return 1
  if command -v jq >/dev/null 2>&1; then
    jq -e '."ip-forward-no-drop" == true' /etc/docker/daemon.json >/dev/null 2>&1
  else
    grep -Eq '"ip-forward-no-drop"[[:space:]]*:[[:space:]]*true' /etc/docker/daemon.json
  fi
}
# Heron's sandboxes use Incus's bridge by the name incusbr0, and step 8b turns on port isolation
# for eth0 in the default profile, which Incus takes only for a NIC on a bridge. A new Incus gets
# both in step 7; one set up before, without them, would stop this run at step 8 or 8b with
# Incus's own error, so this says what is missing and what to do instead.
incus_net_problem() {
  local shown nic kind
  incus storage show default >/dev/null 2>&1 || return 0
  if ! shown=$(incus network show incusbr0 2>/dev/null); then
    printf '%s\n  %s\n' "This Incus has no network incusbr0, the bridge Heron's sandboxes use by that name. To make it:" \
      "incus network create incusbr0 ipv4.address=auto ipv4.nat=true ipv6.address=none"
    return
  fi
  if [[ $'\n'$shown$'\n' != *$'\nmanaged: true\n'* ]]; then
    printf '%s\n  %s\n' "incusbr0 on this PC is a bridge Incus does not manage, and Heron's sandboxes need Incus's own bridge by that name. Rename or remove that bridge, then:" \
      "incus network create incusbr0 ipv4.address=auto ipv4.nat=true ipv6.address=none"
    return
  fi
  if ! incus profile device get default eth0 type >/dev/null 2>&1; then
    printf '%s\n  %s\n' "The default profile of the default project has no network device eth0, where this script turns on port isolation, so that your machines using that profile cannot reach each other. To add one on incusbr0 (machines that use the default profile get it too):" \
      "incus profile device add default eth0 nic network=incusbr0 name=eth0"
    return
  fi
  # On a managed network it is a bridge when that network is one; else its nictype says.
  nic=$(incus profile device get default eth0 network 2>/dev/null) || nic=
  if [[ -n $nic ]]; then
    shown=$'\n'$(incus network show "$nic" 2>/dev/null) || shown=
    kind=
    if [[ $shown == *$'\ntype: '* ]]; then
      kind=${shown#*$'\ntype: '}
      kind=${kind%%$'\n'*}
    fi
  else
    kind=$(incus profile device get default eth0 nictype 2>/dev/null) || kind=
  fi
  if [[ -n $kind && $kind != bridge && $kind != bridged ]]; then
    echo "The default profile's eth0 is of type $kind, not on a bridge, and this script turns on port isolation for it, so that your machines using the default profile cannot reach each other: Incus allows that only for a NIC on a bridge. To go on, put that eth0 on a bridge (the machines that use the default profile move with it)."
  fi
}

step "0. Running kernel must have its modules on disk"
if [[ ! -d /usr/lib/modules/$(uname -r) ]]; then
  echo "Kernel $(uname -r) was upgraded but not rebooted; Incus needs modules it can't load (veth, vhost_vsock, dm_thin_pool)."
  echo "Reboot, then run this script again."
  exit 1
fi

# What this run changes on this PC, read from the PC itself, and a yes before any of it.
changes=()
[[ -e /var/lib/incus ]] || changes+=("Makes /var/lib/incus a new Btrfs subvolume, where Incus keeps its machines.")
packages=()
for package in incus lvm2 cdrtools jq; do
  pacman -Q "$package" >/dev/null 2>&1 || packages+=("$package")
done
[[ ${#packages[@]} -eq 0 ]] || changes+=("Installs with pacman: ${packages[*]}.")
grep -q '^root:' /etc/subuid && grep -q '^root:' /etc/subgid ||
  changes+=("Gives root the sub-user and sub-group IDs 1000000-1000999999 (/etc/subuid, /etc/subgid), for unprivileged containers.")
[[ " $(id -nG "$USER_NAME") " == *" incus-admin "* ]] ||
  changes+=("Adds $USER_NAME to the group incus-admin, which controls Incus and so is as powerful as root.")
if has_docker && ! docker_key_set; then
  if systemctl is-active --quiet docker; then
    changes+=("Adds \"ip-forward-no-drop\": true to /etc/docker/daemon.json (keeping a copy beside it) and restarts Docker: its running containers stop (unless live-restore is on), and those without a restart policy stay stopped.")
  else
    changes+=("Adds \"ip-forward-no-drop\": true to /etc/docker/daemon.json (keeping a copy beside it).")
  fi
fi
sites_bridge="Makes a second bridge, heronbr1 (10.43.84.1/24, no way out but Heron's site filter), and its ACL heron-sites."
isolation="the ACL no-private on the bridge incusbr0 (instances on it, in every project, reach no private address such as the LAN, Docker or Tailscale, and nothing over IPv6), and port isolation in the default profile of the default project (instances using it cannot reach each other)"
if ! command -v incus >/dev/null 2>&1; then
  changes+=("Sets Incus up: a storage pool named default in a sparse 200 GiB file in /var/lib/incus/disks (it takes disk space only as it fills), the bridge incusbr0 (IPv4 with NAT, no IPv6), and the default profile; with $isolation.")
  changes+=("$sites_bridge")
elif ! systemctl is-active --quiet incus.service; then
  changes+=("Incus does not run now, so what it has could not be read. Where not done yet: a storage pool named default in a sparse 200 GiB file; the bridge incusbr0 with IPv6 off; $isolation; the bridge heronbr1 for sites-only sandboxes. An existing security.acls list on incusbr0 is kept and no-private added to it. If Incus, once started in step 6, has a storage pool but not the bridge incusbr0, or a default profile without an eth0 on a bridge, the run stops there, with steps 1 to 6 done.")
else
  problem=$(incus_net_problem)
  if [[ -n $problem ]]; then
    printf 'Stopped before changing anything. %s\nThen run this script again.\n' "$problem"
    exit 1
  fi
  if [[ $(incus version | awk '/^Client/{c=$3} /^Server/{s=$3} END{print (c==s)}') != 1 ]] || pacman -Qu incus >/dev/null 2>&1; then
    changes+=("Restarts Incus to finish an upgrade of it: every running instance on this PC is stopped and started again.")
  fi
  if ! incus storage show default >/dev/null 2>&1; then
    changes+=("Sets Incus up: a storage pool named default in a sparse 200 GiB file in /var/lib/incus/disks (it takes disk space only as it fills), the bridge incusbr0 (IPv4 with NAT, no IPv6), and the default profile.")
  fi
  if incus network show incusbr0 >/dev/null 2>&1; then
    ipv6=$(incus network get incusbr0 ipv6.address)
    [[ -z $ipv6 || $ipv6 == none ]] ||
      changes+=("Turns IPv6 off on the bridge incusbr0 (it is $ipv6 now): every instance on it, yours too, keeps IPv4 only.")
    acls=$(incus network get incusbr0 security.acls)
    [[ ,$acls, == *,no-private,* ]] ||
      changes+=("Adds the ACL no-private to the bridge incusbr0 (its ACLs now: ${acls:-none}; they are kept): every instance on it, in every project and yours too, reaches no private address such as the LAN, Docker or Tailscale, and nothing over IPv6.")
    egress=$(incus network get incusbr0 security.acls.default.egress.action)
    ingress=$(incus network get incusbr0 security.acls.default.ingress.action)
    [[ -z $acls || ($egress == allow && $ingress == allow) ]] ||
      changes+=("Sets what incusbr0's ACLs do with traffic none of them names to allow (now: out ${egress:-reject}, in ${ingress:-reject}).")
  fi
  if incus network acl show no-private >/dev/null 2>&1 && ! incus network acl show no-private | grep -q '::/0'; then
    changes+=("Replaces the rules of the ACL no-private with Heron's: private IPv4 ranges and now all of IPv6.")
  fi
  [[ $(incus profile device get default eth0 security.port_isolation 2>/dev/null) == true ]] ||
    changes+=("Turns on port isolation for eth0 in the default profile of the default project: instances using it, yours too, can no longer reach each other.")
  incus network show heronbr1 >/dev/null 2>&1 || changes+=("$sites_bridge")
fi
added=$(ufw show added 2>/dev/null || true)
[[ $added == *" on incusbr0 "* && $added == *" on heronbr1 "* ]] ||
  changes+=("Adds UFW rules: guests on incusbr0 and heronbr1 may reach this PC only for DHCP and DNS (heronbr1's also Heron's site filter), and incusbr0's addresses are routed out to the internet.")
[[ -e /etc/systemd/system/heron-redirect.service ]] ||
  changes+=("Installs and starts the system service heron-redirect, which loads an nftables table of its own: the web of heronbr1's guests goes to Heron's site filter, and the rest of this PC is shut to them.")
changes+=("Starts and deletes test machines made from Debian 13 images it downloads: smoke-ct, smoke-vm and smoke-sites in the default project, smoke-web in ai-sandbox. Any of yours with one of those names is deleted.")
printf '\nThis run will change this PC:\n'
for change in "${changes[@]}"; do
  fold -s -w 94 <<<"$change" | sed 's/ *$//; 1s/^/  - /; 2,$s/^/    /'
done
echo "Nothing has been changed yet. Later, ./uninstall.sh prints the commands that undo these settings."
if [[ ${HERON_YES:-} == 1 ]]; then
  echo "HERON_YES=1: going on."
elif [[ -t 0 ]]; then
  read -r -p "Press Enter to go on, or Ctrl+C to stop. " _
else
  echo "Stopped: there is no terminal to ask on. To agree to the list above without one: sudo HERON_YES=1 bash ./setup-incus.sh"
  exit 1
fi
trap cleanup_smoke EXIT

step "1. Separate btrfs subvolume for Incus data (keeps VM disks out of snapper root snapshots)"
if [[ ! -e /var/lib/incus ]]; then
  btrfs subvolume create /var/lib/incus
else
  echo "/var/lib/incus is already there: no new subvolume."
fi
mkdir -p /var/lib/incus/disks
if [[ $incus_fs == btrfs ]]; then
  chattr +C /var/lib/incus/disks   # no copy-on-write for the storage loop file
fi

step "2. Install Incus"
# Incus lists these two only as optional: lvm2 for the storage pool of step 7, and cdrtools
# (mkisofs) for the disc that gives a virtual machine its agent (step 10).
# With HERON_YES=1 there may be nobody to answer pacman's own "Proceed with installation?".
if [[ ${HERON_YES:-} == 1 ]]; then
  pacman -S --needed --noconfirm incus lvm2 cdrtools jq
else
  pacman -S --needed incus lvm2 cdrtools jq
fi

step "3. Sub-UID/GID range for root (needed for unprivileged containers)"
grep -q '^root:' /etc/subuid || usermod -v 1000000-1000999999 root
grep -q '^root:' /etc/subgid || usermod -w 1000000-1000999999 root

step "4. Let $USER_NAME control Incus (root-equivalent, same as the docker group)"
usermod -aG incus-admin "$USER_NAME"

step "5. Stop Docker from dropping traffic for other bridges"
if has_docker; then
  if docker_key_set; then
    echo "Already set: Docker and its containers are left running."
  else
    mkdir -p /etc/docker
    if [[ -e /etc/docker/daemon.json ]]; then
      [[ -e /etc/docker/daemon.json.bak-pre-incus ]] || cp /etc/docker/daemon.json /etc/docker/daemon.json.bak-pre-incus
      jq '. + {"ip-forward-no-drop": true}' /etc/docker/daemon.json > /etc/docker/daemon.json.new
      # It may be kept private on purpose: keep its owner and mode.
      chmod --reference=/etc/docker/daemon.json /etc/docker/daemon.json.new
      chown --reference=/etc/docker/daemon.json /etc/docker/daemon.json.new
    else
      printf '{}\n' | jq '. + {"ip-forward-no-drop": true}' > /etc/docker/daemon.json.new
    fi
    mv /etc/docker/daemon.json.new /etc/docker/daemon.json
    if systemctl is-active --quiet docker; then
      echo "Restarting Docker to read it: containers without a restart policy stay stopped."
      systemctl restart docker
    fi
  fi
else
  echo "Docker is not installed, skipping."
fi

step "6. Start Incus now and at boot"
systemctl enable --now incus.socket incus.service
# A package upgrade (step 2, or any `pacman -Syu`) replaces Incus's files while the old daemon
# keeps running; that pair cannot run a command in a guest ("Failed to retrieve PID of executing
# child process"), so every smoke test below times out. This unit's stop shuts down every
# instance first; Incus starts again the ones that were running.
if [[ $(incus version | awk '/^Client/{c=$3} /^Server/{s=$3} END{print (c==s)}') != 1 ]]; then
  echo "Incus was upgraded but its daemon is still the old version: restarting it (running instances are stopped and started again)."
  systemctl restart incus.service
fi

# Incus did not run before step 6, so only now can it be read.
problem=$(incus_net_problem)
if [[ -n $problem ]]; then
  printf 'Stopped: Incus runs now, and it is not as Heron needs. %s\n%s\n' "$problem" \
    "Then run this script again: steps 1 to 6 above are done, and it finds them done."
  exit 1
fi

step "7. Initialize: LVM-thin pool in a 200 GiB sparse file, NAT bridge, default profile"
if ! incus storage show default >/dev/null 2>&1; then
  incus admin init --preseed <<'EOF'
networks:
- name: incusbr0
  type: bridge
  config:
    ipv4.address: auto
    ipv4.nat: "true"
    ipv6.address: none
storage_pools:
- name: default
  driver: lvm
  config:
    size: 200GiB
profiles:
- name: default
  devices:
    root:
      path: /
      pool: default
      type: disk
    eth0:
      name: eth0
      network: incusbr0
      type: nic
EOF
else
  echo "Already initialized, skipping."
fi

step "8. UFW: guests may reach host only for DHCP + DNS; outbound internet is routed"
GW4=$(incus network get incusbr0 ipv4.address | cut -d/ -f1)
[[ -n $GW4 ]] || { echo "FAILED: incusbr0 has no ipv4.address"; exit 1; }
ufw allow in on incusbr0 to any port 67 proto udp
ufw delete allow in on incusbr0 to any port 53 >/dev/null 2>&1 || true
ufw allow in on incusbr0 to "$GW4" port 53
CIDR4=$(incus network get incusbr0 ipv4.address | sed 's|\.[0-9]\+/|.0/|')
ufw route allow in on incusbr0 from "$CIDR4"

step "8b. Isolation: guests cannot reach the LAN, Docker, Tailscale, or each other"
# Over IPv6 a guest would reach the LAN and this PC's own services, and an Incus set up before
# this script keeps IPv6 on its bridge. So IPv6 is off, and no-private rejects all of it too, so
# that turning it on again opens no way around the IPv4 rules. DHCP, DNS and neighbour discovery
# with the bridge itself pass before any ACL.
ipv6=$(incus network get incusbr0 ipv6.address)
if [[ -n $ipv6 && $ipv6 != none ]]; then
  echo "Turning IPv6 off on incusbr0 (it was $ipv6): instances on it keep IPv4 only."
  incus network set incusbr0 ipv6.address=none
fi
incus network acl show no-private >/dev/null 2>&1 || incus network acl create no-private
incus network acl edit no-private <<'EOF'
egress:
- action: reject
  destination: 10.0.0.0/8
  state: enabled
- action: reject
  destination: 172.16.0.0/12
  state: enabled
- action: reject
  destination: 192.168.0.0/16
  state: enabled
- action: reject
  destination: 100.64.0.0/10
  state: enabled
- action: reject
  destination: 169.254.0.0/16
  state: enabled
- action: reject
  destination: 198.18.0.0/15
  state: enabled
- action: reject
  destination: ::/0
  state: enabled
EOF
# Added to the bridge's own list of ACLs, which is kept.
acls=$(incus network get incusbr0 security.acls)
[[ ,$acls, == *,no-private,* ]] || acls=${acls:+$acls,}no-private
incus network set incusbr0 security.acls="$acls" \
  security.acls.default.egress.action=allow security.acls.default.ingress.action=allow
# The ACL does not filter traffic between two guests on the same bridge; port isolation does.
incus profile device set default eth0 security.port_isolation=true

step "8c. Sites-only sandboxes: a second bridge whose only way out is Heron's site filter"
# Its guests get an address but no route out: no NAT, and the host does not route for them.
incus network show heronbr1 >/dev/null 2>&1 ||
  incus network create heronbr1 ipv4.address=10.43.84.1/24 ipv4.nat=false ipv4.routing=false ipv6.address=none
# Every name answers with the bridge itself; nothing is asked upstream, so no DNS leaks out.
incus network set heronbr1 raw.dnsmasq="$(printf 'no-resolv\nno-hosts\ndhcp-ignore-names\naddress=/#/10.43.84.1\nlocal=/#/\n')"
# Out of the bridge only to the site filter's two ports on the bridge's own address.
incus network acl show heron-sites >/dev/null 2>&1 || incus network acl create heron-sites
incus network acl edit heron-sites <<'EOF'
egress:
- action: allow
  destination: 10.43.84.1/32
  protocol: tcp
  destination_port: 8143,8180
  state: enabled
EOF
incus network set heronbr1 security.acls=heron-sites \
  security.acls.default.egress.action=reject security.acls.default.ingress.action=allow
# DHCP, and DNS and the site filter on the bridge's own address only. Not "to any port 53":
# Incus lets a guest's DNS through to every address of this PC, and incusbr0's resolver on
# 10.43.83.1 answers any name by asking the internet, which would let a sandbox that should
# reach only named sites send and fetch data in DNS queries.
ufw allow in on heronbr1 to any port 67 proto udp
ufw delete allow in on heronbr1 to any port 53 >/dev/null 2>&1 || true
ufw allow in on heronbr1 to 10.43.84.1 port 53
ufw allow in on heronbr1 to 10.43.84.1 port 8143,8180 proto tcp
# The web of those guests (ports 443 and 80 of the bridge, where every name points) goes to the
# site filter, which runs as the user's own service heron-proxy (./install.sh --sandboxes installs it).
# The chain `host` keeps them from the rest of this PC whatever UFW and Incus allow: anything
# else they send to this PC, incusbr0's resolver among it, is dropped.
install -Dm644 /dev/stdin /etc/heron/redirect.nft <<'EOF'
table inet heron
delete table inet heron
table inet heron {
	chain web {
		type nat hook prerouting priority dstnat; policy accept;
		iifname "heronbr1" ip daddr 10.43.84.1 tcp dport 80 redirect to :8180
		iifname "heronbr1" ip daddr 10.43.84.1 tcp dport 443 redirect to :8143
	}
	chain host {
		type filter hook input priority filter; policy accept;
		iifname != "heronbr1" accept
		ct state established,related accept
		ip daddr { 10.43.84.1, 255.255.255.255 } udp dport 67 accept
		ip daddr 10.43.84.1 udp dport 53 accept
		ip daddr 10.43.84.1 tcp dport { 53, 8143, 8180 } accept
		drop
	}
}
EOF
install -Dm644 "$HERE/systemd/heron-redirect.service" /etc/systemd/system/heron-redirect.service
systemctl daemon-reload
systemctl enable heron-redirect.service
systemctl restart heron-redirect.service

wait_exec() { # instance, seconds, command...
  local name=$1 secs=$2; shift 2
  for ((i = 0; i < secs; i++)); do
    incus exec "$name" -- "$@" 2>/dev/null && return 0
    sleep 1
  done
  echo "FAILED: $name did not answer within ${secs}s"; return 1
}
net_check='getent hosts deb.debian.org && exec 3<>/dev/tcp/deb.debian.org/80 && echo NET-OK'

step "9. Smoke test: container"
incus delete -f smoke-ct 2>/dev/null || true
incus launch images:debian/13 smoke-ct
wait_exec smoke-ct 60 bash -c "$net_check"
incus delete -f smoke-ct

step "10. Smoke test: virtual machine (1 GiB RAM)"
if [[ -e /dev/kvm ]]; then
  incus delete -f smoke-vm 2>/dev/null || true
  incus launch images:debian/13 smoke-vm --vm -c limits.memory=1GiB -c limits.cpu=2
  wait_exec smoke-vm 120 bash -c "uname -r && $net_check"
  incus delete -f smoke-vm
else
  echo "SKIPPED: this PC has no /dev/kvm, so Incus cannot run virtual machines here, and the sandbox templates that are virtual machines will not start; containers work. To have them: turn on virtualization (Intel VT-x or AMD SVM) in the firmware settings, or nested virtualization if this PC is itself a virtual machine, then run this script again."
fi

step "11. Smoke test: a sites-only container"
incus delete -f smoke-sites 2>/dev/null || true
incus launch images:debian/13 smoke-sites --network heronbr1
# Every name is the bridge, and nothing else can be reached: not the internet, and not
# incusbr0's resolver, which would answer any name from the internet.
wait_exec smoke-sites 60 bash -c 'getent hosts example.org | grep -q "^10\.43\.84\.1 " && echo DNS-OK'
host_full=$(uname -n)
host_short=${host_full%%.*}
check_names=("$host_full")
[[ $host_short == "$host_full" ]] || check_names+=("$host_short")
for host_label in "${check_names[@]}"; do
  [[ -n $host_label ]] || continue
  # Inside Debian 13, dotless hostnames either fail to resolve (NXDOMAIN on *.incus) or must
  # resolve only to the bridge itself — never to /etc/hosts entries like 127.0.1.1.
  if resolved=$(incus exec smoke-sites -- getent hosts "$host_label" 2>/dev/null); then
    if [[ -n $resolved ]] && { ! grep -q '^10\.43\.84\.1 ' <<<"$resolved" || grep -qv '^10\.43\.84\.1 ' <<<"$resolved"; }; then
      echo "FAILED: smoke-sites resolved host name '$host_label' to '$resolved' instead of 10.43.84.1"
      exit 1
    fi
  fi
  # Also query heronbr1's dnsmasq directly so dotless names from /etc/hosts are checked too.
  if command -v dig >/dev/null 2>&1; then
    direct=$(dig +short @10.43.84.1 "$host_label" A)
  else
    direct=$(python3 - "$host_label" <<'PY'
import socket, sys
name = sys.argv[1]
q = b"\x12\x34\x01\x00\x00\x01\x00\x00\x00\x00\x00\x00"
for part in name.encode("ascii").split(b"."):
    q += bytes([len(part)]) + part
q += b"\x00\x00\x01\x00\x01"
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
s.settimeout(2)
s.sendto(q, ("10.43.84.1", 53))
r, _ = s.recvfrom(512)
i = 12
while i < len(r) and r[i] != 0:
    i += 1 + r[i]
i += 5
ips = []
for _ in range(int.from_bytes(r[6:8], "big")):
    if r[i] & 0xC0 == 0xC0:
        i += 2
    else:
        while i < len(r) and r[i] != 0:
            i += 1 + r[i]
        i += 1
    rtype, _, _, rdlen = int.from_bytes(r[i:i+2], "big"), r[i+2:i+4], r[i+4:i+8], int.from_bytes(r[i+8:i+10], "big")
    i += 10
    if rtype == 1 and rdlen == 4:
        ips.append(".".join(str(b) for b in r[i:i+4]))
    i += rdlen
print("\n".join(ips))
PY
)
  fi
  if [[ $direct != "10.43.84.1" ]]; then
    echo "FAILED: heronbr1 DNS resolved '$host_label' to '${direct:-nothing}' instead of 10.43.84.1"
    exit 1
  fi
done
echo "DNS-HOST-OK: ${check_names[*]} does not leak /etc/hosts"
other_resolver=$(incus network get incusbr0 ipv4.address | cut -d/ -f1)
for way_out in 1.1.1.1/443 "$other_resolver/53"; do
  if incus exec smoke-sites -- timeout 5 bash -c "exec 3<>/dev/tcp/$way_out" 2>/dev/null; then
    echo "FAILED: smoke-sites reached $way_out directly"; incus delete -f smoke-sites; exit 1
  fi
done
echo "BLOCKED-OK: no way out but the site filter"
incus delete -f smoke-sites

step "12. Smoke test: the web through the site filter"
# The filter lets through only sandboxes Heron made, so this one is made as Heron makes them: in
# its project, which wants every instance to name its limits, and given one site.
if ! ss -ltnH 'sport = :8180' | grep -q 10.43.84.1; then
  echo "NOT CHECKED: Heron's site filter does not run yet. Run ./install.sh --sandboxes as $USER_NAME, then run this script again."
elif ! incus project show ai-sandbox >/dev/null 2>&1; then
  echo "NOT CHECKED: Heron has not made its Incus project yet. Start one sandbox through Heron, then run this script again."
else
  incus delete -f --project ai-sandbox smoke-web 2>/dev/null || true
  if incus profile show --project ai-sandbox sites >/dev/null 2>&1; then
    net_args=(--profile default --profile sites)
  else
    net_args=(--network heronbr1)
  fi
  if ! incus launch images:debian/13 smoke-web --project ai-sandbox "${net_args[@]}" \
    -c limits.cpu=1 -c limits.memory=512MiB -d root,size=4GiB \
    -c user.heron.network=sites -c user.heron.sites=deb.debian.org; then
    echo "FAILED: could not start smoke-web in Heron's project (its budget may be full: delete a sandbox, then run this again)"
    exit 1
  fi
  # The site's own answer, not the filter's refusal: that one says X-Heron-Blocked.
  web='exec 3<>/dev/tcp/deb.debian.org/80 && printf "HEAD / HTTP/1.1\r\nHost: deb.debian.org\r\nConnection: close\r\n\r\n" >&3 && cat <&3'
  reached() { [[ $answer == "HTTP/1."[01]" "* && $answer != *X-Heron-Blocked* ]]; }
  answer=
  for ((i = 0; i < 30; i++)); do
    answer=$(incus exec --project ai-sandbox smoke-web -- timeout 10 bash -c "$web" 2>/dev/null) || true
    reached && break
    sleep 1
  done
  incus delete -f --project ai-sandbox smoke-web
  if ! reached; then
    echo "FAILED: smoke-web did not reach deb.debian.org through the site filter. It got:"
    printf '%s\n' "${answer:-nothing}" | tr -d '\r' | head -5
    echo "  The filter's log, as $USER_NAME: journalctl --user -u heron-proxy -n 50"
    exit 1
  fi
  echo "WEB-OK: deb.debian.org through the site filter"
fi

step "Done. Restart the PC, so that '$USER_NAME' and the services Heron runs as $USER_NAME get the incus-admin group. Logging out is not enough while any session of yours stays open: your services keep the groups they started with."
