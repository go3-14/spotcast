"""Tests for the limits that eval/speed_bench.py writes. Run with: python3 -m unittest discover -s eval"""

import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

import speed_bench  # noqa: E402


class BaselineFromTest(unittest.TestCase):
    def test_rows_not_measured_are_kept(self):
        existing = {
            "provisional": True,
            "note": "kept note",
            "rows": {
                "hotkey_to_visible_ms": {"max": 100, "target": "hotkey under 100 ms"},
                "photos_per_s": {"min": 2.0, "basis": "value / 1.5, provisional"},
                "name_first_p95_ms": {"max": 50, "target": "name under 50 ms"},
            },
        }
        rows = {"name_first_p95_ms": 6.0, "start_empty_s": 0.1}
        out = speed_bench.baseline_from(rows, existing)
        self.assertEqual(out["rows"]["hotkey_to_visible_ms"], existing["rows"]["hotkey_to_visible_ms"])
        self.assertEqual(out["rows"]["photos_per_s"], existing["rows"]["photos_per_s"])
        self.assertEqual(out["rows"]["name_first_p95_ms"]["target"], "name under 50 ms")
        self.assertEqual(out["rows"]["start_empty_s"]["max"], 0.5)
        self.assertEqual(out["note"], "kept note")

    def test_measured_rows_are_regenerated(self):
        existing = {"rows": {"names_per_s": {"min": 1.0, "basis": "old"}}}
        out = speed_bench.baseline_from({"names_per_s": 300.0}, existing)
        self.assertEqual(out["rows"]["names_per_s"]["min"], 200.0)

    def test_worst_rows_get_no_limit(self):
        out = speed_bench.baseline_from({"name_first_worst_ms": 9.0}, {})
        self.assertNotIn("name_first_worst_ms", out["rows"])

    def test_time_rows_get_the_ten_ms_floor(self):
        out = speed_bench.baseline_from({"name_first_median_ms": 2.0}, {})
        self.assertEqual(out["rows"]["name_first_median_ms"]["max"], 10.0)


if __name__ == "__main__":
    unittest.main()
