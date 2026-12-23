# Launcher

The launcher is a small window (`spotcast-launcher`, a Tauri app in `app/`) that shows a
search box. It is started once and then kept alive and hidden, so showing it is only a map
call. The window holds the input, a row of views, the results and a footer. Photos have
thumbnails, and a preview pane on the right shows the selected file or photo (see
"Photos and previews"). The footer shows the engine's progress; Ctrl+, opens the settings in
the same window, and a first run shows a welcome (see "Status line, settings and first run").
Opening a result is described under "Actions"; the page has the seams for it (`onActivate(item)`
and `onSelect(item)` on `App`).

## How it works

- **Window.** One window, `launcher`, created hidden at start: 760 by 520, no decorations,
  not resizable, not in the taskbar, transparent. The panel (border, 12 px radius) is
  drawn in CSS. Closing the window hides it; the program goes on.
- **Page first.** The page loads while the window is hidden and tells the program when it
  is ready (`page_ready`). A show asked for before that waits for it, so the first show
  never maps an empty window.
- **Control socket.** `launcher.sock`, next to the engine's `engine.sock` (same rules:
  `SPOTCAST_LAUNCHER_SOCKET`, otherwise `$XDG_RUNTIME_DIR/spotcast/`). It speaks JSON lines
  (`spotcast-proto::launcher`): requests `toggle`, `show`, `hide`, `quit`; replies
  `done` with `visible`, or `error`. A request line is at most 1 KiB, a connection lives at
  most 5 seconds, and at most 8 are served at once, so junk, huge lines and silent
  clients cannot block the launcher.
- **One launcher.** A lock file (`launcher.lock`) in the socket folder. A second
  `spotcast-launcher` sends `show` to the first and exits 0.
- **`spotcast toggle`.** Sends `toggle`. If nothing listens it starts `spotcast-launcher
  --show` (next to `spotcast`, otherwise on the `PATH`) with no stdio and exits. The new
  launcher opens as soon as its page is ready.
- **Show and hide rules** are in `app/src-tauri/src/machine.rs`, a state machine with no
  GTK or Tauri in it. Escape hides. Losing focus hides, except a focus loss that comes
  while the window is being shown (before focus was gained, within 400 ms; or within 50 ms
  of gaining it). A toggle within 300 ms after a focus loss hid the window counts as the
  "close" of that same key press and does not open the window again.
- **On show** the page focuses the input and selects its text. There is no animation.
- **Windows** builds, but says it is unsupported for now (no sockets, issue #38).

`SPOTCAST_LAUNCHER_TIMING=1` makes the launcher print to stderr, for each show,
`show mapped_ms=...` (from reading the request to `show()` returning) and
`show painted_ms=...` (to the first frame painted after it, reported by the page after two
`requestAnimationFrame` calls).

## Results

**The link to the engine** (`app/src-tauri/src/engine.rs`, no Tauri in it). One connection
on its own threads: `hello`, then searches with `apps: true` and a limit of 200. It connects
when the launcher starts and retries after 250 ms, growing to 2 s, and at once on every show.
When the engine goes away and comes back, the newest search is sent again. Only replies of the
newest search are passed on (the rest, and `cancelled`, are dropped), and the lock that decides
that is held while the reply goes out, so no old reply can follow a newer search. Every show also
sends `warm_up` without waiting. `request(body)` (the `engine_request` command) uses a
connection of its own with a 5 second limit, for later commands, so a slow one never delays a
search. Commands: `search(query, generation)`, `engine_state`, `launcher_info` (the home folder),
`engine_request`, `results_painted`. Events: `results` and `engine-state`. `engine_request` runs
with a 5 second limit, except `change_settings` and `add_folder`, which scan before they answer and
get 120 seconds. `common_folders` lists the usual folders that exist (`suggest.rs`).

**The reducer** (`app/src/results.ts`) holds the query, generation, rows, selection, `complete`
and `pending`, and is where the two rules live:

1. The selected result never changes because new results arrive, once the user has chosen it. Until
   the user has moved or clicked the selection since the newest query (`touched`, cleared by a new
   query), the first row is selected after each reply, so the first row is always the one Enter opens
   when the last reply has come. After that, a reply keeps the selected key. Later replies of the
   same query keep rows where they are, add new rows at the end of their section, replace changed
   content in place and drop a row they no longer have only if it is not selected. The last reply can
   move rows (see "Pictures found both ways"). If nothing was selected, because the first reply was
   empty, the first row of a later reply is selected.
2. Results of an older query are never shown as new. Replies carry a generation and any but the
   newest are ignored, in Rust and again in the page. The rows of the previous query may stay for
   80 ms, so a keystroke does not flash an empty list; while they do, nothing in them can be
   selected, moved over or activated. Enter pressed in that time is remembered and activates the
   first reply's selected row, once; a further keystroke, a hide or an empty reply forgets it.

A key is `app:<id>`, `file:<id>` or `photo:<id>`: the same file found by name and as a photo is
two rows. Sections are Apps, Files, Photos. View All shows 4 apps, 6 files and all photos, and
the header says "Show all N" for a cut section.

**Keys.** Up, Down, Ctrl+P, Ctrl+N, PageUp, PageDown, Ctrl+Home, Ctrl+End move; nothing wraps.
In the photo grid (5 tiles a row, 3 with the preview pane open) Left, Right, Up and Down move in
two dimensions; with a list row selected, Left and Right still move the text caret. Ctrl+I
shows or hides the preview pane. Enter activates, Escape hides,
Ctrl+1 to Ctrl+4 and Ctrl+Tab / Ctrl+Shift+Tab switch the view. One click selects, a double
click activates, hovering or scrolling never changes the selection. Nothing is searched or
acted on while an input method is composing.

**Reading aloud.** The input is a combobox (`aria-expanded`, `aria-controls`,
`aria-activedescendant`) over a listbox with labelled groups and options. A polite status line
says "12 results" once, when the search is complete and 500 ms have passed without a change.
The results themselves are not a live region. There are no animations.

**Untrusted text.** Names, folders and snippets are always set as text. Control characters and
the bidirectional overrides (U+202A to U+202E, U+2066 to U+2069) are shown as U+FFFD.

**Looking through photos.** If the engine's last reply has not come 300 ms after a keystroke,
the photo section shows a quiet "Looking through photos…" until it does.

`SPOTCAST_LAUNCHER_TIMING=1` also prints `results gen=N painted_ms=...`: from the input event
in the page to the second frame after the first reply of that query was drawn.

**Pictures found both ways.** The Files list has every result, pictures too. The Photos grid is in visual order: the highest score first, over the results that look like the query and the other photos together (`byScore`). Visual order was chosen because the tab order (looks-like results first, then photos) was lower on precision@5 and MRR for short queries (see the report `eval/reports/2026-12-23-blended-pictures.md`). The last reply puts the grid in its order; the selection stays on its picture, or on the first row if the user has not chosen one. All shows a picture once: under the files, only the photos that are not already among them. A picture found by its text says "Text in picture", and one that also looks like the query adds "looks like it": "Text in picture, looks like it". A picture found by its text does not also say "Similar meaning", to keep the label short; `also` still lists every reason. A picture has the same key in the Files list and in the grid, so the selection stays on it when the view changes. The last reply can move such a picture up; then the rows take its order and the selected row stays selected. The tab counts are what each tab shows, with each picture once in All.

## Photos and previews

**Thumbnails** are a custom scheme, `thumb`, registered in the program
(`app/src-tauri/src/media.rs`). A tile asks for `thumb://localhost/<file id>?path=<percent-encoded
path>`, or `http://thumb.localhost/...` on Windows, which is the address Tauri's `convertFileSrc`
builds. The handler accepts exactly a positive file id and a `path` (no other key, no repeat, no
bad escape, not UTF-8, empty, over 4096 bytes or with a NUL); anything else is a 404. It answers
`image/jpeg` or 404, with `Cache-Control: no-store`. The content security policy allows
`img-src` from `thumb:` and `http://thumb.localhost`, and nothing else. The launcher never reads a
file for this: the engine answers `thumbnail`.

- **The pool.** Four worker threads, each with one connection to the engine that stays open
  (`hello` is shared with the search link, `engine.rs`). A worker takes the newest request first,
  so the tiles on screen, asked for last, come before tiles that scrolled away. At most 300
  thumbnails wait; the oldest is refused (404) when another comes. Previews are never refused for
  that reason. A broken connection (the engine restarted) is replaced once and the request sent
  again; if that fails too the answer is "not running", the same sentence as the search link.
- **The cache.** At most 300 thumbnails and 16 MB, least recently used out. It is cleared each time
  the launcher is shown, and the grid is drawn again then, so a photo that changed is not stale.
  The URL carries no modification time, so this is how changes are seen.
- **Previews** go through the same pool as the `preview` command (`max_px` is 600 times the device
  pixel ratio, from 64 to 1600). The page sends one 120 ms after the selection has stayed put, and
  shows an answer only for the selection it was asked for, so a late answer for an older row is
  never shown.

**Tiles.** A tile has a fixed size: a picture of 4:3 (object-fit cover) and the name below on one
line, shortened in the middle, with the whole name in the label. A picture is asked for only when
its tile is within 200 px of the visible part of the list (an `IntersectionObserver`), and then kept,
so 200 photos never load at once. While a picture loads the tile is the plain background; if it
cannot be shown, the name stands in the picture's place, as before thumbnails.

**The pane** (`components/PreviewPane.tsx`, rules in `preview.ts`) is 300 px wide, on the right of
the results. It is open by default for a file or photo in the Files and Photos views, and off at
first in the All view so the results keep their width. Ctrl+I toggles it in any view, and the
choice is kept while the launcher runs. Apps have no preview; with nothing to show, the pane says
what to select.

- Photo: the picture, fitted with its shape kept; dimensions, size and date.
- Text: monospace at 11.5 px, numbered from the first line shown, wrapped, the result's line lightly
  marked, and "Showing the first part." when the engine cut it. Tabs and line breaks are kept;
  everything is rendered as text.
- None: the engine's reason.
- Missing (`exists` false): "This file is no longer on disk." at the top, then the stored picture
  or text marked "Last saved copy."
- The folder is shortened in the middle. Sizes and dates use `Intl` ("2.4 MB", "19 Dec 2026").
- The pane is a region labelled "Preview". The listbox keeps the focus model.

Errors and sentences from the engine are shown as text. Logs never contain file names.

### Results check (release build, nested Hyprland 0.56.2)

Private engine (`SPOTCAST_DATA_DIR`, `SPOTCAST_SOCKET`, `SPOTCAST_LAUNCHER_SOCKET` in a
temporary folder) with about 160 small text, Markdown, Rust and PDF-named files and 200 public
photos. Typed with `wtype -s 250`; each query started from the empty box (`Escape`, then `spotcast
toggle`, which selects the old text).

| Check | Result |
| --- | --- |
| Name, contents and photo-description queries | rows in the right sections, contents rows show a marked snippet and "line N" |
| Up, Down with the real launcher | the selection moves; it stays put at the ends |
| Engine stopped, then started | the page says it is not running, and finds the engine by itself in under 3 s |
| Key press to first reply painted (30 key presses) | median 29 ms, p95 36 ms, max 39 ms |

The last row is from the page's input event to the second frame after the first reply was
rendered (`results gen=N painted_ms`). It does not include `wtype` and the compositor handing
the key to the page. In `jsdom` one reducer and render pass for 200 files and 200 photos takes
about 45 ms (All view), 88 ms (Files view, 200 rows) and 30 ms (Photos view); an unchanged reply
takes 6 ms, because rows are memoized.

## Actions

Enter and a double click open the selected result: an app is started, a file is opened in its
default app. The keys for the selected item:

| Key | File or photo | App |
| --- | --- | --- |
| Enter, double click | Open the file | Start the app |
| Ctrl+Enter | Show it in its folder | (none) |
| Ctrl+Shift+C | Copy its path; the footer says "Path copied" and the launcher stays open | (none) |
| Ctrl+K, right click | Action menu: Open, Show in folder, Copy path | Action menu: Open |
| Ctrl+I | Shows or hides the preview pane (any view; it is off in All at first) | same |
| Ctrl+C | Copies the selected text of the input, as usual | same |

In the menu, Up and Down move, Enter runs the active item, Escape closes only the menu and
puts the focus back in the input. Typing closes it and the typed text goes to the input. The
menu acts on the item it was opened for, even if the results change meanwhile. The footer lists
the main keys for the selected kind.

**Opening at the match** (`crates/spotcast-platform/src/open_at.rs`). A PDF match opens at its
page, and a text, Markdown or code match at its line, when the file's default app is one of these.
The page or line is counted from 1; the program is the one the desktop entry's `Exec` starts.

| App | Desktop ids | Command | Terminal |
| --- | --- | --- | --- |
| Evince | `org.gnome.Evince.desktop`, `evince.desktop` | `evince --page-index=N -- FILE` | no |
| Papers | `org.gnome.Papers.desktop` | `papers --page-index=N -- FILE` | no |
| Atril | `atril.desktop` | `atril --page-index=N -- FILE` | no |
| Xreader | `xreader.desktop` | `xreader --page-index=N -- FILE` | no |
| Okular | `org.kde.okular.desktop`, `okular.desktop`, `okularApplication_pdf.desktop` | `okular --page N -- FILE` (counting from 1 not proven) | no |
| Zathura | `org.pwmt.zathura.desktop`, `zathura.desktop` | `zathura -P N FILE` | no |
| VS Code | `code.desktop`, `com.microsoft.VSCode.desktop` | `code --goto FILE:LINE` | no |
| VSCodium | `codium.desktop`, `vscodium.desktop` | `codium --goto FILE:LINE` (by descent from VS Code) | no |
| Zed | `dev.zed.Zed.desktop` | `zed FILE:LINE` | no |
| Sublime Text | `sublime_text.desktop`, `sublime-text.desktop` | `subl FILE:LINE` | no |
| Helix | `Helix.desktop` | `hx -- FILE:LINE` | yes |
| Micro | `micro.desktop` | `micro +LINE FILE` | yes |
| Neovim | `nvim.desktop` | `nvim +LINE -- FILE` | yes |
| Vim | `vim.desktop` | `vim +LINE -- FILE` | yes |

A name with a colon is never sent to a `FILE:LINE` form, so it opens normally. The program must be
on `PATH`, unless the `Exec` gives an absolute path, which is then started. The `Exec` may hold only
the field codes that give the file (`%f`, `%F`, `%u`, `%U`), and may not start with a wrapper such as
`env`, flatpak or snap. A terminal editor runs in the terminal that `TERMINAL` or
`xdg-terminal-exec` names. A presentation or Word document opens at its start, as does any file whose
app is not in the list.

In every other case the file is opened the normal way, once. That covers an unknown app, a program that
is missing or cannot be run, no terminal, a program that exits with an error within 1.5 seconds, and
a query (`xdg-mime`) that takes more than one second, including one that keeps its output open. A
program that is still running, or exits with 0, counts as opened. Other systems open the file as
before. GNOME Text Editor (its line base is not shown in the source read), Kate, gedit, Emacs, Sioyek
and the browsers are not listed: their options are not verified.

**How an action is checked** (`app/src-tauri/src/actions.rs`, with fakes in its tests):

- A file action first asks the engine to `resolve` the id and path the page got from a search.
  Nothing else happens unless the engine confirms the pair and the file is on disk. The path that
  is opened, shown or copied is the one the engine answers with, not the page's.
- "Not in the index", "no longer on disk", and "the engine is not running" are shown as they are,
  and no program runs.
- Once accepted, an open or reveal hides the launcher. If the action then fails, the launcher is
  shown again with the error in the line above the footer. Opening waits up to 1.5 seconds for
  `xdg-open`, so a failure can come that late.
- A held key does its thing once: repeated Enter, Ctrl+Enter, Ctrl+K and Ctrl+Shift+C are
  ignored. The same action on the same item is not started again while the first waits for the
  program. A show clears those waits and the menu, and closes any open menu.
- Opening records a use of the file (`used`), as the ranking needs. Showing in a folder and
  copying do not.
- An app is started by its id only. An id with a folder in it, or without the `.desktop` ending,
  is refused before the application list is read. The command is the entry's own `Exec`, run
  without a shell. Entries with `Terminal=true` run through `xdg-terminal-exec` if it is on the
  search path, otherwise through `$TERMINAL` (an executable name or path; a known terminal gets its own
  argument, others `-e`), then foot, alacritty, ghostty, kitty, konsole, gnome-terminal or xterm. The working folder is the entry's, otherwise the home folder.
- The program's own environment changes (variables WebKit or Tauri set when the launcher starts,
  such as `GST_PLUGIN_PATH`) are undone for the started program only. Variables the user set are
  passed on unchanged.
- Copying puts the path on the clipboard through GTK, on the main thread. Other systems say so.
- App icons come from `appicon://localhost/<app id>`. The page sends only the id. The program
  reads the icon of that entry: an absolute png, svg or xpm file under 2 MB, or else a name in
  the icon theme, drawn at 32 px times the window's scale. The PNG is cached (256 at most).
  Other systems have no icons, and the letter is shown.

## Status line, settings and first run

The page's code for this is in `app/src/`: `engine.ts` (typed calls, and one queue for changes),
`status.ts` and `folders.ts` (pure rules), `settingsStore.ts` (the settings as the page shows
them), `useLive.ts` (the status poll), and `components/Footer.tsx`, `Settings.tsx`, `Welcome.tsx`.
Their styles are in `settings.css`. Tests use `testing/fakeEngine.ts`, a fake backend with a fake
engine that refuses what the real one refuses.

**Status line** (footer, right side). Text from the engine's `status` and `settings`, in this
order: "Looking through folders…" while scanning; "Paused"; "Index full: new files are found by name
only" while the index is held at its size limit (no time is given then); "Paused on battery" when the battery
setting is `pause` and work is left; "Indexing: 1,240 files left, about 4 minutes" (the time only
when the engine knows it; seconds become "less than a minute", "about N minutes" or "about N
hours"); "Photos need their model" when photos are on and the model is missing; "12 files could
not be read" when nothing else is going on; otherwise nothing. The time is always the engine's
measured estimate; the page never makes one up.

**Polling.** `status` and `settings` are asked for only while the window is visible: at once on
each show, then every 2 s while work goes on and every 10 s when nothing does. Nothing is asked
while hidden. The page knows the window is shown by the show event, and hidden by Escape, by
`visibilitychange`, or by losing focus.

**Settings** (Ctrl+, or the footer's Settings button; Escape or "Back to search" returns to the
search, and the window stays open). The heading takes the focus when it opens, and the search
input takes it back when it closes. The view has these sections:

- *Folders*: each folder with its state in words (Ready, Not reachable, Looks empty). Remove asks
  once inline. Add takes `~/…` or an absolute path; suggestions are the folders that exist and are
  not chosen yet. Each folder has a "Read text in pictures and scans" checkbox (off by default, one
  switch per folder); the page says the text is read on this computer and that switching it off
  removes it. A reader that is not installed is named with `spotcast ocr setup`, while photos and
  contents are on.
- *What to index*: two switches, "Text inside files" and "Photos by description" (role switch).
  With the model missing, the page says it needs a one-time download of about 690 MB and offers to
  copy `spotcast photos setup`.
- *Excluded folders*: the list, add and remove. While the change is saved, "Saving…" shows; the
  form stays usable.
- *On battery*: Slow down, Pause, Carry on (a radio group).
- *Index size*: the size in use against the limit in megabytes, as "Index size: 512 MB of 2,000 MB" (or
  "no limit"). A field takes a whole number of megabytes of at least 100, with Set limit, and No limit
  removes the limit. A number under 100 is refused beside the field. At the limit the problem sentence
  is listed under Progress, in words.
- *Progress*: text and photos done and left, time left when known, Pause or Resume, the number of
  unreadable files with Show (up to 50, from `failures`) and Try again (`retry_failed`), and any
  problems the engine reports.
- A sentence that starts at login with `spotcast service install`. Nothing here installs it.

Changes are optimistic: the control shows the new value at once. All changes go through one queue
(`EngineApi.mutate`), one at a time, and each change sends the newest values for its fields, so two
quick changes never overwrite each other and an excluded list is built from the newest list. When
the engine refuses a change, the control goes back to the value the engine last gave, and the
engine's sentence is shown under that control. An engine that is not running is shown the same way.

**First run.** When the engine is connected, has no folders (`folders` is 0 in `status`) and the
search box is empty, the welcome replaces the results: "Choose what to search", the suggested
folders as checkboxes (Documents, Pictures, Downloads and Desktop ticked when they exist; Home not
ticked), a path field, "Start", and "Everything stays on this computer. Files are only read, never
changed." Nothing is indexed before Start, which adds each ticked folder in turn and tries all of
them even after a refusal. If all succeed the welcome goes. If some are refused, it stays: each
refused path is listed with the engine's words, the added folders are unticked and locked (a second
Start sends only the refused ones), and "Continue to search" leaves the welcome. While Start runs
the welcome is kept on screen, so a poll cannot remove it midway. Result keys (arrows, Enter, Ctrl+N
and the like) act only when the search box or nothing focusable has the focus, and never while the
welcome is shown; Enter in a settings or welcome field does what its Add button does. Typing in the
search box shows normal results at once, and apps can be searched meanwhile. Ticking Home greys
the other folders out with the reason, because the engine refuses folders inside a folder already
chosen, and Start then adds only Home.

**Focus.** Nothing here opens a native popup or a dialog, so the launcher does not hide from its
own controls. Radio groups and lists are used instead of `<select>`.

## Build

System packages (Debian and Ubuntu names; on Arch `webkit2gtk-4.1 gtk3 librsvg`):
`libwebkit2gtk-4.1-dev libgtk-3-dev librsvg2-dev libayatana-appindicator3-dev libsoup-3.0-dev
libjavascriptcoregtk-4.1-dev build-essential pkg-config`. Node 22 or newer.

```sh
cd app && npm ci && npm run build && cd ..
cargo build --release -p spotcast-launcher
```

Plain `cargo build` leaves the launcher out (`default-members`), so it needs no WebKit.
Put `spotcast-launcher` next to `spotcast`, or on your `PATH`. In `app/`: `npm test`,
`npm run lint` (`tsc --noEmit`).

## Hyprland

The window's class is `spotcast-launcher`. These rules were checked against Hyprland
0.56.2 (`hyprctl keyword windowrule ...` accepts each of them and rejects unknown names):

- `float`, `center`: a floating window in the middle of the monitor. Wayland programs
  cannot place themselves.
- `no_anim`: no open or close animation, so the launcher is there on the first frame.
- `no_shadow`, `border_size 0`: the panel draws its own border; a second one doubles it.
- `stay_focused` is deliberately left out. It stops other windows taking focus while the
  launcher is open, but the launcher already closes when it loses focus, and the rule
  would fight that.

`hyprland.conf`:

```
windowrule = match:class ^spotcast-launcher$, float on
windowrule = match:class ^spotcast-launcher$, center on
windowrule = match:class ^spotcast-launcher$, no_anim on
windowrule = match:class ^spotcast-launcher$, no_shadow on
windowrule = match:class ^spotcast-launcher$, border_size 0
bind = SUPER, SPACE, exec, spotcast toggle
```

Omarchy on Hyprland 0.56 (Lua, in `~/.config/hypr/apps.lua` or `bindings.lua`; the form is
the one used in `/usr/share/omarchy/default/hypr/apps/*.lua`):

```lua
o.window("^spotcast-launcher$", {
  float = true,
  center = true,
  no_anim = true,
  no_shadow = true,
  border_size = 0,
})
o.bind("SUPER + SPACE", "Spotcast", "spotcast toggle")
```

`SUPER + SPACE` may already be taken; use `o.rebind` or another key. Start the launcher
at login with `exec-once = spotcast-launcher` (Lua: `hl.exec_cmd("spotcast-launcher")`), so
that even the first toggle is fast; otherwise the first toggle starts it.

The Lua form was not run: the nested test below used the `hyprland.conf` form.

## Measuring

Never on your own session. Start a nested Hyprland with its own runtime folder:

```sh
R=/tmp/ov; mkdir -m 700 $R
env -u DISPLAY -u HYPRLAND_INSTANCE_SIGNATURE XDG_RUNTIME_DIR=$R \
  WAYLAND_DISPLAY=/run/user/$UID/wayland-1 Hyprland -c test.conf &
# clients:  XDG_RUNTIME_DIR=$R WAYLAND_DISPLAY=wayland-1 foot ...
# control:  XDG_RUNTIME_DIR=$R HYPRLAND_INSTANCE_SIGNATURE=<folder in $R/hypr> hyprctl ...
```

Start `foot`, then use a release build, `SPOTCAST_LAUNCHER_SOCKET` in the nested folder
and `SPOTCAST_LAUNCHER_TIMING=1`. Time from starting `spotcast toggle` to the compositor's
`openwindow` event (read from `.socket2.sock`) and to the launcher's `painted_ms` line;
check `hyprctl activewindow -j` after each open and close; send Escape with `wtype -k
Escape`; take a picture with `grim`.

### Results (release build, nested Hyprland 0.56.2, 20 open and close pairs)

| Step | Result |
| --- | --- |
| `spotcast toggle` to window mapped | median 6.4 ms, p95 9.0 ms, max 9.0 ms |
| `spotcast toggle` to first painted frame | median 23.9 ms, p95 27.0 ms, max 27.0 ms |
| `spotcast toggle` to window unmapped | median 3.9 ms, p95 5.6 ms, max 5.6 ms |
| Focused window while open | the launcher, 20 of 20 |
| Focused window after closing | the other window, 20 of 20 |
| Escape; losing focus | both hide, focus returns to the other window |
| Toggle right after a focus loss | stays closed |

Not under 100 ms: the very first show when the launcher is not running yet. `spotcast
toggle` then starts it, and the window was mapped after about 500 ms (one measurement).
Start the launcher at login to avoid that.

Memory with the window hidden after those runs: launcher 197 MB RSS (108 MB PSS), WebKit
web process 229 MB (143 MB), WebKit network process 104 MB (50 MB). Total 530 MB RSS, 301
MB PSS (shared pages counted once).

Caveats: the numbers are from a nested compositor, which draws into a window of the real
one; a real session may differ. `mapped_ms` printed by the launcher itself is not a good
measure of mapping, as `show()` returns before the compositor has mapped the window.
