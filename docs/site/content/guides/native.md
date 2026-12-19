---
title: Native pads and loops
parent: guides/index
status: published
summary: Start the standalone instrument, connect an output and record your first loop.
---

# Play the native kit

The standalone app runs the pads, mixer and transport locally. The five included WAVs play without Python, a server or a pedal build. The tested setup is an Apple silicon Mac with Rust 1.99 or newer.

## Start from source

```bash
git clone https://github.com/drawmeanelephant/brownnote.git
cd brownnote
make native
native/target/release/brownnote-native
```

If you already have a checkout, run the last two lines from its root. To explore silently, append `--no-audio`.

## Find the beat

Read the keyboard in rows from the top left. Each key triggers a pad at full velocity. For softer hits, click near the bottom of a pad.

| Keys | Sounds from left to right |
|---|---|
| 1 2 3 4 | Dry, dry −5, sewer, squeak |
| Q W E R | Fuzz, fuzz +7, fuzz octave, sludge |
| A S D F | Delay, delay −5, chorus, chorus +5 |
| Z X C V | Chain, thud, chorus −7, delay octave |

Play **1**, then **2**. Both use the same recording. **CHOKE** fades its previous voice when you hit it again. Turn it off to stack the two pitches. **Esc** or **PANIC** stops the voices.

Select a pad, open **SHAPE** and change gain, pitch or pan. Hit it again to hear the change. **MASTER** affects the whole mix. If the **CLIP** light comes on, lower the level and replay the loudest passage.

## Record a loop

1. Choose a loop of 1, 2, 4 or 8 bars. Use **−** and **+** to change the default 116 BPM before recording.
2. Turn on count-in for a visual countdown. Press **REC** and follow the beat display. The countdown has no audible click.
3. Play your hits and use **PLAY** to hear the take. Choose **OVERDUB** to add another pass.
4. Open **TAKE EDIT** to nudge a hit, change velocity or try sixteenth-note quantization. Switch quantization off to hear your original timing.

[[guides/projects|Save the project]] before quitting. To return to the pads from a panel, use **BACK TO PADS** or the brownnote wordmark. Leaving a running import or export cancels it.

## Change the sound

Use **IMPORT WAV** to replace the selected pad. For GuitarPedal effects, follow the [[getting-started|CLI and bench setup]] in your existing checkout and restart the instrument. Choose **PEDALS → + PEDAL** and add up to four different effects. The app renders the chain in the background. Wait for it to finish and strike the pad again.

**MIDI INPUT** lets you connect a controller and learn pad or control mappings. **INSTRUMENT** plays a sampled SF2 preset. **LIVE** hosts a CLAP instrument through a separate helper. The project keeps recorded live audio playable if that plugin later goes missing. For setup details see the [live instrument guide](https://github.com/drawmeanelephant/brownnote/blob/main/native/docs/live-instruments.md).

On macOS, try the experimental [[guides/plugins|VST3 instrument and effect workflow]] to play a piano from a MIDI keyboard or render an effect on a pad.

## If you hear nothing

Open **AUDIO OUTPUT**. Pick a device, leave its configuration blank for defaults and press **APPLY OUTPUT**. Switching stops active voices. **RETRY REMEMBERED** tries the last selection again. **USE SYSTEM DEFAULT** returns to the system output.

The machine remembers your choice separately from the project. To test it from a terminal, lower your listening volume first. This command plays a sample for two seconds.

```bash
native/target/release/brownnote-native --check-audio --selection saved
```

Omit `--selection saved` to test the system default. See the [output diagnostics](https://github.com/drawmeanelephant/brownnote/blob/main/native/docs/output-selection.md) for the measured callback timings.
