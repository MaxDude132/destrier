#!/bin/sh
# The tests run on an Android emulator (CI's `android emulator` job, or any
# device `adb` reaches): the programs of tests/cases, cross-built and run
# there, then an app bundled as an APK, installed, started, tapped and
# started again (reading the secret its taps kept).
#
#     scripts/android-emulator-tests.sh
#
# Needs `dst` built (target/debug/dst), the Android SDK (ANDROID_HOME) and
# NDK, and an emulator or phone on `adb`. The app's screen is saved as
# target/android-app.png.
set -eu

adb wait-for-device
abi=$(adb shell getprop ro.product.cpu.abi | tr -d '\r')
case "$abi" in
    x86_64) target=android-x86_64 ;;
    arm64-v8a) target=android ;;
    *) echo "no Destrier programs for $abi"; exit 1 ;;
esac

# On a busy emulator the home screen may stop answering while the programs
# run. Android would then show "isn't responding" over the app of the test,
# and that dialog would take its taps.
adb shell settings put global hide_error_dialogs 1

# The programs of tests/cases.
DESTRIER_CASES_ANDROID=adb DESTRIER_ANDROID_TARGET=$target cargo test --test cases

# The app: built, installed and started.
work=$(mktemp -d)
cp tests/android/tap.dst tests/android/google-services.json "$work/"
# With a Firebase project's file (not a real project's: its token is
# refused, but Firebase's libraries are in the app and start).
printf '[bundle.android]\ngoogle_services = "google-services.json"\n' > "$work/destrier.toml"
case "$abi" in
    x86_64) only=x86_64 ;;
    *) only=arm64 ;;
esac
target/debug/dst bundle --target android --abi "$only" --id org.destrier.tap "$work/tap.dst"
# -g grants the app its permissions: the dialog that asks to allow
# notifications (ask_push, as the app starts) would take a tap meant for
# the app.
adb install -r -g "$work/tap.apk"
adb logcat -c
adb shell am start -W -n org.destrier.tap/org.destrier.app.DestrierActivity
sleep 8
if ! adb shell pidof org.destrier.tap >/dev/null; then
    echo "the app is not running:"
    adb logcat -d | tail -100
    exit 1
fi
# A dialog shown before all the same goes with the app it is about.
silent=$(adb shell dumpsys window | sed -n 's/.*mCurrentFocus=.*Application Not Responding: \([a-zA-Z0-9_.]*\).*/\1/p' | head -1)
if [ -n "$silent" ]; then
    echo "$silent does not respond: stopping it"
    adb shell am force-stop "$silent"
    sleep 2
fi
# A tap on the button (at the window's top left, below the status bar), in
# pixels: the density's scale times its place in the app.
density=$(adb shell wm density | sed -n 's/.*: \([0-9]*\).*/\1/p' | tail -1 | tr -d '\r')
top=$(adb shell dumpsys window | sed -n 's/.*statusBars.*frame=\[[0-9]*,[0-9]*\]\[[0-9]*,\([0-9]*\)\].*/\1/p' | head -1 | tr -d '\r')
x=$((60 * density / 160))
y=$((${top:-0} + 44 * density / 160))
adb shell input tap "$x" "$y"
sleep 2
adb shell input tap "$x" "$y"
sleep 2
# Back goes to the app (`on_back`), which stays open.
adb shell input keyevent KEYCODE_BACK
sleep 2
adb exec-out screencap -p > target/android-app.png
adb logcat -d -s destrier:* > "$work/log.txt" || true
cat "$work/log.txt"
if ! grep -q "tapped 2" "$work/log.txt"; then
    echo "the app did not get the taps; the window in front, and the app's log:"
    adb shell dumpsys window | grep -E "mCurrentFocus|mFocusedApp" || true
    adb logcat -d | grep -E "ANR in|not responding" | tail -5 || true
    adb logcat -d | grep -iE "destrier|SDL|wgpu|DEBUG|AndroidRuntime" | tail -150
    exit 1
fi
if ! grep -q "back after 2 taps" "$work/log.txt" || ! adb shell pidof org.destrier.tap >/dev/null; then
    echo "the back button did not reach the app, or left it"
    adb logcat -d | grep -iE "destrier|SDL|AndroidRuntime" | tail -80
    exit 1
fi
if ! grep -q "kept secret none" "$work/log.txt"; then
    echo "the app did not read its secrets as it started"
    adb logcat -d | grep -iE "destrier|SDL|AndroidRuntime" | tail -80
    exit 1
fi
# Firebase answers `ask_push` over the network: within half a minute.
for _ in $(seq 30); do
    adb logcat -d -s destrier:* | grep -q "push token" && break
    sleep 1
done
adb logcat -d -s destrier:* | grep "push token" || true
if ! adb logcat -d -s destrier:* | grep -q "push token"; then
    echo "the app's ask_push got no answer"
    adb logcat -d | grep -iE "destrier|Firebase|FCM|AndroidRuntime" | tail -80
    exit 1
fi
if adb logcat -d | grep -q "FATAL EXCEPTION\|Fatal signal"; then
    echo "the app crashed:"
    adb logcat -d | tail -150
    exit 1
fi
# A notification's tap opens the app with it (DestrierPush's intent).
adb logcat -c
adb shell am start -n org.destrier.tap/org.destrier.app.DestrierActivity \
    --es org.destrier.app.PUSHED "'{\"title\":\"Ann\",\"body\":\"Hi\",\"data\":{\"room\":\"7\"}}'"
sleep 3
adb logcat -d -s destrier:* > "$work/pushed.txt" || true
cat "$work/pushed.txt"
if ! grep -q "pushed Ann|Hi|7|true" "$work/pushed.txt"; then
    echo "the tapped notification did not reach the app"
    adb logcat -d | grep -iE "destrier|AndroidRuntime" | tail -80
    exit 1
fi
# Android takes the app's surface back and gives it another while the app is
# busy: left and opened again before it asks for events, it is not told of
# the pause (SDL drops one followed by a resume), and must still draw on the
# new surface, not the old one.
adb logcat -c
adb shell am start -n org.destrier.tap/org.destrier.app.DestrierActivity \
    --es org.destrier.app.PUSHED "'{\"title\":\"Ann\",\"body\":\"Hi\",\"data\":{\"room\":\"busy\"}}'"
sleep 1
adb shell input keyevent KEYCODE_HOME
sleep 4
adb shell am start -W -n org.destrier.tap/org.destrier.app.DestrierActivity
sleep 8
adb shell input tap "$x" "$y"
sleep 2
adb logcat -d > "$work/surface.txt" || true
grep -E "destrier|SDL|BufferQueue.*abandoned|Fatal signal" "$work/surface.txt" | tail -60
for step in "surfaceDestroyed()" "surfaceCreated()" "busy no more" "tapped 3"; do
    if ! grep -qF "$step" "$work/surface.txt"; then
        echo "the app did not go on with its new surface: no \"$step\" in the log"
        tail -150 "$work/surface.txt"
        exit 1
    fi
done
if grep -q "FATAL EXCEPTION\|Fatal signal" "$work/surface.txt"; then
    echo "the app crashed as its surface was replaced"
    exit 1
fi
# Started again, it reads the secret its taps kept (`save_secret`,
# encrypted by the Keystore).
adb shell am force-stop org.destrier.tap
adb logcat -c
adb shell am start -W -n org.destrier.tap/org.destrier.app.DestrierActivity
sleep 8
adb logcat -d -s destrier:* > "$work/again.txt" || true
cat "$work/again.txt"
if ! grep -q "kept secret 3" "$work/again.txt"; then
    echo "the secret kept by the taps was not read again"
    adb logcat -d | grep -iE "destrier|SDL|AndroidRuntime|Keystore" | tail -80
    exit 1
fi
echo "the app runs on Android, taps and the back button reach it, it keeps secrets, gets push notifications, and draws on a new surface"
