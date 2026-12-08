#!/bin/sh
# Builds and runs the desktop app for development.
#
# On macOS every rebuild gives the binary a new ad-hoc signature, and the Keychain then asks
# again for each saved device password, whatever was answered before. Signing the build with
# one lasting identity under one fixed identifier makes "Always Allow" hold across rebuilds.
# The identity is the first usable "Apple Development" one in the keychain, or VMS_DEV_SIGN_ID.
set -eu
cd "$(dirname "$0")/.."

cargo build -p unified-vms
bin=target/debug/unified-vms

if [ "$(uname)" = Darwin ]; then
    # An identity whose key can't be used here is skipped for the next one.
    signed=
    for identity in ${VMS_DEV_SIGN_ID:-$(security find-identity -v -p codesigning |
        awk '/Apple Development/ { print $2 }')}; do
        if codesign --force --sign "$identity" \
            --identifier com.kungfufafa.unified-vms.dev "$bin" 2>/dev/null; then
            signed=1
            break
        fi
    done
    if [ -z "$signed" ]; then
        echo "run-dev: could not sign the build; the Keychain will ask after every rebuild" >&2
    fi
fi

exec "$bin" "$@"
