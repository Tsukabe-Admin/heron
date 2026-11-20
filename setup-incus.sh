#!/usr/bin/env bash
# One-time Incus setup for the AI sandbox shell.
# Run from your normal account:  sudo bash ~/chat/setup-incus.sh
set -euo pipefail
[[ $EUID -eq 0 ]] || { echo "Run with sudo."; exit 1; }
USER_NAME=${SUDO_USER:?Run via sudo from your normal account}
step() { printf '\n==> %s\n' "$*"; }

step "0. Running kernel must have its modules on disk"
if [[ ! -d /usr/lib/modules/$(uname -r) ]]; then
  echo "Kernel $(uname -r) was upgraded but not rebooted; Incus needs modules it can't load (veth, vhost_vsock, dm_thin_pool)."
  echo "Reboot, then run this script again."
  exit 1
fi

step "1. Separate btrfs subvolume for Incus data (keeps VM disks out of snapper root snapshots)"
if [[ ! -e /var/lib/incus ]]; then
  btrfs subvolume create /var/lib/incus
fi
mkdir -p /var/lib/incus/disks
chattr +C /var/lib/incus/disks   # no copy-on-write for the storage loop file

step "2. Install Incus"
pacman -S --needed incus

step "3. Sub-UID/GID range for root (needed for unprivileged containers)"
grep -q '^root:' /etc/subuid || usermod -v 1000000-1000999999 root
grep -q '^root:' /etc/subgid || usermod -w 1000000-1000999999 root

step "4. Let $USER_NAME control Incus (root-equivalent, same as the docker group)"
usermod -aG incus-admin "$USER_NAME"

step "5. Stop Docker from dropping traffic for other bridges"
[[ -e /etc/docker/daemon.json.bak-pre-incus ]] || cp /etc/docker/daemon.json /etc/docker/daemon.json.bak-pre-incus
jq '. + {"ip-forward-no-drop": true}' /etc/docker/daemon.json > /etc/docker/daemon.json.new
if cmp -s /etc/docker/daemon.json /etc/docker/daemon.json.new; then
  rm /etc/docker/daemon.json.new   # already set: leave Docker and its containers running
else
  mv /etc/docker/daemon.json.new /etc/docker/daemon.json
  systemctl restart docker
fi

step "6. Start Incus now and at boot"
systemctl enable --now incus.socket incus.service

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
  config:
    security.secureboot: "false"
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
ufw allow in on incusbr0 to any port 67 proto udp
ufw allow in on incusbr0 to any port 53
CIDR4=$(incus network get incusbr0 ipv4.address | sed 's|\.[0-9]\+/|.0/|')
ufw route allow in on incusbr0 from "$CIDR4"

step "8b. Isolation: guests cannot reach the LAN, Docker, Tailscale, or each other"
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
EOF
incus network set incusbr0 security.acls=no-private \
  security.acls.default.egress.action=allow security.acls.default.ingress.action=allow
# The ACL does not filter traffic between two guests on the same bridge; port isolation does.
incus profile device set default eth0 security.port_isolation=true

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
incus delete -f smoke-vm 2>/dev/null || true
incus launch images:debian/13 smoke-vm --vm -c limits.memory=1GiB -c limits.cpu=2
wait_exec smoke-vm 120 bash -c "uname -r && $net_check"
incus delete -f smoke-vm

step "Done. Log out and back in (or reboot) so '$USER_NAME' gets the incus-admin group."
