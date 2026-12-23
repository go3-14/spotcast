# Spotcast

Spotcast is a fast, private launcher that finds files by name or by what is inside them, and finds photos by description.

> **Status:** early development. The launcher works on Linux when built from source. Packages are being prepared, and none is out yet. Progress is tracked in the [milestones](https://github.com/go3-14/spotcast/milestones).

## Planned features

- Search by file name.
- Search inside documents and code.
- Find photos by description, for example "blue t-shirt near slide".
- Search by meaning, not only by exact words.
- Find text inside images (opt-in).
- Launch apps.

Everything runs on your own computer. Files are never modified.

## Platforms

- Linux first.
- Windows second.

## Install

Packages are being prepared: an AppImage for most Linux systems, and an AUR package for Arch.
None is out yet. [docs/INSTALL.md](docs/INSTALL.md) describes both, the first run, the optional
downloads, start at login, updates and how to uninstall. Until then, build from source.

## Build from source

```sh
git clone https://github.com/go3-14/spotcast.git
cd spotcast
mise install        # or install Rust with rustup, which reads rust-toolchain.toml
cargo build --workspace
cargo test --workspace
```

## Try it

Linux only for now. Build, start the engine, add a folder and search it:

```sh
cargo build --release
target/release/spotcastd &                       # or: target/release/spotcast service install
target/release/spotcast folders add ~/Documents
target/release/spotcast status                   # says when indexing is done
target/release/spotcast search quarterly report
target/release/spotcast similar ~/Pictures/bus.jpg   # photos that look like this one
```

### Settings

```sh
target/release/spotcast settings                          # show the settings
target/release/spotcast settings set contents off         # on or off: read the text of files
target/release/spotcast settings set photos off           # on or off: index photos
target/release/spotcast settings set battery pause        # slow (the default), pause or normal, on battery
target/release/spotcast settings set max-index 2000        # limit the index to 2000 MB (at least 100), or off
target/release/spotcast settings exclude ~/Documents/private   # leave a folder out, and remove its files
target/release/spotcast settings include ~/Documents/private   # index it again
```

Changes take effect at once. What is already indexed stays searchable while text is switched
off. `spotcast status` says how long indexing has left once it has measured enough files.

Photos are indexed in the background once their models are downloaded, which takes about
690 MB: run `target/release/spotcast photos setup` first. Until then, photos are only found by name.

Reading PDFs needs a reader library of about 4 MB, and finding passages by meaning needs a text model of about 24 MB. Run `target/release/spotcast documents setup` once to get both. Until then, PDFs are only found by name, and passages are not searched by meaning.

Text in pictures, such as a screenshot, and the scanned pages of a PDF can be searched too. It is off by default and is switched on folder by folder: `target/release/spotcast folders read-images ~/Pictures on` (or `off`, which removes the text read so far). It needs a reader that is installed separately, with `spotcast ocr setup` (about 31 MB, downloaded once). Until then, those pictures wait.

`spotcast service install` starts the engine at login as a systemd user service.
Data is kept in `~/.local/share/spotcast`, and the engine listens on a socket that only
you can open.

### Launcher

A search window that appears at once. It is a Tauri app, so it needs WebKit and Node to
build (Debian and Ubuntu: `libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev
libayatana-appindicator3-dev libsoup-3.0-dev libjavascriptcoregtk-4.1-dev
build-essential pkg-config`, Node 22 or newer; Arch: `webkit2gtk-4.1 gtk3 librsvg`):

```sh
(cd app && npm ci && npm run build)
cargo build --release -p spotcast-launcher
target/release/spotcast toggle      # starts the launcher if needed, then shows or hides it
```

Bind `spotcast toggle` to a key. Window rules and measurements for Hyprland are in
[docs/LAUNCHER.md](docs/LAUNCHER.md). It finds apps, files and photos as you type, opens them, and has its own setup and settings.

### Filters

Filters go inside the search text and narrow every part of the results:

| Filter | Matches | Example |
| --- | --- | --- |
| `type:` | a kind (`pdf`, `image`, `docs`, `md`, ...) or an extension (`png`, `rs`) | `budget type:pdf` |
| `is:` | `image` or `folder` | `beach is:image` |
| `in:` | a folder name, a path under `~/`, or an absolute path | `budget in:Documents`, `in:"My Documents"` |
| `modified:` | `today`, `yesterday`, `week`, `month`, `year`, `3d`, `2w`, `6m`, `1y`, or a date `2026`, `2026-12`, `2026-12-19` | `notes modified:2026-12` |

Several `type:` filters mean any of them. Every `in:` and `modified:` must match. Text that
is not a valid filter, such as `type:banana`, is searched as ordinary text.

## Design

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- [docs/DECISIONS.md](docs/DECISIONS.md)

## Licence

MIT. See [LICENSE](LICENSE).
