#!/usr/bin/env bash
# Make the package for Android from what scripts/library.sh made.
#
#   scripts/kotlin.sh <version> <directory>
#
# Takes dist/libkanade-*/ and build/jni/*/ for the processors, and writes a Maven
# repository to the directory. Needs the Android SDK and Gradle 8.
set -euo pipefail

version=$1
mkdir -p "$2"
into=$(cd "$2" && pwd)
cd "$(dirname "$0")/.."
# A new one every time, so that nothing old gets into the package.
mkdir -p build
natives=$(mktemp -d "$PWD/build/natives.XXXXXX")
# Whose code it contains. They are the same for all processors.
mkdir -p "$natives/assets/kanade"
for processor in arm64:arm64-v8a arm:armeabi-v7a x64:x86_64; do
    target=android-${processor%:*}
    sdk=dist/libkanade-$version-$target
    abi=$natives/jniLibs/${processor#*:}
    mkdir -p "$abi"
    cp "build/jni/$target/"*.so "$sdk/lib/"*.so "$abi/"
    cp "$sdk/"{LICENSE,COPYING,NOTICE} "$sdk/licenses/"* "$natives/assets/kanade/"
done
find "$natives" -type f -exec ls -l {} +
gradle -p ffi/kotlin --no-daemon -Pversion="$version" -Pnatives="$natives" -Pinto="$into" publish
find "$into" -type f
