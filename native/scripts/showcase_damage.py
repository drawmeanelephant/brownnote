"""Measure the same desktop scene with and without retained redraws."""
from collections import Counter
import os
from pathlib import Path
import statistics
import subprocess
import tempfile

from showcase_measure import LOOK, NATIVE, triple


def run(scene, partial, trace, report=False):
    binary = NATIVE / "target/release/brownnote-showcase"
    args = [binary, "--native", "--scene", scene, "--no-audio", "--probe",
            "--frames", "125", "--trace", trace]
    if partial:
        args.append("--partial-frames")
    if report:
        args.append("--report-damage")
    result = subprocess.run(args, cwd=NATIVE, text=True, capture_output=True,
                            env=dict(os.environ, RUNE_WHOLE_FRAMES="0"),
                            check=True, timeout=30)
    if "latency #" in result.stderr:
        raise SystemExit(f"{scene}: input interrupted the measurement")
    return result


def measure(scene, partial, trace):
    result = run(scene, partial, trace)
    line = next((line for line in result.stderr.splitlines()
                 if line.startswith("first 120: ")), "")
    match = LOOK.search(line)
    if not match or not int(match["gpun"]):
        raise SystemExit(f"missing GPU timing for {scene}: {result.stderr}")
    print(scene, "partial" if partial else "full", line, flush=True)
    return triple(match["cpu"])[:2] + triple(match["gpu"])[:2]


def report_damage(scene, trace):
    # Reading damage walks the element tree. Keep it out of timed runs.
    report = run(scene, True, trace, report=True)
    frames = [line.removeprefix("damage ") for line in report.stdout.splitlines()
              if line.startswith("damage ")]
    if len(frames) < 120:
        raise SystemExit(f"{scene}: missing damage reports")
    print(scene, "partial mode, first 120", dict(Counter(frames[:120])), flush=True)


def main():
    scenes = ("pan", "meter", "playhead", "performance", "storm")
    samples = {scene: {"full": [], "partial": []} for scene in scenes}
    with tempfile.TemporaryDirectory() as tmp:
        trace = Path(tmp) / "trace.jsonl"
        for trial in range(3):
            for scene, modes in samples.items():
                for mode in (reversed(modes) if trial % 2 else modes):
                    modes[mode].append(measure(scene, mode == "partial", trace))
                if trial == 0:
                    report_damage(scene, trace)
    for scene, modes in samples.items():
        for mode, runs in modes.items():
            medians = [statistics.median(values) for values in zip(*runs)]
            print(scene, mode, "CPU p50/p95, GPU p50/p95 (ms)", *medians, flush=True)


if __name__ == "__main__":
    main()
