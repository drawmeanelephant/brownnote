"""Compare actual window pixels on an awake desktop with GPU readback."""
import os
from pathlib import Path
import subprocess
import tempfile

BIN = Path(__file__).resolve().parents[1] / "target/release/examples/damage_pixels"


def capture(directory, partial, force_whole, probe=False):
    args = [str(BIN)]
    if partial:
        args.append("--partial-frames")
    if probe:
        args.append("--probe")
    env = dict(os.environ, BROWNNOTE_CAPTURE_DIR=directory,
               RUNE_WHOLE_FRAMES="1" if force_whole else "0")
    result = subprocess.run(args, env=env, check=True, stdout=subprocess.PIPE,
                            text=True, timeout=30)
    damage = {}
    for line in result.stdout.splitlines():
        if line.startswith("step "):
            _, step, mode = line.split()
            damage.setdefault(int(step), mode)
    if not set(range(21)).issubset(damage):
        raise SystemExit(f"{directory.name}: missing presentation reports")
    redraws = {i for i in range(21) if damage[i] == "partial"}
    print(f"{directory.name}: partial steps {sorted(redraws)}")
    if partial and not force_whole:
        if not redraws.intersection(range(1, 7)) or not redraws.intersection(range(16, 21)):
            raise SystemExit("expected partial redraws before glass and after recovery")
        if any(damage[i] != "whole" for i in range(7, 15)):
            raise SystemExit("expected whole redraws through glass removal")
    elif any(damage[i] != "whole" for i in range(21)):
        raise SystemExit(f"{directory.name}: expected whole redraws")
    frames = [(directory / f"{i}.rgba").read_bytes() for i in range(21)]
    if frames[:7] != frames[14:]:
        raise SystemExit(f"{directory.name}: stale pixels after glass removal")
    for start in (0, 7, 14):
        if frames[start] != frames[start + 6] or len(set(frames[start:start + 6])) != 6:
            raise SystemExit(f"{directory.name}: moving or clearing failed at {start}")
    if frames[0] == frames[7]:
        raise SystemExit("glass did not change the image")
    return frames


def main():
    with tempfile.TemporaryDirectory() as tmp:
        for mode in ("default", "partial", "probed", "rollback"):
            directory = Path(tmp) / mode
            directory.mkdir()
            frames = capture(directory, mode != "default", mode == "rollback", mode == "probed")
            if mode == "default":
                reference = frames
            else:
                for i, (actual, expected) in enumerate(zip(frames, reference)):
                    if actual != expected:
                        raise SystemExit(f"{mode}: pixels differ at step {i}")
    print("All 21 frames match in every mode")


if __name__ == "__main__":
    main()
