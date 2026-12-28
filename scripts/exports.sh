#!/usr/bin/env bash
# See that a packed libkanade offers exactly the functions in its header, and
# only needs what every system has.
#
#   scripts/exports.sh <directory of the unpacked archive>
set -euo pipefail

sdk=$1
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
grep -oE '\bkanade_[a-z0-9_]+\(' "$sdk/include/kanade.h" | tr -d '(' | sort -u >"$work/mentioned"
grep -E '^KANADE_API ' "$sdk/include/kanade.h" | grep -oE '\bkanade_[a-z0-9_]+\(' | tr -d '(' | sort -u >"$work/wanted"
diff "$work/mentioned" "$work/wanted"
case $(basename "$sdk") in
    *-windows-*)
        objdump -p "$sdk/lib/kanade.dll" >"$work/all"
        # The names of the functions come after the table of their addresses.
        # A part of AWS-LC exports itself on Windows, under names of its own.
        sed -n '/\[Ordinal\/Name Pointer\] Table/,/^$/p' "$work/all" |
            awk '/^[[:space:]]*\[ *[0-9]+\]/ { print $NF }' | grep -v '^aws_lc_' | sort >"$work/there"
        grep 'DLL Name' "$work/all"
        ;;
    *-macos-* | *-ios-*)
        nm -gU "$sdk/lib/libkanade.dylib" | sed 's/.* _//' | sort >"$work/there"
        otool -L "$sdk/lib/libkanade.dylib"
        otool -D "$sdk/lib/libkanade.dylib" | grep -qx '@rpath/libkanade.dylib'
        vtool -show-build "$sdk/lib/libkanade.dylib"
        ;;
    *)
        readelf -W --dyn-syms "$sdk/lib/libkanade.so" | awk '$5 != "LOCAL" && $7 ~ /^[0-9]+$/ { print $8 }' | sed 's/@.*//' | sort >"$work/there"
        readelf -dW "$sdk/lib/libkanade.so" | grep -E 'NEEDED|SONAME|FLAGS'
        readelf -W --dyn-syms "$sdk/lib/libkanade.so" | grep -oE 'GLIBC_[0-9.]+' | sort -Vu | tail -1
        ;;
esac
diff "$work/wanted" "$work/there"
echo "$(wc -l <"$work/there") functions"
