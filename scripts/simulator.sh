#!/usr/bin/env bash
# Start a simulator of an iPhone, if it does not run yet, and print its name.
#
#   scripts/simulator.sh [calm]
#
# For minutes after its start, it keeps a small computer so busy that
# connections through kanade time out. With "calm", this waits for the end of
# that, up to five minutes.
set -euo pipefail

phone=$(xcrun simctl list devices available -j | python3 -c '
import json, sys
print(next(d["udid"] for r, ds in sorted(json.load(sys.stdin)["devices"].items(), reverse=True) if "iOS" in r for d in ds))')
xcrun simctl bootstatus "$phone" -b >/dev/null
end=$((SECONDS + 300))
while [ "${1:-}" = calm ] && [ $SECONDS -lt $end ]; do
    idle=$(top -l 2 -s 5 -n 0 | awk '/^CPU usage/ { idle = $7 } END { print int(idle) }')
    [ "$idle" -lt 10 ] || break
done
[ -z "${1:-}" ] || echo "waited $((SECONDS + 300 - end)) s, now ${idle:-?} % idle" >&2
echo "$phone"
