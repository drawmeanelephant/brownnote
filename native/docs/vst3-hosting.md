# VST3 hosting

Brownnote hosts third-party VST3 instruments and effects the same way it
hosts CLAP and LADSPA: in a separate helper process, spoken to over a pipe.
This page is the architecture. The decisions behind it are D23–D32 in
[decisions.md](decisions.md).

## What runs where

```
┌─ Brownnote app (brownnote-native, no unsafe, no plugin code) ─────────┐
│                                                                     │
│  UI thread ──► live worker thread ──► audio callback                │
│    browser,      owns the helper,      pops finished blocks,         │
│    generic       every deadline,       adds them to the mix          │
│    parameters    state, capture        (never waits)                 │
│       │               │ stdin  O P Q G S E                             │
└───────┼───────────────┼───────────────────────────────────────────────┘
        │               │ stdout R L T D X + Q/G replies
        │ scan          ▼
        │  ┌─ brownnote-vst3 live ──────────────────────────────┐
        │  │ main thread: factory, every call except process(),  │
        │  │               AppKit run loop, editor NSWindow      │
        │  │ protocol thread: reads stdin, calls process()       │
        │  │ third-party plugin code                             │
        │  └─────────────────────────────────────────────────────┘
        ▼
┌─ brownnote-vst3 scan ─┐   ┌─ brownnote-vst3 offline ─┐
│ reads the factory,    │   │ same instance code, the   │
│ creates no instance,  │   │ offline render protocol   │
│ exits                  │   │ (pad effect stages)       │
└───────────────────────┘   └───────────────────────────┘
```

- `native/plugin-host/vst3-host` builds `brownnote-vst3`. It is a package
  beside `host`, `fault-fixture` and `ladspa-fixture`, so the CLAP and LADSPA
  helpers are built from exactly what they were built from before.
- `native/plugin-host/vst3-fixture` builds the deterministic test plugins:
  an instrument, an effect, several classes in one bundle, and the faults.
  It is a standalone crate with its own workspace, not a plugin-host
  workspace member, so `make native-plugin-host` does not build it; build it
  directly with `cargo build` in its directory.
- Every `unsafe` dereference of plugin code is in `vst3-host/src/com.rs`
  (host objects the plugin calls), `vst3-host/src/factory.rs` (the
  `bundleEntry`/`GetPluginFactory` calls) and `vst3-host/src/instance.rs`
  (calls into the plugin). The app crate is unchanged in its safety rules.

## Binding

[`vst3`](https://crates.io/crates/vst3) `=0.3.0` is Rust bindings generated
from Steinberg's interface headers. It is MIT OR Apache-2.0, depends on
`com-scrape-types` `=0.1.1` only, and ships the generated code, so no SDK
checkout is needed to build. It covers every interface a host needs:
factory, component, audio processor, event and parameter queues, connection
points, edit controller, component handler, plug view, streams and stream
attributes, host application, run loop and MIDI mapping. The helper currently
uses the note-event path only: `IMidiMapping` is bound but not consulted, so
controllers other than notes are not forwarded yet.

Steinberg's SDK is MIT-licensed since 2026
([`LICENSE.txt`](https://github.com/steinbergmedia/vst3sdk/blob/master/LICENSE.txt),
"Copyright (c) 2026, Steinberg Media Technologies GmbH"). Brownnote vendors
and compiles none of it. JUCE is not used.

## Threading inside the helper

VST3 gives a plugin two threads: the main thread for everything except
processing, and the processing thread for `process()`. The helper keeps
that contract literally.

| Thread | Does | Never |
|---|---|---|
| Main | `GetPluginFactory`, `initialize`, state, buses, activation, controller, parameters, view; runs the AppKit loop | calls `process()` |
| Protocol | reads stdin; for a `P` message, calls `process()` and writes the block | touches the controller or the view |

A call that belongs to the main thread arrives on the protocol thread and is
forwarded over a bounded mpsc request/reply channel to the main loop, which
polls it with an 8 ms timeout and pumps AppKit itself (`bn_app_pump`, a drain
loop; the helper never calls `[NSApp run]`). The app's deadlines are the only
bounds on that wait.

Every protocol frame is written by the protocol thread's single writer; the
main thread never writes frames, so a reply and anything else can never
interleave. Plugin-initiated notices are drained into the replies the app
already reads rather than sent as separate frames.

Keeping every non-`process()` call on the real main thread is what
JUCE-built plugins need on macOS: JUCE creates its message manager on the
thread that calls `GetPluginFactory` and services it from the main run loop.
(JUCE's `IRunLoop` bridging is compiled for Linux and BSD only.)

## Lifecycle

The `live` and `offline` roles open a plugin in this order, stopping at the
first failure with its error code:

1. Resolve the bundle: `Contents/Info.plist` names the executable in
   `Contents/MacOS`. Check the Mach-O contains the helper's architecture.
2. Load it and call `bundleEntry` when it is exported.
3. `GetPluginFactory`, then `IPluginFactory3::setHostContext` with the
   helper's `IHostApplication`.
4. Find the class, then `createInstance(class, IComponent)`.
5. `IComponent::initialize`, then the controller: `queryInterface` on the
   component, or `getControllerClassId` and a second `createInstance`, then
   `initialize` and `setComponentHandler`.
6. Connect the two `IConnectionPoint`s, each to the other, once.
7. Load the saved component state, then the controller state.
8. Buses: inspect the main audio buses with `getBusInfo` and activate the
   ones the app uses (an instrument has no audio input; it takes stereo or
   mono output). A plugin whose main output is neither the requested channel
   count nor mono is `unsupported`.
9. `setupProcessing` (32-bit float, the app's rate, the block size),
   `setActive(true)`, `setProcessing(true)`.

Shutdown reverses it: `setProcessing(false)`, `setActive(false)`, disconnect,
`terminate` the controller and the component, `bundleExit`. Every failure
path in between runs the same teardown for the steps that succeeded.

Sample-rate and block-size changes rebuild the helper, as a device change
already rebuilds the CLAP host (D16).

## State

The project keeps one opaque blob:

| Field | Size | Meaning |
|---|---|---|
| magic | 4 | `BNV3` |
| version | u16 | 1 |
| component length | u32 | bytes of `IComponent::getState` |
| component | … | component state |
| controller length | u32 | bytes of `IEditController::getState`, 0 when none |
| controller | … | controller state |

Restore applies the component first, then `setComponentState` and the
controller state. A blob with another magic or version is refused as
`state-rejected` before anything is applied. The whole blob is bounded by
the existing `MAX_STATE_BYTES`.

## Identity

| Field | Value |
|---|---|
| `backend` | `vst3` |
| `id` | the class ID, 32 uppercase hex digits, as Steinberg's `moduleinfo.json` writes it |
| `artifact` | SHA-256 of the bundle's Mach-O |
| `abi` | `vst3` (the scan output reports the declared SDK version separately, but identity does not include it) |
| `version` | the class version |

The bundle path is `location_hint`, a machine hint, as for CLAP. A project
saved with `backend: "vst3"` is refused by an older app, which rejects the
unknown backend spelling rather than guessing. Projects saved before this
change are unchanged.

## Protocols

### Scan

`brownnote-vst3 scan <bundle>` prints one JSON line and exits.

```json
{"ok":true,"path":"/…/Shitway and Sons.vst3",
 "executable":"/…/Contents/MacOS/Shitway and Sons",
 "artifact":"d5cfe0e4…",
 "factory":{"vendor":"Brown Note Audio","url":"","email":"","flags":16},
 "classes":[{"id":"ABCDEF019182FAEB4272776E53686974","name":"Shitway & Sons",
   "category":"Audio Module Class","subcategories":["Instrument","Piano"],
   "vendor":"Brown Note Audio","version":"1.0.0","sdk_version":"VST 3.8.0",
   "flags":2,"cardinality":2147483647,"kind":"instrument"}]}
```

A failure is `{"ok":false,"path":"…","code":"…","message":"…"}` and exit 3.
A crash or a hang prints nothing; the app records that outcome. The scanner
creates no instance, so it never runs a plugin's audio or editor code.

### Live instrument

[LIVE_PROTOCOL.md](../src/plugins/LIVE_PROTOCOL.md), version 1, with the
`backend` header set to `"vst3"`. The VST3 helper answers two extra frames:
`Q` (parameter snapshot; replies with the controller's current normalized
values) and `G` (open the editor). Parameter edits are applied by the
helper's main thread. The CLAP helper speaks the same version 1 framing and
rejects `Q` and `G`; its byte stream is unchanged.

The app rejects live instruments with more than 4,096 exposed controls
before selection so every parameter snapshot fits the project format.
The first state snapshot after an editor dirty notification uses reply
`U` with the usual `T` payload. This lets autosave track opaque edits
without treating every change in serialized bytes as a user edit.

### Offline effect

[PROTOCOL.md](../src/pedals/offline/PROTOCOL.md), version 1, unchanged.
A blank class ID during probing selects the first effect. Subsequent
renders require the discovered class ID and full plugin identity.

## Failure and recovery

| Fault | What the app does |
|---|---|
| Missing bundle | the instrument is disabled with its identity; retained takes still play |
| Changed binary (another artifact hash) | disabled as `ArtifactChanged`; the project is never silently re-pointed |
| Unsupported architecture | `unsupported-architecture`, before any code is loaded |
| Plugin crashes while processing | the worker restarts the helper with the last saved state, within the existing restart budget, then disables the instrument |
| Plugin hangs | the block deadline kills the helper; counted as a timeout; same restart path |
| NaN or infinity | the block is dropped; counted; same restart path |
| A scan crashes or hangs | shown in the browser's error list for the session; the next scan retries it (there is no persistent cache yet) |
| Editor fails to attach | audio keeps running; the panel shows why |
| Plugin closes its own editor window | not detected yet: nothing polls the window state back to the app, so the panel keeps its last state (known limitation) |

## Limits

- macOS on Apple Silicon is the first-class target. An Intel build of the
  helper can load a universal or Intel plugin; other systems are untested.
- One live instrument per project, as for CLAP.
- Live VST3 effect processing is not implemented; VST3 effects render a pad
  offline through the existing renderer.
- Note events only: pitch bend, modulation and other MIDI controllers are
  not forwarded (`IMidiMapping` is bound but unused).
- Scanning bounds: 5 seconds and a 2 MiB stdout cap per bundle; discovery
  walks at most 512 bundles, 5 levels deep; the helper reports at most 4096
  classes per factory; artifact hashing covers at most 1 GiB of Mach-O.
- Scan results live in memory for the browser session only; there is no
  persistent cache yet (see D32).
