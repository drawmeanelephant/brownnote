#!/usr/bin/env python3
"""Exercise brownnote --list --json against fake and real benches."""

import json
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
BIN = ROOT / "build/brownnote"
REAL = ROOT / "vendor/GuitarPedal/Validation/bench/bench"


class CatalogCliTests(unittest.TestCase):
    def bench(self, directory, output, status=0):
        path = Path(directory) / "fake bench"
        path.write_text("#!/bin/sh\nif [ \"$1\" = --list ]; then\n"
                        f"cat <<'EOF'\n{output}EOF\nexit {status}\nfi\nexit 0\n")
        path.chmod(0o755)
        return path

    def test_json_escaping_and_plain_list(self):
        listing = 'Quoted "effect" [mix: none]\n    Weird \\ "pot" 0..120 default 20 dB\n'
        with tempfile.TemporaryDirectory() as temp:
            bench = self.bench(temp, listing)
            result = subprocess.run([str(BIN), "--bench", str(bench),
                                     "--list", "--json"], capture_output=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stderr, b"")
            data = json.loads(result.stdout)
            self.assertEqual(data["schema_version"], 1)
            self.assertEqual(data["effects"][0]["name"], 'Quoted "effect"')
            self.assertEqual(data["effects"][0]["pots"][0]["name"],
                             'Weird \\ "pot"')
            plain = subprocess.run([str(BIN), "--bench", str(bench), "--list"],
                                   capture_output=True)
            self.assertEqual(plain.stdout.decode(), listing)

    def test_other_bench_cannot_inherit_enum_labels(self):
        listing = ("Settings  (always runs) [mix: none]\n"
                   "Cabinet [mix: linear]\n    Cabinet 0..4 default 3\n")
        with tempfile.TemporaryDirectory() as temp:
            bench = self.bench(temp, listing)
            data = json.loads(subprocess.check_output(
                [str(BIN), "--bench", str(bench), "--list", "--json"]))
            system, cabinet = data["effects"]
            self.assertTrue(system["always_runs"])
            self.assertEqual(system["mix"], "none")
            self.assertFalse(cabinet["always_runs"])
            self.assertNotIn("metadata", cabinet["pots"][0])

    def test_bad_listing_and_bench_status_fail(self):
        with tempfile.TemporaryDirectory() as temp:
            for listing, status in (("broken\n", 0),
                                    ("Effect [mix: none]\n", 7)):
                bench = self.bench(temp, listing, status)
                result = subprocess.run([str(BIN), "--bench", str(bench),
                                         "--list", "--json"],
                                        capture_output=True)
                self.assertEqual(result.returncode, status or 2)
                with self.assertRaises(json.JSONDecodeError):
                    json.loads(result.stdout)

    @unittest.skipUnless(REAL.is_file(), "real GuitarPedal bench unavailable")
    def test_real_bench_json_and_plain_list(self):
        json_out = subprocess.check_output([str(BIN), "--bench", str(REAL),
                                            "--list", "--json"])
        plain = subprocess.check_output([str(BIN), "--bench", str(REAL), "--list"])
        data = json.loads(json_out)
        self.assertTrue(data["effects"])
        self.assertEqual(plain, subprocess.check_output([str(REAL), "--list"]))
        for effect in data["effects"]:
            for pot in effect["pots"]:
                labels = pot.get("metadata", {}).get("enum")
                if labels is not None:
                    self.assertEqual(len(labels), pot["max"] + 1)
        self.assertIn("[mix:", plain.decode())


if __name__ == "__main__":
    unittest.main()
