#!/usr/bin/env python3
"""Render bounded local GuitarPedal audition clips and compare bench catalogs."""

import argparse
import hashlib
import html
import io
import json
import math
import os
from pathlib import Path
import re
import selectors
import signal
import struct
import subprocess
import sys
import tempfile
import time
import wave

RATE = 48000
SECONDS = 0.45
TIMEOUT = 12
MAX_WAV = 8 * 1024 * 1024
MAX_STDERR = 64 * 1024
SILENCE = 1e-5


def wav_bytes():
    frames = bytearray()
    for index in range(int(RATE * SECONDS)):
        seconds = index / RATE
        value = 0.22 * (
            math.sin(2 * math.pi * 110 * seconds)
            + 0.35 * math.sin(2 * math.pi * 440 * seconds)
        )
        sample = max(-1.0, min(1.0, value))
        frames += struct.pack("<hh", int(sample * 32767), int(sample * 32767))
    frames += b"\0" * (RATE * 2 * 2 * 2)
    temporary = io.BytesIO()
    with wave.open(temporary, "wb") as output:
        output.setnchannels(2)
        output.setsampwidth(2)
        output.setframerate(RATE)
        output.writeframes(frames)
    return temporary.getvalue()


def parse_json_catalog(raw):
    document = json.loads(raw)
    if not isinstance(document, dict) or document.get("schema_version") != 1:
        raise ValueError("unknown catalog version")
    return [(row["name"], [{k: v for k, v in pot.items() if k != "metadata"}
                           for pot in row["pots"]])
            for row in document["effects"] if not row["always_runs"]]


def parse_text_catalog(raw):
    result = []
    pots = None
    for line in raw.splitlines():
        header = re.fullmatch(r"(.+?)\s+\[mix: [^]]+\]", line)
        if header:
            pots = None
            if "(always runs)" not in header[1]:
                pots = []
                result.append((header[1], pots))
        elif pots is not None:
            match = re.fullmatch(r"\s+(.+?)\s+0\.\.(\d+)\s+default\s+(\d+)\s*(.*)", line)
            if match:
                pots.append(dict(name=match[1], max=int(match[2]),
                                 default=int(match[3]), unit=match[4]))
    return result


def list_effects(cli, bench, timeout):
    command = [str(cli), "--bench", str(bench), "--list"]
    for flags, parse in [(["--json"], parse_json_catalog), ([], parse_text_catalog)]:
        code, data, err, failure, _ = bounded_run(command + flags, b"", timeout)
        if failure:
            raise ValueError(failure)
        if not code:
            rows = parse(data.decode())
            if rows:
                return rows
    raise ValueError(err.decode(errors="replace")[-500:] or "empty catalog")


def analyze(path):
    with wave.open(str(path), "rb") as source:
        if (source.getsampwidth(), source.getnchannels(), source.getframerate()) != (2, 2, RATE):
            raise ValueError("expected 48 kHz stereo 16-bit WAV")
        data = source.readframes(source.getnframes())
        if not data or len(data) != source.getnframes() * 4:
            raise ValueError("empty or truncated WAV")
    peak = squares = last = rails = 0
    for index, (sample,) in enumerate(struct.iter_unpack("<h", data)):
        peak = max(peak, abs(sample))
        squares += sample * sample
        rails += sample in (-32768, 32767)
        if abs(sample) > SILENCE * 32768:
            last = index // 2 + 1
    return {
        "peak": round(peak / 32768, 6),
        "rms": round(math.sqrt(squares / (len(data) // 2)) / 32768, 6),
        "full_scale_samples": rails,
        "tail_seconds": round(max(0, last / RATE - SECONDS), 6),
        "tail_at_limit": last == len(data) // 4,
        "silence_threshold": SILENCE,
    }


def bounded_run(command, source, timeout):
    """Run a CLI while enforcing stdout/stderr byte caps during execution."""
    start = time.monotonic()
    stdout, stderr = bytearray(), bytearray()
    failure = None
    with tempfile.TemporaryFile() as stdin, selectors.DefaultSelector() as selector:
        stdin.write(source)
        stdin.seek(0)
        with subprocess.Popen(command, stdin=stdin, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, start_new_session=True) as process:
            selector.register(process.stdout, selectors.EVENT_READ, ("stdout", stdout, MAX_WAV))
            selector.register(process.stderr, selectors.EVENT_READ, ("stderr", stderr, MAX_STDERR))
            try:
                while selector.get_map() and not failure:
                    remaining = timeout - (time.monotonic() - start)
                    if remaining <= 0:
                        failure = "timeout"
                        break
                    for key, _ in selector.select(remaining):
                        name, buffer, limit = key.data
                        chunk = os.read(key.fd, 65536)
                        if not chunk:
                            selector.unregister(key.fileobj)
                        elif len(buffer) + len(chunk) > limit:
                            failure = f"{name} exceeded {limit} bytes"
                            break
                        else:
                            buffer.extend(chunk)
                if not failure:
                    process.wait(timeout=max(0, timeout - (time.monotonic() - start)))
            except subprocess.TimeoutExpired:
                failure = "timeout"
            finally:
                # Stop both the CLI and its bench if either stalls or floods a pipe.
                if failure or process.returncode is None:
                    try:
                        os.killpg(process.pid, signal.SIGKILL)
                    except ProcessLookupError:
                        # The whole process group exited before killpg ran.
                        pass
    return process.returncode, bytes(stdout), bytes(stderr), failure, time.monotonic() - start


def render(cli, bench, effect, source, dest, timeout):
    command = [str(cli), "--bench", str(bench), "--effect", effect]
    returncode, output, diagnostic, failure, elapsed = bounded_run(command, source, timeout)
    metrics = {"elapsed_seconds": round(elapsed, 4)}
    if failure:
        metrics["error"] = failure
        return metrics
    if returncode:
        metrics["error"] = f"exit {returncode}: {diagnostic.decode(errors='replace')[-500:]}"
        return metrics
    # The CLI cannot seek on a pipe. Finalize its streaming RIFF header
    # before handing a self-contained file to the player and wave module.
    if (output[:8] == b"RIFF" + b"\xff" * 4 and
            output[36:44] == b"data" + b"\xff" * 4):
        output = bytearray(output)
        struct.pack_into("<I", output, 4, len(output) - 8)
        struct.pack_into("<I", output, 40, len(output) - 44)
    dest.write_bytes(output)
    try:
        metrics.update(analyze(dest))
    except (OSError, EOFError, ValueError, wave.Error) as error:
        metrics["error"] = str(error)
        return metrics
    metrics["file"] = dest.name
    metrics["sha256"] = hashlib.sha256(output).hexdigest()
    diagnostic_text = diagnostic.decode(errors="replace")
    clipping = re.search(r"[^\n]*clip[^\n]*", diagnostic_text, re.IGNORECASE)
    metrics["bench_clipping_diagnostic"] = clipping.group(0).strip() if clipping else None
    count = re.search(r"\bclipped (\d+)", diagnostic_text)
    metrics["clipped_samples"] = int(count[1]) if count else 0
    return metrics


def unsupported_settings(left, right):
    missing = []
    for name in left.keys() & right.keys():
        available = {pot["name"]: pot for pot in right[name]["settings"]}
        for pot in left[name]["settings"]:
            target = available.get(pot["name"])
            if not target or pot["default"] > target.get("max", 120):
                missing.append(f"{name}:{pot['name']}")
    return sorted(missing)


def listening_page(reports):
    lines = ['<!doctype html><meta charset="utf-8"><title>Brownnote auditions</title>',
             '<h1>Pedal auditions</h1><p>Start at low volume. Each clip plays on request.</p>',
             '<h2>Dry</h2><audio controls preload="none" src="dry.wav"></audio>']
    for report in reports:
        lines.append(f'<h2>{html.escape(report["bench"])}</h2>')
        if "list_error" in report:
            lines.append(html.escape(report["list_error"]))
        for row in report["effects"]:
            wet = row["wet"]
            lines.append(f'<h3>{html.escape(row["name"])}</h3>')
            if "error" in wet:
                lines.append(html.escape(wet["error"]))
                continue
            lines.append(f'<audio controls preload="none" src="{wet["file"]}"></audio>')
            lines.append(f'<p>Peak {wet["peak"]} · RMS {wet["rms"]} · '
                         f'Tail {wet["tail_seconds"]} s · Clipped {wet["clipped_samples"]}</p>')
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--cli", type=Path, default=Path("build/brownnote"))
    parser.add_argument("--bench", type=Path, default=Path("vendor/GuitarPedal/Validation/bench/bench"))
    parser.add_argument("--compare-bench", type=Path)
    parser.add_argument("--out", type=Path, default=Path("build/audition"))
    parser.add_argument("--timeout", type=int, default=TIMEOUT)
    args = parser.parse_args()
    if not 1 <= args.timeout <= 60:
        parser.error("--timeout must be 1..60 seconds")
    if not args.cli.is_file() or not os.access(args.cli, os.X_OK):
        print(f"audition: CLI unavailable: {args.cli}", file=sys.stderr)
        return 2
    if not args.bench.is_file() or not os.access(args.bench, os.X_OK):
        print(f"audition: SKIP: bench unavailable: {args.bench}", file=sys.stderr)
        return 0
    args.out.mkdir(parents=True, exist_ok=True)
    source = wav_bytes()
    (args.out / "dry.wav").write_bytes(source)
    benches = [args.bench]
    if args.compare_bench:
        benches.append(args.compare_bench)
    reports = []
    for bench in benches:
        try:
            catalog = list_effects(args.cli, bench, args.timeout)
        except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError) as error:
            reports.append({"bench": str(bench), "list_error": str(error), "effects": []})
            continue
        rows = []
        for index, (name, settings) in enumerate(catalog):
            rows.append({
                "name": name,
                "settings": settings,
                "wet": render(args.cli, bench, name, source, args.out / f"wet-{len(reports)}-{index}.wav", args.timeout),
            })
        reports.append({
            "bench": str(bench),
            "sha256": hashlib.sha256(bench.read_bytes()).hexdigest(),
            "effects": rows,
        })
    if len(reports) == 2 and all("list_error" not in report for report in reports):
        left = {row["name"]: row for row in reports[0]["effects"]}
        right = {row["name"]: row for row in reports[1]["effects"]}
        common = left.keys() & right.keys()
        reports.append({"comparison": {
            "added": sorted(right.keys() - left.keys()),
            "removed": sorted(left.keys() - right.keys()),
            "settings_changed": sorted(name for name in common if left[name]["settings"] != right[name]["settings"]),
            "audio_changed": sorted(name for name in common if "error" not in left[name]["wet"] and "error" not in right[name]["wet"] and left[name]["wet"]["sha256"] != right[name]["wet"]["sha256"]),
            "unsupported_settings": unsupported_settings(left, right),
            "render_failures": sorted(
                (report["bench"], row["name"])
                for report in reports[:2]
                for row in report["effects"]
                if "error" in row["wet"]
            ),
        }})
    report = {
        "format": "brownnote-audition-v1",
        "cli": {"path": str(args.cli), "sha256": hashlib.sha256(args.cli.read_bytes()).hexdigest()},
        "dry": {"file": "dry.wav", **analyze(args.out / "dry.wav")},
        "benches": reports,
    }
    (args.out / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    (args.out / "listen.html").write_text(listening_page(reports[:len(benches)]), encoding="utf-8")
    if any("list_error" in report for report in reports):
        print("audition: catalog failed, see report.json", file=sys.stderr)
        return 1
    print(args.out / "report.json")
    if not any("file" in row["wet"] for report in reports[:len(benches)]
               for row in report["effects"]):
        print("audition: all renders failed", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
