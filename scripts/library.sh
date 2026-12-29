#!/usr/bin/env bash
# Build libkanade for a system and pack it with libcronet and the licences.
#
#   scripts/library.sh <system>-<processor>
#
# Phones too: android-arm64, android-arm and android-x64 on Linux, with
# ANDROID_NDK_HOME; ios-arm64, ios-arm64-simulator and ios-x64-simulator on
# macOS with Xcode. The result is dist/libkanade-*, and for Android also
# build/jni/android-<processor>/ with the JNI library for Kotlin.
set -euo pipefail

target=${1:?usage: scripts/library.sh <system>-<processor>}
cd "$(dirname "$0")/.."
python=$(command -v python3 || command -v python)
case $target in
    linux-x64) triple=x86_64-unknown-linux-gnu ;;
    linux-arm64) triple=aarch64-unknown-linux-gnu ;;
    macos-arm64) triple=aarch64-apple-darwin ;;
    macos-x64) triple=x86_64-apple-darwin ;;
    windows-x64) triple=x86_64-pc-windows-msvc ;;
    android-arm64) triple=aarch64-linux-android clang=aarch64-linux-android24-clang ;;
    android-arm) triple=armv7-linux-androideabi clang=armv7a-linux-androideabi24-clang ;;
    android-x64) triple=x86_64-linux-android clang=x86_64-linux-android24-clang ;;
    ios-arm64) triple=aarch64-apple-ios ;;
    ios-arm64-simulator) triple=aarch64-apple-ios-sim ;;
    ios-x64-simulator) triple=x86_64-apple-ios ;;
    *) echo "unknown target $target" >&2; exit 1 ;;
esac

case $target in
    android-*)
        # The oldest Android that libcronet runs on is 7.0, which is 24.
        bin=$(echo "$ANDROID_NDK_HOME"/toolchains/llvm/prebuilt/*/bin)
        name=${triple//-/_}
        export "CC_$name=$bin/$clang" "CXX_$name=$bin/$clang++" "AR_$name=$bin/llvm-ar"
        export "CARGO_TARGET_$(tr '[:lower:]' '[:upper:]' <<<"$name")_LINKER=$bin/$clang"
        ;;
    # The oldest systems that libcronet runs on.
    ios-*) export IPHONEOS_DEPLOYMENT_TARGET=15.0 ;;
    macos-*) export MACOSX_DEPLOYMENT_TARGET=13.0 ;;
    # Otherwise it needs the Visual C++ runtime installed.
    windows-*) export RUSTFLAGS="${RUSTFLAGS:-} -C target-feature=+crt-static" ;;
esac
rustup target add "$triple"
cargo build --release --locked -p kanade-ffi --target "$triple" --config 'profile.release.strip="symbols"'
"$python" scripts/libcronet.py "$target"
"$python" scripts/package.py libkanade "$triple" "$target"

sdk=$(echo dist/libkanade-*-"$target"/)
if [[ $target = android-* ]]; then
    mkdir -p "build/jni/$target"
    "$bin/$clang" -shared -fPIC -s -O2 -std=c11 -Wall -Wextra -Werror "-I${sdk}include" \
        ffi/kotlin/android/src/main/kanade_jni.c "-L${sdk}lib" -lkanade -Wl,-z,defs -Wl,-z,max-page-size=16384 \
        -Wl,-soname,libkanade_jni.so -o "build/jni/$target/libkanade_jni.so"
fi
ls -lR "$sdk"
