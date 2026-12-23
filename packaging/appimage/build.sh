#!/usr/bin/env bash
# Builds Spotcast-<version>-x86_64.AppImage in target/appimage. Used by the release workflow
# and by anyone who builds the AppImage on Ubuntu 24.04 by hand.
#
# The programs are built here, not by the Tauri bundler, so the AppDir layout is plain:
# usr/bin holds spotcast, spotcastd and spotcast-launcher; AppRun is packaging/appimage/AppRun.
# The AppImage ships no libraries. The launcher uses the WebKitGTK of the system, and AppRun
# says so when it is missing. The ONNX Runtime must be linked into the programs, not shipped.
# The tools are downloaded at the versions below, and each download is checked by its sha256.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
work="${SPOTCAST_APPIMAGE_WORK:-$root/target/appimage-work}"
out="$root/target/appimage"

# Pinned tools. The checksums are the ones GitHub publishes for these release assets.
APPIMAGETOOL_VERSION=1.9.1
APPIMAGETOOL_SHA256=ed4ce84f0d9caff66f50bcca6ff6f35aae54ce8135408b3fa33abfc3cb384eb0
RUNTIME_TAG=20251108
RUNTIME_SHA256=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
# The newest glibc the binaries may need. Ubuntu 24.04 has 2.39.
MAX_GLIBC=2.39

fetch() {
    local url=$1 sha=$2 dest=$3
    if [ ! -f "$dest" ]; then
        curl --fail --location --silent --show-error --retry 3 --retry-all-errors -o "$dest.part" "$url"
        mv "$dest.part" "$dest"
    fi
    if ! echo "$sha  $dest" | sha256sum --check --status; then
        echo "The download of $url does not match its checksum. Delete $dest and try again." >&2
        rm -f "$dest"
        exit 1
    fi
}

version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)
if [ -z "$version" ]; then
    echo "Cannot read the version from Cargo.toml." >&2
    exit 1
fi
. /etc/os-release 2>/dev/null || true
if [ "${VERSION_ID:-}" != "24.04" ]; then
    echo "Warning: this is not Ubuntu 24.04. The AppImage is meant to be built there, so it runs on older systems." >&2
fi

mkdir -p "$work/tools" "$out"
tools="$work/tools"
fetch "https://github.com/AppImage/appimagetool/releases/download/$APPIMAGETOOL_VERSION/appimagetool-x86_64.AppImage" \
    "$APPIMAGETOOL_SHA256" "$tools/appimagetool"
chmod +x "$tools/appimagetool"
fetch "https://github.com/AppImage/type2-runtime/releases/download/$RUNTIME_TAG/runtime-x86_64" \
    "$RUNTIME_SHA256" "$tools/runtime-x86_64"

# The page the launcher shows is built first, because the launcher embeds it.
(cd "$root/app" && npm ci && npm run build)

(cd "$root" && cargo build --release --locked -p spotcast-cli -p spotcast-engine -p spotcast-launcher)

target="$root/target/release"
appdir="$work/Spotcast.AppDir"
rm -rf "$appdir"
mkdir -p "$appdir/usr/bin" "$appdir/usr/share/applications" \
    "$appdir/usr/share/icons/hicolor/128x128/apps" "$appdir/usr/share/doc/spotcast"

install -m 755 "$target/spotcast" "$target/spotcastd" "$target/spotcast-launcher" "$appdir/usr/bin/"

install -m 755 "$root/packaging/appimage/AppRun" "$appdir/AppRun"
install -m 644 "$root/packaging/desktop/spotcast.desktop" "$appdir/spotcast.desktop"
install -m 644 "$root/packaging/desktop/spotcast.desktop" "$appdir/usr/share/applications/spotcast.desktop"
install -m 644 "$root/app/src-tauri/icons/128x128.png" "$appdir/spotcast.png"
install -m 644 "$root/app/src-tauri/icons/128x128.png" "$appdir/usr/share/icons/hicolor/128x128/apps/spotcast.png"
install -m 644 "$root/LICENSE" "$root/README.md" "$appdir/usr/share/doc/spotcast/"
install -m 644 "$root/docs/INSTALL.md" "$appdir/usr/share/doc/spotcast/"

# Every library that a program needs must be found: none may say "not found". The ONNX Runtime
# must not be a shared library of ours, because the AppImage ships none.
for program in "$appdir"/usr/bin/*; do
    if ldd "$program" | grep -q "not found"; then
        echo "A library of $(basename "$program") is missing on this build machine:" >&2
        ldd "$program" | grep "not found" >&2
        exit 1
    fi
    if readelf -d "$program" | grep NEEDED | grep -q onnxruntime; then
        echo "$(basename "$program") needs the ONNX Runtime as a shared library, which the AppImage does not ship." >&2
        exit 1
    fi
done

# The newest glibc symbol version tells which systems can run the file.
newest=$(for program in "$appdir"/usr/bin/*; do
    objdump -T "$program" | grep -o 'GLIBC_[0-9.]*' || true
done | sed 's/GLIBC_//' | sort -V | tail -1)
echo "The newest glibc symbol used is ${newest:-none}."
if [ -n "$newest" ] && [ "$(printf '%s\n%s\n' "$newest" "$MAX_GLIBC" | sort -V | tail -1)" != "$MAX_GLIBC" ]; then
    echo "The programs need glibc $newest, newer than $MAX_GLIBC. Build on an older system." >&2
    exit 1
fi

name="Spotcast-$version-x86_64.AppImage"
rm -f "$out/$name"
APPIMAGE_EXTRACT_AND_RUN=1 ARCH=x86_64 "$tools/appimagetool" --runtime-file "$tools/runtime-x86_64" \
    "$appdir" "$out/$name"
# The smoke test is kept beside the file for the CI smoke job. It is not a release file, so the
# checksums list the AppImage alone: a user who downloads only the AppImage can check it.
install -m 755 "$root/packaging/smoke.sh" "$out/smoke.sh"
(cd "$out" && sha256sum "$name" > SHA256SUMS)
echo "Built $out/$name"
cat "$out/SHA256SUMS"
