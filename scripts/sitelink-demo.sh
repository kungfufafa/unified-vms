#!/usr/bin/env bash
# LOCAL DEMO, not an installer: `bash scripts/sitelink-demo.sh`
# Starts the Site Link hub, a gateway, and an agent on loopback, sends GET /api/health through
# the tunnel, and keeps all three running until Ctrl+C. See docs/SITE_LINK_DEPLOY.md.
# Needs bash for /dev/tcp.
set -eu
cd "$(dirname "$0")/.."
if command -v cygpath >/dev/null; then
    . scripts/env.sh
fi
cargo build -p unified-vms-sitelink -p unified-vms-gateway

random_hex() {
    od -An -tx1 -N16 /dev/urandom | tr -d ' \n'
}
token=$(random_hex)
hex=$(random_hex)
site="${hex:0:8}-${hex:8:4}-${hex:12:4}-${hex:16:4}-${hex:20:12}"
data=$(mktemp -d)
pids=
cleanup() {
    if [ -n "$pids" ]; then
        kill $pids 2>/dev/null || true
        # The gateway holds its database files until it has exited.
        wait $pids 2>/dev/null || true
    fi
    rm -rf "$data"
}
trap cleanup EXIT
trap 'exit 130' INT TERM

wait_port() {
    for _ in $(seq 100); do
        if (exec 3<>"/dev/tcp/127.0.0.1/$1") 2>/dev/null; then
            return
        fi
        sleep 0.2
    done
    echo "sitelink-demo: nothing listens on 127.0.0.1:$1" >&2
    exit 1
}

# Sends one request line to the hub's center listener and prints the detail of its OK.
# With a second argument, sends it on the same connection after the OK and prints the reply.
hub() {
    exec 3<>/dev/tcp/127.0.0.1/7701
    printf '%s\n' "$1" >&3
    read -r reply <&3
    case "$reply" in
        OK*) ;;
        *) echo "sitelink-demo: the hub answered '$reply'" >&2; exit 1 ;;
    esac
    if [ $# -eq 1 ]; then
        echo "${reply#OK }"
    else
        printf '%s' "$2" >&3
        cat <&3
    fi
    exec 3<&-
}

SITELINK_OWNER_TOKEN=$token target/debug/sitelink-hub &
pids="$pids $!"
target/debug/unified-vms-gateway --site-link-listen 127.0.0.1:8081 --data-dir "$data" \
    --ephemeral-secrets &
pids="$pids $!"
wait_port 7701
wait_port 8081

code=$(hub "MINT $token $site 600")
echo "Pairing code: $code"
SITELINK_CODE=$code target/debug/sitelink-agent --hub 127.0.0.1:7700 --gateway 127.0.0.1:8081 &
pids="$pids $!"
tries=0
until [ "$(hub "STATUS $token $site")" = online ]; do
    tries=$((tries + 1))
    if [ "$tries" -ge 100 ]; then
        echo "sitelink-demo: the agent did not come online" >&2
        exit 1
    fi
    sleep 0.2
done

echo "GET /api/health through the tunnel answered:"
hub "SITE $token $site" $'GET /api/health HTTP/1.1\r\nHost: shop\r\nConnection: close\r\n\r\n'
echo
echo "Hub, gateway and agent are running. Press Ctrl+C to stop them."
wait
