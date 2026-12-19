//! The lifetime of one VST3 processor in the disposable helper.
use crate::{
    bundle,
    com::*,
    factory::{Factory, Kind},
    sys::*,
};
use brownnote_plugin_host::{
    clap::InputEvent,
    protocol::{Open, ParamInfo, Plugin, PluginInfo},
};
use std::{collections::BTreeMap, path::Path, ptr, sync::Arc};
use vst3::{ComPtr, ComRef, ComWrapper, Interface};

pub type Result<T> = std::result::Result<T, &'static str>;

fn create<T: Interface>(factory: &Factory, id: &TUID) -> Result<ComPtr<T>> {
    let mut object = ptr::null_mut();
    // SAFETY: Factory keeps its module loaded; the requested IID identifies T.
    unsafe {
        let f = ComRef::from_raw_unchecked(factory.as_ptr());
        if f.createInstance(id.as_ptr().cast(), T::IID.as_ptr().cast(), &mut object) != kResultTrue
        {
            return Err("init-failed");
        }
        ComPtr::from_raw(object.cast()).ok_or("init-failed")
    }
}

pub struct Session {
    pub controller: Option<ComPtr<IEditController>>,
    component: ComPtr<IComponent>,
    processor: ComPtr<IAudioProcessor>,
    separate: bool,
    active: bool,
    processing: bool,
    state: Arc<HostState>,
    _host: ComWrapper<HostApplication>,
    _handler: ComWrapper<ComponentHandler>,
    _factory: Factory,
    pub info: PluginInfo,
    channels: usize,
    inputs: usize,
    outputs: usize,
    setup: ProcessSetup,
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: same main thread that initialized each interface, in reverse order.
        unsafe {
            if self.processing {
                self.processor.setProcessing(0);
            }
            if self.active {
                self.component.setActive(0);
            }
            if let Some(c) = &self.controller {
                c.setComponentHandler(ptr::null_mut());
                if self.separate {
                    if let (Some(a), Some(b)) = (
                        self.component.cast::<IConnectionPoint>(),
                        c.cast::<IConnectionPoint>(),
                    ) {
                        a.disconnect(b.as_ptr());
                        b.disconnect(a.as_ptr());
                    }
                    c.terminate();
                }
            }
            self.component.terminate();
        }
    }
}
impl Session {
    pub fn open(o: &Open, state: Option<Vec<u8>>, live: bool) -> Result<Self> {
        if o.protocol != 1
            || o.backend != "vst3"
            || !(1..=2).contains(&o.channels)
            || !(1..=65536).contains(&o.max_block_frames)
            || !(8000..=384000).contains(&o.rate)
        {
            return Err("unsupported");
        }
        let resolved = bundle::resolve(Path::new(&o.location)).map_err(|e| e.code())?;
        let factory = Factory::open(&resolved).map_err(|e| e.code())?;
        let kind = if live { Kind::Instrument } else { Kind::Effect };
        let class = factory
            .classes()
            .iter()
            .find(|c| c.kind == kind && (o.plugin_id.is_empty() || o.plugin_id == c.id))
            .ok_or("unknown-plugin-id")?;
        let mut cid = [0; 16];
        for (n, b) in cid.iter_mut().enumerate() {
            *b = u8::from_str_radix(&class.id[n * 2..n * 2 + 2], 16)
                .map_err(|_| "unknown-plugin-id")? as i8;
        }
        let component = create::<IComponent>(&factory, &cid)?;
        let processor = component.cast::<IAudioProcessor>().ok_or("unsupported")?;
        let host = ComWrapper::new(HostApplication);
        let context = host
            .as_com_ref::<IHostApplication>()
            .ok_or("init-failed")?
            .as_ptr()
            .cast();
        let shared = Arc::new(HostState::default());
        let handler = ComWrapper::new(ComponentHandler {
            state: shared.clone(),
        });
        let info = PluginInfo {
            protocol: 1,
            name: class.name.clone(),
            plugin: Plugin {
                backend: "vst3",
                id: class.id.clone(),
                artifact: factory.artifact().into(),
                abi: "vst3".into(),
                version: class.version.clone(),
            },
            latency_frames: 0,
            tail_frames: None,
            params: Vec::new(),
        };
        // SAFETY: host context lives at least until component termination.
        if unsafe { component.initialize(context) } != kResultTrue {
            return Err("init-failed");
        }
        let mut s = Self {
            component,
            processor,
            controller: None,
            separate: false,
            active: false,
            processing: false,
            state: shared,
            _host: host,
            _handler: handler,
            _factory: factory,
            info,
            channels: o.channels as usize,
            inputs: 0,
            outputs: 0,

            setup: ProcessSetup {
                processMode: if live { kRealtime } else { kOffline } as i32,
                symbolicSampleSize: kSample32 as i32,
                maxSamplesPerBlock: o.max_block_frames as i32,
                sampleRate: o.rate.into(),
            },
        };
        s.connect()?;
        if let Some(blob) = state {
            s.restore(&blob)?;
        }
        s.parameters(o)?;
        s.refresh()?;
        s.activate(live)?;
        // Initialization and preset restoration precede user edits.
        s.state.take_dirty();
        Ok(s)
    }

    fn connect(&mut self) -> Result<()> {
        let mut cid = [0; 16];
        // SAFETY: pointers are owned by the session and disconnected before termination.
        unsafe {
            self.controller = self.component.cast::<IEditController>();
            if self.controller.is_none()
                && self.component.getControllerClassId(&mut cid) == kResultTrue
            {
                let c = create::<IEditController>(&self._factory, &cid)?;
                let host = self
                    ._host
                    .as_com_ref::<IHostApplication>()
                    .ok_or("init-failed")?;
                if c.initialize(host.as_ptr().cast()) != kResultTrue {
                    return Err("init-failed");
                }
                self.separate = true;
                if let (Some(a), Some(b)) = (
                    self.component.cast::<IConnectionPoint>(),
                    c.cast::<IConnectionPoint>(),
                ) {
                    a.connect(b.as_ptr());
                    b.connect(a.as_ptr());
                }
                self.controller = Some(c);
            }
            if let Some(c) = &self.controller {
                c.setComponentHandler(
                    self._handler
                        .as_com_ref::<IComponentHandler>()
                        .ok_or("init-failed")?
                        .as_ptr(),
                );
                let stream = ByteStream::writing();
                if self.component.getState(stream_ptr(&stream)) == kResultTrue {
                    let data = stream.written().ok_or("state-rejected")?;
                    c.setComponentState(stream_ptr(&ByteStream::reading(data)));
                }
            }
        }
        Ok(())
    }

    fn parameters(&mut self, o: &Open) -> Result<()> {
        if let Some(c) = &self.controller {
            // SAFETY: initialized controller and zeroable ABI record.
            unsafe {
                for i in 0..c.getParameterCount().clamp(0, 65536) {
                    let mut p: ParameterInfo = std::mem::zeroed();
                    if c.getParameterInfo(i, &mut p) == kResultTrue
                        && p.flags & (kIsHidden | kIsReadOnly) == 0
                        && p.defaultNormalizedValue.is_finite()
                        && !fixed16(&p.title).starts_with("MIDI CC ")
                    {
                        self.info.params.push(ParamInfo {
                            id: p.id,
                            name: fixed16(&p.title),
                            min: 0.,
                            max: 1.,
                            default: p.defaultNormalizedValue.clamp(0., 1.),
                            stepped: p.stepCount == 1,
                        });
                    }
                }
            }
            self.info.params.sort_by_key(|p| p.id);
        }
        for p in &o.params {
            self.edit(p.id, p.value)?;
            self.state.automate(p.id, p.value);
        }
        Ok(())
    }

    pub fn edit(&self, id: u32, value: f64) -> Result<()> {
        if !(0.0..=1.0).contains(&value)
            || self
                .info
                .params
                .binary_search_by_key(&id, |p| p.id)
                .is_err()
        {
            return Err("param-rejected");
        }
        let c = self.controller.as_ref().ok_or("param-rejected")?;
        // SAFETY: value and ID checked above.
        unsafe {
            c.setParamNormalized(id, value);
        }
        self.state.record(id, value);
        Ok(())
    }

    fn bus(&self, dir: i32) -> Result<usize> {
        // SAFETY: plain writable descriptor, main bus only.
        unsafe {
            let mut b: BusInfo = std::mem::zeroed();
            if self.component.getBusInfo(kAudio as i32, dir, 0, &mut b) != kResultTrue
                || !(1..=2).contains(&b.channelCount)
                || self.component.activateBus(kAudio as i32, dir, 0, 1) != kResultTrue
            {
                return Err("unsupported");
            }
            Ok(b.channelCount as usize)
        }
    }
    fn activate(&mut self, live: bool) -> Result<()> {
        // SAFETY: component initialized and inactive, buses configured before activation.
        unsafe {
            if self.processor.canProcessSampleSize(kSample32 as i32) != kResultTrue {
                return Err("unsupported");
            }
            if live
                && (self.component.getBusCount(kEvent as i32, kInput as i32) < 1
                    || self
                        .component
                        .activateBus(kEvent as i32, kInput as i32, 0, 1)
                        != kResultTrue)
            {
                return Err("unsupported");
            }
            if !live {
                self.inputs = self.bus(kInput as i32)?;
            }
            self.outputs = self.bus(kOutput as i32)?;
            if self.processor.setupProcessing(&mut self.setup) != kResultTrue
                || self.component.setActive(1) != kResultTrue
            {
                return Err("activate-failed");
            }
            self.active = true;
            self.info.latency_frames = self.processor.getLatencySamples();
            let tail = self.processor.getTailSamples();
            self.info.tail_frames = (tail != u32::MAX).then_some(tail);
            if self.processor.setProcessing(1) != kResultTrue {
                return Err("activate-failed");
            }
            self.processing = true;
        }
        Ok(())
    }
    pub fn save(&self) -> Result<Option<Vec<u8>>> {
        let a = ByteStream::writing();
        let b = ByteStream::writing();
        // SAFETY: streams live through the synchronous state calls.
        unsafe {
            if self.component.getState(stream_ptr(&a)) != kResultTrue {
                return Ok(None);
            }
            let mut blob = b"BNV3\x01\x00".to_vec();
            let component = a.written().ok_or("state-rejected")?;
            let controller = if let Some(c) = &self.controller
                && c.getState(stream_ptr(&b)) == kResultTrue
            {
                b.written().ok_or("state-rejected")?
            } else {
                vec![]
            };
            for data in [component, controller] {
                blob.extend_from_slice(&(data.len() as u32).to_le_bytes());
                blob.extend(data);
            }
            if blob.len() > MAX_STREAM_BYTES {
                return Err("state-rejected");
            }
            Ok(Some(blob))
        }
    }
    fn restore(&self, blob: &[u8]) -> Result<()> {
        let (a, b) = parse_state(blob).ok_or("state-rejected")?;
        // SAFETY: each call has an independent stream, rewound to byte zero.
        unsafe {
            if self
                .component
                .setState(stream_ptr(&ByteStream::reading(a.to_vec())))
                != kResultTrue
            {
                return Err("state-rejected");
            }
            if let Some(c) = &self.controller {
                c.setComponentState(stream_ptr(&ByteStream::reading(a.to_vec())));
                if !b.is_empty()
                    && c.setState(stream_ptr(&ByteStream::reading(b.to_vec()))) != kResultTrue
                {
                    return Err("state-rejected");
                }
            } else if !b.is_empty() {
                return Err("state-rejected");
            }
        }
        Ok(())
    }
    pub fn refresh(&self) -> Result<()> {
        if let Some(c) = &self.controller {
            for p in &self.info.params {
                // SAFETY: known parameter, initialized controller on main.
                let value = unsafe { c.getParamNormalized(p.id) };
                if !(0.0..=1.0).contains(&value) {
                    return Err("param-rejected");
                }
                self.state.record(p.id, value);
            }
        }
        Ok(())
    }

    pub fn audio(&self) -> Audio<'_> {
        Audio {
            processor: &self.processor,
            state: &self.state,
            channels: self.channels,
            inputs: self.inputs,
            outputs: self.outputs,
            setup: self.setup,
            clock: 0,
        }
    }
}

/// Only processing and block-local data cross to the protocol thread.
/// The session is retained on the main thread until that thread exits.
pub struct Audio<'a> {
    processor: &'a ComPtr<IAudioProcessor>,
    state: &'a HostState,
    channels: usize,
    inputs: usize,
    outputs: usize,
    setup: ProcessSetup,
    clock: i64,
}
impl Audio<'_> {
    pub fn take_dirty(&self) -> bool {
        self.state.take_dirty()
    }

    /// Read the last known values without requiring an AppKit round-trip.
    pub fn query(&self) -> Result<Vec<u8>> {
        serde_json::to_vec(&self.state.snapshot()).map_err(|_| "param-rejected")
    }

    pub fn process(
        &mut self,
        n: u32,
        events: Vec<InputEvent>,
        samples: &[f32],
    ) -> Result<Vec<f32>> {
        if n == 0 || n > self.setup.maxSamplesPerBlock as u32 {
            return Err("process-failed");
        }
        let mut points: BTreeMap<u32, Vec<(i32, f64)>> = BTreeMap::new();
        for (id, v) in self.state.take_pending() {
            points.entry(id).or_default().push((0, v));
        }
        let mut notes = Vec::new();
        for e in events {
            match e {
                InputEvent::Param { time, id, value } if time < n => {
                    if !(0.0..=1.0).contains(&value) {
                        return Err("param-rejected");
                    }
                    points.entry(id).or_default().push((time as i32, value));
                }
                InputEvent::NoteOn {
                    time,
                    note_id,
                    channel,
                    key,
                    velocity,
                } if valid_note(n, time, channel, key, velocity) => notes.push(event(
                    kNoteOnEvent as u16,
                    time as i32,
                    Event__type0 {
                        noteOn: NoteOnEvent {
                            channel,
                            pitch: key,
                            velocity: velocity as f32,
                            noteId: note_id,
                            length: 0,
                            tuning: 0.,
                        },
                    },
                )),
                InputEvent::NoteOff {
                    time,
                    note_id,
                    channel,
                    key,
                    velocity,
                } if valid_note(n, time, channel, key, velocity) => notes.push(event(
                    kNoteOffEvent as u16,
                    time as i32,
                    Event__type0 {
                        noteOff: NoteOffEvent {
                            channel,
                            pitch: key,
                            velocity: velocity as f32,
                            noteId: note_id,
                            tuning: 0.,
                        },
                    },
                )),
                _ => return Err("process-failed"),
            }
        }
        let queues: Vec<_> = points
            .iter()
            .map(|(&id, values)| ParamQueue::new(id, values))
            .collect();
        let mut params = InputParams::new(&queues, queues.len());
        let mut list = InputEvents::new(&notes);
        let frames = n as usize;
        let mut input = vec![vec![0.; frames]; self.inputs];
        if self.inputs > 0 {
            if samples.len() != self.channels * frames || samples.iter().any(|x| !x.is_finite()) {
                return Err("process-failed");
            }
            for (i, frame) in samples.chunks_exact(self.channels).enumerate() {
                for (c, row) in input.iter_mut().enumerate() {
                    row[i] = if self.inputs == 1 && self.channels == 2 {
                        0.5 * (frame[0] + frame[1])
                    } else {
                        frame[c % self.channels]
                    };
                }
            }
        }
        let mut output = vec![vec![0f32; frames]; self.outputs];
        let mut in_ptrs: Vec<_> = input.iter_mut().map(Vec::as_mut_ptr).collect();
        let mut out_ptrs: Vec<_> = output.iter_mut().map(Vec::as_mut_ptr).collect();
        let mut ins = audio_bus(&mut in_ptrs);
        let mut outs = audio_bus(&mut out_ptrs);
        // SAFETY: all-zero is valid for this C record, flags mark unused fields.
        let mut context: ProcessContext = unsafe { std::mem::zeroed() };
        context.sampleRate = self.setup.sampleRate;
        context.projectTimeSamples = self.clock;
        let mut data = ProcessData {
            processMode: self.setup.processMode,
            symbolicSampleSize: kSample32 as i32,
            numSamples: n as i32,
            numInputs: i32::from(self.inputs != 0),
            numOutputs: 1,
            inputs: if self.inputs != 0 {
                &mut ins
            } else {
                ptr::null_mut()
            },
            outputs: &mut outs,
            inputParameterChanges: ptr::from_mut(&mut params).cast(),
            outputParameterChanges: ptr::null_mut(),
            inputEvents: ptr::from_mut(&mut list).cast(),
            outputEvents: ptr::null_mut(),
            processContext: &mut context,
        };
        // SAFETY: channel planes, event and parameter views stay live for this call.
        if unsafe { self.processor.process(&mut data) } != kResultTrue {
            return Err("process-failed");
        }
        self.clock += i64::from(n);
        let mut out = Vec::with_capacity(frames * self.channels);
        for (i, _) in output[0].iter().enumerate() {
            for c in 0..self.channels {
                let x = if self.channels == 1 && self.outputs == 2 {
                    0.5 * (output[0][i] + output[1][i])
                } else {
                    output[c % self.outputs][i]
                };
                if !x.is_finite() {
                    return Err("process-failed");
                }
                out.push(x)
            }
        }
        Ok(out)
    }
}
fn valid_note(n: u32, t: u32, c: i16, k: i16, v: f64) -> bool {
    t < n && (0..16).contains(&c) && (0..128).contains(&k) && (0.0..=1.0).contains(&v)
}
fn audio_bus(channels: &mut [*mut f32]) -> AudioBusBuffers {
    AudioBusBuffers {
        numChannels: channels.len() as i32,
        silenceFlags: 0,
        __field0: AudioBusBuffers__type0 {
            channelBuffers32: channels.as_mut_ptr(),
        },
    }
}
fn parse_state(blob: &[u8]) -> Option<(&[u8], &[u8])> {
    fn field(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
        let (len, rest) = bytes.split_first_chunk::<4>()?;
        rest.split_at_checked(u32::from_le_bytes(*len) as usize)
    }
    if blob.len() > MAX_STREAM_BYTES {
        return None;
    }
    let (a, rest) = field(blob.strip_prefix(b"BNV3\x01\x00")?)?;
    let (b, rest) = field(rest)?;
    rest.is_empty().then_some((a, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_requires_complete_versioned_component_and_controller_streams() {
        let blob = b"BNV3\x01\0\x02\0\0\0ab\x01\0\0\0c";
        assert_eq!(parse_state(blob), Some((&b"ab"[..], &b"c"[..])));
        for cut in 0..blob.len() {
            assert!(parse_state(&blob[..cut]).is_none());
        }
        let mut unknown = blob.to_vec();
        unknown[4] = 2;
        assert!(parse_state(&unknown).is_none());
        assert!(parse_state(&[&blob[..], b"d"].concat()).is_none());
        assert!(parse_state(b"BNV3\x01\0\xff\xff\xff\xff").is_none());
    }

    #[test]
    fn editor_gesture_updates_the_snapshot_and_coalesces_pending_values() {
        let state = HostState::default();
        state.record(4, 0.2);
        state.automate(4, 0.4);
        state.automate(4, 0.6);
        assert_eq!(
            state.snapshot(),
            vec![serde_json::json!({"id":4,"value":0.6})]
        );
        assert_eq!(state.take_pending(), vec![(4, 0.6)]);
        assert!(state.take_pending().is_empty());
    }

    #[test]
    fn notes_are_bounded_to_the_current_block_and_midi_ranges() {
        assert!(valid_note(128, 127, 15, 127, 1.0));
        assert!(!valid_note(128, 128, 0, 60, 1.0));
        assert!(!valid_note(128, 0, -1, 60, 1.0));
        assert!(!valid_note(128, 0, 0, 128, 1.0));
        assert!(!valid_note(128, 0, 0, 60, f64::NAN));
    }
}
