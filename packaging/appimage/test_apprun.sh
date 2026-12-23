#!/usr/bin/env bash
# Tests of AppRun with a made-up AppDir: which program runs, that no environment variable is
# changed, and that a missing WebKitGTK is reported before the launcher starts.
# Usage: test_apprun.sh [PATH_TO_APPRUN]   (default: AppRun next to this script)
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
apprun=${1:-$here/AppRun}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
fails=0

check() { # description, command...
    local description=$1
    shift
    if "$@"; then
        echo "ok   $description"
    else
        echo "FAIL $description"
        fails=$((fails + 1))
    fi
}

# An AppDir whose programs print what they were given, and the PATH they saw.
appdir="$work/Spotcast.AppDir"
mkdir -p "$appdir/usr/bin"
cp "$apprun" "$appdir/AppRun"
chmod +x "$appdir/AppRun"
for program in spotcast spotcastd spotcast-launcher; do
    cat > "$appdir/usr/bin/$program" <<PROGRAM
#!/bin/sh
echo "PROG=$program"
echo "ARGS=\$*"
echo "PATH=\$PATH"
echo "LD=\${LD_LIBRARY_PATH-unset}"
PROGRAM
    chmod +x "$appdir/usr/bin/$program"
done

run() { "$appdir/AppRun" "$@" 2>&1; }

out=$(run toggle foo)
check "toggle goes to the command line with its words" grep -qx 'PROG=spotcast' <<<"$out"
check "the words are passed on" grep -qx 'ARGS=toggle foo' <<<"$out"

out=$(run engine x)
check "engine goes to the engine" grep -qx 'PROG=spotcastd' <<<"$out"
check "engine words are passed on" grep -qx 'ARGS=x' <<<"$out"

out=$(run)
check "no words starts the launcher" grep -qx 'PROG=spotcast-launcher' <<<"$out"

out=$(run launcher --show)
check "the word launcher is no longer special: it goes to the command line" grep -qx 'PROG=spotcast' <<<"$out"

ln -s "$appdir/AppRun" "$work/spotcastd"
out=$("$work/spotcastd" y 2>&1)
check "a link named spotcastd runs the engine" grep -qx 'PROG=spotcastd' <<<"$out"
ln -s "$appdir/AppRun" "$work/spotcast-launcher"
out=$("$work/spotcast-launcher" 2>&1)
check "a link named spotcast-launcher runs the launcher" grep -qx 'PROG=spotcast-launcher' <<<"$out"

out=$(env PATH=/usr/bin:/bin "$appdir/AppRun" 2>&1)
check "PATH is not changed for the launcher" grep -qx 'PATH=/usr/bin:/bin' <<<"$out"
out=$(env PATH=/usr/bin:/bin "$appdir/AppRun" toggle 2>&1)
check "PATH is not changed for the command line" grep -qx 'PATH=/usr/bin:/bin' <<<"$out"
out=$(env -u LD_LIBRARY_PATH "$appdir/AppRun" 2>&1)
check "LD_LIBRARY_PATH stays unset for the launcher" grep -qx 'LD=unset' <<<"$out"

# A launcher with a missing library. The library is linked in, then deleted, so the loader
# cannot find it, as when WebKitGTK is not installed.
if command -v cc >/dev/null 2>&1; then
    libdir="$work/lib"
    mkdir -p "$libdir"
    printf 'int webkit_probe(void) { return 0; }\n' > "$work/lib.c"
    printf 'int main(void) { return 0; }\n' > "$work/main.c"
    cc -shared -o "$libdir/libspotcast-test-missing.so.1" "$work/lib.c"
    # Ubuntu's linker leaves out a library that is not used, unless told to keep it.
    cc -o "$appdir/usr/bin/spotcast-launcher" "$work/main.c" -Wl,--no-as-needed -L"$libdir" \
        -l:libspotcast-test-missing.so.1 -Wl,-rpath,"$libdir"
    rm -r "$libdir"
    set +e
    out=$(run)
    code=$?
    set -e
    check "a missing WebKitGTK stops the launcher with exit 1" test "$code" -eq 1
    check "the message names the missing library" grep -q 'libspotcast-test-missing.so.1' <<<"$out"
    check "the message names the Ubuntu and Debian package" grep -q 'libwebkit2gtk-4.1-0' <<<"$out"
    check "the message names the Fedora package" grep -q 'webkit2gtk4.1' <<<"$out"
    check "the message names the Arch package" grep -q 'webkit2gtk-4.1$' <<<"$out"
    # The command line is not affected by the launcher's library.
    out=$(run toggle)
    check "the command line still runs" grep -qx 'PROG=spotcast' <<<"$out"
else
    echo "skip the missing-library test: no C compiler"
fi

if [ "$fails" -ne 0 ]; then
    echo "$fails check(s) failed"
    exit 1
fi
echo "all checks passed"
