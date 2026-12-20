"""Measure the same desktop scene with and without retained redraws."""
from pathlib import Path
import statistics
import subprocess
import tempfile

from showcase_measure import LOOK, NATIVE, triple


def measure(scene, partial, trace):
    binary = NATIVE / "target/release/brownnote-showcase"
    args = [binary, "--native", "--scene", scene, "--no-audio", "--probe",
            "--frames", "125", "--trace", trace]
    if partial:
        args.append("--partial-frames")
    result = subprocess.run(args, cwd=NATIVE, text=True, capture_output=True,
                            check=True, timeout=30)
    line = next((line for line in result.stderr.splitlines()
                 if line.startswith("first 120: ")), "")
    match = LOOK.search(line)
    if not match or not int(match["gpun"]):
        raise SystemExit(f"missing GPU timing for {scene}: {result.stderr}")
    print(scene, "partial" if partial else "full", line, flush=True)
    return triple(match["cpu"])[:2] + triple(match["gpu"])[:2]


def main():
    with tempfile.TemporaryDirectory() as tmp:
        for scene in ("performance", "storm"):
            samples = {"full": [], "partial": []}
            for run in range(3):
                for mode in (reversed(samples) if run % 2 else samples):
                    samples[mode].append(measure(scene, mode == "partial",
                                                 Path(tmp) / "trace.jsonl"))
            for mode, runs in samples.items():
                medians = [statistics.median(values) for values in zip(*runs)]
                print(scene, mode, "CPU p50/p95, GPU p50/p95 (ms)", *medians, flush=True)


if __name__ == "__main__":
    main()
