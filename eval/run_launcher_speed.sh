#!/bin/sh
# Hotkey to visible launcher, measured in a NESTED Hyprland with its own runtime folder.
# The real session is never touched: the nested compositor, its foot terminal, the launcher
# and the spotcast toggle all get a private XDG_RUNTIME_DIR, and the window is found by its
# class. Needs Hyprland, hyprctl, foot, socat and wtype. Run it by hand, on mains power, with
# nothing else building. It is not in CI.
#
#   eval/run_launcher_speed.sh          # 20 open and close pairs, then the limits check
#
# Times: `spotcast toggle` to the compositor's openwindow event (the window is mapped), and to
# the first painted frame, which the launcher prints with SPOTCAST_LAUNCHER_TIMING=1.
set -eu
cd "$(dirname "$0")/.."
ROOT=$PWD
PAIRS=${PAIRS:-20}
OUT_DIR=$ROOT/eval/data/speed
mkdir -p "$OUT_DIR"

for tool in Hyprland hyprctl foot socat wtype; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "run_launcher_speed: $tool is not installed." >&2
        exit 1
    fi
done
export CARGO_BUILD_JOBS=3
BIN=$ROOT/target/release
if [ ! -x "$BIN/spotcast-launcher" ] || [ ! -x "$BIN/spotcast" ]; then
    echo "run_launcher_speed: build first: (cd app && npm run build) && cargo build --release -p spotcast-launcher -p spotcast-cli" >&2
    exit 1
fi

# A private runtime folder, with the same window rules as docs/LAUNCHER.md.
R=$(mktemp -d /var/tmp/spotcast-hypr.XXXXXX)
chmod 700 "$R"
PARENT=/run/user/$(id -u)/wayland-1
cat > "$R/test.conf" <<CONF
windowrule = match:class ^spotcast-launcher$, float on
windowrule = match:class ^spotcast-launcher$, center on
windowrule = match:class ^spotcast-launcher$, no_anim on
windowrule = match:class ^spotcast-launcher$, no_shadow on
windowrule = match:class ^spotcast-launcher$, border_size 0
CONF
cleanup() {
    [ -n "${LAUNCHER_PID:-}" ] && kill "$LAUNCHER_PID" 2>/dev/null || true
    [ -n "${HYPR_PID:-}" ] && kill "$HYPR_PID" 2>/dev/null || true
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
export XDG_RUNTIME_DIR="$R" HYPRLAND_INSTANCE_SIGNATURE="$SIG" WAYLAND_DISPLAY=wayland-1
export SPOTCAST_LAUNCHER_SOCKET="$R/spotcast/launcher.sock"
export SPOTCAST_LAUNCHER_TIMING=1
export SPOTCAST_DATA_DIR="$R/data" SPOTCAST_SOCKET="$R/data/run/engine.sock"

# A terminal for focus, and the launcher. Its stderr has the timings.
foot >/dev/null 2>&1 &
sleep 1
"$BIN/spotcast-launcher" >"$R/launcher.log" 2>&1 &
LAUNCHER_PID=$!
sleep 1

# Every openwindow and closewindow event, with the time it was read.
socat -u "UNIX-CONNECT:$R/hypr/$SIG/.socket2.sock" - | while IFS= read -r line; do
    printf '%s %s\n' "$(date +%s%N)" "$line"
done >"$R/events.log" &
EVENTS_PID=$!

now_ms() { echo $(( $(date +%s%N) / 1000000 )); }
: >"$OUT_DIR/launcher-raw.txt"
for pair in $(seq 1 "$PAIRS"); do
    before_painted=$(grep -c 'show painted_ms' "$R/launcher.log" || true)
    t0=$(date +%s%N)
    "$BIN/spotcast" toggle >/dev/null 2>&1 || true
    mapped=""
    for _ in $(seq 1 400); do
        if grep -q 'openwindow>>.*,spotcast-launcher,' "$R/events.log" 2>/dev/null; then
            mapped=$(grep 'openwindow>>.*,spotcast-launcher,' "$R/events.log" | tail -n 1 | cut -d' ' -f1)
            break
        fi
        sleep 0.002
    done
    painted=""
    for _ in $(seq 1 400); do
        if [ "$(grep -c 'show painted_ms' "$R/launcher.log" || true)" -gt "$before_painted" ]; then
            painted=$(date +%s%N)
            break
        fi
        sleep 0.002
    done
    focus_open=$(hyprctl activewindow -j 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("class",""))' 2>/dev/null || true)
    wtype -k Escape
    unmapped=""
    for _ in $(seq 1 400); do
        if [ "$(grep -c 'closewindow>>' "$R/events.log" || true)" -ge "$pair" ]; then
            unmapped=$(date +%s%N)
            break
        fi
        sleep 0.002
    done
    focus_closed=$(hyprctl activewindow -j 2>/dev/null | python3 -c 'import json,sys; print(json.load(sys.stdin).get("class",""))' 2>/dev/null || true)
    echo "$pair $t0 ${mapped:--} ${painted:--} ${unmapped:--} $focus_open $focus_closed" >>"$OUT_DIR/launcher-raw.txt"
    sleep 0.3
done
kill "$EVENTS_PID" 2>/dev/null || true

# The stats and the limits check. Times are in milliseconds from the toggle.
python3 - "$OUT_DIR/launcher-raw.txt" "$OUT_DIR/launcher.json" "$OUT_DIR/launcher.md" "$ROOT/eval/speed_limits.json" <<'PY'
import json, sys
raw, out_json, out_md, limits_path = sys.argv[1:5]
def ms(a, b):
    return round((int(a) - int(b)) / 1e6, 2) if a != "-" else None
mapped, painted, unmapped, bad_focus = [], [], [], 0
for line in open(raw):
    parts = line.split()
    pair, t0, m, p, u = parts[0], parts[1], parts[2], parts[3], parts[4]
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
hotkey = result["painted"]["worst_ms"] if result["painted"] else None
result["hotkey_to_visible_ms"] = hotkey
over = []
rule = limits.get("rows", {}).get("hotkey_to_visible_ms")
if hotkey is None:
    over.append("hotkey_to_visible_ms was not measured")
elif rule and "max" in rule and hotkey > rule["max"]:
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
