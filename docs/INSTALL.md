# Install Spotcast

Spotcast runs on Linux (x86_64). Windows comes later. Packages are being prepared; none is out
yet. Until one is published, build from source with the README.

This page is for the two Linux packages: the **AppImage**, one file that runs on most
distributions, and the **AUR package** for Arch. Both install the same three programs:

- `spotcast`: the command line, for example `spotcast search quarterly report`.
- `spotcastd`: the engine. It reads the folders and answers the command line.
- `spotcast-launcher`: the search window. `spotcast toggle` shows or hides it.

Tested: Wayland with Hyprland. Other desktops may work, but they are not tested.

## What you need

**Too old for the AppImage:** Ubuntu 22.04 and Debian 12. The AppImage needs glibc 2.39 or
newer, and these have 2.35 and 2.36. Use the AUR package on Arch, or build from source.

- glibc 2.39 or newer: Ubuntu 24.04 and later, Debian 13 and later, Fedora 40 and later, and
  current Arch. The release build checks that the programs need nothing newer than 2.39.
- For the launcher window, WebKitGTK 4.1, which the AppImage does not contain. Install it once:

  | System | Command |
  | --- | --- |
  | Ubuntu, Debian | `sudo apt install libwebkit2gtk-4.1-0` |
  | Fedora | `sudo dnf install webkit2gtk4.1` |
  | Arch | `sudo pacman -S webkit2gtk-4.1` |

  Without it the launcher stops at once, and AppRun says which library is missing. The AUR
  package installs it for you.
- For start at login: a systemd user session (the default on most desktops).

## Install the AppImage

1. Download `Spotcast-<version>-x86_64.AppImage` and `SHA256SUMS` from the release page.
2. Check the file, then make it runnable:

   ```sh
   sha256sum --check SHA256SUMS
   chmod +x Spotcast-0.1.0-x86_64.AppImage
   ```

3. Keep the file in a folder you will not move, such as `~/Apps`. Start at login uses its path.
4. Make the short names. A link named `spotcast` runs the command line, a link named
   `spotcast-launcher` runs the window, and a link named `spotcastd` runs the engine:

   ```sh
   mkdir -p ~/.local/bin
   ln -sf ~/Apps/Spotcast-0.1.0-x86_64.AppImage ~/.local/bin/spotcast
   ln -sf ~/Apps/Spotcast-0.1.0-x86_64.AppImage ~/.local/bin/spotcast-launcher
   ln -sf ~/Apps/Spotcast-0.1.0-x86_64.AppImage ~/.local/bin/spotcastd
   ```

   Make sure `~/.local/bin` is on your `PATH`. Without the links, the AppImage works too:
   `Spotcast-0.1.0-x86_64.AppImage toggle`, `... engine` and `...` (no words, the window).

The AppImage ships no libraries and changes no environment variable. Programs that Spotcast
starts, such as a file's app, run with your own environment. Only the variables that the
AppImage runtime sets for itself are removed for them.

## Install the AUR package

The AUR package is `spotcast`. It is built from the source archive of the release tag, so it
needs the build tools (Rust, Node and npm). It is not yet published; the steps will be the same:

```sh
git clone https://aur.archlinux.org/spotcast.git
cd spotcast
makepkg -si
```

The package installs `/usr/bin/spotcast`, `/usr/bin/spotcastd` and `/usr/bin/spotcast-launcher`,
a desktop entry, icons, the licence and the documents. It enables no service.

## First run

Start the engine, add a folder and search it. With the AppImage, use the links from above:

```sh
spotcastd &                        # the engine; the AppImage: Spotcast-0.1.0-x86_64.AppImage engine
spotcast folders add ~/Documents
spotcast status                    # says when indexing is done
spotcast search quarterly report
```

File names are found at once. Text inside files is found after indexing. `spotcast status` says
how long it has left.

### Optional downloads

Each one is downloaded once, into `~/.local/share/spotcast/models`:

| Command | What it adds | Size |
| --- | --- | --- |
| `spotcast documents setup` | Reads PDFs and finds passages by meaning | about 28 MB (4 MB reader, 24 MB text model) |
| `spotcast photos setup` | Finds photos by description and similar photos | about 690 MB |
| `spotcast ocr setup` | Finds text inside pictures and scanned pages (switched on per folder) | about 31 MB |

Until a download is done, the matching files are found by name only.

## The launcher window

Bind a key to `spotcast toggle`, and start the window at login so the first toggle is fast.
Hyprland, in `hyprland.conf`:

```
windowrule = match:class ^spotcast-launcher$, float on
windowrule = match:class ^spotcast-launcher$, center on
windowrule = match:class ^spotcast-launcher$, no_anim on
windowrule = match:class ^spotcast-launcher$, no_shadow on
windowrule = match:class ^spotcast-launcher$, border_size 0
bind = SUPER, SPACE, exec, spotcast toggle
exec-once = spotcast-launcher
```

`exec-once = spotcast-launcher` needs the link `spotcast-launcher` from the AppImage steps, or
the AUR package. `SUPER + SPACE` may already be taken. The Omarchy and Lua forms are in
[LAUNCHER.md](LAUNCHER.md#hyprland).

## Start at login

The engine can start at login as a systemd user service:

```sh
spotcast service print             # shows the service file, changes nothing
spotcast service install           # writes it, starts the engine and enables it at login
spotcast service status
```

With the AppImage, the service runs the AppImage file itself (`ExecStart` names the file and
`engine`), so keep the file where it is. If you move it, run `service install` again from the new
place. The AUR package runs `/usr/bin/spotcastd`.

## Update

Download the new file, check it, and replace the old one in the same place. The links keep
working. Then restart the engine: `systemctl --user restart spotcast.service` if you use the
service, or stop and start `spotcastd` by hand. Your index and models are kept.

For the AUR package, `makepkg -si` again from the new release, or the AUR helper you use.

## Uninstall

Do the steps in this order. The service first, so that nothing starts again; then the program;
then the data.

1. Stop the service and remove it:

   ```sh
   spotcast service uninstall
   ```

   If you started `spotcastd` by hand, stop it too: press Ctrl+C where it runs, or
   `kill` its process number.
2. Remove the program:
   - AppImage: delete the file and the links: `rm ~/Apps/Spotcast-*.AppImage ~/.local/bin/spotcast ~/.local/bin/spotcast-launcher ~/.local/bin/spotcastd`.
   - AUR package: `sudo pacman -R spotcast`.
3. Remove the data. This deletes the index, the downloaded models and the settings. It does not
   touch your files:

   ```sh
   rm -r ~/.local/share/spotcast
   rm -rf ~/.cache/io.github.go3-14.spotcast ~/.local/share/io.github.go3-14.spotcast
   ```

   The second line removes the window's web cache and storage, if they exist.
4. Remove the lines you added to `hyprland.conf` by hand.

The socket, in `$XDG_RUNTIME_DIR/spotcast`, goes away when you log out. Nothing else is written.

**What is kept if you skip a step:** without step 1, the service file stays in
`~/.config/systemd/user/spotcast.service` and the engine tries to start at login. Without step 2,
the program stays. Without step 3, the index and the models (up to about 750 MB) stay in
`~/.local/share/spotcast`, and the window's web files in `~/.local/share/io.github.go3-14.spotcast`.
Step 4 is never done for you.
