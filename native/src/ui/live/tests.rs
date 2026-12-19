//! The live instrument through the real app entry points: recall, retained
//! take audio, missing bundles and the panel.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use super::*;
use crate::{ui::projects, ui::transport, ui_test_support};
use brownnote_native::{
    engine::SLOTS,
    live_audio,
    pedals::offline::{Backend, Hash256, Plugin},
    performance::{InstrumentId, NoteKey, OriginalTime, SourceId, Target},
    plugins::live::{LiveState, SendOutcome},
    project::{Asset, AssetId, Document, MediaKind, store::Store},
    takes::PassOptions,
};
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime};
use std::{
    fs,
    path::Path,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Instant,
};

const INSTRUMENT: &str = "org.brownnote.fixture.instrument";
const RATE: u32 = 48_000;

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Root(PathBuf);
impl Root {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "brownnote-live-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}
impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The live helper and fixture, or `None` (a skip) unless
/// `BROWNNOTE_REQUIRE_CLAP=1`, which `make native-test` sets.
fn env() -> Option<(HelperCommand, PathBuf)> {
    let require = std::env::var("BROWNNOTE_REQUIRE_CLAP").as_deref() == Ok("1");
    let helper = std::env::var_os("BROWNNOTE_CLAP_LIVE_HELPER")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("BROWNNOTE_CLAP_HELPER").and_then(|offline| {
                std::path::Path::new(&offline).parent().map(|dir| {
                    dir.join(format!(
                        "brownnote-clap-live{}",
                        std::env::consts::EXE_SUFFIX
                    ))
                })
            })
        });
    let fixture = std::env::var_os("BROWNNOTE_CLAP_FAULT_FIXTURE").map(PathBuf::from);
    match (helper, fixture) {
        (Some(helper), Some(fixture)) if helper.is_file() && fixture.is_file() => Some((
            HelperCommand {
                program: helper,
                args: Vec::new(),
            },
            fixture,
        )),
        other => {
            assert!(
                !require,
                "BROWNNOTE_REQUIRE_CLAP=1 but the live helper or fixture is missing: {other:?}"
            );
            eprintln!("skipping: live CLAP helper or fixture not built ({other:?})");
            None
        }
    }
}

fn state() -> State {
    let mut state = State::new(ui_test_support::kit(0.25, 44_100, 44_100), true, true);
    state.pedals.auto_load = false;
    state
}

fn finish(s: &mut State) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while (s.projects.busy() || s.live.busy()) && Instant::now() < deadline {
        projects::poll(s);
        poll(s);
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!s.projects.busy(), "project worker timed out");
    assert!(!s.live.busy(), "live lookup timed out");
}

fn identify_fixture(helper: &HelperCommand, path: &Path) -> PluginInfo {
    identify(helper, INSTRUMENT, path, RATE, Duration::from_secs(5))
        .unwrap_or_else(|error| panic!("identify: {error}"))
}

/// Waits (off the callback) until the worker has rendered through `frame`.
fn wait_rendered(host: &LiveHost, frame: u64) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let status = host.status();
        let done = match status.state {
            LiveState::Running => status.rendered >= frame,
            LiveState::Restarting => false,
            LiveState::Disabled | LiveState::Stopped => true,
        };
        if done {
            return;
        }
        assert!(Instant::now() < deadline, "worker stalled: {status:?}");
        std::thread::sleep(Duration::from_micros(200));
    }
}

/// Plays `frames` frames through the callback handle, only after the worker
/// rendered them, so the capture sees every frame the callback played.
fn play_lockstep(host: &LiveHost, voice: &mut LiveVoice, frames: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames * 2);
    while out.len() < frames * 2 {
        let n = 256.min(frames - out.len() / 2);
        wait_rendered(host, voice.frame() + n as u64);
        let mut buffer = vec![0.0; n * 2];
        voice.render_add(&mut buffer, 2);
        out.extend_from_slice(&buffer);
    }
    out
}

fn send(s: &mut State, events: &[LiveEvent]) {
    let session = s.live.session.as_mut().unwrap();
    for event in events {
        assert_eq!(session.sender.try_send(*event), SendOutcome::Accepted);
    }
}

fn note(id: u64, frame: u64, on: bool) -> LiveEvent {
    let event = EventId {
        take: TakeId(3),
        sequence: id,
    };
    LiveEvent {
        frame,
        action: if on {
            LiveAction::NoteOn {
                id: event,
                channel: Channel::try_from(0).unwrap(),
                pitch: Pitch::try_from(64).unwrap(),
                velocity: Velocity::try_from(90).unwrap(),
            }
        } else {
            LiveAction::NoteOff { id: event }
        },
    }
}

/// Save, then reopen in a new app instance: the opaque state is restored and
/// the recalled instrument renders the same samples as the saved session.
#[test]
fn save_then_reopen_restores_opaque_state_and_renders_identically() {
    let Some((helper, fixture)) = env() else {
        return;
    };
    let root = Root::new();
    let mut s = state();
    s.live.set_helper(helper.clone());
    let info = identify_fixture(&helper, &fixture);
    s.live
        .adopt(
            Chosen {
                info: info.clone(),
                path: fixture.clone(),
            },
            RATE,
        )
        .unwrap();
    let stage = s.live.stage_from_document().unwrap();
    let mut voice = s.live.mount(stage, RATE, 256).unwrap();

    // A parameter change lives only in the plugin's state.
    let base = s.live.session.as_ref().unwrap().sender.earliest_exact();
    send(
        &mut s,
        &[
            LiveEvent {
                frame: base,
                action: LiveAction::Param { id: 0, value: 1.5 },
            },
            note(1, base + 64, true),
            note(1, base + 1_064, false),
        ],
    );
    let played = {
        let session = s.live.session.as_ref().unwrap();
        play_lockstep(&session.host, &mut voice, 2_048)
    };
    assert!(
        played.iter().any(|sample| sample.abs() > 0.1),
        "fixture note was silent"
    );

    let saved = s.live.for_save().unwrap().unwrap();
    assert_eq!(saved.plugin, info.plugin);
    assert_eq!(saved.params.len(), 1);
    assert_eq!(saved.params[0].value.0, 1.5);
    let state_bytes = saved.state.as_ref().unwrap().0.clone();
    assert!(state_bytes.len() >= 16);
    s.live.document = Some(saved.clone());

    s.projects.path = TextEdit::new(root.0.to_string_lossy());
    projects::save(&mut s);
    finish(&mut s);
    assert!(s.projects.error.is_none(), "{:?}", s.projects.error);

    // Opening the same project while the live session runs is not a user
    // edit: inspecting opaque state must not fail admission.
    projects::open(&mut s);
    finish(&mut s);
    assert!(s.projects.error.is_none(), "{:?}", s.projects.error);
    assert!(s.live.mounted());
    assert_eq!(
        s.live.document.as_ref().unwrap().plugin,
        saved.plugin,
        "the opened project keeps the identity"
    );

    // A new app instance, an empty kit, and no live session from the old one.
    let mut reopened = state();
    reopened.live.set_helper(helper);
    reopened.projects.path = TextEdit::new(root.0.to_string_lossy());
    projects::open(&mut reopened);
    finish(&mut reopened);
    assert!(
        reopened.projects.error.is_none(),
        "{:?}",
        reopened.projects.error
    );
    let document = reopened.live.document.clone().unwrap();
    assert_eq!(document.plugin, saved.plugin);
    assert_eq!(document.plugin.artifact, saved.plugin.artifact);
    assert_eq!(document.params, saved.params);
    let recalled_state = document.state.as_ref().unwrap().0.clone();
    assert_eq!(recalled_state.len(), 16);
    assert_eq!(&recalled_state[8..], &1.5f64.to_le_bytes());
    assert_eq!(document.identity_hash(), saved.identity_hash());
    assert!(
        reopened.live.mounted(),
        "reopened project did not start the instrument"
    );
    assert_eq!(reopened.live.status().unwrap().state, LiveState::Running);

    // The recalled session plays the same samples as the saved one.
    let stage = reopened.live.stage_from_document().unwrap();
    let mut voice = reopened.live.mount(stage, RATE, 256).unwrap();
    let base = reopened
        .live
        .session
        .as_ref()
        .unwrap()
        .sender
        .earliest_exact();
    send(
        &mut reopened,
        &[note(1, base + 64, true), note(1, base + 1_064, false)],
    );
    let recalled = {
        let session = reopened.live.session.as_ref().unwrap();
        play_lockstep(&session.host, &mut voice, 2_048)
    };
    assert_eq!(recalled, played);
    assert!(reopened.live.status_line().contains(INSTRUMENT));
}

/// A recorded pass keeps the exact stereo audio the instrument played. With
/// the bundle deleted the project still opens, the instrument is disabled with
/// its identity for a reason, and the retained take still plays.
#[test]
fn a_recorded_take_survives_a_missing_bundle_and_replays_its_audio() {
    let Some((helper, fixture)) = env() else {
        return;
    };
    let root = Root::new();
    let bundle = root.0.join("pinned-instrument.clap");
    fs::copy(&fixture, &bundle).unwrap();
    let mut s = state();
    s.live.set_helper(helper.clone());
    let info = identify_fixture(&helper, &bundle);
    s.live
        .adopt(
            Chosen {
                info: info.clone(),
                path: bundle.clone(),
            },
            RATE,
        )
        .unwrap();
    let stage = s.live.stage_from_document().unwrap();
    let mut voice = s.live.mount(stage, RATE, 256).unwrap();

    let pass_start = 5_000_000_000;
    let pass_end = pass_start + 100_000_000; // 4,800 frames at 48 kHz
    s.live.begin_capture(TakeId(9), pass_start, pass_start);
    let base = s.live.session.as_ref().unwrap().sender.earliest_exact();
    send(&mut s, &[note(4, base + 64, true)]);
    {
        let session = s.live.session.as_ref().unwrap();
        play_lockstep(&session.host, &mut voice, 4_800);
    }
    let media = s.media.owned.clone();
    s.live.finish_capture(
        media.as_ref(),
        &mut s.assets,
        &mut s.output,
        TakeId(9),
        pass_start..pass_end,
        false,
    );
    assert!(s.live.error.is_none(), "{:?}", s.live.error);
    let retained_notice = s.live.notice.clone().unwrap_or_default();
    assert!(retained_notice.starts_with("Retained"), "{retained_notice}");
    assert!(
        !retained_notice.contains("not retained"),
        "{retained_notice}"
    );
    // Bug #1: the take just recorded is playable in this same session, with
    // two mixer slots of its own, not only after a save and reopen.
    assert!(
        s.live.takes.contains_key(&TakeId(9)),
        "committed take has no mixer slots: {:?}",
        s.live.notice
    );
    let committed = s.live.takes[&TakeId(9)];
    assert_ne!(committed.left, committed.right);
    let committed_left = s.assets.slots().get(committed.left).unwrap();
    assert_eq!(committed_left.rate, RATE);
    assert!(committed_left.data.iter().any(|sample| *sample != 0.0));
    let saved = s.live.for_save().unwrap().unwrap();
    assert_eq!(
        saved.takes.len(),
        1,
        "{:?} {:?}",
        s.live.notice,
        s.live.error
    );
    let take = &saved.takes[0];
    assert_eq!(take.take, "9");
    assert_eq!(take.rate, RATE);
    assert!(
        (3_776..=4_800).contains(&take.frames),
        "retained {} frames",
        take.frames
    );
    s.live.document = Some(saved.clone());
    s.projects.path = TextEdit::new(root.0.to_string_lossy());
    projects::save(&mut s);
    finish(&mut s);
    assert!(s.projects.error.is_none(), "{:?}", s.projects.error);

    let project = root.0.clone();
    let retained = fs::read(project.join(take.asset.relative_path())).unwrap();
    let clip = live_audio::decode(&retained, take.frames + 1).unwrap();
    assert_eq!(clip.rate, RATE);
    assert_eq!(clip.frames, take.frames);
    // The fixture plays a constant level while the note is held. Every
    // retained sample after the onset is exactly that level, so this is the
    // audio the callback played, not a re-render.
    let onset = clip
        .left
        .iter()
        .position(|sample| *sample != 0.0)
        .expect("retained audio never sounded");
    let played = clip.left[onset];
    assert!((played - 0.1 * 90.0 / 127.0).abs() < 1e-6);
    assert!(clip.left[onset..].iter().all(|sample| *sample == played));
    assert!(
        clip.right[onset..]
            .iter()
            .all(|sample| (*sample - played * 64.0 / 127.0).abs() < 1e-6),
        "right channel differs from the played note"
    );
    assert!(clip.left[..onset].iter().all(|sample| *sample == 0.0));
    // Capture begins on the worker's 64-frame block boundary, so the onset
    // offset from it is exact.
    assert_eq!((base + 64 - onset as u64) % 64, 0);

    // The bundle is gone: open a new app instance on the saved project.
    fs::remove_file(&bundle).unwrap();
    let mut reopened = state();
    reopened.live.set_helper(helper);
    reopened.projects.path = TextEdit::new(project.to_string_lossy());
    projects::open(&mut reopened);
    finish(&mut reopened);
    assert!(
        reopened.projects.error.is_none(),
        "a missing plugin must not fail the open: {:?}",
        reopened.projects.error
    );
    let document = reopened.live.document.clone().unwrap();
    assert_eq!(document.plugin, info.plugin);
    assert!(!reopened.live.mounted(), "missing bundle must not run");
    let reason = reopened.live.disabled_reason.clone().unwrap();
    assert!(reason.contains(INSTRUMENT), "{reason}");
    assert!(reason.contains(&info.plugin.version), "{reason}");
    assert!(
        reason.contains(&info.plugin.artifact.to_string()[..12]),
        "{reason}"
    );
    assert!(
        reason.contains("CLAP"),
        "the backend must be named: {reason}"
    );
    assert!(!reason.contains(&bundle.display().to_string()), "{reason}");
    assert_eq!(reopened.live.takes.len(), 1);
    let slots = reopened.live.takes[&TakeId(9)];
    assert_ne!(slots.left, slots.right);
    let loaded_left = reopened.assets.slots().get(slots.left).unwrap();
    let loaded_right = reopened.assets.slots().get(slots.right).unwrap();
    assert_eq!(loaded_left.data.as_ref(), clip.left.as_ref());
    assert_eq!(loaded_right.data.as_ref(), clip.right.as_ref());
    assert_eq!(loaded_left.rate, RATE);

    // The retained take plays from its own stereo slots, without a pad meter.
    reopened.now = 1.0;
    transport::play(&mut reopened);
    transport::poll(&mut reopened);
    reopened.output.advance(0.02);
    let peak = f32::from_bits(reopened.output.meters.peak.load(Relaxed));
    assert!(peak > 0.0, "retained take did not play");
    assert_eq!(reopened.output.meters.counts(), [0; 16]);
    transport::stop(&mut reopened, "test");
}

/// A pass whose instrument is stopped mid-recording still commits its MIDI
/// take, and the take says its live audio was not retained instead of
/// dropping the loss silently.
#[test]
fn a_take_committed_after_the_instrument_stopped_reports_the_missing_audio() {
    let Some((helper, fixture)) = env() else {
        return;
    };
    let root = Root::new();
    let bundle = root.0.join("pinned-instrument.clap");
    fs::copy(&fixture, &bundle).unwrap();
    let mut s = state();
    s.live.set_helper(helper.clone());
    let info = identify_fixture(&helper, &bundle);
    s.live
        .adopt(
            Chosen {
                info,
                path: bundle.clone(),
            },
            RATE,
        )
        .unwrap();
    let stage = s.live.stage_from_document().unwrap();
    let _voice = s.live.mount(stage, RATE, 256).unwrap();

    s.now = 0.25;
    transport::record(&mut s);
    assert!(
        s.live.capture.is_some(),
        "REC starts retaining the live audio"
    );
    s.now = 0.26;
    s.trigger(4, 1.0);
    s.now = 0.27;
    s.trigger(4, 0.3);

    // The panel's CLEAR INSTRUMENT drops the live capture during the pass.
    clear(&mut s);
    assert!(s.live.capture.is_none());
    assert!(
        s.live
            .notice
            .as_deref()
            .unwrap_or_default()
            .contains("cleared"),
        "{:?}",
        s.live.notice
    );

    transport::stop(&mut s, "Stopped");
    let take = s.takes.selected().expect("the pass still commits its take");
    let notes = s.takes.take(take).map_or(0, |pass| pass.notes().len());
    assert!(notes > 0, "the committed take kept its MIDI notes");
    let notice = s.live.notice.clone().expect("the loss is reported");
    assert!(notice.contains(&take.0.to_string()), "{notice}");
    assert!(notice.contains("live audio was not retained"), "{notice}");
    assert!(notice.contains("stopped during the pass"), "{notice}");
    assert!(
        !notice.contains("failed"),
        "a user CLEAR is not a device failure: {notice}"
    );
    assert!(s.live.error.is_none(), "{:?}", s.live.error);
    assert!(
        s.live.for_save().unwrap().unwrap().takes.is_empty(),
        "no audio was published for the take"
    );
}

/// The host can answer that it kept nothing for an active capture (a capture
/// that already stopped inside the helper). The take still says the audio was
/// not retained rather than returning silently.
#[test]
fn a_take_whose_host_kept_no_capture_reports_the_missing_audio() {
    let Some((helper, fixture)) = env() else {
        return;
    };
    let root = Root::new();
    let bundle = root.0.join("pinned-instrument.clap");
    fs::copy(&fixture, &bundle).unwrap();
    let mut s = state();
    s.live.set_helper(helper.clone());
    let info = identify_fixture(&helper, &bundle);
    s.live
        .adopt(
            Chosen {
                info,
                path: bundle.clone(),
            },
            RATE,
        )
        .unwrap();
    let stage = s.live.stage_from_document().unwrap();
    let mut voice = s.live.mount(stage, RATE, 256).unwrap();

    let pass_start = 5_000_000_000;
    let pass_end = pass_start + 100_000_000;
    s.live.begin_capture(TakeId(9), pass_start, pass_start);
    let base = s.live.session.as_ref().unwrap().sender.earliest_exact();
    send(&mut s, &[note(5, base + 64, true)]);
    {
        let session = s.live.session.as_ref().unwrap();
        play_lockstep(&session.host, &mut voice, 1_024);
    }
    // The helper already stopped keeping the capture: the UI's request then
    // returns `Ok(None)`.
    assert!(
        s.live
            .session
            .as_ref()
            .unwrap()
            .host
            .capture(false)
            .unwrap()
            .is_some()
    );

    let media = s.media.owned.clone();
    s.live.finish_capture(
        media.as_ref(),
        &mut s.assets,
        &mut s.output,
        TakeId(9),
        pass_start..pass_end,
        false,
    );
    let notice = s.live.notice.clone().expect("the loss is reported");
    assert!(notice.contains("9"), "{notice}");
    assert!(notice.contains("live audio was not retained"), "{notice}");
    assert!(notice.contains("kept no capture"), "{notice}");
    assert!(s.live.error.is_none(), "{:?}", s.live.error);
    assert!(s.live.for_save().unwrap().unwrap().takes.is_empty());
}

/// A pass captured for one take is not reported as the audio of another.
#[test]
fn a_take_finished_without_its_capture_reports_which_capture_was_running() {
    let Some((helper, fixture)) = env() else {
        return;
    };
    let root = Root::new();
    let bundle = root.0.join("pinned-instrument.clap");
    fs::copy(&fixture, &bundle).unwrap();
    let mut s = state();
    s.live.set_helper(helper.clone());
    let info = identify_fixture(&helper, &bundle);
    s.live
        .adopt(
            Chosen {
                info,
                path: bundle.clone(),
            },
            RATE,
        )
        .unwrap();
    let stage = s.live.stage_from_document().unwrap();
    let _voice = s.live.mount(stage, RATE, 256).unwrap();

    s.live
        .begin_capture(TakeId(4), 1_000_000_000, 1_000_000_000);
    assert_eq!(
        s.live.capture.as_ref().map(|capture| capture.take),
        Some(TakeId(4))
    );
    let media = s.media.owned.clone();
    s.live.finish_capture(
        media.as_ref(),
        &mut s.assets,
        &mut s.output,
        TakeId(5),
        1_000_000_000..2_000_000_000,
        false,
    );
    let notice = s.live.notice.clone().expect("the loss is reported");
    assert!(notice.contains("Take 5"), "{notice}");
    assert!(notice.contains("live audio was not retained"), "{notice}");
    assert!(notice.contains("belonged to take 4"), "{notice}");
    assert!(s.live.for_save().unwrap().unwrap().takes.is_empty());
}

/// The project's live instrument identity, without a running host.
fn instrument_record() -> LiveInstrumentDocument {
    let stage = Stage {
        plugin: Plugin {
            backend: Backend::Clap,
            id: INSTRUMENT.into(),
            artifact: Hash256::of(b"fixture bundle bytes"),
            abi: "clap-1.2".into(),
            version: "1.0.0".into(),
        },
        location: PathBuf::from("/tmp/brownnote-fixture.clap"),
        params: Vec::new(),
        state: None,
    };
    LiveInstrumentDocument::from_stage(&stage, "Fixture".into(), true)
}

/// One committed take whose only note targets the live instrument, so replay
/// either plays its retained clip or falls through to the sampled instrument.
fn committed_instrument_take(s: &mut State) -> TakeId {
    let key = NoteKey {
        source: SourceId(1),
        channel: Channel::try_from(0).unwrap(),
        pitch: Pitch::try_from(64).unwrap(),
    };
    let id = s.takes.arm(PassOptions::default()).unwrap();
    s.takes.start(id).unwrap();
    s.takes
        .note_on(
            id,
            Target::Instrument(InstrumentId(1)),
            key,
            Velocity::try_from(96).unwrap(),
            OriginalTime::from_nanos(0),
        )
        .unwrap();
    s.takes
        .note_off(id, key, OriginalTime::from_nanos(50_000_000))
        .unwrap();
    s.takes.finish(id).unwrap();
    id
}

/// Constant-level interleaved stereo, the shape a captured pass has.
fn tone(level: f32, frames: usize) -> Vec<f32> {
    (0..frames).flat_map(|_| [level, level * 0.5]).collect()
}

/// The commit half of `finish_capture`, without a host to capture from.
fn retain(s: &mut State, take: TakeId, samples: &[f32]) {
    let media = s.media.owned.clone();
    s.live.retain_take(
        media.as_ref(),
        &mut s.assets,
        &mut s.output,
        take,
        RATE,
        samples,
    );
}

/// Sixteen distinct pad sources, so pad assets and take slots are both known.
fn distinct_pad_sources(s: &mut State) {
    for index in 0..16 {
        let imported = ui_test_support::source(0.01 + index as f32 * 0.001, 8_000);
        ui_test_support::replace(s, index, &imported);
    }
    s.output.advance(0.001);
    s.poll_assets();
    assert_eq!(s.assets.pad_assets(), 16);
}

/// A retained take clip published as project media, distinct per `index`.
fn take_media(s: &mut State, index: u128) -> (AssetRef, LiveTakeDocument) {
    let bytes = live_audio::encode(RATE, &[0.1, 0.2, index as f32 * 0.001, 0.0]).unwrap();
    let reference = AssetRef::of(&bytes);
    s.media.owned.publish(&reference, &bytes).unwrap();
    let document = LiveTakeDocument {
        take: index.to_string(),
        asset: reference.id,
        rate: RATE,
        frames: 2,
    };
    (reference, document)
}

fn take_document(s: &mut State, index: u128) -> LiveTakeDocument {
    take_media(s, index).1
}

fn published(s: &State, samples: &[f32]) -> bool {
    let bytes = live_audio::encode(RATE, samples).unwrap();
    s.media.owned.get(AssetRef::of(&bytes).id).is_some()
}

/// Bug 1: a take that commits is playable at once, from its own mixer slots,
/// and its instrument notes no longer fall through to the sampled instrument.
#[test]
fn a_committed_take_is_audible_in_the_session_that_recorded_it() {
    let mut s = state();
    s.live
        .install_project(Some(instrument_record()), BTreeMap::new());
    let take = committed_instrument_take(&mut s);
    let samples = tone(0.5, 2_400);
    retain(&mut s, take, &samples);
    assert!(s.live.error.is_none(), "{:?}", s.live.error);
    assert!(
        s.live.takes.contains_key(&take),
        "the committed take has no mixer slots: {:?}",
        s.live.notice
    );
    let slots = s.live.takes[&take];
    assert_ne!(slots.left, slots.right);
    let left = s.assets.slots().get(slots.left).unwrap();
    assert_eq!(left.rate, RATE);
    assert!(left.data.iter().any(|sample| *sample != 0.0));
    assert_eq!(left.data.len(), 2_400);

    // Replay in this same session: the take's clip sounds, its instrument
    // notes are not counted as unsounded, and no pad meter lights.
    s.now = 1.0;
    transport::play(&mut s);
    transport::poll(&mut s);
    s.output.advance(0.02);
    let peak = f32::from_bits(s.output.meters.peak.load(Relaxed));
    assert!(
        peak > 0.0,
        "the committed take did not play: {:?}",
        s.live.notice
    );
    assert_eq!(s.output.meters.counts(), [0; 16], "a take is not a pad hit");
    let status = transport::status(&s);
    assert!(
        !status.contains("NOT SOUNDED"),
        "the take's notes fell through to the sampled instrument: {status}"
    );
    transport::stop(&mut s, "test");
}

/// Bug 1: one take owns one slot pair. Committing it again keeps that pair.
#[test]
fn committing_the_same_take_twice_keeps_one_slot_pair() {
    let mut s = state();
    s.live
        .install_project(Some(instrument_record()), BTreeMap::new());
    let take = committed_instrument_take(&mut s);
    let samples = tone(0.4, 960);
    retain(&mut s, take, &samples);
    let first = s.live.takes[&take];
    let occupied = (0..SLOTS)
        .filter(|slot| s.assets.slots().get(*slot).is_some())
        .count();
    retain(&mut s, take, &samples);
    assert_eq!(s.live.takes.len(), 1);
    assert_eq!(s.live.takes[&take], first);
    assert_eq!(
        (0..SLOTS)
            .filter(|slot| s.assets.slots().get(*slot).is_some())
            .count(),
        occupied,
        "a second commit allocated more mixer slots"
    );
    assert_eq!(s.live.document.as_ref().unwrap().takes.len(), 1);
    assert!(
        s.live
            .notice
            .as_deref()
            .unwrap()
            .contains("already retained"),
        "{:?}",
        s.live.notice
    );
    assert!(s.live.error.is_none());
}

/// Bug 2: recording asks the same capacity question a save does, so a take the
/// save could not hold is refused at commit, before any media or document
/// entry exists.
#[test]
fn recording_is_refused_at_the_mixer_capacity_a_save_enforces() {
    let mut s = state();
    distinct_pad_sources(&mut s);
    // 16 pad assets hold one slot each; 24 retained takes hold the other 48.
    let mut record = instrument_record();
    record.takes = (0..24)
        .map(|index| take_document(&mut s, 100 + index))
        .collect();
    s.live.install_project(Some(record), BTreeMap::new());
    let take = committed_instrument_take(&mut s);
    let samples = tone(0.4, 480);
    retain(&mut s, take, &samples);
    let notice = s.live.notice.clone().unwrap();
    assert!(notice.contains("was not retained"), "{notice}");
    assert!(notice.contains("capacity"), "{notice}");
    assert!(notice.contains("16 pad asset(s)"), "{notice}");
    assert!(notice.contains("66 of 64"), "{notice}");
    assert!(!s.live.takes.contains_key(&take));
    assert_eq!(s.live.document.as_ref().unwrap().takes.len(), 24);
    assert!(
        !published(&s, &samples),
        "a refused take published project media"
    );
    assert!(s.live.error.is_none(), "{:?}", s.live.error);
}

/// Bug 2: with no free slot pair left in this session, the commit is refused
/// with a notice and leaves no take, media or document entry behind.
#[test]
fn a_take_is_refused_when_the_session_has_no_free_mixer_slot() {
    let mut s = state();
    s.live
        .install_project(Some(instrument_record()), BTreeMap::new());
    ui_test_support::fill_slots(&mut s, 0);
    assert!(
        (0..SLOTS).all(|slot| !s.assets.slots().is_empty(slot)),
        "the fixture did not fill the mixer"
    );
    let take = committed_instrument_take(&mut s);
    let samples = tone(0.3, 480);
    retain(&mut s, take, &samples);
    let notice = s.live.notice.clone().unwrap();
    assert!(notice.contains("was not retained"), "{notice}");
    assert!(notice.contains("slot"), "{notice}");
    assert!(!s.live.takes.contains_key(&take));
    assert!(s.live.document.as_ref().unwrap().takes.is_empty());
    assert!(!published(&s, &samples));
}

/// Bug 2: a project at the slot boundary saves and opens; one take past it is
/// refused with the counts rather than written unopenable.
#[test]
fn a_save_refuses_more_retained_takes_than_the_mixer_holds() {
    let good = Root::new();
    let mut s = state();
    distinct_pad_sources(&mut s);
    let mut record = instrument_record();
    record.takes = (0..24)
        .map(|index| take_document(&mut s, 100 + index))
        .collect();
    s.live.document = Some(record);
    s.projects.path = TextEdit::new(good.0.join("good").to_string_lossy());
    projects::save(&mut s);
    finish(&mut s);
    assert!(s.projects.error.is_none(), "{:?}", s.projects.error);

    let overflow = Root::new();
    let mut record = s.live.document.clone().unwrap();
    record.takes.push(take_document(&mut s, 200));
    s.live.document = Some(record);
    s.projects.path = TextEdit::new(overflow.0.join("over").to_string_lossy());
    projects::save(&mut s);
    let error = s.projects.error.clone().expect("the over-capacity save");
    assert!(error.contains("capacity"), "{error}");
    assert!(error.contains("16 pad asset(s)"), "{error}");
    assert!(error.contains("25 retained live take(s)"), "{error}");
    assert!(error.contains("66 of 64"), "{error}");
    assert!(
        !overflow.0.join("over").exists(),
        "a refused save wrote a project"
    );

    // The boundary document still opens with every retained take playable.
    let mut reopened = state();
    reopened.projects.path = TextEdit::new(good.0.join("good").to_string_lossy());
    projects::open(&mut reopened);
    finish(&mut reopened);
    assert!(
        reopened.projects.error.is_none(),
        "{:?}",
        reopened.projects.error
    );
    assert_eq!(reopened.live.takes.len(), 24);
    assert_eq!(reopened.live.document.as_ref().unwrap().takes.len(), 24);
    for take in 0..24 {
        let slots = reopened.live.takes[&TakeId(100 + take)];
        assert_ne!(slots.left, slots.right);
        assert!(reopened.assets.slots().get(slots.left).is_some());
    }
}

/// Bug 2: open still refuses a hand-built document that cannot fit the mixer.
#[test]
fn an_open_still_refuses_a_hand_built_document_over_the_take_capacity() {
    let root = Root::new();
    let project = root.0.join("over-capacity");
    let mut s = state();
    let media = s.media.owned.clone();
    let mut document = Document::default();
    let mut record = instrument_record();
    for index in 0..33u128 {
        let (reference, take) = take_media(&mut s, 300 + index);
        document.assets.push(Asset {
            reference,
            kind: MediaKind::LiveTakeRender,
        });
        record.takes.push(take);
    }
    document.live_instrument = Some(record);
    fs::create_dir(&project).unwrap();
    media
        .adopt(&brownnote_native::import::ProjectMedia::new(
            project.clone(),
        ))
        .unwrap();
    Store::new(project.clone()).save(&document, &[]).unwrap();

    s.projects.path = TextEdit::new(project.to_string_lossy());
    projects::open(&mut s);
    finish(&mut s);
    let error = s.projects.error.clone().expect("the over-capacity open");
    assert!(error.contains("capacity"), "{error}");
    assert!(error.contains("66 of 64"), "{error}");
    assert!(s.live.document.is_none());
    assert!(s.live.takes.is_empty());
}

fn panel_view(state: &State, _cx: &mut Cx<State>) -> El {
    rune::col().child(header(state)).child(panel(state))
}

fn key(rt: &mut Runtime<State>, key: Key) {
    rt.key(KeyEvent {
        key,
        mods: Mods::default(),
    });
    rt.frame(0.0);
    rt.frame(0.001);
}

fn focus(rt: &mut Runtime<State>, target: &str) {
    for _ in 0..120 {
        if rt
            .elements()
            .iter()
            .any(|element| element.key.as_deref() == Some(target) && element.focused)
        {
            return;
        }
        key(rt, Key::Tab);
    }
    panic!("Tab never reached {target}");
}

/// The panel names the instrument, its status reason and the bundled path/id
/// controls, and clears the instrument without touching the retained audio.
#[test]
fn the_panel_shows_the_instrument_status_and_clears_it() {
    let mut s = state();
    let stage = Stage {
        plugin: Plugin {
            backend: brownnote_native::pedals::offline::Backend::Clap,
            id: INSTRUMENT.into(),
            artifact: Hash256::of(b"panel fixture"),
            abi: "clap-1.2".into(),
            version: "0.4.0".into(),
        },
        location: PathBuf::from("/machine/fixture.clap"),
        params: Vec::new(),
        state: None,
    };
    s.live.document = Some(LiveInstrumentDocument::from_stage(
        &stage,
        "Fixture Instrument".into(),
        true,
    ));
    s.live.takes.insert(
        TakeId(9),
        RetainedTake {
            asset: AssetId::of(b"retained"),
            left: 0,
            right: 1,
            rate: RATE,
            frames: 4_800,
        },
    );
    s.live.disabled_reason = Some(format!(
        "{} · missing bundle",
        s.live.document.as_ref().unwrap().identity_line()
    ));
    s.live.visible = true;
    let mut rt = Runtime::new(s, panel_view, (820.0, 600.0), Env::new(true, 2.0));
    rt.set_full_keyboard_access(true);
    rt.frame(0.0);

    for (key, role) in [
        ("live-panel", "group"),
        ("live-status", "status"),
        ("live-path", "textbox"),
        ("live-plugin-id", "textbox"),
        ("live-choose", "button"),
        ("live-clear", "button"),
    ] {
        let element = rt
            .elements()
            .into_iter()
            .find(|element| element.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key}"));
        assert_eq!(element.role, role, "{key}");
    }
    let status = rt
        .elements()
        .into_iter()
        .find(|element| element.key.as_deref() == Some("live-status"))
        .unwrap();
    let status_text = status.text.as_deref().unwrap_or("");
    assert!(status_text.contains(INSTRUMENT), "{status_text}");
    assert!(status_text.contains("missing bundle"), "{status_text}");

    focus(&mut rt, "live-clear");
    key(&mut rt, Key::Text(" ".into()));
    let document = rt.state.live.document.as_ref().unwrap();
    assert!(!document.enabled);
    assert_eq!(document.plugin.id, INSTRUMENT);
    assert!(
        rt.state
            .live
            .disabled_reason
            .as_deref()
            .unwrap()
            .contains("cleared in this project")
    );
    assert_eq!(
        rt.state.live.takes[&TakeId(9)].left,
        0,
        "clearing the plugin must keep retained takes"
    );
    assert!(
        rt.state
            .live
            .status_line()
            .contains("cleared in this project")
    );
    assert_eq!(
        rt.state.live.path.text, "",
        "clearing leaves no path to reuse silently"
    );
}

#[test]
fn vst3_projects_preserve_their_backend_and_state_when_relinked() {
    let mut doc = instrument_record();
    doc.plugin.backend = Backend::Vst3;
    doc.state = Some(brownnote_native::project::plugin::StateBytes(
        vec![1, 2, 3].into(),
    ));
    doc.validate().unwrap();
    let stage = doc.to_stage("/missing/Piano.vst3".into());
    assert_eq!(stage.plugin.backend.as_str(), "vst3");
    assert_eq!(stage.state.as_deref(), Some(&[1, 2, 3][..]));
    assert_eq!(instrument_backend(&stage.location), Backend::Vst3);
    assert_eq!(instrument_backend(Path::new("/x.clap")), Backend::Clap);
}

/// Run with an explicit local piano. No third-party binary is bundled.
#[cfg(target_os = "macos")]
#[test]
fn vst3_piano_records_reopens_and_replays_without_the_bundle() {
    let Some(path) = std::env::var_os("BROWNNOTE_VST3_PIANO") else {
        eprintln!("SKIP: set BROWNNOTE_VST3_PIANO to a local VST3 piano");
        return;
    };
    let root = Root::new();
    let bundle = root.0.join("Piano.vst3");
    std::os::unix::fs::symlink(fs::canonicalize(path).unwrap(), &bundle).unwrap();
    let classes = brownnote_native::plugins::catalog::scan(&bundle).unwrap();
    let piano = classes.iter().find(|c| c.kind == "instrument").unwrap();
    let mut s = state();
    s.live.path = TextEdit::new(bundle.to_string_lossy());
    s.live.plugin_id = TextEdit::new(piano.id.clone());
    choose(&mut s);
    finish(&mut s);
    assert!(s.live.mounted(), "{:?}", s.live.error);
    let stage = s.live.stage_from_document().unwrap();
    assert_eq!(stage.plugin.backend, Backend::Vst3);
    let mut voice = s.live.mount(stage, RATE, 256).unwrap();
    let duration = 4;
    s.takes
        .set_loop_bars(brownnote_native::performance::LoopBars::try_from(2).unwrap())
        .unwrap();
    s.now = 5.0;
    transport::record(&mut s);
    let base = s.live.session.as_ref().unwrap().sender.earliest_exact();
    for (index, (key, tick)) in [
        (60, 0),
        (64, 1),
        (67, 2),
        (71, 3),
        (72, 4),
        (67, 6),
        (60, 8),
        (63, 8),
        (67, 8),
        (70, 8),
    ]
    .into_iter()
    .enumerate()
    {
        let at = base + tick * 12000;
        let mut on = note(index as u64, at, true);
        if let LiveAction::NoteOn {
            pitch, velocity, ..
        } = &mut on.action
        {
            *pitch = Pitch::try_from(key as u8).unwrap();
            *velocity = Velocity::try_from(60 + index as u8 * 6).unwrap();
        }
        send(
            &mut s,
            &[
                on,
                note(
                    index as u64,
                    at + if tick == 8 { 38000 } else { 10500 },
                    false,
                ),
            ],
        );
    }
    let host = &s.live.session.as_ref().unwrap().host;
    let samples = play_lockstep(host, &mut voice, (RATE * duration) as usize);
    let peak = samples.iter().map(|n| n.abs()).fold(0f32, f32::max);
    assert!(samples.iter().all(|x| x.is_finite()) && peak > 0.001);
    assert_eq!(host.status().voices, 0);
    assert_eq!(host.status().counters.underrun_frames, 0);
    eprintln!("{} stereo peak {peak}; {:?}", piano.name, host.status());
    if let Some(output) = std::env::var_os("BROWNNOTE_VST3_DEMO") {
        fs::write(output, live_audio::encode(RATE, &samples).unwrap()).unwrap();
    }
    s.now += f64::from(duration);
    transport::stop(&mut s, "Stopped");
    let id = s.takes.selected().expect("VST3 audio-only pass");
    assert!(s.takes.take(id).unwrap().notes().is_empty());
    let saved = s.live.for_save().unwrap().unwrap();
    assert!(saved.state.is_some());
    assert_eq!(saved.takes.len(), 1);
    let project = root.0.join("project");
    s.projects.path = TextEdit::new(project.to_string_lossy());
    projects::save(&mut s);
    finish(&mut s);
    assert!(s.projects.error.is_none(), "{:?}", s.projects.error);
    drop(s);
    for missing in [false, true] {
        if missing {
            fs::remove_file(&bundle).unwrap();
        }
        let mut reopened = state();
        reopened.projects.path = TextEdit::new(project.to_string_lossy());
        projects::open(&mut reopened);
        finish(&mut reopened);
        assert!(
            reopened.projects.error.is_none(),
            "{:?}",
            reopened.projects.error
        );
        assert_eq!(
            reopened.live.mounted(),
            !missing,
            "{:?}",
            reopened.live.error
        );
        let doc = reopened.live.document.as_ref().unwrap();
        assert_eq!(doc.plugin, saved.plugin);
        assert_eq!(doc.state, saved.state);
        let slots = reopened.live.takes[&id];
        assert!(
            reopened
                .assets
                .slots()
                .get(slots.left)
                .unwrap()
                .data
                .iter()
                .any(|s| s.abs() > 0.001)
        );
        reopened.now = 1.;
        transport::play(&mut reopened);
        transport::poll(&mut reopened);
        reopened.output.advance(0.08);
        assert!(f32::from_bits(reopened.output.meters.peak.load(Relaxed)) > 0.);
    }
}

#[test]
fn audio_only_pass_replays_after_reopen_without_a_plugin_or_host_notes() {
    let Some((helper, fixture)) = env() else {
        return;
    };
    let root = Root::new();
    let bundle = root.0.join("editor.clap");
    fs::copy(fixture, &bundle).unwrap();
    let mut s = state();
    s.live.set_helper(helper.clone());
    s.live
        .adopt(
            Chosen {
                info: identify_fixture(&helper, &bundle),
                path: bundle.clone(),
            },
            RATE,
        )
        .unwrap();
    let mut voice = s.live.mount_current(RATE, 256).unwrap();

    // Silence during Replace must leave the earlier take alone.
    let prior = committed_instrument_take(&mut s);
    transport::toggle_mode(&mut s);
    s.now = 0.25;
    transport::record(&mut s);
    play_lockstep(&s.live.session.as_ref().unwrap().host, &mut voice, 4800);
    s.now = 0.35;
    transport::stop(&mut s, "Stopped");
    assert_eq!(s.takes.selected(), Some(prior));
    assert!(s.takes.take(prior).unwrap().removal().is_none());
    assert!(s.live.takes.is_empty());

    // Drive only the helper, bypassing the transport's MIDI recorder just
    // like an editor keyboard or an instrument's built-in demo.
    s.now = 0.5;
    transport::record(&mut s);
    let base = s.live.session.as_ref().unwrap().sender.earliest_exact();
    send(&mut s, &[note(1, base, true), note(1, base + 3000, false)]);
    play_lockstep(&s.live.session.as_ref().unwrap().host, &mut voice, 4800);
    s.now = 0.6;
    transport::stop(&mut s, "Stopped");
    let id = s.takes.selected().unwrap();
    assert_ne!(id, prior);
    assert!(s.takes.take(prior).unwrap().removal().is_some());
    assert!(s.takes.take(id).unwrap().notes().is_empty());
    assert!(s.live.takes.contains_key(&id));
    assert!(transport::status(&s).contains("AUDIO ONLY"));
    assert!(s.takes.audible_notes().next().is_none());

    s.projects.path = TextEdit::new(root.0.join("project").to_string_lossy());
    projects::save(&mut s);
    finish(&mut s);
    assert!(s.projects.error.is_none(), "{:?}", s.projects.error);
    fs::remove_file(bundle).unwrap();
    let mut reopened = state();
    reopened.live.set_helper(helper);
    reopened.projects.path = TextEdit::new(&s.projects.path.text);
    projects::open(&mut reopened);
    finish(&mut reopened);
    assert!(
        reopened.projects.error.is_none(),
        "{:?}",
        reopened.projects.error
    );
    assert!(reopened.takes.take(id).unwrap().notes().is_empty());
    assert!(!reopened.live.mounted());
    reopened.now = 1.0;
    transport::play(&mut reopened);
    transport::poll(&mut reopened);
    reopened.output.advance(0.05);
    assert!(f32::from_bits(reopened.output.meters.peak.load(Relaxed)) > 0.);
    assert_eq!(reopened.output.meters.counts(), [0; 16]);
}
