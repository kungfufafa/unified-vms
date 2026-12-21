#!/usr/bin/env bash
set -euo pipefail

if [[ $# -gt 1 ]]; then
  echo "Usage: $0 [serve|funnel]" >&2
  exit 2
fi

mode=${1-serve}
case "$mode" in
  serve) ;;
  funnel) echo "Funnel exposes the gateway to the public internet." >&2 ;;
  *) echo "Usage: $0 [serve|funnel]" >&2; exit 2 ;;
esac

exec tailscale "$mode" --bg --https=443 http://127.0.0.1:8080
