#!/usr/bin/env bash
# Run the example app in the emulator that is running. scripts/ffi.py starts
# this and says where the server is.
#
#   scripts/android.sh <app.apk> <app-androidTest.apk> [abi]...
#
# Without any, it installs what the emulator prefers.
set -euo pipefail

app=$1 test=$2
shift 2
adb=$ANDROID_HOME/platform-tools/adb
package=io.github.shirabenetwork.kanade.example
arguments=(-e KANADE_CA_BASE64 "$(base64 <"$KANADE_CA" | tr -d '\n')")
for name in SERVER PORT USERNAME PASSWORD IP TEST_URL TEST_SHA256; do
    variable=KANADE_$name
    arguments+=(-e "$variable" "${!variable}")
done
[ $# -gt 0 ] || set -- ""
# It says that it has started before it has a network.
"$adb" shell "for i in \$(seq 60); do ip route get $KANADE_IP >/dev/null 2>&1 && break; sleep 1; done"
for abi in "$@"; do
    "$adb" uninstall $package >/dev/null 2>&1 || true
    "$adb" install ${abi:+--abi "$abi"} "$app" >/dev/null
    "$adb" install ${abi:+--abi "$abi"} "$test" >/dev/null
    "$adb" shell dumpsys package $package | grep -m1 primaryCpuAbi
    "$adb" logcat -c
    # Its exit code says nothing.
    "$adb" shell am instrument -w "${arguments[@]}" $package.test/androidx.test.runner.AndroidJUnitRunner </dev/null | tee instrument.log
    if ! grep -q '^OK (' instrument.log; then
        "$adb" logcat -d | grep -E 'kanade|cronet|chromium|DEBUG|AndroidRuntime|linker' | tail -80
        exit 1
    fi
done
