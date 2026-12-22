#!/usr/bin/env python3
"""Exercise brownnote --list --json against fake and real benches."""

import json
import os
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

    def test_audio_arguments_stay_literal_for_the_selected_bench(self):
        with tempfile.TemporaryDirectory() as temp:
            bench = Path(temp) / "selected bench"
            bench.write_text("#!/bin/sh\nprintf '%s\\n' \"$@\" >&2\ncat\n")
            bench.chmod(0o755)
            values = ["--route", "/bin/false", "--pot", "A B:Gain=42",
                      "--mix", "name; echo unexpected=1"]
            result = subprocess.run(
                [str(BIN), "--bench", str(bench), *values],
                env=dict(os.environ, BROWNNOTE_BENCH="/bin/false"),
                input=bytes(8), capture_output=True, check=True)
            self.assertEqual(result.stdout, bytes(8))
            self.assertEqual(result.stderr.decode().splitlines(), values)

    def test_non_regular_bench_is_rejected_before_catalog_read(self):
        with tempfile.TemporaryDirectory() as temp:
            fifo = Path(temp) / "bench"
            os.mkfifo(fifo, 0o700)
            for path in (temp, str(fifo)):
                for flags in (["--bench", path], []):
                    result = subprocess.run(
                        [str(BIN), *flags, "--list", "--json"],
                        env=dict(os.environ, BROWNNOTE_BENCH=path),
                        capture_output=True, timeout=3)
                    self.assertEqual(result.returncode, 127)
                    self.assertIn(b"not a regular file", result.stderr)
                    self.assertEqual(result.stdout, b"")

    def test_long_name_is_preserved_or_rejected_without_truncation(self):
        with tempfile.TemporaryDirectory() as temp:
            for length in (4000, 4096):
                name = "a" * length
                bench = self.bench(temp, name + " [mix: none]\n")
                result = subprocess.run([str(BIN), "--bench", str(bench),
                                         "--list", "--json"], capture_output=True)
                if length == 4000:
                    self.assertEqual(json.loads(result.stdout)["effects"][0]["name"], name)
                else:
                    self.assertEqual(result.returncode, 2)
                    self.assertEqual(result.stdout, b"")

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
