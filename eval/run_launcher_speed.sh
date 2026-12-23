#!/bin/sh
# Hotkey to visible launcher, measured in a NESTED Hyprland with its own runtime folder.
# The real session is never touched: the nested compositor, its foot terminal, the launcher,
# the engine and `spotcast toggle` all get a private XDG_RUNTIME_DIR and data folder, and the
# keys are sent only after checking that WAYLAND_DISPLAY is the nested socket inside that
# folder. Everything started here is stopped again. Needs Hyprland, hyprctl, foot, socat,
# wtype and grim. Run it by hand, on mains power, with nothing else building. Not in CI.
#
#   eval/run_launcher_speed.sh          # 20 open and close pairs, a screenshot, the limits check
#
# Times: `spotcast toggle` to the compositor's openwindow event (the window is mapped), to the
# first painted frame (the launcher prints it with SPOTCAST_LAUNCHER_TIMING=1), and to the
# closewindow event after Escape.
set -eu
cd "$(dirname "$0")/.."
ROOT=$PWD
PAIRS=${PAIRS:-20}
OUT_DIR=$ROOT/eval/data/speed
UI_DIR=$ROOT/eval/data/ui
mkdir -p "$OUT_DIR" "$UI_DIR"

for tool in Hyprland hyprctl foot socat wtype grim; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "run_launcher_speed: $tool is not installed." >&2
        exit 1
    fi
done
BIN=$ROOT/target/release
# The launcher starts its engine from the PATH, so the build folder comes first.
export PATH="$BIN:$PATH"
for file in "$BIN/spotcast-launcher" "$BIN/spotcast" "$BIN/spotcastd"; do
    if [ ! -x "$file" ]; then
        echo "run_launcher_speed: build first: (cd app && npm run build) && cargo build --release -p spotcast-launcher -p spotcast-cli -p spotcast-engine" >&2
        exit 1
    fi
done

# A private runtime folder, with the same window rules as docs/LAUNCHER.md.
# The folder name is short: the compositor socket path must stay under 108 characters.
R=$(mktemp -d /var/tmp/sh.XXXXXX)
chmod 700 "$R"
PARENT=/run/user/$(id -u)/wayland-1
cat > "$R/test.conf" <<CONF
windowrule = match:class ^spotcast-launcher$, float on
windowrule = match:class ^spotcast-launcher$, center on
windowrule = match:class ^spotcast-launcher$, no_anim on
windowrule = match:class ^spotcast-launcher$, no_shadow on
windowrule = match:class ^spotcast-launcher$, border_size 0
monitor = , 1600x1000, auto, 1
CONF

# Stops every process started here: found by the private data folder in its environment,
# never by name, so that nothing outside this run is touched.
stop_ours() {
    for env in /proc/[0-9]*/environ; do
        pid=${env#/proc/}; pid=${pid%/environ}
        if { tr '\0' '\n' <"$env"; } 2>/dev/null | grep -q "^SPOTCAST_DATA_DIR=$R/data\$"; then
            kill "$pid" 2>/dev/null || true
        fi
    done
    for pid in ${ENGINE_PID:-} ${LAUNCHER_PID:-} ${FOOT_PID:-} ${EVENTS_PID:-} ${HYPR_PID:-}; do
        kill "$pid" 2>/dev/null || true
    done
}
cleanup() {
    stop_ours
    sleep 1
    rm -rf "$R"
}
trap cleanup EXIT
env -u DISPLAY -u HYPRLAND_INSTANCE_SIGNATURE XDG_RUNTIME_DIR="$R" \
    WAYLAND_DISPLAY="$PARENT" Hyprland -c "$R/test.conf" >"$R/hyprland.log" 2>&1 &
HYPR_PID=$!
SIG=""
for _ in $(seq 1 200); do
    SIG=$(ls "$R/hypr" 2>/dev/null | head -n 1 || true)
    [ -n "$SIG" ] && [ -S "$R/hypr/$SIG/.socket2.sock" ] && break
    sleep 0.05
done
if [ -z "$SIG" ]; then
    echo "run_launcher_speed: the nested Hyprland did not start. See $R/hyprland.log" >&2
    exit 1
fi
# The nested socket is the one inside the private folder. Its name is looked up, not guessed.
NESTED=""
for _ in $(seq 1 200); do
    NESTED=$(cd "$R" && ls -1 | grep '^wayland-[0-9]*$' | head -n 1 || true)
    [ -n "$NESTED" ] && [ -S "$R/$NESTED" ] && break
    sleep 0.05
done
if [ -z "$NESTED" ] || [ ! -S "$R/$NESTED" ]; then
    echo "run_launcher_speed: no nested Wayland socket in $R. Stopping before any key is sent." >&2
    exit 1
fi
export XDG_RUNTIME_DIR="$R" HYPRLAND_INSTANCE_SIGNATURE="$SIG" WAYLAND_DISPLAY="$NESTED"
export SPOTCAST_LAUNCHER_SOCKET="$R/spotcast/launcher.sock"
export SPOTCAST_LAUNCHER_TIMING=1
export SPOTCAST_DATA_DIR="$R/data" SPOTCAST_SOCKET="$R/data/run/engine.sock"
export SPOTCAST_MODELS_DIR="$R/models"
mkdir -p "$SPOTCAST_MODELS_DIR"

# Starts spotcastd in the nested environment and waits until its socket answers `spotcast status`.
start_engine() {
    "$BIN/spotcastd" >"$R/engine.log" 2>&1 &
    ENGINE_PID=$!
    for _ in $(seq 1 1200); do
        if "$BIN/spotcast" status >/dev/null 2>&1; then
            return 0
        fi
        if ! kill -0 "$ENGINE_PID" 2>/dev/null; then
            echo "run_launcher_speed: spotcastd exited. See $R/engine.log" >&2
            exit 1
        fi
        sleep 0.1
    done
    echo "run_launcher_speed: spotcastd did not answer in time" >&2
    exit 1
}
stop_engine() {
    kill "$ENGINE_PID" 2>/dev/null || true
    for _ in $(seq 1 100); do
        kill -0 "$ENGINE_PID" 2>/dev/null || break
        sleep 0.1
    done
    ENGINE_PID=""
}

# A small folder of made-up files, so the index has a real size.
mkdir -p "$R/notes"
for n in 1 2 3 4; do
    printf 'Sample note %s. Plans for the garden, a list of tools, and the dates of the next visit.
' "$n" \
        >"$R/notes/note-$n.txt"
done
start_engine
"$BIN/spotcast" folders add "$R/notes" >/dev/null

# Keys go only to the nested display. Refuses if the variable points anywhere else.
check_nested() {
    case "$WAYLAND_DISPLAY" in
        /*) echo "run_launcher_speed: WAYLAND_DISPLAY is a path, not the nested socket. Stopping." >&2; exit 1 ;;
    esac
    if [ "$(realpath "$R/$WAYLAND_DISPLAY")" != "$(realpath "$R/$NESTED")" ]; then
        echo "run_launcher_speed: WAYLAND_DISPLAY does not point at the nested socket. Stopping." >&2
        exit 1
    fi
}
check_nested

foot >/dev/null 2>&1 &
FOOT_PID=$!
sleep 1
"$BIN/spotcast-launcher" >"$R/launcher.log" 2>&1 &
LAUNCHER_PID=$!
sleep 1

# Every openwindow and closewindow event, with the time it was read.
socat -u "UNIX-CONNECT:$R/hypr/$SIG/.socket2.sock" - | while IFS= read -r line; do
    printf '%s %s\n' "$(date +%s%N)" "$line"
done >"$R/events.log" &
EVENTS_PID=$!
sleep 0.5

count_lines() { grep -c "$1" "$2" 2>/dev/null || true; }
: >"$OUT_DIR/launcher-raw.txt"
for pair in $(seq 1 "$PAIRS"); do
    opened_before=$(count_lines 'openwindow>>.*,spotcast-launcher,' "$R/events.log")
    painted_before=$(count_lines 'show painted_ms' "$R/launcher.log")
    closed_before=$(count_lines 'closewindow>>' "$R/events.log")
    t0=$(date +%s%N)
    "$BIN/spotcast" toggle >/dev/null 2>&1 || true
    mapped=""; address=""
    for _ in $(seq 1 1000); do
        if [ "$(count_lines 'openwindow>>.*,spotcast-launcher,' "$R/events.log")" -gt "$opened_before" ]; then
            line=$(grep 'openwindow>>.*,spotcast-launcher,' "$R/events.log" | tail -n 1)
            mapped=$(echo "$line" | cut -d' ' -f1)
            address=$(echo "$line" | sed 's/.*openwindow>>\([^,]*\),.*/\1/')
            break
        fi
        sleep 0.002
    done
    painted=""
    for _ in $(seq 1 1000); do
        if [ "$(count_lines 'show painted_ms' "$R/launcher.log")" -gt "$painted_before" ]; then
            painted=$(date +%s%N)
            break
        fi
        sleep 0.002
    done
    focus_open=$(hyprctl activewindow -j 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("class",""))' 2>/dev/null || true)
    check_nested
    wtype -k Escape
    unmapped=""
    for _ in $(seq 1 1000); do
        if [ "$(count_lines 'closewindow>>' "$R/events.log")" -gt "$closed_before" ]; then
            # The first close after the Escape is this pair's window, as the openwindow was.
            unmapped=$(grep 'closewindow>>' "$R/events.log" | sed -n "$((closed_before + 1))p" | cut -d' ' -f1)
            break
        fi
        sleep 0.002
    done
    focus_closed=$(hyprctl activewindow -j 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("class",""))' 2>/dev/null || true)
    echo "$pair $t0 ${mapped:--} ${painted:--} ${unmapped:--} $focus_open $focus_closed" >>"$OUT_DIR/launcher-raw.txt"
    sleep 0.3
done

# Two screenshots of the Index size section: with no limit, then with a 100 MB limit and an index
# that is full. The launcher opens, Ctrl+, shows the settings, and Tab moves to the section. The
# number of Tabs is SETTINGS_TABS; the section is looked at in the pictures before it is kept.
SETTINGS_TABS=${SETTINGS_TABS:-14}
shot_index() {
    check_nested
    "$BIN/spotcast" toggle >/dev/null 2>&1 || true
    sleep 1.5
    check_nested
    wtype -M ctrl -k comma -m ctrl || true
    sleep 1.5
    for _ in $(seq 1 "$SETTINGS_TABS"); do
        wtype -k Tab
        sleep 0.05
    done
    sleep 0.8
    grim "$UI_DIR/$1" || echo "run_launcher_speed: the screenshot $1 failed" >&2
    wtype -k Escape || true
    sleep 0.5
    wtype -k Escape || true
    sleep 0.8
}
shot_index index-size-no-limit.png

"$BIN/spotcast" settings set max-index 100 >/dev/null
stop_engine
python3 - "$R/data/spotcast.db" <<'PY'
import sqlite3, sys
db = sqlite3.connect(sys.argv[1])
db.execute("CREATE TABLE IF NOT EXISTS padding (x BLOB)")
db.execute("INSERT INTO padding (x) VALUES (zeroblob(?))", (101 * 1024 * 1024,))
db.commit()
db.close()
PY
start_engine
sleep 3
if ! "$BIN/spotcast" status | grep -q 'Index full'; then
    echo "run_launcher_speed: the index is not full; the second picture shows the limit only" >&2
fi
shot_index index-size-limit-full.png

# The stats and the limits check. Times are in milliseconds from the toggle.
python3 - "$OUT_DIR/launcher-raw.txt" "$OUT_DIR/launcher.json" "$OUT_DIR/launcher.md" "$ROOT/eval/speed_limits.json" <<'PY'
import json, sys
raw, out_json, out_md, limits_path = sys.argv[1:5]
def ms(a, b):
    return round((int(a) - int(b)) / 1e6, 2) if a != "-" else None
mapped, painted, unmapped, bad_focus = [], [], [], 0
for line in open(raw):
    parts = line.split()
    t0, m, p, u = parts[1], parts[2], parts[3], parts[4]
    focus_open = parts[5] if len(parts) > 5 else ""
    focus_closed = parts[6] if len(parts) > 6 else ""
    if focus_open != "spotcast-launcher" or focus_closed == "spotcast-launcher":
        bad_focus += 1
    mapped.append(ms(m, t0)); painted.append(ms(p, t0)); unmapped.append(ms(u, t0))
def stats(values):
    v = sorted(x for x in values if x is not None)
    if not v:
        return None
    return {"median_ms": v[len(v) // 2], "p95_ms": v[min(len(v) - 1, round(0.95 * (len(v) - 1)))], "worst_ms": v[-1], "count": len(v)}
result = {"mapped": stats(mapped), "painted": stats(painted), "unmapped": stats(unmapped), "focus_wrong": bad_focus}
limits = json.load(open(limits_path))
over = []
hotkey = result["painted"]["p95_ms"] if result["painted"] else None
result["hotkey_to_visible_ms"] = hotkey
rule = limits.get("rows", {}).get("hotkey_to_visible_ms")
if rule is None:
    over.append("hotkey_to_visible_ms has no row in speed_limits.json")
elif hotkey is None:
    over.append("hotkey_to_visible_ms was not measured")
elif "max" in rule and hotkey > rule["max"]:
    over.append(f"hotkey_to_visible_ms = {hotkey} (limit {rule['max']})")
json.dump(result, open(out_json, "w"), indent=2)
lines = ["| Step | Median | p95 | Worst |", "|---|---|---|---|"]
for label, key in [("toggle to window mapped", "mapped"), ("toggle to first painted frame", "painted"), ("toggle to window unmapped", "unmapped")]:
    s = result[key]
    lines.append(f"| {label} | {s['median_ms']} ms | {s['p95_ms']} ms | {s['worst_ms']} ms |" if s else f"| {label} | not measured | | |")
lines.append("")
lines.append(f"Focus was wrong in {bad_focus} of {len(mapped)} pairs.")
lines.append("Over the limit: " + ("; ".join(over) if over else "nothing"))
open(out_md, "w").write("\n".join(lines) + "\n")
print("\n".join(lines))
sys.exit(1 if over or bad_focus else 0)
PY
