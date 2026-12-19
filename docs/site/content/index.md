---
title: brownnote
status: published
summary: Play sixteen pads, record a loop and take it into your DAW. Hear the original five samples here.
---

<div class="front-cover">
<img src="index.assets/mascot.webp" alt="The brownnote mascot holding a guitar pedal">
<div>
<p class="eyebrow">BN–01 / Field manual</p>
<h1 id="welcome" class="hero-heading">One fart.<br>Sixteen pads.</h1>
<p>Play the original kit or bring your own WAVs. Shape each hit with guitar pedals, overdub a loop and carry the takes into your DAW.</p>
<div class="home-actions">
<a href="guides/native.html">Play the native kit</a>
<a href="getting-started.html">Build the CLI</a>
</div>
</div>
</div>

<div class="sound-bank">
<p>Tap a pad to hear the same sample through different pedals.</p>
<div class="sound-keys">
<a href="index.assets/fart_dry.wav"><kbd>1</kbd> Dry</a>
<a href="index.assets/fart_fuzz.wav"><kbd>Q</kbd> Fuzz</a>
<a href="index.assets/fart_delay.wav"><kbd>A</kbd> Delay</a>
<a href="index.assets/fart_chorus.wav"><kbd>D</kbd> Chorus</a>
<a href="index.assets/fart_chain.wav"><kbd>Z</kbd> Chain</a>
</div>
<small role="status">The key labels match the native app.</small>
</div>

[Recording notes](guides/recordings.html) · [Sample license](index.assets/LICENSE.txt)

## From a hit to a take

The standalone app loads the five recordings above. Hit **1** for the dry sample, **Q** for fuzz, then **Z** to hear fuzz, delay and chorus together. Click higher on a pad for a louder hit.

![The native app playing three pads, with waveforms, output meter, loop transport and pitch controls](index.assets/pads.png)

- [[guides/native|Play and record]] on the keyboard or a MIDI controller. Set the tempo, arm a loop and edit a take.
- [[guides/projects|Save and export]] portable projects, recover unsaved changes or prepare a SoundCraft session.
- [[guides/plugins|Try a VST3 piano]] with the experimental macOS plugin helper.
- [[roadmap|Check the roadmap]] for tested platforms, plugin support and hardware work.

## Two other ways to play

The [[guides/studio|browser studio]] runs locally. Program a 16-step pattern, mix stems and export a track. It needs Python 3 and the pedal tools.

The [[getting-started|command-line tool]] pipes audio through Linus Torvalds’ [GuitarPedal](https://github.com/torvalds/GuitarPedal) bench. Try the same fuzz on any WAV.

```bash
build/brownnote --effect fuzz < in.wav > out.wav
```

See the [[reference/effects|effect aliases]] or connect the [[guides/pipeline|original fart-app → pedal → NINJAM pipeline]].
