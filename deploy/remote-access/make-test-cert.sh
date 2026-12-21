#!/usr/bin/env bash
set -euo pipefail

if [[ $# -ne 2 || -z ${2-} ]]; then
  echo "Usage: $0 NEW_OUTPUT_DIR SUBJECT_ALT_NAME (e.g. IP:127.0.0.1,DNS:localhost)" >&2
  exit 2
fi

umask 077
mkdir -- "$1"
(
  cd -- "$1"
  openssl req -x509 -newkey rsa:2048 -sha256 -nodes -days 30 \
    -subj "/CN=Unified VMS test certificate" \
    -addext "subjectAltName=$2" -addext "basicConstraints=critical,CA:FALSE" \
    -keyout key.pem -out cert.pem
)
