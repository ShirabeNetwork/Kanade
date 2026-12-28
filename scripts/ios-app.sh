#!/usr/bin/env bash
# Build the app in ffi/objc/app, or run it in a simulator.
#
#   scripts/ios-app.sh build <iphoneos|iphonesimulator> <directory>
#   scripts/ios-app.sh run <directory of KanadeTest.app>
#   scripts/ios-app.sh settings
#
# Takes CKanade.xcframework and Cronet.xcframework from the directory
# KANADE_XCFRAMEWORKS. The app only has an ad hoc signature, which is enough for a
# virtual iPhone. A real one wants yours, for both frameworks, the tunnel in
# PlugIns/ and the app, the last two with ffi/objc/app/App.entitlements.
#
# scripts/ffi.py starts `run`. `settings` prints what it writes to
# Documents/kanade.json, for a phone that the script cannot reach.
set -euo pipefail

cd "$(dirname "$0")/.."

settings() {
    python3 -c '
import json, os, pathlib
wanted = {k: v for k, v in os.environ.items() if k.startswith("KANADE_") and k != "KANADE_TEST_PEER"}
wanted["KANADE_CA"] = pathlib.Path(wanted["KANADE_CA"]).read_text()
print(json.dumps(wanted))'
}

build() {
    local sdk=$1 app=$2/KanadeTest.app slice flags
    case $sdk in
        iphoneos) slice=ios-arm64 flags=(-arch arm64 -miphoneos-version-min=15.0) ;;
        iphonesimulator) slice=ios-arm64_x86_64-simulator flags=(-arch arm64 -arch x86_64 -mios-simulator-version-min=15.0) ;;
        *) echo "unknown SDK $sdk" >&2; exit 1 ;;
    esac
    mkdir -p "$app/Frameworks"
    for name in CKanade Cronet; do
        flags+=(-F "$KANADE_XCFRAMEWORKS/$name.xcframework/$slice" -framework "$name")
        rsync -a --delete --exclude Headers --exclude Modules \
            "$KANADE_XCFRAMEWORKS/$name.xcframework/$slice/$name.framework" "$app/Frameworks/"
        codesign --force --sign - "$app/Frameworks/$name.framework"
    done
    flags+=(-O1 -Wall -Wextra -Wno-unused-parameter -Werror -fobjc-arc -fmodules -Iffi/objc/include ffi/objc/Kanade.m
        -framework Foundation -framework NetworkExtension)
    xcrun -sdk "$sdk" clang "${flags[@]}" ffi/objc/app/main.m -framework UIKit \
        -Wl,-rpath,@executable_path/Frameworks -o "$app/KanadeTest"
    cp ffi/objc/app/Info.plist "$app/"
    # Not for a simulator, which cannot start it.
    if [ "$sdk" = iphoneos ]; then
        local tunnel=$app/PlugIns/Tunnel.appex
        mkdir -p "$tunnel"
        xcrun -sdk "$sdk" clang "${flags[@]}" ffi/objc/app/Tunnel.m -fapplication-extension -Wl,-e,_NSExtensionMain \
            -Wl,-rpath,@executable_path/../../Frameworks -o "$tunnel/Tunnel"
        cp ffi/objc/app/Tunnel.plist "$tunnel/Info.plist"
        # A real signature adds the identifier by itself. Without one, iOS does not
        # let the app talk to the tunnel.
        local entitlements=$2/entitlements.plist code
        for code in "$tunnel" "$app"; do
            cp ffi/objc/app/App.entitlements "$entitlements"
            plutil -insert application-identifier \
                -string "KANADETEST.$(plutil -extract CFBundleIdentifier raw "$code/Info.plist")" "$entitlements"
            codesign --force --sign - --entitlements "$entitlements" "$code"
        done
    else
        codesign --force --sign - "$app"
    fi
    codesign --verify --deep "$app"
}

run() {
    local phone id=io.github.shirabenetwork.kanade.test documents
    phone=$(xcrun simctl list devices available -j | python3 -c '
import json, sys
print(next(d["udid"] for r, ds in sorted(json.load(sys.stdin)["devices"].items(), reverse=True) if "iOS" in r for d in ds))')
    xcrun simctl bootstatus "$phone" -b >/dev/null
    xcrun simctl install "$phone" "$1/KanadeTest.app"
    documents=$(xcrun simctl get_app_container "$phone" $id data)/Documents
    mkdir -p "$documents"
    settings >"$documents/kanade.json"
    xcrun simctl launch "$phone" $id
    for _ in $(seq 120); do
        ! grep -qxE 'passed|failed' "$documents/kanade.log" 2>/dev/null || break
        sleep 1
    done
    # To the background and back.
    if grep -qx passed "$documents/kanade.log"; then
        xcrun simctl launch "$phone" com.apple.Preferences
        sleep 5
        xcrun simctl launch "$phone" $id
        for _ in $(seq 60); do
            ! grep -qE '^back: (passed|failed)' "$documents/kanade.log" || break
            sleep 1
        done
    fi
    cat "$documents/kanade.log"
    grep -qx 'back: passed' "$documents/kanade.log"
}

command=${1:-}
case $command in
    build | run) "$command" "${@:2}" ;;
    settings) settings ;;
    *) sed -n '2,/^set/{/^set/d;s/^# \{0,1\}//p;}' "$0" >&2; exit 1 ;;
esac
