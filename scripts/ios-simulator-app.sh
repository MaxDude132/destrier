#!/bin/sh
# An app bundled for the iOS simulator (`dst bundle --target ios-simulator`),
# installed, started and checked: still running after a while, with no
# graphics error, and a screen that is not one plain color (CI's `ios
# simulator` job). The screen is saved as target/ios-app.png.
#
#     scripts/ios-simulator-app.sh [device]
#
# Needs `dst` built (target/debug/dst), Xcode, and a booted simulator
# (`booted`, or the device named).
set -eu

device=${1:-${DESTRIER_IOS_SIMULATOR:-booted}}
work=$(mktemp -d)
cp tests/android/tap.dst "$work/"
target/debug/dst bundle --target ios-simulator --id org.destrier.tap --build 7 "$work/tap.dst"
# The keys App Store Connect reads (issue #273).
plist="$work/Tap.app/Info.plist"
build=$(/usr/libexec/PlistBuddy -c "Print :CFBundleVersion" "$plist")
platform=$(/usr/libexec/PlistBuddy -c "Print :DTPlatformName" "$plist")
xcode=$(/usr/libexec/PlistBuddy -c "Print :DTXcode" "$plist")
echo "build $build, platform $platform, Xcode $xcode"
if [ "$build" != 7 ] || [ "$platform" != iphonesimulator ] || [ -z "$xcode" ]; then
    echo "the app's Info.plist lacks its build number or Xcode's keys"
    exit 1
fi
# Privacy manifests for the app and its frameworks (issue #274).
for manifest in "$work/Tap.app/PrivacyInfo.xcprivacy" \
    "$work/Tap.app/Frameworks/SDL3.framework/PrivacyInfo.xcprivacy" \
    "$work/Tap.app/Frameworks/wgpu_native.framework/PrivacyInfo.xcprivacy"; do
    plutil -lint "$manifest"
done
if ! grep -q NSPrivacyAccessedAPICategoryFileTimestamp "$work/Tap.app/PrivacyInfo.xcprivacy"; then
    echo "the app's privacy manifest gives no reason for file timestamps"
    cat "$work/Tap.app/PrivacyInfo.xcprivacy"
    exit 1
fi
xcrun simctl install "$device" "$work/Tap.app"
# Twelve pool threads, whatever the machine's cores: the window's layout
# then splits across them, as on a Mac with many cores (issue #277: the main
# thread slept for good, and the screen stayed black).
SIMCTL_CHILD_DESTRIER_THREADS=12 \
    xcrun simctl launch --stdout="$work/out.txt" --stderr="$work/err.txt" "$device" org.destrier.tap
sleep 10
mkdir -p target
xcrun simctl io "$device" screenshot target/ios-app.png
echo "== output"; cat "$work/out.txt" || true
echo "== errors"; cat "$work/err.txt" || true
if ! pgrep -f "Tap.app/tap" > /dev/null; then
    echo "the app is not running; the simulator's log:"
    xcrun simctl spawn "$device" log show --last 2m --style compact \
        --predicate 'process == "tap" OR eventMessage CONTAINS "org.destrier.tap"' | tail -80
    exit 1
fi
if grep -q "graphics:" "$work/err.txt"; then
    echo "the app could not draw"
    exit 1
fi
# How many colors the app's part of the screen shows, below the status bar
# (whose clock and icons have colors of their own even on a black screen),
# from a BMP copy (sips) read here.
sips -s format bmp target/ios-app.png --out "$work/screen.bmp" > /dev/null
colors=$(python3 - "$work/screen.bmp" <<'PYTHON'
import struct, sys
data = open(sys.argv[1], "rb").read()
start = struct.unpack_from("<I", data, 10)[0]
width, height = struct.unpack_from("<ii", data, 18)
bits = struct.unpack_from("<H", data, 28)[0] // 8
stride = (width * bits + 3) // 4 * 4
rows = abs(height)
seen = set()
# Rows from a twelfth of the way down (below the status bar, above the
# first widgets) to near the bottom, top first.
for row in range(rows // 12, rows * 19 // 20, 7):
    stored = row if height < 0 else rows - 1 - row
    line = start + stored * stride
    for column in range(0, width, 7):
        at = line + column * bits
        seen.add(data[at:at + 3])
print(len(seen))
PYTHON
)
echo "colors below the status bar: $colors"
if [ "$colors" -lt 3 ]; then
    echo "the app's screen is blank"
    echo "the simulator's log:"
    xcrun simctl spawn "$device" log show --last 1m --style compact \
        --predicate 'process == "tap"' | tail -40
    exit 1
fi
# The app writes what it read of its secrets in its Documents folder.
documents="$(xcrun simctl get_app_container "$device" org.destrier.tap data)/Documents"
echo "== secret.txt"; cat "$documents/secret.txt" || true
if ! grep -q "kept secret none" "$documents/secret.txt"; then
    echo "the app did not read its secrets as it started"
    exit 1
fi
# `ask_push`: the answer comes from Apple's push service by way of the Mac
# (a token, or why there is none: an ad-hoc signed app has no
# aps-environment). iOS tells the app nothing until that service was
# reached, which a Mac in CI may never do: so no answer is only told, with
# what the simulator logged of it.
for _ in 1 2 3 4 5 6; do
    grep -q "push token" "$documents/push.txt" 2>/dev/null && break
    sleep 2
done
echo "== push.txt"; cat "$documents/push.txt" 2>/dev/null || true
if grep -q "push token" "$documents/push.txt" 2>/dev/null; then
    echo "the app's ask_push was answered"
else
    echo "note: the app's ask_push got no answer yet (Apple's push service not reached?); the simulator's log:"
    xcrun simctl spawn "$device" log show --last 2m --style compact \
        --predicate 'process == "tap" OR eventMessage CONTAINS[c] "remote notification" OR eventMessage CONTAINS[c] "apsd"' | tail -30 || true
fi
# A notification sent to the simulator while the app is in front. iOS
# hands it to the app only when notifications are allowed, which the
# simulator asks the person (no one, here): so this one is only told.
printf '{"aps": {"alert": {"title": "Ann", "body": "Hi"}}, "room": "7"}' > "$work/push.json"
xcrun simctl push "$device" org.destrier.tap "$work/push.json" || true
sleep 3
if grep -q "pushed Ann|Hi|7|false" "$documents/push.txt" 2>/dev/null; then
    echo "the notification reached the app (on_push)"
else
    echo "note: the notification did not reach the app (notifications not allowed in the simulator)"
fi
xcrun simctl terminate "$device" org.destrier.tap || true
rm -f "$documents/secret.txt"
# Started again, it reads the secret it kept in the Keychain as it started.
xcrun simctl launch "$device" org.destrier.tap
sleep 8
echo "== secret.txt, started again"; cat "$documents/secret.txt" || true
if ! grep -q "kept secret started" "$documents/secret.txt"; then
    echo "the secret kept in the Keychain was not read again; the simulator's log:"
    xcrun simctl spawn "$device" log show --last 1m --style compact \
        --predicate 'process == "tap"' | tail -40
    exit 1
fi
xcrun simctl terminate "$device" org.destrier.tap || true
echo "the app runs in the iOS simulator, draws, and keeps secrets"
