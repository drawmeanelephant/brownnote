#!/usr/bin/env python3
"""Extract optional control metadata from GuitarPedal's generated schema."""

import argparse
import json
import math
import re
from pathlib import Path


def load_schema(path):
    text = Path(path).read_text(encoding="utf-8")
    match = re.search(r'=\s*"((?:\\.|[^"\\])*)";\s*$', text, re.S)
    if not match:
        raise ValueError("not a generated midi_schema.h")
    encoded = match.group(1)
    # Decode exactly the C escapes emitted by gen_effects.py.
    decoded = re.sub(r"\\([\\\"])", r"\1", encoded)
    decoded = re.sub(r"\\([0-7]{3})", lambda m: chr(int(m.group(1), 8)), decoded)
    obj = json.loads(decoded)
    if not isinstance(obj, dict) or not isinstance(obj.get("effects"), list):
        raise ValueError("schema has no effects array")
    return obj


def metadata(schema):
    result = {}
    for effect in schema["effects"]:
        name = effect.get("name")
        pots = effect.get("pots")
        if not isinstance(name, str) or not isinstance(pots, list):
            continue
        controls = {}
        for pot in pots:
            label = pot.get("name")
            if not isinstance(label, str):
                continue
            item = {}
            curve = pot.get("curve")
            low, high = pot.get("min"), pot.get("max")
            if curve not in ("RAW", "LINEAR", "SQUARED", "EXPONENTIAL",
                             "FREQUENCY", "ENUM"):
                continue
            if (not isinstance(low, (int, float)) or
                    not isinstance(high, (int, float)) or
                    not math.isfinite(low) or not math.isfinite(high) or
                    low > high):
                continue
            item.update(curve=curve, min=low, max=high)
            if isinstance(effect.get("base"), str):
                item["effect_base"] = effect["base"]
            raw_default = pot.get("defaultPot")
            if type(raw_default) is not int or not 0 <= raw_default <= 120:
                continue
            item["defaultPot"] = raw_default
            if curve == "ENUM":
                values = pot.get("enum")
                if (not isinstance(values, list) or not values or
                        not all(isinstance(value, str) for value in values) or
                        low != 0 or high != len(values) - 1 or raw_default >= len(values)):
                    continue
                item["enum"] = values
            controls[label.strip()] = item
        result[name] = controls
    return result


def c_string(value):
    raw = value.encode("utf-8")
    out = '"'
    for byte in raw:
        if byte == 34 or byte == 92:
            out += "\\" + chr(byte)
        elif 32 <= byte < 127:
            out += chr(byte)
        else:
            out += "\\%03o" % byte
    return out + '"'


def write_header(path, controls):
    lines = [
        "/* Generated from the matching GuitarPedal midi_schema.h. */",
        "static const struct catalog_metadata catalog_metadata[] = {",
    ]
    for effect, pots in sorted(controls.items()):
        for pot, item in sorted(pots.items()):
            max_value = (len(item["enum"]) - 1 if item.get("enum")
                         else 120)
            default = item["defaultPot"]
            payload = json.dumps(item, ensure_ascii=True, separators=(",", ":"))
            lines.append("\t{%s, %s, %d, %d, %s}," % (
                c_string(effect), c_string(pot), max_value, default,
                c_string(payload)))
    lines += ["\t{NULL, NULL, 0, 0, NULL}", "};", ""]
    Path(path).write_text("\n".join(lines), encoding="utf-8")


def fnv1a64(path):
    if not Path(path).is_file():
        return 0
    value = 14695981039346656037
    for byte in Path(path).read_bytes():
        value = ((value ^ byte) * 1099511628211) & 0xffffffffffffffff
    return value


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("schema")
    parser.add_argument("output")
    parser.add_argument("--bench", default="vendor/GuitarPedal/Validation/bench/bench")
    args = parser.parse_args()
    schema = load_schema(args.schema)
    bench = Path(args.bench)
    # A newer schema may describe controls from a different build.
    current = bench.is_file() and Path(args.schema).stat().st_mtime_ns <= bench.stat().st_mtime_ns
    write_header(args.output, metadata(schema) if current else {})
    with Path(args.output).open("a", encoding="utf-8") as output:
        output.write("static const uint64_t catalog_bench_hash = "
                     "UINT64_C(%d);\n" % fnv1a64(args.bench))


if __name__ == "__main__":
    main()
