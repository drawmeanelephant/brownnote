---
title: VST3 instruments and effects
parent: guides/index
status: published
summary: Try Shitway & Sons, route a MIDI keyboard to a live instrument or render an effect on a pad.
---

# Play a VST3 piano

VST3 hosting is experimental on macOS. The [Shitway & Sons download](https://slopstruments.com/#downloads) supplies a piano you can try. Brownnote runs a plugin in a separate helper process. Only scan and load plugins you trust.

## Build the helper

From the checkout used for [[guides/native|native pads]], build the helper and app together.

```bash
make native-plugin-host
make native
native/target/release/brownnote-native
```

The helper lives at `native/plugin-host/target/debug/brownnote-vst3` in a development checkout. The app looks for it there. If you move the helper separately, point `BROWNNOTE_VST3_HELPER` at the executable.

## Choose an instrument

1. Unzip the Mac download. Keep the entire `.vst3` bundle together. The standard locations are `~/Library/Audio/Plug-Ins/VST3/` and `/Library/Audio/Plug-Ins/VST3/`. You can also leave the bundle in its own folder and enter its absolute path in **LIVE**.
2. Open **LIVE → SCAN VST3**. Filter by name or vendor. Select the piano under **INSTRUMENT** and press **CHOOSE PLUGIN**. If you enter a bundle path directly, a blank plugin ID selects the first VST3 instrument in it.
3. Use **OPEN EDITOR** to request the plugin’s own window. If it has no editor, use the parameter arrows in **LIVE** and change values with **−** and **+**.

## Record from the plugin window

Choose **LOOP 8** for a longer pass. Press **REC** in Brownnote, then play the plugin’s on-screen keys or press **PLAY FÜR ELISE** in Shitway & Sons. Stop the demo and press **STOP** in Brownnote before the loop repeats. Press **PLAY** to hear the recording.

If the plugin produces sound without sending notes to Brownnote, the selected take shows **AUDIO ONLY**. The project keeps the stereo recording, so it can replay after save and reopen even without the plugin. You can mute it or export it, but there are no individual notes to edit. A silent pass leaves earlier takes alone.

## Connect a MIDI keyboard

Open **MIDI INPUT**, select the port and turn on **LEARN**. Play one note and press **WHOLE CHANNEL → INSTRUMENT**. Turn learn mode off and play a chord. Existing notes mapped to pads keep triggering those pads.

Try a short pass with **REC**. Listen back, then [[guides/projects|save the project]]. A recorded take can keep stereo audio even if you later remove the instrument. To play new notes on another machine, bring the matching plugin build as well.

## Put an effect on a pad

Select a pad before opening **LIVE → SCAN VST3**. Choose an **EFFECT** result to send its path and ID to the pad’s plugin strip. Press **LOAD**, adjust the controls and wait for the offline render to finish. Trigger the pad again to hear it.
