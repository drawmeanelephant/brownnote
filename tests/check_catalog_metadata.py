#!/usr/bin/env python3
"""Check optional GuitarPedal schema extraction and C escaping."""

import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
FIXTURE = ROOT / "tests/fixtures/catalog-schema.json"
GENERATOR = ROOT / "scripts/gen_catalog_metadata.py"


class CatalogMetadataTests(unittest.TestCase):
    def test_generated_table_contains_only_schema_controls(self):
        schema = json.loads(FIXTURE.read_text())
        with tempfile.TemporaryDirectory() as temp:
            temp = Path(temp)
            header = temp / "midi_schema.h"
            header.write_text("const char *schema = " +
                              json.dumps(json.dumps(schema)) + ";\n")
            output = temp / "catalog_metadata.h"
            bench = temp / "bench"
            bench.write_bytes(b"bench fixture")
            subprocess.run(["python3", str(GENERATOR), str(header),
                            str(output), "--bench", str(bench)], check=True)
            text = output.read_text()
            self.assertIn('"Cabinet", "Cabinet", 4, 3', text)
            self.assertIn('"Tape Echo", "Time", 120, 93', text)
            self.assertIn('\\\"enum\\\"', text)
            self.assertIn("catalog_bench_hash", text)
            self.assertNotIn("Always Block", text)
            self.assertNotIn("No Mix", text)
            os.utime(bench, (1, 1))
            subprocess.run(["python3", str(GENERATOR), str(header),
                            str(output), "--bench", str(bench)], check=True)
            self.assertNotIn("Cabinet", output.read_text())

    def test_bad_schema_fails_without_output(self):
        with tempfile.TemporaryDirectory() as temp:
            temp = Path(temp)
            source = temp / "bad.h"
            source.write_text("not generated")
            output = temp / "out.h"
            result = subprocess.run(["python3", str(GENERATOR), str(source),
                                     str(output)], capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse(output.exists())


if __name__ == "__main__":
    unittest.main()
