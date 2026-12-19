"""Compare actual window pixels on an awake desktop with GPU readback."""
import os
from pathlib import Path
import subprocess
import tempfile

BIN = Path(__file__).resolve().parents[1] / "target/release/examples/damage_pixels"


def capture(directory, partial, force_whole):
    args = [str(BIN)]
    if partial:
        args.append("--partial-frames")
    env = dict(os.environ, BROWNNOTE_CAPTURE_DIR=directory,
               RUNE_WHOLE_FRAMES="1" if force_whole else "0")
    result = subprocess.run(args, env=env, check=True, stdout=subprocess.PIPE,
                            text=True, timeout=30)
    count = result.stdout.count("partial redraw")
    print(f"{directory.name}: {count} partial redraws")
    if bool(count) != (partial and not force_whole):
        raise SystemExit("unexpected damage path, check adapter and window support")
    frames = [(directory / f"{i}.rgba").read_bytes() for i in range(14)]
    for start in (0, 7):
        if frames[start] != frames[start + 6] or len(set(frames[start:start + 6])) != 6:
            raise SystemExit(f"{directory.name}: moving or clearing failed at {start}")
    if frames[0] == frames[7]:
        raise SystemExit("glass did not change the image")
    return frames


def main():
    with tempfile.TemporaryDirectory() as tmp:
        for mode in ("default", "partial", "rollback"):
            directory = Path(tmp) / mode
            directory.mkdir()
            frames = capture(directory, mode != "default", mode == "rollback")
            if mode == "default":
                reference = frames
            else:
                for i, (actual, expected) in enumerate(zip(frames, reference)):
                    if actual != expected:
                        raise SystemExit(f"{mode}: pixels differ at step {i}")
    print("All 14 frames match in every mode")


if __name__ == "__main__":
    main()
