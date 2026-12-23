# Packaging

Files for the Linux packages. The user steps are in [docs/INSTALL.md](../docs/INSTALL.md).

| Path | What it is |
| --- | --- |
| `appimage/build.sh` | Builds `Spotcast-<version>-x86_64.AppImage` and `SHA256SUMS` in `target/appimage`. Run it on Ubuntu 24.04. |
| `appimage/AppRun` | The entry point inside the AppImage. It picks the program to run and changes no environment variable. |
| `appimage/test_apprun.sh` | Tests of `AppRun` with a made-up AppDir: routing, the environment and the missing-WebKitGTK message. |
| `aur/PKGBUILD`, `aur/.SRCINFO` | The AUR package `spotcast`, built from the source archive of the release tag. |
| `desktop/spotcast.desktop` | The desktop entry, used by both packages. |
| `smoke.sh` | A test run by a new user with an empty home. Used by CI and by hand. |

The release workflow is `.github/workflows/release.yml`. It runs by hand, on tags `v*`, and on
pull requests that change this folder. Each tag makes a draft release only.

## Running the smoke test by hand

```sh
packaging/smoke.sh CLI ENGINE EXEC_MARKER
```

`CLI` and `ENGINE` are the `spotcast` and `spotcastd` programs, or names on `PATH`. `EXEC_MARKER`
is text that the `ExecStart=` line of `spotcast service print` must contain. Use `/usr/bin/spotcastd`
for a package, or `Spotcast-0.1.0-x86_64.AppImage" "engine` for the AppImage. Set `SMOKE_WORK`
to keep the files. The script uses its own home folder, data folder and socket. It never runs
`service install`.

## Filling in the AUR checksum at release

The PKGBUILD names the archive of the tag `v0.1.0`, which exists only after the release is tagged.
Until then, `sha256sums` holds a placeholder, and `SKIP` is not allowed. At release:

1. Tag the commit `v0.1.0` and push the tag.
2. Download the archive and compute its checksum:

   ```sh
   curl -L -o spotcast-0.1.0.tar.gz https://github.com/go3-14/spotcast/archive/refs/tags/v0.1.0.tar.gz
   sha256sum spotcast-0.1.0.tar.gz
   ```

3. Put that value in `sha256sums` in `aur/PKGBUILD`, and regenerate `.SRCINFO`:

   ```sh
   cd packaging/aur && makepkg --printsrcinfo > .SRCINFO
   ```

Until the tag exists, the workflow's `aur` job builds a copy of the PKGBUILD that points at an
archive of the current commit, so the real file is not used there.

## The AppImage tools

`appimage/build.sh` downloads two tools at pinned versions and checks each one's sha256: appimagetool
1.9.1 and the AppImage runtime from release 20251108. To change a version, change the version and the
checksum together, and take the checksum from the release's published digest.
