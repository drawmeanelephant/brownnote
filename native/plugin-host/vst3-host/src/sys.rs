//! The VST3 names this crate uses, in one place.
//!
//! The generated bindings keep a C++ enum class's values in a nested module
//! (`Steinberg::Vst::ControllerNumbers_`) and an interface's nested types in
//! another (`Steinberg::Vst::IAttributeList_`). This module flattens the ones
//! the host uses, so no other file spells those paths.
#![allow(unused_imports)]

pub use vst3::Steinberg::Linux::{
    FileDescriptor, IEventHandler, IRunLoop, IRunLoopTrait, ITimerHandler, TimerInterval,
};
pub use vst3::Steinberg::Vst::BusDirections_::{kInput, kOutput};
pub use vst3::Steinberg::Vst::BusInfo_::BusFlags_::kDefaultActive;
pub use vst3::Steinberg::Vst::ControllerNumbers_::{
    kAfterTouch, kCtrlAllNotesOff, kCtrlAllSoundsOff, kCtrlModWheel, kCtrlPolyPressure,
    kCtrlProgramChange, kCtrlSustainOnOff, kPitchBend,
};
pub use vst3::Steinberg::Vst::Event_::EventTypes_::{
    kDataEvent, kNoteOffEvent, kNoteOnEvent, kPolyPressureEvent,
};
pub use vst3::Steinberg::Vst::IAttributeList_::AttrID;
pub use vst3::Steinberg::Vst::MediaTypes_::{kAudio, kEvent};
pub use vst3::Steinberg::Vst::ParameterInfo_::ParameterFlags_::{
    kCanAutomate, kIsBypass, kIsHidden, kIsList, kIsProgramChange, kIsReadOnly,
};
pub use vst3::Steinberg::Vst::ProcessContext_::StatesAndFlags_::{
    kContTimeValid, kPlaying, kProjectTimeMusicValid, kTempoValid, kTimeSigValid,
};
pub use vst3::Steinberg::Vst::ProcessModes_::{kOffline, kPrefetch, kRealtime};
pub use vst3::Steinberg::Vst::RestartFlags_::{
    kLatencyChanged, kMidiCCAssignmentChanged, kParamTitlesChanged, kParamValuesChanged,
    kReloadComponent,
};
pub use vst3::Steinberg::Vst::SymbolicSampleSizes_::{kSample32, kSample64};
pub use vst3::Steinberg::Vst::*;
pub use vst3::Steinberg::*;
