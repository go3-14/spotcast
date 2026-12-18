"""Tests for fetch_coco.py. No internet: a local HTTP server stands in for COCO."""

import hashlib
import http.server
import io
import os
import random
import re
import sys
import tempfile
import threading
import unittest
import zipfile
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import fetch_coco  # noqa: E402


def fake_captions():
    images = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]
    annotations = []
    ann_id = 100
    for image_id in images[:-1]:  # image 12 has no captions and must never be selected
        for n in range(2):
            annotations.append({
                "id": ann_id,
                "image_id": image_id,
                "caption": f"  caption {image_id}   variant {n}\n",
            })
            ann_id += 1
    return {"images": [{"id": i} for i in images], "annotations": annotations}


class SelectionTest(unittest.TestCase):
    def test_selection_is_deterministic_sorted_and_only_captioned(self):
        captions = fake_captions()
        first = fetch_coco.select_ids(captions, count=5)
        second = fetch_coco.select_ids(captions, count=5)
        self.assertEqual(first, second)
        self.assertEqual(first, sorted(first))
        captioned = {a["image_id"] for a in captions["annotations"]}
        self.assertTrue(set(first) <= captioned)
        self.assertNotIn(12, first)
        self.assertEqual(len(first), 5)

    def test_selection_matches_seeded_sample(self):
        captions = fake_captions()
        ids = sorted({a["image_id"] for a in captions["annotations"]})
        expected = sorted(random.Random(2017).sample(ids, 5))
        self.assertEqual(fetch_coco.select_ids(captions, count=5), expected)


class QueryTest(unittest.TestCase):
    def test_query_is_lowest_annotation_id_with_whitespace_collapsed(self):
        captions = {
            "images": [],
            "annotations": [
                {"id": 9, "image_id": 1, "caption": "A dog on grass."},
                {"id": 3, "image_id": 1, "caption": "  A   brown\tdog \n on grass. "},
                {"id": 7, "image_id": 1, "caption": "Something else."},
            ],
        }
        queries = fetch_coco.make_queries(captions, [1])
        self.assertEqual(queries, [{"image": "000000000001.jpg", "query": "A brown dog on grass."}])

    def test_queries_follow_photo_order(self):
        captions = fake_captions()
        ids = [5, 2, 9]
        names = [q["image"] for q in fetch_coco.make_queries(captions, ids)]
        self.assertEqual(names, ["000000000005.jpg", "000000000002.jpg", "000000000009.jpg"])


class _Handler(http.server.BaseHTTPRequestHandler):
    files = {}
    hits = {}
    fail_first = {}

    def do_GET(self):
        name = self.path.rsplit("/", 1)[-1]
        self.hits[name] = self.hits.get(name, 0) + 1
        if self.fail_first.get(name, 0) > 0:
            self.fail_first[name] -= 1
            self.send_error(500)
            return
        body = self.files.get(name)
        if body is None:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


class DownloadTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.out = Path(self.tmp.name)
        (self.out / "images").mkdir()
        _Handler.files = {}
        _Handler.hits = {}
        _Handler.fail_first = {}
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), _Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        base = f"http://127.0.0.1:{self.server.server_address[1]}/val2017/"
        self.patches = [
            mock.patch.object(fetch_coco, "IMAGE_BASE", base),
            mock.patch.object(fetch_coco, "BACKOFF_SECONDS", 0.0),
        ]
        for p in self.patches:
            p.start()

    def tearDown(self):
        for p in self.patches:
            p.stop()
        self.server.shutdown()
        self.server.server_close()
        self.tmp.cleanup()

    def entry_for(self, name, body):
        return {"id": 1, "file": name, "size": len(body), "sha256": hashlib.sha256(body).hexdigest()}

    def test_corrupt_file_is_detected_and_refetched(self):
        good = b"\xff\xd8\xff" + b"photo-bytes" * 50
        name = "000000000001.jpg"
        _Handler.files = {name: good}
        entry = self.entry_for(name, good)
        path = self.out / "images" / name

        path.write_bytes(good + b"X")  # corrupt by appending one byte
        self.assertFalse(fetch_coco.file_matches(path, entry["size"], entry["sha256"]))

        fetch_coco.fetch_photo(name, entry, self.out, threading.Event())

        self.assertTrue(fetch_coco.file_matches(path, entry["size"], entry["sha256"]))
        self.assertEqual(path.read_bytes(), good)
        self.assertEqual(_Handler.hits.get(name), 1)
        self.assertFalse((self.out / "images" / (name + ".part")).exists())

    def test_good_file_is_not_refetched(self):
        good = b"\xff\xd8\xff" + b"ok" * 10
        name = "000000000002.jpg"
        _Handler.files = {name: good}
        path = self.out / "images" / name
        path.write_bytes(good)
        entry = self.entry_for(name, good)
        self.assertTrue(fetch_coco.file_matches(path, entry["size"], entry["sha256"]))
        self.assertEqual(_Handler.hits.get(name, 0), 0)

    def test_transient_server_error_is_retried(self):
        body = b"\xff\xd8\xff" + b"retry" * 20
        name = "000000000003.jpg"
        _Handler.files = {name: body}
        _Handler.fail_first = {name: 2}
        fetch_coco.fetch_photo(name, self.entry_for(name, body), self.out, threading.Event())
        self.assertEqual((self.out / "images" / name).read_bytes(), body)
        self.assertEqual(_Handler.hits[name], 3)

    def test_gives_up_after_four_tries(self):
        name = "000000000004.jpg"
        _Handler.files = {}
        with self.assertRaises(fetch_coco.FetchError):
            fetch_coco.fetch_photo(name, None, self.out, threading.Event())
        self.assertEqual(_Handler.hits[name], fetch_coco.ATTEMPTS)
        self.assertFalse((self.out / "images" / (name + ".part")).exists())


class _ZipHandler(http.server.BaseHTTPRequestHandler):
    """Serves one file with HTTP Range support, an ETag and If-Match checks."""

    data = b""
    etag = '"zip-v1"'
    honor_range = True
    bytes_sent = 0

    def do_GET(self):
        range_header = self.headers.get("Range")
        if_match = self.headers.get("If-Match")
        if if_match is not None and if_match != self.etag:
            self.send_response(412)
            self.end_headers()
            return
        if not self.honor_range or range_header is None:
            body = self.data  # ignores Range: a plain 200 with the whole file
            self.send_response(200)
        else:
            m = re.match(r"bytes=(\d+)-(\d+)$", range_header)
            first, last = int(m.group(1)), min(int(m.group(2)), len(self.data) - 1)
            body = self.data[first:last + 1]
            self.send_response(206)
            self.send_header("Content-Range", f"bytes {first}-{last}/{len(self.data)}")
        self.send_header("ETag", self.etag)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        try:
            self.wfile.write(body)
        except (ConnectionResetError, BrokenPipeError):
            pass  # the client gave up after the headers (the no-Range test does this)
        type(self).bytes_sent += len(body)

    def log_message(self, *args):
        pass


class RemoteZipTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        self.captions = b'{"images": [], "annotations": []}' + b" " * 20000
        big = os.urandom(2_000_000)  # incompressible, so the archive is really big
        buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as zf:
            zf.writestr(fetch_coco.CAPTIONS_MEMBER, self.captions)
            zf.writestr("annotations/instances_val2017.json", big)
        self.archive = buf.getvalue()

        handler = type("Handler", (_ZipHandler,), {
            "data": self.archive,
            "bytes_sent": 0,
            "honor_range": True,
        })
        self.handler = handler
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}/annotations.zip"
        self.patch = mock.patch.object(fetch_coco, "BACKOFF_SECONDS", 0.0)
        self.patch.start()

    def tearDown(self):
        self.patch.stop()
        self.server.shutdown()
        self.server.server_close()
        self.tmp.cleanup()

    def test_only_the_captions_member_is_extracted_with_few_bytes(self):
        dest = self.dir / "captions.part"
        with mock.patch.object(fetch_coco, "READ_AHEAD", 1 << 16):
            remote = fetch_coco.fetch_captions_member(self.url, dest, threading.Event())
        self.assertEqual(dest.read_bytes(), self.captions)
        self.assertLess(remote.bytes_fetched, len(self.archive) // 4)
        self.assertLess(self.handler.bytes_sent, len(self.archive) // 4)
        self.assertEqual(remote.size, len(self.archive))

    def test_server_without_range_gives_a_clear_error(self):
        self.handler.honor_range = False
        dest = self.dir / "captions.part"
        with self.assertRaises(fetch_coco.FetchError) as ctx:
            fetch_coco.fetch_captions_member(self.url, dest, threading.Event())
        self.assertIn("Range", str(ctx.exception))
        self.assertFalse(dest.exists())


if __name__ == "__main__":
    unittest.main()
