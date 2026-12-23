#!/usr/bin/env python3
"""Speed and memory of the real `spotcastd`, measured through its socket.

Run by `eval/run_speed.sh` after the release build, not by hand. It needs only the standard
library. It writes a Markdown table and a JSON file, and checks the rows against
`eval/speed_limits.json`.

The corpus is made up, in a folder on disk (`--work`), and the models are the real ones from
`SPOTCAST_MODELS_DIR`. Text files are read by the engine, so text indexing is real. The photo and
passage vectors are made up and written into the database while the engine is stopped; the
engine then searches them with the real query models. A made-up vector gives meaningless scores,
but the time to search it is real.

Only the engine's own memory is read: VmRSS of the `spotcastd` process, from /proc.
"""

import argparse
import json
import os
import random
import re
import socket
import sqlite3
import subprocess
import sys
import time
from datetime import datetime, timezone

PHOTO_MODEL_KEY = "siglip2-b16-224/full"
PHOTO_DIM = 768
PASSAGE_MODEL_KEY = "minilm-l6/int8/v1"
PASSAGE_DIM = 384
PASSAGES_PER_SECTION = 5
CLOCK_TICKS = os.sysconf("SC_CLK_TCK")
HERE = os.path.dirname(os.path.abspath(__file__))
LIMITS_FILE = os.path.join(HERE, "speed_limits.json")

# The smallest limit given to a row whose measured value is zero.
FLOORS = {"idle_cpu_30s_s": 0.5}

NAME_QUERIES = 30
WORD_QUERIES = 30
MEANING_QUERIES = [
    "a plan for a trip to the mountains",
    "notes about money and the budget for next year",
    "how to fix a broken bicycle chain",
    "a letter thanking a friend for their help",
    "the schedule for the school term",
    "recipes for a quick dinner",
    "an argument about who should pay the rent",
    "a summary of the meeting with the landlord",
    "instructions for setting up a new computer",
    "a list of things to pack for the holiday",
    "a story about a dog finding its way home",
    "research on the weather and rainfall",
    "plans for the garden this spring",
    "a report on the health of the city's trees",
    "advice on looking after a sick parent",
    "thoughts on learning a second language",
    "the rules of a card game for four players",
    "a complaint about a late delivery",
    "a review of a book about the sea",
    "a checklist before a long drive",
    "the costs of running a small shop",
    "a poem about the first snow of winter",
    "how the new train timetable changes the commute",
    "a description of a house by the river",
    "the minutes of the club's annual meeting",
    "a guide to planting tomatoes",
    "a diary entry about a long walk",
    "a request for a refund on a faulty kettle",
    "a summary of the history of the bridge",
    "a message about the party on saturday",
]
PHOTO_QUERIES = [
    "a dog running on a beach",
    "a plate of food on a wooden table",
    "people walking in a busy street at night",
    "a red bicycle leaning on a wall",
    "a mountain covered in snow",
    "a cat asleep on a sofa",
    "a boat on a calm lake",
    "a child holding a balloon",
    "a city skyline at sunset",
    "a bowl of fruit on a kitchen counter",
    "a train going through the countryside",
    "a group of friends laughing at a table",
    "a flower garden in the sun",
    "a car parked by the sea",
    "a bird standing on a branch",
    "a crowded market with striped awnings",
    "a person reading a book in a park",
    "an old church with a tall tower",
    "a green field with a tractor",
    "a pair of shoes on a doormat",
    "a snowy forest path",
    "a sandwich cut in half",
    "fireworks over a river",
    "a laptop on a desk by a window",
    "a horse in a field",
    "a rainy window with a cup of tea",
    "a playground with a slide",
    "a plane flying above clouds",
    "a stack of books on a shelf",
    "a campfire at night under the stars",
]


class Rng:
    """A seeded generator, so that two runs make the same corpus."""

    def __init__(self, seed):
        self.r = random.Random(seed)


def stats(values):
    """Median, 95th percentile and worst of a list of seconds, in milliseconds."""
    ordered = sorted(values)
    n = len(ordered)
    median = ordered[n // 2]
    p95 = ordered[min(n - 1, int(round(0.95 * (n - 1))))]
    return {
        "median_ms": round(median * 1000, 2),
        "p95_ms": round(p95 * 1000, 2),
        "worst_ms": round(ordered[-1] * 1000, 2),
        "count": n,
    }


def rss_mb(pid):
    with open(f"/proc/{pid}/status") as f:
        for line in f:
            if line.startswith("VmRSS:"):
                return int(line.split()[1]) / 1024.0
    raise RuntimeError("no VmRSS in /proc status")


def cpu_seconds(pid):
    with open(f"/proc/{pid}/stat") as f:
        fields = f.read().rsplit(")", 1)[1].split()
    # utime and stime are fields 14 and 15 of the stat line, counted from 1.
    return (int(fields[11]) + int(fields[12])) / CLOCK_TICKS


# Every engine this run started, so that an error stops them all rather than leaving them running.
RUNNING = []


class Engine:
    """One `spotcastd` process, with its own data folder and socket."""

    def __init__(self, binary, work, models):
        self.binary = binary
        self.data = os.path.join(work, "data")
        self.socket = os.path.join(work, "run", "engine.sock")
        self.models = models
        self.proc = None
        self.reader = None
        self.sock = None
        self.next_id = 1

    def env(self):
        env = dict(os.environ)
        env.pop("XDG_RUNTIME_DIR", None)
        env["SPOTCAST_DATA_DIR"] = self.data
        env["SPOTCAST_SOCKET"] = self.socket
        env["SPOTCAST_MODELS_DIR"] = self.models
        return env

    def start(self, timeout=120.0):
        """Starts the engine and returns the seconds until it answers `hello`."""
        os.makedirs(os.path.dirname(self.socket), mode=0o700, exist_ok=True)
        if os.path.exists(self.socket):
            os.remove(self.socket)
        began = time.perf_counter()
        self.proc = subprocess.Popen(
            [self.binary],
            env=self.env(),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        RUNNING.append(self)
        deadline = began + timeout
        while True:
            if self.proc.poll() is not None:
                raise RuntimeError("spotcastd exited while starting")
            if os.path.exists(self.socket) and self.connect():
                return time.perf_counter() - began
            if time.perf_counter() > deadline:
                raise RuntimeError("spotcastd did not answer in time")
            time.sleep(0.005)

    def connect(self):
        try:
            sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            sock.settimeout(120)
            sock.connect(self.socket)
        except OSError:
            return False
        self.sock = sock
        self.reader = sock.makefile("rb")
        try:
            reply = self.call({"type": "hello", "protocol": 1})
        except (OSError, RuntimeError, ValueError):
            self.close_socket()
            return False
        return reply.get("type") == "hello"

    def close_socket(self):
        try:
            if self.reader:
                self.reader.close()
            if self.sock:
                self.sock.close()
        finally:
            self.reader = None
            self.sock = None

    def send(self, body):
        body = dict(body)
        body["id"] = self.next_id
        self.next_id += 1
        self.sock.sendall((json.dumps(body) + "\n").encode())
        return body["id"]

    def read(self):
        line = self.reader.readline()
        if not line:
            raise RuntimeError("the engine closed the connection")
        return json.loads(line)

    def call(self, body):
        """One request whose single reply is returned. Errors raise."""
        request_id = self.send(body)
        while True:
            reply = self.read()
            if reply.get("id") != request_id:
                continue
            if reply.get("type") == "error":
                raise RuntimeError(f"the engine refused {body['type']}: {reply.get('message')}")
            return reply

    def status(self):
        return self.call({"type": "status"})

    def settings(self, **change):
        return self.call(dict({"type": "change_settings"}, **change))

    def add_folder(self, path):
        self.call({"type": "add_folder", "path": path})

    def search(self, query):
        """Runs one search. Returns (seconds to the first reply, seconds to the last)."""
        began = time.perf_counter()
        request_id = self.send({"type": "search", "query": query, "limit": 50, "photos": True, "apps": False})
        first = None
        while True:
            reply = self.read()
            if reply.get("id") != request_id:
                continue
            if first is None:
                first = time.perf_counter() - began
            if reply.get("type") == "results" and reply.get("complete"):
                return first, time.perf_counter() - began
            if reply.get("type") == "error":
                raise RuntimeError(f"search failed: {reply.get('message')}")

    def stop(self):
        if self.proc is None:
            return
        self.close_socket()
        self.proc.terminate()
        try:
            self.proc.wait(timeout=30)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()
        self.proc = None
        if self in RUNNING:
            RUNNING.remove(self)

    def wait_for(self, check, what, timeout=1800.0):
        """Polls `status` until `check(status)` is true. Returns the seconds it took."""
        began = time.perf_counter()
        while True:
            status = self.status()
            if check(status):
                return time.perf_counter() - began
            if time.perf_counter() - began > timeout:
                raise RuntimeError(f"timed out waiting for {what}: {status}")
            time.sleep(0.1)


def make_text(rng, vocabulary, i):
    lines = []
    for line in range(30):
        words = [vocabulary[rng.r.randrange(len(vocabulary))] for _ in range(8)]
        if line == 10:
            words.append(f"uniquetoken{i}")
        lines.append(" ".join(words))
    return "\n".join(lines) + "\n"


def make_files(docs, texts, names, seed):
    """Text files, other files by name only, in 200 folders. Returns the counts made."""
    rng = Rng(seed)
    vocabulary = [f"word{i}x{i % 97}" for i in range(3000)]
    for d in range(200):
        os.makedirs(os.path.join(docs, f"dir{d:03d}"), exist_ok=True)
    for i in range(texts):
        path = os.path.join(docs, f"dir{i % 200:03d}", f"note-{i:06d}.txt")
        with open(path, "w", encoding="utf-8") as f:
            f.write(make_text(rng, vocabulary, i))
    for i in range(names):
        path = os.path.join(docs, f"dir{i % 200:03d}", f"doc-{i:06d}.bin")
        with open(path, "wb") as f:
            f.write(b"x")
    return texts + names


def make_photos(docs, count):
    """Placeholder pictures, one byte each, in the top folder. Their vectors are made up."""
    paths = []
    for i in range(count):
        path = os.path.join(docs, f"photo-{i:06d}.jpg")
        with open(path, "wb") as f:
            f.write(b"x")
        paths.append(path)
    return paths


def vector_bytes(rng, dim):
    """A made-up vector of signed 8-bit values, as the engine stores them."""
    return bytes(rng.r.randrange(256) for _ in range(dim))


def seed_database(db_path, docs, photo_paths, rng):
    """Writes the made-up photo and passage vectors. The engine must be stopped."""
    con = sqlite3.connect(db_path)
    con.execute("PRAGMA busy_timeout = 10000")
    cur = con.cursor()
    folder_id = cur.execute("SELECT id FROM folders ORDER BY id LIMIT 1").fetchone()[0]
    scale = 1.0 / 127.0

    photo_rows = []
    for path in photo_paths:
        st = os.stat(path)
        photo_rows.append((folder_id, path, os.path.basename(path), st.st_size, st.st_mtime_ns))
    cur.executemany(
        "INSERT INTO files (folder_id, parent_id, path, name, kind, size, mtime_ns) "
        "VALUES (?, NULL, ?, ?, 'image', ?, ?)",
        photo_rows,
    )
    photo_ids = [
        row[0] for row in cur.execute("SELECT id FROM files WHERE kind = 'image' AND folder_id = ? AND parent_id IS NULL", (folder_id,))
    ]
    cur.executemany(
        "INSERT INTO images (file_id, width, height, orientation) VALUES (?, 640, 480, 1)",
        [(i,) for i in photo_ids],
    )
    cur.executemany(
        "INSERT INTO image_vectors (file_id, model, scale, vector) VALUES (?, ?, ?, ?)",
        [(i, PHOTO_MODEL_KEY, scale, vector_bytes(rng, PHOTO_DIM)) for i in photo_ids],
    )

    # Passages of every section of a text file, and one vector each. Text files already have
    # their sections, because the engine read them.
    # The engine may have cut passages already, when it read the text. Only the sections that
    # have none get them.
    sections = cur.execute(
        "SELECT s.id, s.file_id, length(CAST(s.text AS BLOB)) FROM sections s "
        "WHERE s.id NOT IN (SELECT section_id FROM passages) ORDER BY s.id"
    ).fetchall()
    all_sections = cur.execute(
        "SELECT s.id, s.file_id FROM sections s ORDER BY s.id"
    ).fetchall()
    passage_rows = []
    for section_id, _file_id, size in sections:
        size = max(size, PASSAGES_PER_SECTION)
        for ord_ in range(PASSAGES_PER_SECTION):
            start = size * ord_ // PASSAGES_PER_SECTION
            end = size * (ord_ + 1) // PASSAGES_PER_SECTION
            passage_rows.append((section_id, ord_, start, end))
    cur.executemany(
        "INSERT INTO passages (section_id, ord, start_byte, end_byte) VALUES (?, ?, ?, ?)",
        passage_rows,
    )
    passage_ids = [
        row[0]
        for row in cur.execute(
            "SELECT id FROM passages WHERE id NOT IN "
            "(SELECT passage_id FROM passage_vectors WHERE model = ?) ORDER BY id",
            (PASSAGE_MODEL_KEY,),
        )
    ]
    cur.executemany(
        "INSERT INTO passage_vectors (passage_id, model, scale, vector) VALUES (?, ?, ?, ?)",
        [(i, PASSAGE_MODEL_KEY, scale, vector_bytes(rng, PASSAGE_DIM)) for i in passage_ids],
    )
    total_passages = cur.execute("SELECT count(*) FROM passages").fetchone()[0]
    text_files = sorted({row[1] for row in all_sections})
    cur.executemany(
        "INSERT OR REPLACE INTO embedded_files (file_id, model, done) VALUES (?, ?, 1)",
        [(i, PASSAGE_MODEL_KEY) for i in text_files],
    )
    # Jobs for pictures and passages would run the real models over the made-up rows, and
    # would take hours. They are removed here, so the search timings are not disturbed.
    cur.execute("DELETE FROM jobs WHERE kind IN ('embed', 'image', 'image_text')")
    con.commit()
    counts = {
        "photos": len(photo_ids),
        "passages": total_passages,
        "passage_vectors_written": len(passage_ids),
        "text_files": len(text_files),
    }
    con.close()
    return counts


def power_state():
    """'mains', 'battery' or 'unknown', from /sys/class/power_supply."""
    base = "/sys/class/power_supply"
    if not os.path.isdir(base):
        return "unknown"
    mains = []
    batteries = []
    for name in os.listdir(base):
        folder = os.path.join(base, name)
        try:
            kind = open(os.path.join(folder, "type")).read().strip()
        except OSError:
            continue
        if kind == "Mains" or kind == "USB":
            try:
                mains.append(open(os.path.join(folder, "online")).read().strip() == "1")
            except OSError:
                pass
        elif kind == "Battery":
            try:
                batteries.append(open(os.path.join(folder, "status")).read().strip())
            except OSError:
                pass
    if any(mains):
        return "mains"
    if any(s == "Discharging" for s in batteries):
        return "battery"
    if batteries:
        return "mains"
    return "unknown"


def machine():
    info = {"kernel": os.uname().release, "cpus": os.cpu_count()}
    try:
        for line in open("/proc/cpuinfo"):
            if line.startswith("model name"):
                info["cpu"] = line.split(":", 1)[1].strip()
                break
    except OSError:
        pass
    try:
        for line in open("/proc/meminfo"):
            if line.startswith("MemTotal:"):
                info["memory_mb"] = int(line.split()[1]) // 1024
                break
    except OSError:
        pass
    info["load_1min_before"] = os.getloadavg()[0]
    info["power"] = power_state()
    return info


def run_measurements(args):
    results = {"rows": {}, "details": {}}
    rows = results["rows"]
    details = results["details"]
    rng = Rng(args.seed)
    docs = os.path.join(args.work, "docs")
    os.makedirs(docs, exist_ok=True)
    binary = os.path.join(args.bin_dir, "spotcastd")

    # 1. An empty index: start time, idle memory, and indexing of names and text.
    engine = Engine(binary, args.work, args.models)
    print("start with an empty index ...", flush=True)
    rows["start_empty_s"] = round(engine.start(), 3)
    time.sleep(3)
    rows["idle_memory_empty_mb"] = round(rss_mb(engine.proc.pid), 1)
    engine.settings(photos=False)

    names = args.files - args.texts - args.photos
    print(f"making {args.files - args.photos} files ...", flush=True)
    began = time.perf_counter()
    made = make_files(docs, args.texts, names, args.seed)
    details["made_files"] = made
    details["made_files_s"] = round(time.perf_counter() - began, 2)

    print("indexing names and text ...", flush=True)
    began = time.perf_counter()
    engine.add_folder(docs)
    scan_done = engine.wait_for(lambda s: s["files"] >= made and not s["scanning"], "the scan")
    scan_s = time.perf_counter() - began
    rows["names_per_s"] = round(made / scan_s, 1)
    text_done = engine.wait_for(
        lambda s: s["waiting"] + s["retrying"] + s["running"] == 0 and not s["scanning"],
        "the text jobs",
    )
    text_s = time.perf_counter() - began
    rows["text_per_s"] = round(args.texts / text_s, 1)
    details["scan_s"] = round(scan_s, 2)
    details["text_s"] = round(text_s, 2)
    details["text_done_after_scan_s"] = round(text_done - scan_done, 2)
    # Meaning jobs of the same files run alongside the text jobs, as they do in real use. Their
    # rate is not measured here: the real passage model over 100,000 passages takes far longer
    # than a run.
    details["meaning_jobs_left_when_text_done"] = engine.status()["meaning"]["waiting"]
    details["text_note"] = "Text indexing ran next to the meaning jobs of the same files, as in real use."

    # Real pictures, if a folder of them was given. Each is read with the picture model.
    if args.photos_real:
        real = os.path.join(args.work, "photos-real")
        os.makedirs(real, exist_ok=True)
        count = 0
        for name in sorted(os.listdir(args.photos_real)):
            if name.lower().endswith((".jpg", ".jpeg")) and count < args.real_photos:
                with open(os.path.join(args.photos_real, name), "rb") as src, open(os.path.join(real, name), "wb") as dst:
                    dst.write(src.read())
                count += 1
        engine.add_folder(real)
        engine.settings(photos=True)
        began = time.perf_counter()
        engine.wait_for(lambda s: s["photos"]["waiting"] == 0 and s["progress"]["photos"]["left"] == 0, "the pictures")
        rows["photos_per_s"] = round(count / (time.perf_counter() - began), 2)
        details["real_photos"] = count
        engine.settings(photos=False)
    else:
        details["photos_per_s"] = "not measured: give --photos DIR with real JPEG files"

    engine.stop()

    # 2. Made-up picture and passage vectors, written while the engine is stopped.
    print("writing the made-up vectors ...", flush=True)
    photo_paths = make_photos(docs, args.photos)
    counts = seed_database(os.path.join(args.data_db_dir(), "spotcast.db"), docs, photo_paths, rng)
    details["seeded"] = counts

    # 3. The full index: start time, idle memory, and the searches.
    engine = Engine(binary, args.work, args.models)
    print("start with the full index ...", flush=True)
    rows["start_full_s"] = round(engine.start(), 3)
    time.sleep(3)
    rows["idle_memory_full_mb"] = round(rss_mb(engine.proc.pid), 1)
    engine.settings(photos=True, contents=True)
    status = engine.status()
    details["status_after_start"] = {
        "files": status["files"],
        "waiting": status["waiting"],
        "photos_waiting": status["photos"]["waiting"],
        "meaning_waiting": status["meaning"]["waiting"],
    }

    # Warm-up: loads the query models, which the first search of each kind needs.
    rows["first_search_cold_ms"] = round(engine.search("doc-000001")[1] * 1000, 2)
    engine.search(MEANING_QUERIES[0])
    engine.search(PHOTO_QUERIES[0])
    cold = {}
    for label, queries in [
        ("name", [f"doc-{rng.r.randrange(70000):06d}" for _ in range(NAME_QUERIES)]),
        ("keywords", [f"uniquetoken{rng.r.randrange(args.texts)}" for _ in range(WORD_QUERIES)]),
        ("meaning", MEANING_QUERIES),
        ("photos", PHOTO_QUERIES),
    ]:
        firsts = []
        lasts = []
        for query in queries:
            first, last = engine.search(query)
            firsts.append(first)
            lasts.append(last)
        cold[label] = stats(firsts)
        details[f"{label}_complete"] = stats(lasts)
        rows[f"{label}_first_median_ms"] = cold[label]["median_ms"]
        rows[f"{label}_first_p95_ms"] = cold[label]["p95_ms"]
        rows[f"{label}_first_worst_ms"] = cold[label]["worst_ms"]
    rows["memory_after_search_mb"] = round(rss_mb(engine.proc.pid), 1)

    # Idle CPU: the engine does nothing for 30 seconds, and the CPU it uses is counted.
    before = cpu_seconds(engine.proc.pid)
    time.sleep(30)
    used = cpu_seconds(engine.proc.pid) - before
    rows["idle_cpu_30s_s"] = round(used, 2)

    if args.wait_unload:
        print("waiting for the models to unload (about 11 minutes) ...", flush=True)
        time.sleep(11 * 60)
        rows["memory_after_unload_mb"] = round(rss_mb(engine.proc.pid), 1)
    else:
        details["memory_after_unload_mb"] = "not measured: the models unload after 10 minutes idle; give --wait-unload"

    engine.stop()
    machine_info = machine()
    machine_info["load_1min_after"] = os.getloadavg()[0]
    machine_info["power_after"] = power_state()
    details["machine"] = machine_info
    return results


def markdown(results, limits_check):
    rows = results["rows"]
    lines = [
        "| Measure | Result |",
        "|---|---|",
    ]
    order = [
        ("start_empty_s", "Start with an empty index, until it answers (s)"),
        ("idle_memory_empty_mb", "Idle memory at start, empty index (MB, RSS)"),
        ("names_per_s", "Indexing: names (files a second)"),
        ("text_per_s", "Indexing: text (files a second)"),
        ("photos_per_s", "Indexing: pictures (pictures a second)"),
        ("start_full_s", "Start with the full index, until it answers (s)"),
        ("idle_memory_full_mb", "Idle memory at start, full index (MB, RSS)"),
        ("first_search_cold_ms", "First search after start, models loaded by it (ms)"),
        ("name_first_median_ms", "Name results, first reply: median (ms)"),
        ("name_first_p95_ms", "Name results, first reply: p95 (ms)"),
        ("name_first_worst_ms", "Name results, first reply: worst (ms)"),
        ("keywords_first_median_ms", "Names and keywords, first reply: median (ms)"),
        ("keywords_first_p95_ms", "Names and keywords, first reply: p95 (ms)"),
        ("keywords_first_worst_ms", "Names and keywords, first reply: worst (ms)"),
        ("meaning_first_median_ms", "Meaning, first reply: median (ms)"),
        ("meaning_first_p95_ms", "Meaning, first reply: p95 (ms)"),
        ("meaning_first_worst_ms", "Meaning, first reply: worst (ms)"),
        ("photos_first_median_ms", "Photos, first reply: median (ms)"),
        ("photos_first_p95_ms", "Photos, first reply: p95 (ms)"),
        ("photos_first_worst_ms", "Photos, first reply: worst (ms)"),
        ("memory_after_search_mb", "Memory after the searches (MB, RSS)"),
        ("memory_after_unload_mb", "Memory after the models unload (MB, RSS)"),
        ("idle_cpu_30s_s", "CPU used while idle for 30 s (s)"),
    ]
    for key, label in order:
        if key in rows:
            lines.append(f"| {label} | {rows[key]} |")
        else:
            note = results["details"].get(key, "not measured")
            lines.append(f"| {label} | {note} |")
    lines.append("")
    lines.append("| Last reply of each search (all results) | Median | p95 | Worst |")
    lines.append("|---|---|---|---|")
    for label in ["name", "keywords", "meaning", "photos"]:
        done = results["details"].get(f"{label}_complete")
        if done:
            lines.append(f"| {label} | {done['median_ms']} ms | {done['p95_ms']} ms | {done['worst_ms']} ms |")
    lines.append("")
    for key in ["text_note"]:
        if key in results["details"]:
            lines.append(results["details"][key])
    lines.append("")
    if limits_check["over"]:
        lines.append("Rows over their limit: " + ", ".join(limits_check["over"]))
    else:
        lines.append("No row is over its limit.")
    return "\n".join(lines) + "\n"


def check_limits(rows, limits):
    """Compares the rows with their limits. Returns the rows that are over."""
    over = []
    checked = []
    for key, rule in limits.get("rows", {}).items():
        if key not in rows:
            continue
        value = rows[key]
        checked.append(key)
        if "max" in rule and value > rule["max"]:
            over.append(f"{key} = {value} (limit {rule['max']})")
        if "min" in rule and value < rule["min"]:
            over.append(f"{key} = {value} (limit {rule['min']})")
    return {"checked": checked, "over": over}


def baseline_from(rows, existing):
    """Limits for a first run: 1.5 times the value, or the target that the architecture sets."""
    out = {"provisional": True, "rows": {}}
    for key, value in rows.items():
        if key in existing.get("rows", {}) and "target" in existing["rows"][key]:
            out["rows"][key] = dict(existing["rows"][key])
            continue
        if key.endswith("_per_s"):
            out["rows"][key] = {"min": round(value / 1.5, 2), "basis": "value / 1.5, provisional"}
        else:
            # A value of 0 (no CPU time at all, say) would make any real use a failure, so a
            # floor keeps the limit meaningful.
            limit = max(value * 1.5, FLOORS.get(key, 0))
            out["rows"][key] = {"max": round(limit, 2), "basis": "value * 1.5, provisional, with a floor"}
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--work", required=True, help="a folder on disk, not in /tmp")
    parser.add_argument("--bin-dir", required=True)
    parser.add_argument("--models", required=True)
    parser.add_argument("--files", type=int, default=100000)
    parser.add_argument("--texts", type=int, default=20000)
    parser.add_argument("--photos", type=int, default=10000)
    parser.add_argument("--seed", type=int, default=36)
    parser.add_argument("--photos-real", default=None, help="a folder of real JPEGs, for picture indexing")
    parser.add_argument("--real-photos", type=int, default=200)
    parser.add_argument("--wait-unload", action="store_true", help="also wait for the models to unload")
    parser.add_argument("--out", required=True, help="the Markdown file to write")
    parser.add_argument("--json", required=True, help="the JSON file to write")
    parser.add_argument("--limits", default=LIMITS_FILE)
    parser.add_argument("--update-limits", action="store_true", help="write the limits from this run")
    args = parser.parse_args()
    args.data_db_dir = lambda: os.path.join(args.work, "data")

    started = datetime.now(timezone.utc).isoformat(timespec="seconds")
    try:
        results = run_measurements(args)
    finally:
        for engine in list(RUNNING):
            engine.stop()
    results["started"] = started

    existing = {}
    if os.path.exists(args.limits):
        with open(args.limits) as f:
            existing = json.load(f)
    if args.update_limits:
        with open(args.limits, "w") as f:
            json.dump(baseline_from(results["rows"], existing), f, indent=2)
            f.write("\n")
        existing = baseline_from(results["rows"], existing)
    check = check_limits(results["rows"], existing)
    results["limits"] = check
    with open(args.json, "w") as f:
        json.dump(results, f, indent=2)
        f.write("\n")
    with open(args.out, "w") as f:
        f.write(markdown(results, check))
    print(markdown(results, check))
    if check["over"]:
        print("OVER THEIR LIMITS: " + "; ".join(check["over"]), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
