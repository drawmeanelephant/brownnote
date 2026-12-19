"""Exercise a local Shitway & Sons bundle in fresh helper processes.

Run cargo build --bin brownnote-vst3, then python3 vst3-host/tests/check_instrument.py
"/path/to/Shitway and Sons.vst3" from native/plugin-host. Add --editor on a
desktop to check open and refocus. Timings include pipe traffic and scheduling,
not the app's mixer or an audio device.
"""
import argparse
import json
import math
from pathlib import Path
import statistics
import struct
import subprocess
import threading
import time

HELPER = Path(__file__).resolve().parents[2] / "target/debug/brownnote-vst3"


def exchange(child, tag, payload=b"", expected=None):
    child.stdin.write(tag + struct.pack("<I", len(payload)) + payload)
    child.stdin.flush()
    header = child.stdout.read(5)
    if len(header) != 5:
        raise RuntimeError(f"short header from helper after {tag}")
    response, length = struct.unpack("<cI", header)
    if length > 32 << 20:
        raise RuntimeError("oversize reply")
    data = child.stdout.read(length)
    allowed = (b"T", b"U") if tag == b"S" else (expected or tag,)
    if response not in allowed or len(data) != length:
        raise RuntimeError(f"unexpected reply to {tag}: {response} {data[:256]!r}")
    return data


def event(offset, kind, key, identifier, value):
    return struct.pack("<IBxhhxxId", offset, kind, 0, key, identifier, value)


def exercise(child, path, rate, frames, saved, editor):
    header = json.dumps(dict(protocol=1, backend="vst3", plugin_id="",
                             location=str(path), rate=rate, channels=2,
                             max_block_frames=frames, params=[], state=bool(saved))).encode()
    start = time.perf_counter()
    info = json.loads(exchange(child, b"O", struct.pack("<I", len(header)) + header + saved, b"R"))
    opened = (time.perf_counter() - start) * 1000
    sag = next(p["id"] for p in info["params"] if p["name"] == "Sag")

    def value():
        return next(p["value"] for p in json.loads(exchange(child, b"Q")) if p["id"] == sag)

    if saved and abs(value() - 0.3) > 1e-5:
        raise RuntimeError("parameter did not survive opaque state restore")
    if editor:
        for _ in range(2):
            if exchange(child, b"G"):
                raise RuntimeError("editor acknowledgment had a payload")
    times = []
    audio = []
    for block in range(rate * 2 // frames):
        payload = struct.pack("<I", frames)
        if block == 0:
            payload += event(0, 2, 0, sag, 0.3)
        if block in (0, rate // 2 // frames):
            for identifier, key in enumerate((60, 64, 67), 1):
                payload += event(frames // 4, int(block != 0), key, identifier, 0.85)
        start = time.perf_counter()
        data = exchange(child, b"P", payload, b"L")
        times.append((time.perf_counter() - start) * 1000)
        if struct.unpack("<II", data[:8]) != (frames, 0):
            raise RuntimeError("invalid block header")
        audio.extend(struct.unpack(f"<{frames * 2}f", data[8:]))
    if abs(value() - 0.3) > 1e-5:
        raise RuntimeError("controller did not reflect host edit")
    if not all(map(math.isfinite, audio)):
        raise RuntimeError("non-finite samples")
    peak = max(map(abs, audio))
    if peak < 0.01 or max(map(abs, audio[-frames * 2:])) >= 0.01:
        raise RuntimeError("missing chord or notes did not release")
    onset = next(i for i, sample in enumerate(audio) if abs(sample) > 1e-5) // 2
    if onset < frames // 4 or onset >= frames:
        raise RuntimeError(f"unexpected first note onset {onset}")
    state = exchange(child, b"S", expected=b"T")
    if not state.startswith(b"\x01BNV3") or not exchange(child, b"E", expected=b"D").startswith(b"\x01BNV3"):
        raise RuntimeError("missing state")
    if child.wait(timeout=5):
        raise RuntimeError("abnormal helper exit")
    print(f"{rate} Hz, {frames} frames, open {opened:.1f} ms, latency {info['latency_frames']} frames,"
          f" onset {onset}, peak {peak:.3f}, block p50/p95 {statistics.median(times):.3f}/"
          f"{sorted(times)[int(.95 * len(times))]:.3f} ms")
    return state[1:]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bundle", type=Path)
    parser.add_argument("--editor", action="store_true")
    args = parser.parse_args()
    saved = b""
    for rate, frames in [(48000, 128), (44100, 256), (96000, 512), (48000, 64)]:
        with subprocess.Popen([HELPER, "live"], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
            deadline = threading.Timer(30, child.kill)
            deadline.start()
            try:
                saved = exercise(child, args.bundle.resolve(), rate, frames, saved, args.editor and not saved)
            finally:
                deadline.cancel()
                if child.poll() is None:
                    child.kill()


if __name__ == "__main__":
    main()
