#!/usr/bin/env bash
# Make the packages for Kotlin and Java from what scripts/library.sh made.
#
#   scripts/kotlin.sh <version> <directory>
#
# Takes every dist/libkanade-*/ and build/jni/*/ there is, and writes a Maven
# repository to the directory. Needs the Android SDK and Gradle 8.
set -euo pipefail

version=$1
mkdir -p "$2"
into=$(cd "$2" && pwd)
cd "$(dirname "$0")/.."
# A new one every time, so that nothing old gets into the packages.
mkdir -p build
natives=$(mktemp -d "$PWD/build/natives.XXXXXX")
for jni in build/jni/*/; do
    target=$(basename "$jni")
    sdk=dist/libkanade-$version-$target
    case $target in
        android-arm64) to=android/arm64-v8a ;;
        android-arm) to=android/armeabi-v7a ;;
        android-x64) to=android/x86_64 ;;
        *) to=jvm/$target ;;
    esac
    licences=$natives/licences/$target
    # They are the same for all processors, and in the assets of an app.
    [[ $target != android-* ]] || licences=$natives/licences/android/kanade
    mkdir -p "$natives/$to" "$licences"
    # Not kanade.lib, which is only for a linker.
    find "$jni" "$sdk/lib" -type f ! -name '*.lib' -exec cp {} "$natives/$to/" \;
    # Whose code the packages contain.
    cp "$sdk/"{LICENSE,COPYING,NOTICE} "$sdk/licenses/"* "$licences/"
done
find "$natives" -type f -exec ls -l {} +
gradle -p ffi/kotlin --no-daemon -Pversion="$version" -Pnatives="$natives" -Pinto="$into" publish
find "$into" -type f
