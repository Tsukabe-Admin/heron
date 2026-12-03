#!/usr/bin/env bash
# Shows that the dashboard sees what is really there.
#
#   dashboard/check.sh
#
# It starts one of each kind that costs nothing (a sandbox container and a sandbox virtual
# machine through the real MCP server, and a Docker container), asks the dashboard what it
# sees (`--json`, the same code the window runs) and compares that with what Incus, Docker,
# Ollama and Tern say themselves at the same moment. Then it removes what it started and
# counts what is left over. Agents and model runtimes cannot be started for free: there the
# ones already running are the test.
#
# Run it in a Tern tab: the sandboxes must then carry that tab's name.
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1

cargo build --quiet -p heron -p heron-server || exit 1
dashboard=target/debug/heron
server=target/debug/heron-server
container=heron-check-$$
failures=0
sandboxes=()

say() { printf '\n== %s\n' "$*"; }
same() { # same <what> <what the dashboard says> <what the tool says>
  if [[ $2 != "$3" ]]; then
    printf 'FAIL  %s\n      dashboard: %s\n      tool:      %s\n' "$1" "${2//$'\n'/ }" "${3//$'\n'/ }"
    failures=$((failures + 1))
  elif [[ $2 == *$'\n'* ]]; then
    printf 'ok    %-42s %s lines, the same\n' "$1" "$(wc -l <<<"$2")"
  else
    printf 'ok    %-42s %s\n' "$1" "${2:-nothing}"
  fi
}
# Icon characters that terminals put in titles are not part of a name (see model.rs).
plain() { jq -r 'gsub("[\\x{E000}-\\x{F8FF}\\x{F0000}-\\x{FFFFD}\\x{100000}-\\x{10FFFD}]"; "") | gsub("^\\s+|\\s+$"; "")'; }

# One tool call through the MCP server, as an agent's harness makes it. Prints the answer.
# The action log goes to a throwaway place, so the real one is not filled with test lines.
mcp() { # mcp <tool> <arguments as JSON>
  XDG_STATE_HOME=${state:?} python3 - "$server" "$1" "$2" <<'EOF'
import json, subprocess, sys
server, tool, arguments = sys.argv[1], sys.argv[2], json.loads(sys.argv[3])
p = subprocess.Popen([server], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
def send(message):
    p.stdin.write(json.dumps(message) + "\n"); p.stdin.flush()
def call(method, params):
    send({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
    while True:
        reply = json.loads(p.stdout.readline())
        if reply.get("id") == 1:
            return reply
call("initialize", {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "check", "version": "0"}})
send({"jsonrpc": "2.0", "method": "notifications/initialized"})
result = call("tools/call", {"name": tool, "arguments": arguments})["result"]
print("\n".join(part.get("text", "") for part in result["content"]))
p.stdin.close()
p.stdout.close()
try:
    p.wait(timeout=10)
except subprocess.TimeoutExpired:
    pass  # left running: "processes of the check left over" counts it
sys.exit(1 if result.get("isError") else 0)
EOF
}

remove_everything() {
  for sandbox in "${sandboxes[@]}"; do
    [[ -n $sandbox ]] || continue
    mcp destroy "{\"env_id\": \"$sandbox\"}" >/dev/null 2>&1 || true
  done
  sandboxes=()
  docker rm --force "$container" >/dev/null 2>&1 || true
  if [[ -n ${state:-} ]]; then
    rm -rf "$state"
    state=
  fi
}
state=$(mktemp -d)
trap remove_everything EXIT
before_incus=$(incus list --all-projects --format csv --columns n | wc -l)
before_docker=$(docker ps --all --quiet | wc -l)

say "Start one of each kind"
for template in debian-13 debian-13-vm; do
  answer=$(mcp spawn_env "{\"template\": \"$template\", \"task\": \"dashboard check\", \"ttl_minutes\": 10}") || {
    echo "could not start $template: $answer"
    remove_everything
    exit 1
  }
  sandboxes+=("$(sed -n 's/^env_id: //p' <<<"$answer")")
  echo "sandbox ${sandboxes[-1]}"
done
docker run --detach --name "$container" --network none alpine sleep 600 >/dev/null || {
  echo "could not start a Docker container"
  remove_everything
  exit 1
}
echo "docker container $container"

say "What the dashboard sees, against what the tools say"
sight=$("$dashboard" --json)
items() { jq -r "$1" <<<"$sight" | sort; }
jq -r '.sources[] | select(.missing != null) | "note: \(.name) did not answer: \(.missing)"' <<<"$sight"

same "Incus instances" "$(items '.items[] | select(.source == "incus") | .name')" \
  "$(incus list --all-projects --format csv --columns n | sort)"
same "Incus instances that run" "$(items '.items[] | select(.source == "incus" and .running) | .name')" \
  "$(incus list --all-projects --format csv --columns n status=running | sort)"
same "Docker containers" "$(items '.items[] | select(.source == "docker") | .name')" \
  "$(docker ps --all --format '{{.Names}}' | sort)"
same "Docker containers that run" "$(items '.items[] | select(.source == "docker" and .running) | .name')" \
  "$(docker ps --format '{{.Names}}' | sort)"
same "models Ollama has loaded" "$(items '.items[] | select(.detail.runtime == "ollama") | .detail.loaded[].name')" \
  "$(ollama ps 2>/dev/null | awk 'NR > 1 { sub(/:latest$/, "", $1); print $1 }' | sort)"
same "agents, by process" "$(items '.items[] | select(.kind == "agent" and .detail.worker == null and .detail.harness != "antigravity") | .detail.pid')" \
  "$(ps -eo pid=,tty=,comm= | awk '$2 != "?" && ($3 == "omp" || $3 == "claude" || $3 == "codex" || $3 == "opencode" || $3 == "agy") { print $1 }' | sort)"
tern_titles=$(tern ls --json)
same "agents' names, by Tern pane" \
  "$(items '.items[] | select(.kind == "agent" and .detail.pane != null) | "\(.detail.pane) \(.name)"')" \
  "$(for pane in $(jq -r '.items[] | select(.kind == "agent") | .detail.pane // empty' <<<"$sight"); do
    printf '%s %s\n' "$pane" "$(jq --argjson pane "$pane" '.sessions[].tabs[].blocks[] | select(.id == $pane) | .title' <<<"$tern_titles" | plain)"
  done | sort)"

say "What it says about the things just started"
this_tab=$(jq --argjson pane "${TERN_PANE:-0}" '.sessions[].tabs[].blocks[] | select(.id == $pane) | .title' <<<"$tern_titles" | plain)
jq -r --arg a "${sandboxes[0]}" --arg b "${sandboxes[1]}" --arg c "$container" \
  '.items[] | select(.name == $a or .name == $b or .name == $c)
   | "\(.name): \(.isolation), running \(.running), network \(.uses.network), started by \"\(.started_by)\""' <<<"$sight"
same "kinds: container, vm, container" \
  "$(jq -r --arg a "${sandboxes[0]}" --arg b "${sandboxes[1]}" --arg c "$container" \
    '[$a, $b, $c][] as $name | .items[] | select(.name == $name) | "\(.isolation) \(.running) \(.uses.network)"' <<<"$sight")" \
  $'container true none\nvm true none\ncontainer true none'
if [[ -n $this_tab ]]; then
  same "sandboxes carry this tab's name" \
    "$(jq -r --arg a "${sandboxes[0]}" --arg b "${sandboxes[1]}" '.items[] | select(.name == $a or .name == $b) | .started_by' <<<"$sight" | sort -u)" \
    "$this_tab"
else
  echo "note: not run in a Tern tab, so who started the sandboxes was not checked"
fi

say "Remove them, and look again"
started=("${sandboxes[@]}")
remove_everything
sight=$("$dashboard" --json)
same "nothing of the check is left on the wall" \
  "$(jq -r --arg a "${started[0]}" --arg b "${started[1]}" --arg c "$container" '[.items[] | select(.name == $a or .name == $b or .name == $c)] | length' <<<"$sight")" 0
same "Incus instances, as before" "$(incus list --all-projects --format csv --columns n | wc -l)" "$before_incus"
same "Docker containers, as before" "$(docker ps --all --quiet | wc -l)" "$before_docker"
same "processes of the check left over" "$(pgrep -fc "^$server")" 0

say "$failures failed"
exit "$((failures > 0))"
