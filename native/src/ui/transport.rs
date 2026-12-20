//! Live recording transport: arm/record/stop, loop replay and capture.
//!
//! Capture runs on the UI thread from the same entry points that sound the
//! performance (keyboard, pointer and MIDI dispatch) and writes into the one
//! `State.takes` registry. Every recorded time is integer nanoseconds from its
//! pass start (D9); nothing is quantized at capture. A pass always starts on a
//! loop boundary and records one loop cycle, so overdubs line up with replay.
//! Replay schedules committed, effective notes through the existing bounded
//! scheduler (`Output::schedule`), never through ad-hoc triggers. Queue
//! admission is not a sound acknowledgement: a refused send is reported, and
//! a bounded scheduler recovery (a refused release panics the callback and
//! cancels queued/pending work) is observed once per coalesced panic so the
//! rest of the loop cycle can be rebuilt instead of going silent.
//!
//! One-shot pads ignore release (as live), so they are stored as zero-length
//! notes and replayed without a note-off. Held-instrument notes keep their
//! real FIFO durations (D14) and replay as a scheduled start plus a separately
//! scheduled end on the mounted instrument; with no instrument they are
//! counted as not sounded.
use super::{State, caption, ink, live::CaptureOutcome};
use brownnote_native::{
    engine::Command,
    output::Output,
    performance::{
        Channel, EventId, Note, NoteKey, NoteOn, OriginalTime, PerformanceError, Pitch, SourceId,
        StreamEpoch, TakeId, Target, Tempo, Velocity,
        scheduler::{ScheduleOutcome, ScheduledAction, ScheduledEvent, Trigger},
    },
    project::PadId,
    takes::{CountIn, PassMode, PassOptions, Takes, TakesError},
};
use rune::{El, TextStyle, el, row, text};
use std::collections::{BTreeMap, BTreeSet};

#[cfg(test)]
mod tests;

/// Logical sources for one-shot pad capture. One-shots open and close at the
/// same instant, so they get their own identity space and can never end a held
/// note of a MIDI device through the FIFO matcher.
pub const KEYBOARD_SOURCE: SourceId = SourceId(u128::MAX);
pub const MIDI_PAD_SOURCE: SourceId = SourceId(u128::MAX - 1);
/// Replay scheduling horizon; far inside the scheduler's 2 s admission window.
const LOOKAHEAD_NANOS: u64 = 500_000_000;
const NANOS: u128 = 1_000_000_000;

#[derive(Clone, Copy, Debug)]
struct Pass {
    id: TakeId,
    /// App-clock nanoseconds of the loop boundary this pass starts on.
    start: u64,
    end: u64,
    started: bool,
    /// Past its cycle (or stopped): no new notes, waiting for held ends.
    closing: bool,
}

#[derive(Clone, Copy, Debug)]
struct Anchor {
    epoch: StreamEpoch,
    app: u64,
    frame: u64,
    rate: u32,
}

/// Cumulative, independent observations shown in the status line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub recorded: u64,
    pub held_recorded: u64,
    /// Played while armed/closing: sounded live, not added to a pass.
    pub outside_pass: u64,
    pub scheduled: u64,
    /// Replay events the scheduler refused (full, too far, stale stream).
    pub schedule_lost: u64,
    /// Refused releases that reported `release_recovery_requested`, so the
    /// callback will panic. Each stream coalesces these into one recovery.
    pub recovery_requested: u64,
    /// Coalesced scheduler recoveries this transport observed. The engine's
    /// own `recoveries` / `cancelled` counters are what the status line shows.
    pub recovered: u64,
}

#[derive(Default)]
pub struct Transport {
    pub options: PassOptions,
    /// App-clock nanoseconds of loop cycle zero while playing.
    playing: Option<u64>,
    pass: Option<Pass>,
    anchor: Option<Anchor>,
    scheduled: BTreeSet<(u64, EventId)>,
    /// Scheduled ends of replayed held-instrument notes.
    ends: BTreeSet<(u64, EventId)>,
    /// Retained live-take clips scheduled at their loop cycles.
    clips: BTreeSet<(u64, TakeId)>,
    /// MIDI backend clock to app clock, per connection source.
    midi_anchor: Option<(SourceId, u64, u64)>,
    /// Controller held-note IDs captured into the current pass.
    held: BTreeMap<EventId, u64>,
    pub counters: Counters,
    /// The stream and `recoveries` count already accounted for. Each coalesced
    /// panic is observed once, whatever number of releases requested it, and a
    /// replaced stream starts its own count.
    seen: Option<(StreamEpoch, u64)>,
    pub notice: Option<String>,
    pub error: Option<String>,
    /// Why the open pass is closing early (stop, panic), kept for its notice.
    reason: Option<String>,
    /// Committed held notes without a sounding backend (gauge, per poll).
    unsounded: usize,
    /// Last drawn (bar, beat, count-in): keeps `is_count_in`, so the final
    /// count-in beat `(1, 1, true)` and the downbeat `(1, 1, false)` differ and
    /// the indicator redraws deterministically.
    shown: Option<(u64, u64, bool)>,
}

impl Transport {
    pub fn playing(&self) -> bool {
        self.playing.is_some()
    }
    pub fn active(&self) -> bool {
        self.playing.is_some() || self.pass.is_some()
    }
}

pub fn app_nanos(s: &State) -> u64 {
    (s.now.max(0.0) * 1e9).min(u64::MAX as f64) as u64
}

fn loop_nanos(takes: &Takes) -> u64 {
    let quarters = u128::from(takes.loop_bars().bars()) * 4;
    let nanos = quarters * 60 * NANOS * 1000 / u128::from(takes.tempo().milli_bpm());
    u64::try_from(nanos).unwrap_or(u64::MAX).max(1)
}

fn rate(output: &Output) -> u32 {
    output
        .opened()
        .map_or(44_100, |opened| opened.configuration.stream.sample_rate)
}

fn velocity_of(value: f32) -> Velocity {
    let scaled = (value.clamp(0.0, 1.0) * 127.0).round() as u8;
    Velocity::try_from(scaled.max(1)).unwrap_or_else(|_| unreachable!("1..=127"))
}

/// Backend MIDI time to the app clock. The controller's per-connection clock
/// only keeps exact *differences* between packets, so the first packet seen
/// from a source is anchored at the poll that received it.
pub fn midi_time(s: &mut State, source: SourceId, time: OriginalTime) -> u64 {
    let now = app_nanos(s);
    let t = &mut s.transport;
    match t.midi_anchor {
        Some((anchored, backend, app)) if anchored == source && time.nanos() >= backend => {
            app.saturating_add(time.nanos() - backend)
        }
        _ => {
            t.midi_anchor = Some((source, time.nanos(), now));
            now
        }
    }
}

/// The open pass and this event's take-relative time, starting the pass when
/// its boundary has been reached.
fn open_pass(t: &mut Transport, takes: &mut Takes, at: u64) -> Option<(TakeId, OriginalTime)> {
    let pass = t.pass.as_mut()?;
    if pass.closing || at < pass.start || at >= pass.end {
        t.counters.outside_pass += 1;
        return None;
    }
    if !pass.started {
        if let Err(error) = takes.start(pass.id) {
            t.error = Some(format!("Recording could not start: {error}"));
            return None;
        }
        pass.started = true;
    }
    Some((pass.id, OriginalTime::from_nanos(at - pass.start)))
}

/// A one-shot pad hit (keyboard, pointer or MIDI) at app time `at`.
pub fn capture_pad(s: &mut State, pad: PadId, velocity: Velocity, source: SourceId, at: u64) {
    let (t, takes) = (&mut s.transport, &mut s.takes);
    let Some((pass, time)) = open_pass(t, takes, at) else {
        return;
    };
    let key = NoteKey {
        source,
        channel: Channel::try_from(0).unwrap_or_else(|_| unreachable!("channel 0")),
        pitch: Pitch::try_from(u8::from(pad)).unwrap_or_else(|_| unreachable!("pad < 16")),
    };
    let result = takes
        .note_on(pass, Target::Pad(pad), key, velocity, time)
        .and_then(|_| takes.note_off(pass, key, time));
    match result {
        Ok(_) => t.counters.recorded += 1,
        Err(error) => t.error = Some(format!("Hit not recorded: {error}")),
    }
}

pub fn capture_trigger(s: &mut State, pad: usize, velocity: f32) {
    if s.transport.pass.is_none() {
        return;
    }
    let at = app_nanos(s);
    capture_pad(
        s,
        super::media::pad_id(pad),
        velocity_of(velocity),
        KEYBOARD_SOURCE,
        at,
    );
}

pub fn held_start(s: &mut State, on: &NoteOn, at: u64) {
    let (t, takes) = (&mut s.transport, &mut s.takes);
    let Some((pass, time)) = open_pass(t, takes, at) else {
        return;
    };
    match takes.note_on(pass, on.target, on.key, on.velocity, time) {
        Ok(_) => {
            t.held.insert(on.id, time.nanos());
            t.counters.recorded += 1;
            t.counters.held_recorded += 1;
        }
        Err(error) => t.error = Some(format!("Held note not recorded: {error}")),
    }
}

/// Ends only notes that started inside the current pass; both sides are FIFO
/// per key, so the controller's ended note is the pass's oldest of that key.
pub fn held_end(s: &mut State, note: &Note, at: u64) {
    let (t, takes) = (&mut s.transport, &mut s.takes);
    let Some(start) = t.held.remove(&note.on().id) else {
        return;
    };
    let Some(pass) = t.pass else {
        return;
    };
    let time = OriginalTime::from_nanos(at.saturating_sub(pass.start).max(start));
    if let Err(error) = takes.note_off(pass.id, note.on().key, time) {
        t.error = Some(format!("Held note end not recorded: {error}"));
    }
}

/// REC: arm the next pass, or close the current one early.
pub fn record(s: &mut State) {
    if s.transport.pass.is_some_and(|pass| pass.started) {
        close(s, "Recording stopped");
        return;
    }
    if let Some(pass) = s.transport.pass {
        let _ = s.takes.cancel(pass.id);
        s.transport.pass = None;
        s.transport.notice = Some("Armed pass cancelled".into());
        return;
    }
    let now = app_nanos(s);
    let length = loop_nanos(&s.takes);
    let id = match s.takes.arm(s.transport.options) {
        Ok(id) => id,
        Err(error) => {
            s.transport.error = Some(format!("Cannot arm: {error}"));
            return;
        }
    };
    let t = &mut s.transport;
    let start = match t.playing {
        // Overdub on the running loop from its next boundary.
        Some(origin) => origin + now.saturating_sub(origin).div_ceil(length) * length,
        None => {
            let bar = length / u64::from(s.takes.loop_bars().bars());
            let start = now
                + match t.options.count_in {
                    CountIn::Off => 0,
                    CountIn::OneBar => bar,
                };
            start_playing(t, start);
            start
        }
    };
    let mut pass = Pass {
        id,
        start,
        end: start + length,
        started: false,
        closing: false,
    };
    if start <= now {
        match s.takes.start(id) {
            Ok(()) => pass.started = true,
            Err(error) => t.error = Some(format!("Recording could not start: {error}")),
        }
    }
    let t = &mut s.transport;
    let capturing = pass.started;
    let started = pass.start;
    t.pass = Some(pass);
    t.held.clear();
    t.reason = None;
    t.error = None;
    t.notice = None;
    if capturing {
        super::live::begin_take_capture(s, id, started);
    }
}

fn start_playing(t: &mut Transport, origin: u64) {
    t.playing = Some(origin);
    t.anchor = None;
    t.scheduled.clear();
    t.ends.clear();
    t.clips.clear();
}

/// PLAY / STOP.
pub fn play(s: &mut State) {
    if s.transport.playing.is_some() {
        stop(s, "Stopped");
    } else {
        let now = app_nanos(s);
        start_playing(&mut s.transport, now);
        s.transport.notice = None;
    }
}

/// Stop replay. Pending scheduled hits and sounding voices are cancelled by
/// the engine's own panic; an open pass closes (or is discarded if armed).
pub fn stop(s: &mut State, reason: &str) -> bool {
    let queued = s.output.send(Command::Panic);
    let t = &mut s.transport;
    t.playing = None;
    t.anchor = None;
    t.scheduled.clear();
    t.ends.clear();
    t.clips.clear();
    if t.pass.is_some_and(|pass| !pass.started) {
        if let Some(pass) = t.pass.take() {
            let _ = s.takes.cancel(pass.id);
        }
        t.notice = Some(format!("{reason}; armed pass cancelled"));
    } else if t.pass.is_some() {
        close(s, reason);
    } else {
        t.notice = Some(reason.into());
    }
    queued
}

/// App panic (Escape, PANIC button, MIDI panic CC): silence and stop replay.
pub fn panic(s: &mut State) -> bool {
    stop(s, "Panic")
}

fn close(s: &mut State, reason: &str) {
    if let Some(pass) = &mut s.transport.pass {
        pass.closing = true;
    }
    s.transport.reason = Some(reason.into());
    finish(s);
}

/// Commit a closing pass once no held note is open. Never invents note ends.
fn finish(s: &mut State) {
    let Some(pass) = s.transport.pass.filter(|pass| pass.closing) else {
        return;
    };
    let held = s.takes.pass(pass.id).map_or(0, |p| p.held_count());
    let t = &mut s.transport;
    let reason = |t: &Transport, message: String| match &t.reason {
        Some(reason) => format!("{reason}; {message}"),
        None => message,
    };
    if held > 0 {
        t.notice = Some(reason(t, format!("waiting for {held} held note(s) to end")));
        return;
    }
    let notes = s
        .takes
        .pass(pass.id)
        .map_or(0, |p| p.completed_notes().len());
    let end = app_nanos(s).clamp(pass.start + 1, pass.end);
    let mut capture = |audio_only| {
        s.live.finish_capture(
            s.media.owned.as_ref(),
            &mut s.assets,
            &mut s.output,
            pass.id,
            pass.start..end,
            audio_only,
        )
    };
    let mut outcome = CaptureOutcome::Empty;
    let result = s.takes.finish_or_retain_audio(pass.id, || {
        outcome = capture(true);
        outcome == CaptureOutcome::Retained
    });
    let t = &mut s.transport;
    match result {
        Ok(()) => {
            let detail = if notes == 0 {
                "audio-only".to_owned()
            } else {
                capture(false);
                format!("{notes} note(s)")
            };
            t.notice = Some(reason(t, format!("take {} recorded: {detail}", pass.id.0)));
        }
        Err(TakesError::EmptyPass(_)) => {
            if outcome == CaptureOutcome::Failed {
                t.error =
                    Some("Audio-only take could not be retained. See LIVE for details.".into());
            } else {
                t.notice = Some(reason(t, "nothing played, empty pass discarded".into()));
            }
        }
        Err(error) => {
            t.error = Some(format!("Pass discarded: {error}"));
        }
    }
    t.pass = None;
    t.held.clear();
    t.reason = None;
    if result.is_err() {
        let _ = s.takes.cancel(pass.id);
        super::live::cancel_take_capture(s, pass.id);
    }
}

/// Discard the open pass, held notes included; committed takes are untouched.
pub fn cancel(s: &mut State) {
    if let Some(pass) = s.transport.pass.take() {
        let _ = s.takes.cancel(pass.id);
        s.transport.held.clear();
        s.transport.reason = None;
        s.transport.notice = Some("Pass discarded".into());
        super::live::cancel_take_capture(s, pass.id);
    }
}

pub fn cycle_loop(s: &mut State) {
    let next = match s.takes.loop_bars().bars() {
        1 => 2,
        2 => 4,
        4 => 8,
        _ => 1,
    };
    let result = brownnote_native::performance::LoopBars::try_from(next)
        .map_err(|error| error.to_string())
        .and_then(|bars| s.takes.set_loop_bars(bars).map_err(|e| e.to_string()));
    match result {
        Ok(()) => {
            // A new cycle length restarts the loop at the next scheduling.
            if s.transport.playing.is_some() {
                let now = app_nanos(s);
                start_playing(&mut s.transport, now);
            }
            s.transport.error = None;
        }
        Err(_) => s.transport.error = Some("Loop length is locked while recording".into()),
    }
}

pub fn toggle_mode(s: &mut State) {
    let options = &mut s.transport.options;
    options.mode = match options.mode {
        PassMode::Overdub => PassMode::Replace,
        PassMode::Replace => PassMode::Overdub,
    };
}

pub fn toggle_count_in(s: &mut State) {
    let options = &mut s.transport.options;
    options.count_in = match options.count_in {
        CountIn::Off => CountIn::OneBar,
        CountIn::OneBar => CountIn::Off,
    };
}

/// One BPM step for the tempo controls, inside a playable range so a press can
/// never zero the tempo or race off the top.
const TEMPO_STEP_MILLI_BPM: i64 = 1_000;
const TEMPO_MIN_MILLI_BPM: i64 = 20_000;
const TEMPO_MAX_MILLI_BPM: i64 = 300_000;

/// `116 BPM` for an integral tempo, `116.5 BPM` while the milli-BPM stays
/// fractional, so a loaded project never loses precision in the display.
pub fn format_bpm(tempo: Tempo) -> String {
    let milli = tempo.milli_bpm();
    let whole = milli / 1_000;
    let fraction = milli % 1_000;
    if fraction == 0 {
        format!("{whole} BPM")
    } else {
        let mut digits = format!("{fraction:03}");
        while digits.ends_with('0') {
            digits.pop();
        }
        format!("{whole}.{digits} BPM")
    }
}

fn tempo_target(current: Tempo, steps: i64) -> Option<Tempo> {
    let milli = (i64::from(current.milli_bpm()) + steps * TEMPO_STEP_MILLI_BPM)
        .clamp(TEMPO_MIN_MILLI_BPM, TEMPO_MAX_MILLI_BPM);
    Tempo::try_from(u32::try_from(milli).ok()?).ok()
}

/// Move the project tempo by whole BPM steps. Every mutation goes through
/// `Takes::set_tempo`, so an armed or recording pass refuses with the
/// registry's own `TempoLocked` (leaving its timing untouched) and active
/// playback re-anchors at this instant: the changed loop keeps replaying from
/// the new origin instead of going silent or double-triggering.
pub fn tempo_step(s: &mut State, steps: i64) {
    let Some(tempo) = tempo_target(s.takes.tempo(), steps) else {
        return;
    };
    match s.takes.set_tempo(tempo) {
        Ok(()) => {
            if s.transport.playing.is_some() {
                let now = app_nanos(s);
                start_playing(&mut s.transport, now);
            }
            s.transport.error = None;
            s.transport.notice = None;
        }
        Err(TakesError::Performance(PerformanceError::TempoLocked)) => {
            s.transport.error = Some("Tempo is locked while a pass is armed or recording".into());
        }
        Err(error) => s.transport.error = Some(format!("Tempo not changed: {error}")),
    }
}

/// Reset after a project replaces the registry. Replay stops; nothing records.
pub fn reset(s: &mut State) {
    let options = s.transport.options;
    s.transport = Transport {
        options,
        ..Transport::default()
    };
}

/// Call after the output advanced, so the frame cursor matches `clock`.
pub fn poll(s: &mut State) -> bool {
    let now = app_nanos(s);
    let before = (s.transport.counters, s.transport.pass.map(|p| p.started));
    let mut just_started = None;
    if let Some(pass) = &mut s.transport.pass {
        if !pass.started && now >= pass.start {
            match s.takes.start(pass.id) {
                Ok(()) => {
                    pass.started = true;
                    just_started = Some((pass.id, pass.start));
                }
                Err(error) => s.transport.error = Some(format!("{error}")),
            }
        }
        if let Some(pass) = &mut s.transport.pass
            && pass.started
            && !pass.closing
            && now >= pass.end
        {
            pass.closing = true;
        }
    }
    if let Some((id, start)) = just_started {
        super::live::begin_take_capture(s, id, start);
    }
    let was = s.transport.pass.is_some();
    finish(s);
    let recovered = recoveries(s);
    schedule(s, now, recovered);
    let beat = position(s, now);
    let shown = std::mem::replace(&mut s.transport.shown, beat) != beat;
    shown
        || recovered
        || was != s.transport.pass.is_some()
        || before != (s.transport.counters, s.transport.pass.map(|p| p.started))
}

/// Count recoveries the callback performed since the previous poll, one per
/// coalesced panic however many releases requested it. A replaced output is a
/// fresh stream whose counters restart at zero, so its count is its own.
fn recoveries(s: &mut State) -> bool {
    let epoch = s.output.scheduler().epoch();
    let performed = s.output.schedule_counters().recoveries;
    let t = &mut s.transport;
    let fresh = match t.seen {
        Some((seen, count)) if seen == epoch => performed > count,
        _ => performed > 0,
    };
    t.seen = Some((epoch, performed));
    t.counters.recovered += u64::from(fresh);
    fresh
}

fn schedule(s: &mut State, now: u64, recovered: bool) {
    let Some(origin) = s.transport.playing else {
        return;
    };
    let epoch = s.output.scheduler().epoch();
    let frame = s.output.scheduler().frame();
    let rate = rate(&s.output);
    let anchor = match s.transport.anchor {
        Some(anchor) if anchor.epoch == epoch => anchor,
        // A new stream (device change, project open) re-anchors on its own clock.
        _ => {
            let anchor = Anchor {
                epoch,
                app: now,
                frame,
                rate,
            };
            s.transport.anchor = Some(anchor);
            s.transport.scheduled.clear();
            s.transport.ends.clear();
            s.transport.clips.clear();
            anchor
        }
    };
    if recovered {
        // The coalesced panic cancelled every accepted event the callback had
        // not dispatched, so none of the recorded entries is still scheduled.
        // Forget them: this pass rebuilds whatever the loop still wants from
        // the new `now` boundary. Entries whose deadline has already passed
        // are outside that window, so dispatched work is never retriggered.
        s.transport.scheduled.clear();
        s.transport.ends.clear();
        s.transport.clips.clear();
    }
    let notes = match s.edit.model.effective_notes(&s.takes) {
        Ok(notes) => notes,
        Err(error) => {
            s.transport.error = Some(format!("Replay: {error}"));
            return;
        }
    };
    let length = loop_nanos(&s.takes);
    let bars = s.takes.loop_bars();
    let tempo = s.takes.tempo();
    let from = now.max(origin);
    let horizon = now + LOOKAHEAD_NANOS;
    let floor = (
        now.saturating_sub(LOOKAHEAD_NANOS),
        EventId {
            take: TakeId(0),
            sequence: 0,
        },
    );
    s.transport.scheduled = s.transport.scheduled.split_off(&floor);
    s.transport.ends = s.transport.ends.split_off(&floor);
    s.transport
        .clips
        .retain(|(at, _)| *at >= now.saturating_sub(LOOKAHEAD_NANOS));
    // Retained live takes replay as their captured stereo audio (D4), not as
    // a re-render and not as a second instrument performance. A muted or
    // removed take stays silent like its notes.
    let retained: Vec<(TakeId, usize, usize)> = s
        .live
        .takes
        .iter()
        .filter(|(id, _)| {
            s.takes
                .take(**id)
                .is_none_or(|take| !take.muted() && take.removal().is_none())
        })
        .map(|(id, clip)| (*id, clip.left, clip.right))
        .collect();
    for (take, left, right) in &retained {
        let first = (from.saturating_sub(origin)) / length;
        let last = horizon.saturating_sub(origin) / length;
        for cycle in first..=last {
            let at = origin + cycle * length;
            if at < from || at >= horizon || !s.transport.clips.insert((at, *take)) {
                continue;
            }
            let action = ScheduledAction::Clip {
                id: EventId {
                    take: *take,
                    sequence: u64::MAX,
                },
                left: *left,
                right: *right,
                velocity: 1.0,
                gain: 1.0,
            };
            if !replay(s, anchor, epoch, at, OriginalTime::default(), action) {
                s.transport.clips.remove(&(at, *take));
            }
        }
    }
    let mut unsounded = 0;
    for note in notes {
        if s.live.takes.contains_key(&note.id.take) {
            continue;
        }
        let pad = match note.target {
            Target::Pad(pad) => Some(pad),
            target if s.instrument.plays(target) => None,
            _ => {
                unsounded += 1;
                continue;
            }
        };
        let Ok(offset) = note
            .start
            .split_loop(bars)
            .and_then(|position| position.within.at_tempo_nanos(tempo))
        else {
            continue;
        };
        let Some(pad) = pad else {
            // Start and end enter the scheduling window independently, so a
            // note longer than the window still ends on its own frame.
            let Ok(duration) = note.end.at_tempo_nanos(tempo).and_then(|end| {
                note.start
                    .at_tempo_nanos(tempo)
                    .map(|start| end.saturating_sub(start))
            }) else {
                continue;
            };
            let original = original_time(s, note.id);
            for at in cycle_times(origin, length, offset, from, horizon) {
                if s.transport.scheduled.insert((at, note.id)) {
                    let action = ScheduledAction::HeldOn {
                        id: note.id,
                        pitch: note.key.pitch.value(),
                        velocity: note.velocity.value(),
                    };
                    if !replay(s, anchor, epoch, at, original, action) {
                        s.transport.scheduled.remove(&(at, note.id));
                    }
                }
            }
            for at in cycle_times(origin, length, offset + duration, from, horizon) {
                if s.transport.ends.insert((at, note.id)) {
                    let action = ScheduledAction::NoteOff { id: note.id };
                    if !replay(s, anchor, epoch, at, original, action) {
                        s.transport.ends.remove(&(at, note.id));
                    }
                }
            }
            continue;
        };
        let first = (from - origin) / length;
        let last = horizon.saturating_sub(origin) / length;
        for cycle in first..=last {
            let at = origin + cycle * length + offset;
            if at < from || at >= horizon || !s.transport.scheduled.insert((at, note.id)) {
                continue;
            }
            let Some((slot, group)) = s.assets.playback(pad) else {
                continue;
            };
            let settings = s.settings[pad.index()];
            let action = ScheduledAction::NoteOn {
                id: note.id,
                trigger: Trigger {
                    pad: pad.index(),
                    slot,
                    group,
                    velocity: f32::from(note.velocity.value()) / 127.0,
                    gain: settings.gain,
                    pan: settings.pan,
                    semitones: settings.pitch,
                },
            };
            let original = original_time(s, note.id);
            if !replay(s, anchor, epoch, at, original, action) {
                s.transport.scheduled.remove(&(at, note.id));
            }
        }
    }
    s.transport.unsounded = unsounded;
}

fn original_time(s: &State, id: EventId) -> OriginalTime {
    s.takes
        .take(id.take)
        .and_then(|take| take.notes().iter().find(|n| n.on().id == id))
        .map_or(OriginalTime::default(), |n| n.on().original_time)
}

/// App times in `[from, horizon)` of an event `offset` into each loop cycle.
fn cycle_times(
    origin: u64,
    length: u64,
    offset: u64,
    from: u64,
    horizon: u64,
) -> impl Iterator<Item = u64> {
    let base = origin.saturating_add(offset);
    let first = from.saturating_sub(base).div_ceil(length);
    let last = horizon.saturating_sub(base) / length;
    (first..=last)
        .map(move |cycle| base.saturating_add(cycle.saturating_mul(length)))
        .filter(move |at| (from..horizon).contains(at))
}

/// Submit one replay event. Acceptance is not a sound acknowledgement; a
/// refusal is counted and reported so the caller drops its bookkeeping entry.
fn replay(
    s: &mut State,
    anchor: Anchor,
    epoch: StreamEpoch,
    at: u64,
    original: OriginalTime,
    action: ScheduledAction,
) -> bool {
    let delta = u128::from(at.saturating_sub(anchor.app)) * u128::from(anchor.rate) / NANOS;
    let result = s.output.schedule(ScheduledEvent {
        epoch,
        frame: anchor.frame + u64::try_from(delta).unwrap_or(u64::MAX / 2),
        original_time: original,
        action,
    });
    if result.outcome == ScheduleOutcome::Accepted {
        s.transport.counters.scheduled += 1;
        true
    } else {
        s.transport.counters.schedule_lost += 1;
        s.transport.counters.recovery_requested += u64::from(result.release_recovery_requested);
        false
    }
}

/// (bar, beat, count-in) of the running loop, both one-based.
fn position(s: &State, now: u64) -> Option<(u64, u64, bool)> {
    let origin = s.transport.playing?;
    let length = loop_nanos(&s.takes);
    let beats = u128::from(s.takes.loop_bars().bars()) * 4;
    // Beat indices from exact ratios: a truncated beat length drifts at bar ends.
    let beat_of = |nanos: u64| u64::try_from(u128::from(nanos) * beats / u128::from(length));
    if now < origin {
        let remaining = u128::from(origin - now) * beats;
        let count = u64::try_from(remaining.div_ceil(u128::from(length))).ok()?;
        return Some((1, count, true));
    }
    let index = beat_of((now - origin) % length).ok()?;
    Some((index / 4 + 1, index % 4 + 1, false))
}

/// The status line: phase, loop position, take summary, refused sends and the
/// engine's recovered/cancelled/late observations.
pub fn status(s: &State) -> String {
    let t = &s.transport;
    let now = app_nanos(s);
    let mut parts = Vec::new();
    match (t.pass, position(s, now)) {
        (Some(pass), _) if pass.closing => {
            let held = s.takes.pass(pass.id).map_or(0, |p| p.held_count());
            parts.push(format!("CLOSING T{} · {held} HELD", pass.id.0));
        }
        (Some(pass), Some((_, beats, true))) => {
            parts.push(format!("COUNT-IN {beats} · T{}", pass.id.0))
        }
        (Some(pass), _) if !pass.started || now < pass.start => {
            parts.push(format!("ARMED T{} · NEXT LOOP", pass.id.0))
        }
        (Some(pass), _) => {
            let notes = s
                .takes
                .pass(pass.id)
                .map_or(0, |p| p.completed_notes().len());
            parts.push(format!("REC T{} · {notes} NOTES", pass.id.0));
        }
        (None, Some(_)) => parts.push("PLAYING".into()),
        (None, None) => parts.push("STOPPED".into()),
    }
    if let Some((bar, beat, false)) = position(s, now) {
        parts.push(format!("BAR {bar}.{beat}"));
    }
    let live: Vec<_> = s.takes.takes().filter(|t| t.removal().is_none()).collect();
    let notes: usize = live.iter().map(|t| t.notes().len()).sum();
    parts.push(format!("{} TAKES · {notes} NOTES", live.len()));
    // The mixer's own count of scheduled events it reached, not our sends.
    let engine = s.output.schedule_counters();
    parts.push(format!(
        "REPLAY {} SENT · {} PLAYED",
        t.counters.scheduled, engine.dispatched
    ));
    if t.unsounded > 0 {
        parts.push(format!(
            "{} HELD NOT SOUNDED (NO INSTRUMENT LOADED)",
            t.unsounded
        ));
    }
    if t.counters.schedule_lost > 0 {
        parts.push(format!("LOSS {}", t.counters.schedule_lost));
    }
    // The engine's own recovery/loss counters, separate from refused sends:
    // one `RECOVERED` per coalesced panic, `CANCELLED` for the accepted work it
    // removed before dispatch, `LATE` for events it reached behind their frame.
    if engine.recoveries > 0 {
        parts.push(format!(
            "RECOVERED {} · CANCELLED {}",
            engine.recoveries, engine.cancelled
        ));
    }
    if engine.late > 0 {
        parts.push(format!("LATE {}", engine.late));
    }
    if let Some(take) = s.takes.selected().and_then(|id| s.takes.take(id)) {
        let held: Vec<String> = take
            .notes()
            .iter()
            .filter(|note| !matches!(note.on().target, Target::Pad(_)))
            .map(|note| format!("{}ms", note.duration_nanos() / 1_000_000))
            .collect();
        if take.notes().is_empty() && s.live.takes.contains_key(&take.id()) {
            parts.insert(1, format!("T{} AUDIO ONLY", take.id().0));
        } else {
            parts.push(format!(
                "SEL T{}: {} NOTES{}",
                take.id().0,
                take.notes().len(),
                if held.is_empty() {
                    String::new()
                } else {
                    format!(" · HELD {}", held.join("/"))
                }
            ));
        }
    }
    if let Some(error) = &t.error {
        parts.push(error.clone());
    } else if let Some(notice) = &t.notice {
        parts.push(notice.clone());
    }
    parts.join(" · ")
}

fn pill(key: &str, label: &str, on: bool) -> El {
    el().key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .checked(on)
        .h(16.0)
        .px(6.0)
        .center()
        .radius(3.0)
        .fill(if on { ink("#5a2f2a") } else { ink("#1b251f") })
        .border(1.0, if on { ink("#ff8e7a") } else { ink("#3b4c42") })
        .child(text(label).font(TextStyle::new(9.5, 700.0)).color(if on {
            ink("#ffe1d8")
        } else {
            ink("#c0cbbf")
        }))
}

/// A compact, focusable tempo stepper. It is a button, not a text field, so
/// the printable pad trigger keys (`1234QWERASDFZXCV`) keep playing pads.
fn tempo_stepper(key: &str, glyph: &str, label: &str, a11y: String, steps: i64) -> El {
    el().key(key)
        .role("button")
        .label(label)
        .a11y_value(a11y)
        .focusable(true)
        .h(16.0)
        .px(5.0)
        .center()
        .radius(3.0)
        .fill(ink("#1b251f"))
        .border(1.0, ink("#3b4c42"))
        .child(
            text(glyph)
                .font(TextStyle::new(10.0, 700.0))
                .color(ink("#c0cbbf")),
        )
        .on_press(move |s: &mut State| tempo_step(s, steps))
}

/// The project tempo readout: `116 BPM`, or `116.5 BPM` when fractional.
fn bpm_display(s: &State) -> El {
    let value = format_bpm(s.takes.tempo());
    el().key("transport-bpm")
        .role("status")
        .label(format!("Tempo {value}"))
        .a11y_value(value.clone())
        .h(16.0)
        .px(6.0)
        .center()
        .radius(3.0)
        .fill(ink("#1b251f"))
        .border(1.0, ink("#3b4c42"))
        .child(
            text(value)
                .font(TextStyle::new(9.5, 700.0))
                .color(ink("#ffe1d8")),
        )
}

/// A dedicated visual beat/count-in reference driven by `position`, kept out
/// of the truncating `transport-status` caption. It shows the remaining
/// count-in (`COUNT-IN 4..1`) or the running `bar.beat` (`1.1..N.4`) next to
/// four step pips, and exposes the same reading to assistive technology.
fn beat_indicator(s: &State) -> El {
    let position = position(s, app_nanos(s));
    let (badge, label) = match position {
        Some((_, beat, true)) => (
            format!("COUNT-IN {beat}"),
            format!("Count-in beat {beat} of 4"),
        ),
        Some((bar, beat, false)) => (format!("{bar}.{beat}"), format!("Bar {bar} beat {beat}")),
        None => ("–".into(), "Transport stopped".into()),
    };
    let mut pips = row().gap(2.0).center_y();
    for step in 1..=4 {
        let lit = position.is_some_and(|(_, beat, _)| beat == step);
        pips = pips.child(el().w(5.0).h(5.0).radius(2.5).fill(if lit {
            ink("#ff8e7a")
        } else {
            ink("#3b4c42")
        }));
    }
    row()
        .key("transport-beat")
        .role("status")
        .label(&label)
        .a11y_value(badge.clone())
        .gap(4.0)
        .center_y()
        .child(pips)
        .child(
            text(badge)
                .font(TextStyle::new(9.5, 700.0))
                .color(ink("#c0cbbf")),
        )
}

/// The compact transport strip mounted above the pads.
pub fn strip(s: &State) -> El {
    let t = &s.transport;
    let recording = t.pass.is_some();
    let status = status(s);
    let mut strip = row()
        .key("transport")
        .role("toolbar")
        .label("Recording transport")
        .gap(4.0)
        .center_y()
        .grow(1.0)
        .min_w(0.0)
        .child(
            pill(
                "transport-record",
                if recording { "■ REC" } else { "● REC" },
                recording,
            )
            .role("switch")
            .help("Record one loop cycle from the next loop boundary · press again to stop")
            .on_press(record),
        )
        .child(
            pill(
                "transport-play",
                if t.playing() { "■ STOP" } else { "▶ PLAY" },
                t.playing(),
            )
            .role("switch")
            .on_press(play),
        )
        .child(
            pill(
                "transport-loop",
                &format!("LOOP {}", s.takes.loop_bars().bars()),
                false,
            )
            .help("Loop length in 4/4 bars (1, 2, 4, 8)")
            .on_press(cycle_loop),
        )
        .child(
            pill(
                "transport-mode",
                match t.options.mode {
                    PassMode::Overdub => "OVERDUB",
                    PassMode::Replace => "REPLACE",
                },
                t.options.mode == PassMode::Replace,
            )
            .role("switch")
            .on_press(toggle_mode),
        )
        .child(
            pill(
                "transport-count-in",
                match t.options.count_in {
                    CountIn::Off => "COUNT-IN OFF",
                    CountIn::OneBar => "COUNT-IN 1",
                },
                t.options.count_in == CountIn::OneBar,
            )
            .role("switch")
            .on_press(toggle_count_in),
        )
        .child(tempo_stepper(
            "transport-tempo-down",
            "−",
            "Slower tempo",
            format!("Decrease tempo from {}", format_bpm(s.takes.tempo())),
            -1,
        ))
        .child(bpm_display(s))
        .child(tempo_stepper(
            "transport-tempo-up",
            "+",
            "Faster tempo",
            format!("Increase tempo from {}", format_bpm(s.takes.tempo())),
            1,
        ))
        .child(beat_indicator(s));
    if recording {
        strip = strip.child(pill("transport-cancel", "DISCARD", false).on_press(cancel));
    }
    strip.child(
        caption(&status)
            .key("transport-status")
            .role("status")
            .label(&status)
            .min_w(0.0)
            .grow(1.0)
            .truncate()
            .color(if t.error.is_some() {
                ink("#ffad92")
            } else {
                ink("#c0cbbf")
            }),
    )
}

/// Startup scenes for the real binary (see `tests/headless.rs`).
pub fn scene_midi(s: &mut State) {
    // ch 2 / note 40 → pad 4 one-shot; ch 1 / note 60 → held instrument 1.
    let mappings = r#"{"version":1,"mappings":[
        {"type":"note","channel":1,"pitch":40,"target":{"type":"one_shot","pad":4}},
        {"type":"note","channel":0,"pitch":60,"target":{"type":"held","instrument":"1"}}
    ]}"#;
    if let Ok(bars) = brownnote_native::performance::LoopBars::try_from(1) {
        let _ = s.takes.set_loop_bars(bars);
    }
    let midi = s.midi.clone();
    super::midi::fixture(
        &midi,
        SourceId(4242),
        mappings,
        &[
            (0, &[0x90, 60, 100]),
            (100_000, &[0x90, 60, 90]),
            (200_000, &[0x91, 40, 1]),
            (215_000, &[0x91, 40, 127]),
            (500_000, &[0x80, 60, 0]),
            (900_000, &[0x80, 60, 0]),
        ],
    );
    record(s);
}
