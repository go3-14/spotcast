#!/usr/bin/env python3
"""Fetch the fixed evaluation set: 1,000 captioned COCO val2017 photos.

    python3 eval/fetch_coco.py                 # download or resume into eval/data/coco
    python3 eval/fetch_coco.py --verify        # check existing files, download nothing
    python3 eval/fetch_coco.py --write-manifest  # maintainer only: regenerate the manifest

Standard library only. See eval/README.md for what the set is.
"""

import argparse
import concurrent.futures
import hashlib
import http.client
import json
import os
import random
import re
import shutil
import sys
import threading
import time
import urllib.request
import zipfile
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
DEFAULT_OUT = SCRIPT_DIR / "data" / "coco"
MANIFEST_PATH = SCRIPT_DIR / "coco_manifest.json"

BASE_URL = "https://s3.amazonaws.com/images.cocodataset.org"
ANNOTATIONS_URL = f"{BASE_URL}/annotations/annotations_trainval2017.zip"
IMAGE_BASE = f"{BASE_URL}/val2017/"
CAPTIONS_MEMBER = "annotations/captions_val2017.json"
CAPTIONS_FILE = "captions_val2017.json"
QUERIES_FILE = "queries.json"

SEED = 2017
SAMPLE_SIZE = 1000
USER_AGENT = "spotcast-eval"
TIMEOUT_SECONDS = 30
ATTEMPTS = 4
BACKOFF_SECONDS = 1.0  # doubles after each failed try
PROGRESS_INTERVAL = 1.0
CHUNK = 1 << 16
READ_AHEAD = 1 << 19  # bytes fetched per range request when reading the archive
CONTENT_RANGE = re.compile(r"^bytes (\d+)-(\d+)/(\d+)$")


class Stopped(Exception):
    """Ctrl+C asked the run to stop."""


class FetchError(Exception):
    """A file could not be downloaded or checked."""


def die(message):
    print(f"error: {message}", file=sys.stderr)
    sys.exit(1)


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(CHUNK), b""):
            digest.update(chunk)
    return digest.hexdigest()


def file_matches(path, size, sha256):
    """True if the file exists and has exactly the manifest size and hash."""
    try:
        if os.path.getsize(path) != size:
            return False
    except OSError:
        return False
    return sha256_file(path) == sha256


def photo_name(image_id):
    return f"{image_id:012d}.jpg"


def select_ids(captions, count=SAMPLE_SIZE):
    """The fixed selection: sorted caption-bearing image ids, sampled with a seed."""
    ids = sorted({ann["image_id"] for ann in captions["annotations"]})
    return sorted(random.Random(SEED).sample(ids, count))


def make_queries(captions, photo_ids):
    """One query per photo: its caption with the lowest annotation id."""
    best = {}
    for ann in captions["annotations"]:
        current = best.get(ann["image_id"])
        if current is None or ann["id"] < current["id"]:
            best[ann["image_id"]] = ann
    return [
        {
            "image": photo_name(image_id),
            "query": " ".join(best[image_id]["caption"].split()),
        }
        for image_id in photo_ids
    ]


def queries_text(queries):
    return json.dumps(queries, indent=2, ensure_ascii=False) + "\n"


def write_atomic(dest, text):
    part = dest.with_name(dest.name + ".part")
    with open(part, "w", encoding="utf-8", newline="\n") as f:
        f.write(text)
    os.replace(part, dest)


def remove_quietly(path):
    try:
        os.remove(path)
    except OSError:
        pass


def _stream_to(url, part_path, stop):
    request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    # urlopen verifies HTTPS certificates by default; that is not changed here.
    with urllib.request.urlopen(request, timeout=TIMEOUT_SECONDS) as resp:
        with open(part_path, "wb") as out:
            expected = resp.headers.get("Content-Length")
            total = 0
            while True:
                if stop.is_set():
                    raise Stopped()
                chunk = resp.read(CHUNK)
                if not chunk:
                    break
                out.write(chunk)
                total += len(chunk)
    if expected is not None and total != int(expected):
        raise FetchError(f"got {total} bytes, expected {expected}")
    return total


def download_checked(url, dest, check, stop):
    """Download url to dest.part, check it, then rename it to dest.

    Makes up to ATTEMPTS tries with exponential backoff. Returns the byte count.
    Raises FetchError when every try fails, or Stopped on Ctrl+C.
    """
    part = dest.with_name(dest.name + ".part")
    delay = BACKOFF_SECONDS
    last_error = None
    for attempt in range(1, ATTEMPTS + 1):
        if stop.is_set():
            remove_quietly(part)
            raise Stopped()
        try:
            size = _stream_to(url, part, stop)
            if not check(part):
                raise FetchError("failed the checksum check")
            os.replace(part, dest)
            return size
        except Stopped:
            remove_quietly(part)
            raise
        except (OSError, http.client.HTTPException, ValueError, FetchError) as e:
            last_error = e
            if attempt < ATTEMPTS:
                if stop.wait(delay):
                    remove_quietly(part)
                    raise Stopped()
                delay *= 2
    remove_quietly(part)
    raise FetchError(f"{url}: {last_error} (after {ATTEMPTS} tries)")


def fetch_photo(name, expected, out, stop):
    """Download one photo. expected is its manifest entry, or None when writing the manifest."""
    if expected is None:
        check = lambda path: True  # noqa: E731 - no manifest yet, nothing to check against
    else:
        check = lambda path: file_matches(path, expected["size"], expected["sha256"])  # noqa: E731
    return download_checked(IMAGE_BASE + name, out / "images" / name, check, stop)


class NoRangeSupport(FetchError):
    """The server ignored a Range request, so the archive cannot be read in parts."""


class HttpRangeFile:
    """Read-only, seekable view of a remote file, fetched with HTTP Range requests.

    Reads go through a read-ahead block so zipfile does not make many tiny
    requests. Every range request is pinned to the ETag of the first response
    (If-Match), so the file cannot change while it is being read.
    """

    def __init__(self, url, stop):
        self.url = url
        self.stop = stop
        self.pos = 0
        self.requests = 0
        self.bytes_fetched = 0
        self._block_start = 0
        self._block = b""
        self.size, self.etag = self._probe()

    def readable(self):
        return True

    def seekable(self):
        return True

    def tell(self):
        return self.pos

    def seek(self, offset, whence=0):
        if whence == 0:
            new = offset
        elif whence == 1:
            new = self.pos + offset
        elif whence == 2:
            new = self.size + offset
        else:
            raise ValueError(f"bad whence {whence}")
        if new < 0:
            raise ValueError("negative seek position")
        self.pos = new
        return self.pos

    def read(self, n=-1):
        if n is None or n < 0:
            n = self.size - self.pos
        n = min(n, self.size - self.pos)
        parts = []
        while n > 0:
            start = self.pos
            if not (self._block_start <= start < self._block_start + len(self._block)):
                self._fill(start)
            offset = start - self._block_start
            chunk = self._block[offset:offset + n]
            parts.append(chunk)
            self.pos += len(chunk)
            n -= len(chunk)
        return b"".join(parts)

    def _probe(self):
        """First request: bytes 0-0. Learns the total size and the ETag."""
        _, total, etag = self._retrying(lambda: self._range_request(0, 1, None))
        if not etag:
            raise FetchError(f"{self.url}: server sent no ETag, cannot pin the archive")
        return total, etag

    def _fill(self, start):
        length = min(READ_AHEAD, self.size - start)
        data = self._retrying(
            lambda: self._range_request(start, length, self.etag, self.size)[0]
        )
        self._block_start = start
        self._block = data
        self.requests += 1
        self.bytes_fetched += len(data)

    def _retrying(self, action):
        delay = BACKOFF_SECONDS
        last_error = None
        for attempt in range(1, ATTEMPTS + 1):
            if self.stop.is_set():
                raise Stopped()
            try:
                return action()
            except (Stopped, NoRangeSupport):
                raise
            except (OSError, http.client.HTTPException, ValueError, FetchError) as e:
                last_error = e
                if attempt < ATTEMPTS:
                    if self.stop.wait(delay):
                        raise Stopped()
                    delay *= 2
        raise FetchError(f"{self.url}: {last_error} (after {ATTEMPTS} tries)")

    def _range_request(self, start, length, if_match, expected_total=None):
        """Return (bytes, total_size, etag) for exactly the requested range."""
        end = start + length - 1
        headers = {"User-Agent": USER_AGENT, "Range": f"bytes={start}-{end}"}
        if if_match:
            headers["If-Match"] = if_match
        request = urllib.request.Request(self.url, headers=headers)
        # urlopen verifies HTTPS certificates by default; that is not changed here.
        with urllib.request.urlopen(request, timeout=TIMEOUT_SECONDS) as resp:
            if resp.status != 206:
                raise NoRangeSupport(
                    f"{self.url} answered {resp.status} to a Range request; "
                    "the server does not support Range, so the archive is not fetched whole"
                )
            match = CONTENT_RANGE.match(resp.headers.get("Content-Range") or "")
            if not match:
                raise FetchError(f"{self.url}: missing or bad Content-Range header")
            first, last, total = (int(g) for g in match.groups())
            want_last = min(end, total - 1)
            if first != start or last != want_last:
                raise FetchError(
                    f"Content-Range {first}-{last} does not match the request {start}-{end}"
                )
            if expected_total is not None and total != expected_total:
                raise FetchError(f"archive size changed from {expected_total} to {total}")
            data = resp.read()
            etag = resp.headers.get("ETag")
        if len(data) != want_last - start + 1:
            raise FetchError(f"short range read: got {len(data)} bytes")
        return data, total, etag


def fetch_captions_member(url, dest_part, stop):
    """Extract only the captions JSON from the remote zip into dest_part.

    Reading the member to its end runs zipfile's CRC check. Returns the
    HttpRangeFile so the caller can report how many bytes were transferred.
    """
    remote = HttpRangeFile(url, stop)
    try:
        with zipfile.ZipFile(remote) as zf:
            with zf.open(CAPTIONS_MEMBER) as src, open(dest_part, "wb") as dst:
                shutil.copyfileobj(src, dst)
    except KeyError:
        raise FetchError(f"{CAPTIONS_MEMBER} is not in the archive")
    except zipfile.BadZipFile as e:
        raise FetchError(f"bad zip data for {CAPTIONS_MEMBER}: {e}")
    return remote


def load_json(path):
    with open(path, encoding="utf-8") as f:
        return json.load(f)


def ensure_captions(out, manifest, stop):
    """Return the parsed captions JSON, fetching only that member if needed.

    The JSON is checked against the manifest hash when a manifest exists.
    """
    path = out / CAPTIONS_FILE
    want = manifest["captions_sha256"] if manifest else None
    if path.exists() and (want is None or sha256_file(path) == want):
        return load_json(path)

    part = out / (CAPTIONS_FILE + ".part")
    print("Fetching captions_val2017.json from the COCO annotations archive (range requests)...")
    try:
        remote = fetch_captions_member(ANNOTATIONS_URL, part, stop)
        print(
            f"Read {remote.bytes_fetched / 1e3:.0f} KB in {remote.requests} range requests "
            f"(archive is {remote.size / 1e6:.0f} MB)."
        )
        if want is not None and sha256_file(part) != want:
            raise FetchError(f"{CAPTIONS_FILE} does not match the manifest hash")
        try:
            load_json(part)
        except ValueError as e:
            raise FetchError(f"{CAPTIONS_FILE} is not valid JSON: {e}")
        os.replace(part, path)
    finally:
        remove_quietly(part)
    print("Captions extracted and verified.")
    return load_json(path)


def load_manifest():
    if not MANIFEST_PATH.exists():
        die(
            f"{MANIFEST_PATH} is missing. It is committed to the repo; "
            "restore it with git. (Maintainers only: --write-manifest.)"
        )
    manifest = load_json(MANIFEST_PATH)
    for key in ("captions_sha256", "photos"):
        if key not in manifest:
            die(f"{MANIFEST_PATH} has no '{key}' field")
    return manifest


def fetch(out, manifest, workers, stop, write_manifest):
    out.mkdir(parents=True, exist_ok=True)
    (out / "images").mkdir(exist_ok=True)

    captions = ensure_captions(out, manifest, stop)
    ids = select_ids(captions)
    by_id = {}
    if manifest:
        by_id = {entry["id"]: entry for entry in manifest["photos"]}
        if ids != sorted(by_id):
            die("the selection from the captions file does not match the manifest")

    present = 0
    todo = []
    for image_id in ids:
        name = photo_name(image_id)
        entry = by_id.get(image_id)
        path = out / "images" / name
        if entry is not None and file_matches(path, entry["size"], entry["sha256"]):
            present += 1
        elif entry is None and path.exists():
            present += 1
        else:
            todo.append((name, entry))
    print(f"{present} photos already present and verified, {len(todo)} to fetch.")

    failures = []
    downloaded = 0
    if todo:
        executor = concurrent.futures.ThreadPoolExecutor(max_workers=workers)
        try:
            futures = {
                executor.submit(fetch_photo, name, entry, out, stop): name
                for name, entry in todo
            }
            started = time.monotonic()
            last_print = 0.0
            done = 0
            for future in concurrent.futures.as_completed(futures):
                name = futures[future]
                done += 1
                try:
                    downloaded += future.result()
                except Stopped:
                    raise
                except FetchError as e:
                    failures.append((name, str(e)))
                now = time.monotonic()
                if now - last_print >= PROGRESS_INTERVAL or done == len(futures):
                    last_print = now
                    rate = downloaded / 1e6 / max(now - started, 1e-9)
                    print(
                        f"  {done}/{len(futures)} fetched, {len(failures)} failed, "
                        f"{downloaded / 1e6:.1f} MB, {rate:.2f} MB/s",
                        flush=True,
                    )
        except BaseException:
            stop.set()
            raise
        finally:
            executor.shutdown(wait=True, cancel_futures=True)

    if failures:
        print(f"{len(failures)} file(s) failed:", file=sys.stderr)
        for name, reason in failures:
            print(f"  {name}: {reason}", file=sys.stderr)
        print("Re-run the same command to retry the failed files.", file=sys.stderr)
        return 1

    if write_manifest:
        photos = []
        for image_id in ids:
            path = out / "images" / photo_name(image_id)
            photos.append({
                "id": image_id,
                "file": photo_name(image_id),
                "size": os.path.getsize(path),
                "sha256": sha256_file(path),
            })
        manifest_out = {
            "dataset": "COCO val2017, 1000 captioned photos",
            "seed": SEED,
            "sample_size": SAMPLE_SIZE,
            "captions_file": CAPTIONS_FILE,
            "captions_sha256": sha256_file(out / CAPTIONS_FILE),
            "photos": photos,
        }
        write_atomic(MANIFEST_PATH, json.dumps(manifest_out, indent=2) + "\n")
        print(f"Wrote {MANIFEST_PATH} ({len(photos)} photos). Review it with git diff.")
    write_atomic(out / QUERIES_FILE, queries_text(make_queries(captions, ids)))

    print(f"Done: {len(ids)} photos in {out}; downloaded {downloaded / 1e6:.1f} MB this run.")
    return 0


def verify(out, manifest):
    problems = []
    captions_path = out / CAPTIONS_FILE
    captions = None
    if not captions_path.exists():
        problems.append(f"{CAPTIONS_FILE} is missing")
    elif sha256_file(captions_path) != manifest["captions_sha256"]:
        problems.append(f"{CAPTIONS_FILE} does not match the manifest hash")
    else:
        captions = load_json(captions_path)
        ids = select_ids(captions)
        if ids != sorted(entry["id"] for entry in manifest["photos"]):
            problems.append("selection from captions does not match the manifest")

    for entry in manifest["photos"]:
        path = out / "images" / entry["file"]
        if not file_matches(path, entry["size"], entry["sha256"]):
            problems.append(f"{entry['file']} is missing or does not match the manifest")

    if captions is not None:
        ids = [entry["id"] for entry in manifest["photos"]]
        expected = queries_text(make_queries(captions, ids))
        queries_path = out / QUERIES_FILE
        if not queries_path.exists() or queries_path.read_text(encoding="utf-8") != expected:
            problems.append(f"{QUERIES_FILE} is missing or differs from the captions")

    if problems:
        print(f"Verify FAILED: {len(problems)} problem(s):", file=sys.stderr)
        for problem in problems:
            print(f"  {problem}", file=sys.stderr)
        return 1
    print(f"Verify OK: {len(manifest['photos'])} photos match the manifest.")
    return 0


def parse_args(argv):
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--out", default=str(DEFAULT_OUT), help="output folder")
    parser.add_argument(
        "--workers", type=int, default=16, help="parallel photo downloads, 1-16 (default 16)"
    )
    parser.add_argument("--verify", action="store_true", help="check existing files, download nothing")
    parser.add_argument(
        "--write-manifest",
        action="store_true",
        help="maintainer only: create eval/coco_manifest.json from the downloaded files",
    )
    args = parser.parse_args(argv)
    if args.verify and args.write_manifest:
        parser.error("--verify and --write-manifest cannot be used together")
    if not 1 <= args.workers <= 16:
        parser.error("--workers must be between 1 and 16")
    return args


def main(argv=None):
    args = parse_args(argv)
    out = Path(args.out).expanduser().resolve()
    if args.write_manifest:
        if MANIFEST_PATH.exists():
            die(f"{MANIFEST_PATH} already exists; delete it first to regenerate the set")
        manifest = None
    else:
        manifest = load_manifest()

    stop = threading.Event()
    try:
        if args.verify:
            return verify(out, manifest)
        return fetch(out, manifest, args.workers, stop, args.write_manifest)
    except KeyboardInterrupt:
        stop.set()
        print("\nInterrupted. Re-run the same command to continue.", file=sys.stderr)
        return 130
    except Stopped:
        print("\nInterrupted. Re-run the same command to continue.", file=sys.stderr)
        return 130
    except FetchError as e:
        print(f"error: {e}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
