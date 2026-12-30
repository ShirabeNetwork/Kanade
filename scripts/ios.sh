#!/usr/bin/env bash
# Run the tests of the Swift package in a simulator. scripts/ffi.py starts this
# and says where the server is.
#
#   scripts/ios.sh <directory of the package>
set -euo pipefail

phone=$("$(dirname "$0")/simulator.sh" calm)
cd "$1"
# xcodebuild hands these to the tests, without the prefix.
for variable in $(compgen -e | grep '^KANADE_'); do
    export "TEST_RUNNER_$variable=${!variable}"
done
xcodebuild test -scheme Kanade-Package -destination "id=$phone" -derivedDataPath build/ios \
    CODE_SIGNING_ALLOWED=NO 2>&1 </dev/null | tee xcodebuild.log | grep -E 'Test Case|error|Executed|\*\*|warning: ' || true
grep -q '\*\* TEST SUCCEEDED \*\*' xcodebuild.log
# Not skipped.
grep -qE 'Executed 5 tests, with 0 failures' xcodebuild.log
