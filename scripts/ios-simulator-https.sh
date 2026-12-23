#!/bin/sh
# HTTPS on iOS, checked by the system's trust store (runtime/tls.c): a
# program built for the iOS simulator reaches a real site and refuses an
# expired certificate and one for another name (run by scripts/test-mac.sh).
#
#     scripts/ios-simulator-https.sh [device]
#
# Needs `dst` built (target/debug/dst), Xcode, network access, and a booted
# simulator (`booted`, or the device named).
set -eu

device=${1:-${DESTRIER_IOS_SIMULATOR:-booted}}
work=$(mktemp -d)
DESTRIER_DEV_OUTPUT="$work/https" target/debug/dst build --target ios-simulator tests/ios/https.dst
xcrun simctl spawn "$device" "$work/https" | tee "$work/out.txt"
expect() {
    if ! grep -q "^$1" "$work/out.txt"; then
        echo "expected a line starting with: $1"
        exit 1
    fi
}
expect "https://github.com trusted"
expect "https://expired.badssl.com refused: .*not trusted"
expect "https://wrong.host.badssl.com refused: .*not trusted"
echo "HTTPS in the iOS simulator trusts what the system trusts"
