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
# How many colors the screen shows, from a BMP copy (sips) read here.
sips -s format bmp target/ios-app.png --out "$work/screen.bmp" > /dev/null
colors=$(python3 - "$work/screen.bmp" <<'PYTHON'
import struct, sys
data = open(sys.argv[1], "rb").read()
start = struct.unpack_from("<I", data, 10)[0]
bits = struct.unpack_from("<H", data, 28)[0] // 8
pixels = data[start:]
seen = set()
for at in range(0, len(pixels) - bits, bits * 97):
    seen.add(pixels[at:at + 3])
print(len(seen))
PYTHON
)
echo "colors on the screen: $colors"
if [ "$colors" -lt 3 ]; then
    echo "the app's screen is blank"
    exit 1
fi
xcrun simctl terminate "$device" org.destrier.tap || true
echo "the app runs in the iOS simulator and draws"
