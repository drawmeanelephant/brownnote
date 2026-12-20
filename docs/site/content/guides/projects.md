---
title: Projects and export
parent: guides/index
status: published
summary: Save a portable kit, recover changes and hand a loop to your DAW.
---

# Keep the whole performance

After [[guides/native|recording a take]], save a project for the next brownnote session. Export a separate bundle to work on the music elsewhere.

## Save and reopen

Open **PROJECT**. Enter an absolute directory path such as `/Users/alex/Music/First loop`. Type spaces as they appear in the name. The field reads quotes and `~` literally.

- **SAVE / SAVE AS** stores the kit, samples, pedal settings, takes, edits and MIDI mappings. Copy the whole project directory when moving machines. Keep the media alongside `project.json`.
- **OPEN (REPLACE KIT)** checks the document and its media before replacing your current kit. Save your current edits first.
- A machine keeps its own audio output preference. A missing plugin may need reconnecting even when its recorded audio is available.

## Recover a session

Make an initial explicit save. After that, the app writes a separate recovery copy every 60 seconds when idle with unsaved changes. Quitting does not save the project for you.

On **OPEN**, the app offers a newer recovery copy if available. Choose whether to use it. **LIST RECOVERY** shows available saved generations. Choose a specific generation and save recovered work to a new directory so you keep the original intact.

The default recovery history budget is 64 MiB. Current project media sits outside that budget. History follows document identity order, so keep separate backups of versions you care about. See the [retention policy](https://github.com/drawmeanelephant/brownnote/blob/main/native/docs/project-retention.md) for collection and protected files.

## Export a bundle

Finish recording and wait for any pending pedal renders. Open **EXPORT** and give it a new destination outside the project. The directory must not already exist.

The version 4 bundle includes `manifest.json`, `notes.mid` and a `media/` directory. Keep these together. The manifest describes how the clips and notes fit the timeline. A DAW that only imports MIDI will need sounds assigned to its tracks.

## Open in SoundCraft

After export, copy the command shown in the panel. It includes your bundle path. Supply the matching SoundCraft app and CLI paths and choose a fresh output directory.

```bash
native/target/release/brownnote-soundcraft \
  --bundle '/exports/First loop' \
  --app /path/to/SoundCraft.app/Contents/MacOS/SoundCraft \
  --cli /path/to/soundcraft-cli \
  --output /exports/First-session
```

The adapter targets SoundCraft 0.20.1. It creates a `session.scraft` directory. Review `adapter-report.json` for conversion details and listen back before editing. The [adapter guide](https://github.com/drawmeanelephant/brownnote/blob/main/native/src/adapters/soundcraft/README.md) lists the pinned binaries and limits.
