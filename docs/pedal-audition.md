# Compare GuitarPedal builds by ear

Build the bench before the CLI to include optional control metadata. Run the
audition tool from the repository root with Python 3 on macOS or Linux.

```sh
make -C vendor/GuitarPedal/Validation bench
make
python3 scripts/audition.py --out build/audition
```

Open `build/audition/listen.html` for the dry input and each routable effect at
its defaults. Start at low volume, especially for Test Tone. Nothing autoplays
or leaves the machine. Use a dedicated output folder because subsequent runs
replace the report and numbered WAV files.

To compare two revisions, build each bench separately and run

```sh
python3 scripts/audition.py --bench /tmp/old/bench \
  --compare-bench /tmp/new/bench --out build/audition-compare
```

## Reading the report

Each case uses the same 450 ms two-tone stereo signal at 48 kHz in 16-bit PCM,
followed by two seconds of silence. The tool tries `--list --json` first and
falls back to plain `--list` for older CLIs. A missing primary bench prints
`SKIP`. A failed catalog or a run without any successful clips exits nonzero.
Individual failures appear in the report alongside successful clips.

`report.json` records tool hashes, raw controls, elapsed seconds, peak and RMS
as fractions of full scale, and the bench's reported clipping count. Full-scale
PCM samples are counted separately. Tail time runs from the end of the tone to
the last frame above 0.00001 full scale. The two-second window can cut off long
echoes. A true `tail_at_limit` means the last frame was still active.

The comparison matches effects by name. It separates catalog changes, failed
renders and WAV hash differences. A changed hash alone says nothing about
audibility. Unsupported settings are controls from the first build that are
missing in the second or whose original default exceeds the new maximum.
The tool renders each build's own defaults.

Each invocation has a 12-second timeout (override with `--timeout` from 1 to
60 seconds), an 8 MiB stdout limit and a 64 KiB stderr limit. Run the fixture
checks with `python3 tests/check_audition.py`.
