//! Objects the plugin calls on the host. Every method here is entered from
//! plugin code, on whatever thread the plugin chooses, so nothing in this
//! module trusts an argument and everything shared is behind a mutex.
//!
//! Long-lived objects ([`HostApplication`], [`ComponentHandler`], the
//! streams, the frame) are reference-counted through `ComWrapper`. The
//! per-block input objects ([`InputEvents`], [`InputParams`]) carry a static
//! vtable and live exactly as long as one `process` call, so their reference
//! counting is a no-op.
use crate::sys::*;
use std::{
    ffi::{CStr, CString, c_void},
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicPtr, Ordering},
    },
};
use vst3::{Class, ComPtr, ComWrapper, Interface};

/// What the helper calls itself when a plugin asks the host's name.
pub const HOST_NAME: &str = "Brownnote";
/// Largest state this host will write or hand to a plugin, per stream.
pub const MAX_STREAM_BYTES: usize = 16 << 20;
/// Attribute identifiers a plugin may set in one list.
const MAX_ATTRIBUTES: usize = 256;
/// Longest attribute identifier accepted from a plugin.
const MAX_ATTR_ID: usize = 256;
/// Largest binary attribute accepted from a plugin.
const MAX_ATTRIBUTE_BYTES: usize = 1 << 20;
/// Notices a plugin may queue before the oldest are dropped.
const MAX_NOTICES: usize = 4096;
/// Two values this close are the same value echoed back.
const ECHO_EPSILON: f64 = 1e-9;
/// Largest view edge the host will give a plugin, in pixels.
pub const MAX_VIEW_EDGE: i32 = 16_384;

/// A lock that keeps working after another thread panicked while holding it:
/// a poisoned queue is still the only record of what the plugin asked for.
macro_rules! locked {
    ($mutex:expr) => {
        $mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    };
}

/// Writes `text` into a caller-owned UTF-16 `String128`, NUL-terminated.
fn set_string128(text: &str, out: *mut String128) -> tresult {
    if out.is_null() {
        return kInvalidArgument;
    }
    // SAFETY: a `String128` out-parameter is writable for its 128 units.
    let slots = unsafe { &mut *out };
    let mut units = text.encode_utf16();
    for slot in slots.iter_mut() {
        *slot = units.next().unwrap_or(0);
    }
    kResultTrue
}

/// A NUL-terminated 8-bit fixed field, as text.
pub fn fixed8(bytes: &[int8]) -> String {
    let raw: Vec<u8> = bytes
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&raw).into_owned()
}

/// A NUL-terminated UTF-16 fixed field, as text.
pub fn fixed16(units: &[char16]) -> String {
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}

/// A class ID as Steinberg's `moduleinfo.json` writes it.
pub fn class_id(cid: &TUID) -> String {
    cid.iter().map(|&b| format!("{:02X}", b as u8)).collect()
}

/// A value an `IAttributeList` holds.
#[derive(Clone, Debug, PartialEq)]
pub enum AttrValue {
    Int(i64),
    Float(f64),
    String(String),
    Binary(Vec<u8>),
}

#[derive(Default)]
struct Attributes {
    values: Mutex<Vec<(String, AttrValue)>>,
}

fn attr_key(id: AttrID) -> Option<String> {
    if id.is_null() {
        return None;
    }
    // SAFETY: an `AttrID` is a NUL-terminated string, read only to that NUL
    // and accepted only within a bound.
    let bytes = unsafe { CStr::from_ptr(id) }.to_bytes();
    (bytes.len() <= MAX_ATTR_ID).then(|| String::from_utf8_lossy(bytes).into_owned())
}

impl Attributes {
    fn set(&self, id: AttrID, value: AttrValue) -> tresult {
        let Some(key) = attr_key(id) else {
            return kInvalidArgument;
        };
        let mut values = locked!(self.values);
        match values.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = value,
            None => {
                if values.len() >= MAX_ATTRIBUTES {
                    return kResultFalse;
                }
                values.push((key, value));
            }
        }
        kResultTrue
    }

    fn get(&self, id: AttrID) -> Option<AttrValue> {
        let key = attr_key(id)?;
        locked!(self.values)
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.clone())
    }

    fn set_string(&self, id: AttrID, string: *const TChar) -> tresult {
        if string.is_null() {
            return kInvalidArgument;
        }
        let mut units = Vec::new();
        let mut at = string;
        loop {
            // SAFETY: a UTF-16 string parameter is NUL-terminated; one unit
            // is read at a time and never past its NUL, within a bound.
            let unit = unsafe { at.read() };
            if unit == 0 {
                break;
            }
            if units.len() >= MAX_ATTR_ID {
                return kResultFalse;
            }
            units.push(unit);
            at = unsafe { at.add(1) };
        }
        self.set(id, AttrValue::String(String::from_utf16_lossy(&units)))
    }

    fn get_string(&self, id: AttrID, string: *mut TChar, size_in_bytes: uint32) -> tresult {
        let Some(AttrValue::String(found)) = self.get(id) else {
            return kResultFalse;
        };
        if string.is_null() || size_in_bytes < 2 {
            return kInvalidArgument;
        }
        let room = (size_in_bytes / 2) as usize - 1;
        // SAFETY: the caller owns `size_in_bytes` writable bytes at `string`.
        let out = unsafe { std::slice::from_raw_parts_mut(string, room + 1) };
        for (slot, unit) in out
            .iter_mut()
            .zip(found.encode_utf16().take(room).chain([0]))
        {
            *slot = unit;
        }
        kResultTrue
    }

    fn set_binary(&self, id: AttrID, data: *const c_void, size_in_bytes: uint32) -> tresult {
        if data.is_null() || size_in_bytes as usize > MAX_ATTRIBUTE_BYTES {
            return kInvalidArgument;
        }
        // SAFETY: the caller guarantees `size_in_bytes` readable bytes.
        let bytes =
            unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size_in_bytes as usize) };
        self.set(id, AttrValue::Binary(bytes.to_vec()))
    }

    fn get_binary(
        &self,
        id: AttrID,
        data: *mut *const c_void,
        size_in_bytes: *mut uint32,
    ) -> tresult {
        let Some(key) = attr_key(id) else {
            return kInvalidArgument;
        };
        // Return the list-owned bytes, valid until this entry is replaced.
        let values = locked!(self.values);
        let Some((_, AttrValue::Binary(found))) = values.iter().find(|(k, _)| *k == key) else {
            return kResultFalse;
        };
        if data.is_null() || size_in_bytes.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: two writable out-parameters.
        unsafe {
            data.write(found.as_ptr().cast());
            size_in_bytes.write(found.len() as u32);
        }
        kResultTrue
    }
}

/// The eight `IAttributeList` methods, over a field named `attributes`.
macro_rules! attribute_list {
    ($type:ty) => {
        impl IAttributeListTrait for $type {
            unsafe fn setInt(&self, id: AttrID, value: int64) -> tresult {
                self.attributes.set(id, AttrValue::Int(value))
            }
            unsafe fn getInt(&self, id: AttrID, value: *mut int64) -> tresult {
                match self.attributes.get(id) {
                    Some(AttrValue::Int(found)) if !value.is_null() => {
                        // SAFETY: the out-parameter is writable for an `int64`.
                        unsafe { value.write(found) };
                        kResultTrue
                    }
                    _ => kResultFalse,
                }
            }
            unsafe fn setFloat(&self, id: AttrID, value: f64) -> tresult {
                self.attributes.set(id, AttrValue::Float(value))
            }
            unsafe fn getFloat(&self, id: AttrID, value: *mut f64) -> tresult {
                match self.attributes.get(id) {
                    Some(AttrValue::Float(found)) if !value.is_null() => {
                        // SAFETY: the out-parameter is writable for an `f64`.
                        unsafe { value.write(found) };
                        kResultTrue
                    }
                    _ => kResultFalse,
                }
            }
            unsafe fn setString(&self, id: AttrID, string: *const TChar) -> tresult {
                self.attributes.set_string(id, string)
            }
            unsafe fn getString(
                &self,
                id: AttrID,
                string: *mut TChar,
                size_in_bytes: uint32,
            ) -> tresult {
                self.attributes.get_string(id, string, size_in_bytes)
            }
            unsafe fn setBinary(
                &self,
                id: AttrID,
                data: *const c_void,
                size_in_bytes: uint32,
            ) -> tresult {
                self.attributes.set_binary(id, data, size_in_bytes)
            }
            unsafe fn getBinary(
                &self,
                id: AttrID,
                data: *mut *const c_void,
                size_in_bytes: *mut uint32,
            ) -> tresult {
                self.attributes.get_binary(id, data, size_in_bytes)
            }
        }
    };
}

/// A standalone `IAttributeList`, for `IHostApplication::createInstance`.
pub struct AttributeList {
    attributes: Attributes,
}

attribute_list!(AttributeList);

impl Class for AttributeList {
    type Interfaces = (IAttributeList,);
}

/// `IHostApplication`: the host's name and its small factory, through which
/// SDK-built plugins create messages and attribute lists.
pub struct HostApplication;

impl Class for HostApplication {
    type Interfaces = (IHostApplication,);
}

impl IHostApplicationTrait for HostApplication {
    unsafe fn getName(&self, name: *mut String128) -> tresult {
        set_string128(HOST_NAME, name)
    }

    unsafe fn createInstance(
        &self,
        cid: *mut TUID,
        _iid: *mut TUID,
        obj: *mut *mut c_void,
    ) -> tresult {
        if cid.is_null() || obj.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: a class ID is 16 readable bytes and `obj` one pointer out.
        let (cid, out) = unsafe { (*cid, &mut *obj) };
        *out = ptr::null_mut();
        let made = if cid == IMessage_iid {
            new_message().map(ComPtr::into_raw).map(|p| p.cast())
        } else if cid == IAttributeList_iid {
            Some(
                ComWrapper::new(AttributeList {
                    attributes: Attributes::default(),
                })
                .to_com_ptr::<IAttributeList>()
                .map(ComPtr::into_raw)
                .unwrap_or_else(attribute_list_in_class)
                .cast(),
            )
        } else {
            None
        };
        match made {
            Some(pointer) => {
                *out = pointer;
                kResultTrue
            }
            None => kResultFalse,
        }
    }
}

// `to_com_ptr` answers `None` only for an interface outside the class's own
// list, which is fixed at compile time.
fn attribute_list_in_class() -> *mut IAttributeList {
    unreachable!("IAttributeList is in the class's own interface list")
}

/// A host-made `IMessage`, which is also its own attribute list.
pub struct Message {
    id: Mutex<CString>,
    attributes: Attributes,
    /// This object's `IAttributeList` interface, for `getAttributes`.
    self_ptr: AtomicPtr<IAttributeList>,
}

attribute_list!(Message);

impl Class for Message {
    type Interfaces = (IMessage, IAttributeList);
}

impl IMessageTrait for Message {
    unsafe fn getMessageID(&self) -> FIDString {
        // The pointer stays valid after the guard drops: the string lives in
        // the mutex and is only replaced, never freed, before the message.
        match self.id.try_lock() {
            Ok(id) => id.as_ptr(),
            Err(_) => ptr::null(),
        }
    }

    unsafe fn setMessageID(&self, id: FIDString) {
        if id.is_null() {
            return;
        }
        // SAFETY: a `FIDString` is NUL-terminated, read only to that NUL.
        let copied = unsafe { CStr::from_ptr(id) }.to_string_lossy().into_owned();
        if let Ok(mut slot) = self.id.try_lock()
            && let Ok(made) = CString::new(copied)
        {
            *slot = made;
        }
    }

    unsafe fn getAttributes(&self) -> *mut IAttributeList {
        self.self_ptr.load(Ordering::Acquire)
    }
}

/// An empty message the host may fill in and send through
/// `IConnectionPoint::notify`. `None` cannot happen: `IMessage` is in the
/// class's own interface list.
pub fn new_message() -> Option<ComPtr<IMessage>> {
    let wrapper = ComWrapper::new(Message {
        id: Mutex::new(CString::default()),
        attributes: Attributes::default(),
        self_ptr: AtomicPtr::new(ptr::null_mut()),
    });
    let list = wrapper.to_com_ptr::<IAttributeList>()?;
    wrapper.self_ptr.store(list.as_ptr(), Ordering::Release);
    wrapper.to_com_ptr::<IMessage>()
}

/// What a plugin told the host since the app last asked.
#[derive(Clone, Debug, PartialEq)]
pub enum Notice {
    /// The plugin changed one of its own parameters: its editor, a mapped
    /// MIDI controller, a program change.
    Param { id: u32, value: f64 },
    /// `IComponentHandler::restartComponent` with these flags.
    Restart(i32),
    /// `IComponentHandler2::setDirty`.
    Dirty(bool),
    /// The plugin's view asked to be this size, in pixels.
    Resize { width: i32, height: i32 },
    /// `IComponentHandler2::requestOpenEditor`.
    OpenEditor,
}

/// State every host object shares with the session.
#[derive(Default)]
pub struct HostState {
    /// Parameter values the component must receive in its next `process`.
    pending: Mutex<Vec<(ParamID, ParamValue)>>,
    values: Mutex<std::collections::BTreeMap<ParamID, ParamValue>>,
    /// Values the host is pushing into the controller, so the plugin's own
    /// `performEdit` echo of them is recognised and not queued twice.
    host_edits: Mutex<Vec<(ParamID, ParamValue)>>,
    dirty: AtomicBool,
    notices: Mutex<Vec<Notice>>,
}

impl HostState {
    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }

    fn push(&self, notice: Notice) {
        let mut notices = locked!(self.notices);
        if notices.len() >= MAX_NOTICES {
            notices.remove(0);
        }
        notices.push(notice);
    }

    /// Queue a value for the component's next `process`, from automation.
    pub fn automate(&self, id: ParamID, value: ParamValue) {
        let mut pending = locked!(self.pending);
        if let Some(p) = pending.iter_mut().find(|p| p.0 == id) {
            p.1 = value;
        } else if pending.len() < MAX_NOTICES {
            pending.push((id, value));
        }
        if let Some(v) = locked!(self.values).get_mut(&id) {
            *v = value;
        }
    }

    pub(crate) fn record(&self, id: ParamID, value: ParamValue) {
        locked!(self.values).insert(id, value);
    }

    pub(crate) fn snapshot(&self) -> Vec<serde_json::Value> {
        let values = locked!(self.values).clone();
        values
            .into_iter()
            .map(|(id, value)| serde_json::json!({"id":id,"value":value}))
            .collect()
    }

    /// Queue a value the host is setting on the controller right now.
    pub fn host_edit(&self, id: ParamID, value: ParamValue) {
        locked!(self.host_edits).push((id, value));
        self.automate(id, value);
    }

    /// Take what the next `process` must deliver.
    pub fn take_pending(&self) -> Vec<(ParamID, ParamValue)> {
        std::mem::take(&mut *locked!(self.pending))
    }

    /// Take the plugin's notices, oldest first.
    pub fn take_notices(&self) -> Vec<Notice> {
        std::mem::take(&mut *locked!(self.notices))
    }

    /// Whether this value is the plugin echoing a host edit, and forget it.
    fn forget_host_edit(&self, id: ParamID, value: ParamValue) -> bool {
        let mut edits = locked!(self.host_edits);
        let echoed = edits
            .iter()
            .position(|&(edit, v)| edit == id && (v - value).abs() <= ECHO_EPSILON);
        if let Some(index) = echoed {
            edits.remove(index);
        }
        echoed.is_some()
    }
}

/// `IComponentHandler`: how a plugin reports its own parameter changes and
/// asks the host to re-read what changed.
pub struct ComponentHandler {
    pub state: Arc<HostState>,
}

impl Class for ComponentHandler {
    type Interfaces = (
        IComponentHandler,
        IComponentHandler2,
        IEditControllerHostEditing,
    );
}

impl IComponentHandlerTrait for ComponentHandler {
    unsafe fn beginEdit(&self, _id: ParamID) -> tresult {
        kResultTrue
    }

    unsafe fn performEdit(&self, id: ParamID, value_normalized: ParamValue) -> tresult {
        if !value_normalized.is_finite() {
            return kResultFalse;
        }
        if self.state.forget_host_edit(id, value_normalized) {
            return kResultTrue;
        }
        let value = value_normalized.clamp(0.0, 1.0);
        self.state.automate(id, value);
        self.state.push(Notice::Param { id, value });
        kResultTrue
    }

    unsafe fn endEdit(&self, _id: ParamID) -> tresult {
        kResultTrue
    }

    unsafe fn restartComponent(&self, flags: int32) -> tresult {
        // Reloading the component means a new instance; this host ends the
        // session rather than pretending. Everything else is a re-read.
        if flags & kReloadComponent != 0 {
            return kResultFalse;
        }
        self.state.push(Notice::Restart(flags));
        kResultTrue
    }
}

impl IComponentHandler2Trait for ComponentHandler {
    unsafe fn setDirty(&self, state: TBool) -> tresult {
        // A later reset cannot retract an edit the app has yet to see.
        if state != 0 {
            self.state.dirty.store(true, Ordering::Release);
        }
        self.state.push(Notice::Dirty(state != 0));
        kResultTrue
    }

    unsafe fn requestOpenEditor(&self, _name: FIDString) -> tresult {
        self.state.push(Notice::OpenEditor);
        kResultTrue
    }

    unsafe fn startGroupEdit(&self) -> tresult {
        kNotImplemented
    }

    unsafe fn finishGroupEdit(&self) -> tresult {
        kNotImplemented
    }
}

impl IEditControllerHostEditingTrait for ComponentHandler {
    unsafe fn beginEditFromHost(&self, _param_id: ParamID) -> tresult {
        kResultTrue
    }

    unsafe fn endEditFromHost(&self, _param_id: ParamID) -> tresult {
        kResultTrue
    }
}

/// `IPlugFrame`: the plugin's view asks for a new size here, on the main
/// thread, where the editor window can be resized.
pub struct PlugFrame {
    pub state: Arc<HostState>,
}

impl Class for PlugFrame {
    type Interfaces = (IPlugFrame,);
}

impl IPlugFrameTrait for PlugFrame {
    unsafe fn resizeView(&self, _view: *mut IPlugView, new_size: *mut ViewRect) -> tresult {
        if new_size.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: the size is readable for the call.
        let rect = unsafe { *new_size };
        let width = rect.right.saturating_sub(rect.left);
        let height = rect.bottom.saturating_sub(rect.top);
        if width <= 0 || height <= 0 || width > MAX_VIEW_EDGE || height > MAX_VIEW_EDGE {
            return kResultFalse;
        }
        self.state.push(Notice::Resize { width, height });
        kResultTrue
    }
}

/// `IRunLoop`. macOS plugins use the main run loop directly (JUCE's bridging
/// through this interface is Linux-only), so registration answers honestly.
pub struct RunLoop;

impl Class for RunLoop {
    type Interfaces = (IRunLoop,);
}

impl IRunLoopTrait for RunLoop {
    unsafe fn registerEventHandler(
        &self,
        _handler: *mut IEventHandler,
        _fd: FileDescriptor,
    ) -> tresult {
        kNotImplemented
    }
    unsafe fn unregisterEventHandler(&self, _handler: *mut IEventHandler) -> tresult {
        kNotImplemented
    }
    unsafe fn registerTimer(
        &self,
        _handler: *mut ITimerHandler,
        _milliseconds: TimerInterval,
    ) -> tresult {
        kNotImplemented
    }
    unsafe fn unregisterTimer(&self, _handler: *mut ITimerHandler) -> tresult {
        kNotImplemented
    }
}

/// One `IBStream` with a byte buffer, for reading a saved state into a plugin
/// or writing one out. It is also its own `IStreamAttributes` and attribute
/// list, which is how SDK-built plugins carry controller data in a state.
pub struct ByteStream {
    bytes: Mutex<Vec<u8>>,
    position: Mutex<usize>,
    writing: bool,
    /// The plugin wrote past [`MAX_STREAM_BYTES`].
    overflow: Mutex<bool>,
    attributes: Attributes,
    /// This object's `IAttributeList` interface, for `getAttributes`.
    self_ptr: AtomicPtr<IAttributeList>,
}

attribute_list!(ByteStream);

impl Class for ByteStream {
    type Interfaces = (IBStream, IStreamAttributes, IAttributeList);
}

/// `IBStream::seek` modes.
const SEEK_SET: int32 = 0;
const SEEK_CUR: int32 = 1;
const SEEK_END: int32 = 2;

impl ByteStream {
    /// A stream a plugin reads `bytes` from.
    pub fn reading(bytes: Vec<u8>) -> ComWrapper<Self> {
        Self::wrap(bytes, false)
    }

    /// A stream a plugin writes its state into.
    pub fn writing() -> ComWrapper<Self> {
        Self::wrap(Vec::new(), true)
    }

    fn wrap(bytes: Vec<u8>, writing: bool) -> ComWrapper<Self> {
        let wrapper = ComWrapper::new(Self {
            bytes: Mutex::new(bytes),
            position: Mutex::new(0),
            writing,
            overflow: Mutex::new(false),
            attributes: Attributes::default(),
            self_ptr: AtomicPtr::new(ptr::null_mut()),
        });
        // `IAttributeList` is in this class's own interface list.
        if let Some(list) = wrapper.to_com_ptr::<IAttributeList>() {
            wrapper.self_ptr.store(list.as_ptr(), Ordering::Release);
        }
        wrapper
    }

    /// What the plugin wrote, or `None` if it wrote past the bound.
    pub fn written(&self) -> Option<Vec<u8>> {
        (!*locked!(self.overflow)).then(|| locked!(self.bytes).clone())
    }
}

impl IBStreamTrait for ByteStream {
    unsafe fn read(
        &self,
        buffer: *mut c_void,
        num_bytes: int32,
        num_bytes_read: *mut int32,
    ) -> tresult {
        if buffer.is_null() || num_bytes < 0 {
            return kInvalidArgument;
        }
        let bytes = locked!(self.bytes);
        let mut position = locked!(self.position);
        let count = (num_bytes as usize).min(bytes.len().saturating_sub(*position));
        if count == 0 {
            if !num_bytes_read.is_null() {
                // SAFETY: a writable out-parameter.
                unsafe { num_bytes_read.write(0) };
            }
            return kResultFalse;
        }
        // SAFETY: the caller owns `count` writable bytes at `buffer`.
        unsafe {
            ptr::copy_nonoverlapping(bytes.as_ptr().add(*position), buffer.cast::<u8>(), count);
        }
        *position += count;
        if !num_bytes_read.is_null() {
            // SAFETY: as above.
            unsafe { num_bytes_read.write(count as int32) };
        }
        kResultTrue
    }

    unsafe fn write(
        &self,
        buffer: *mut c_void,
        num_bytes: int32,
        num_bytes_written: *mut int32,
    ) -> tresult {
        if buffer.is_null() || num_bytes < 0 || !self.writing {
            return kResultFalse;
        }
        let mut bytes = locked!(self.bytes);
        let mut position = locked!(self.position);
        let end = *position + num_bytes as usize;
        if end > MAX_STREAM_BYTES {
            *locked!(self.overflow) = true;
            return kResultFalse;
        }
        // SAFETY: the caller guarantees `num_bytes` readable bytes.
        let added = unsafe { std::slice::from_raw_parts(buffer.cast::<u8>(), num_bytes as usize) };
        if end > bytes.len() {
            bytes.resize(end, 0);
        }
        bytes[*position..end].copy_from_slice(added);
        *position = end;
        if !num_bytes_written.is_null() {
            // SAFETY: a writable out-parameter.
            unsafe { num_bytes_written.write(num_bytes) };
        }
        kResultTrue
    }

    unsafe fn seek(&self, pos: int64, mode: int32, result: *mut int64) -> tresult {
        let len = locked!(self.bytes).len() as i64;
        let target = match mode {
            SEEK_SET => Some(pos),
            SEEK_CUR => (*locked!(self.position) as i64).checked_add(pos),
            SEEK_END => len.checked_add(pos),
            _ => None,
        };
        match target.filter(|&at| (0..=len).contains(&at)) {
            Some(at) => {
                *locked!(self.position) = at as usize;
                if !result.is_null() {
                    // SAFETY: a writable out-parameter.
                    unsafe { result.write(at) };
                }
                kResultTrue
            }
            None => kResultFalse,
        }
    }

    unsafe fn tell(&self, pos: *mut int64) -> tresult {
        if pos.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: a writable out-parameter.
        unsafe { pos.write(*locked!(self.position) as i64) };
        kResultTrue
    }
}

impl IStreamAttributesTrait for ByteStream {
    unsafe fn getFileName(&self, _name: *mut String128) -> tresult {
        kResultFalse
    }

    unsafe fn getAttributes(&self) -> *mut IAttributeList {
        self.self_ptr.load(Ordering::Acquire)
    }
}

/// A stream's `IBStream` pointer, valid while the `ComWrapper` lives.
pub fn stream_ptr(stream: &ComWrapper<ByteStream>) -> *mut IBStream {
    stream
        .as_com_ref::<IBStream>()
        .map_or(ptr::null_mut(), |stream| stream.as_ptr())
}

/// `IEventList` over events the host built for one `process` call.
#[repr(C)]
pub struct InputEvents<'a> {
    vtbl: *const IEventListVtbl,
    events: &'a [Event],
}

static INPUT_EVENTS_VTBL: IEventListVtbl = IEventListVtbl {
    base: FUnknownVtbl {
        queryInterface: input_query_interface::<IEventList>,
        addRef: input_add_ref,
        release: input_release,
    },
    getEventCount: input_event_count,
    getEvent: input_get_event,
    addEvent: input_refuse_event,
};

/// `IParameterChanges` over queues the host filled for one `process` call.
#[repr(C)]
pub struct InputParams<'a> {
    vtbl: *const IParameterChangesVtbl,
    queues: &'a [ParamQueue<'a>],
    /// How many of `queues` are in use this call.
    used: usize,
}

/// One parameter's points for one `process` call: its own COM object.
#[repr(C)]
pub struct ParamQueue<'a> {
    vtbl: *const IParamValueQueueVtbl,
    id: ParamID,
    points: &'a [(int32, ParamValue)],
}

static INPUT_PARAMS_VTBL: IParameterChangesVtbl = IParameterChangesVtbl {
    base: FUnknownVtbl {
        queryInterface: input_query_interface::<IParameterChanges>,
        addRef: input_add_ref,
        release: input_release,
    },
    getParameterCount: input_param_count,
    getParameterData: input_param_data,
    addParameterData: input_refuse_queue,
};

static PARAM_QUEUE_VTBL: IParamValueQueueVtbl = IParamValueQueueVtbl {
    base: FUnknownVtbl {
        queryInterface: input_query_interface::<IParamValueQueue>,
        addRef: input_add_ref,
        release: input_release,
    },
    getParameterId: input_queue_id,
    getPointCount: input_queue_len,
    getPoint: input_queue_point,
    addPoint: input_refuse_point,
};

// SAFETY: every `input_*` function receives an object the host built for one
// `process` call on the calling thread, and reads it in place. Reference
// counting is a no-op because that lifetime is the call itself.
unsafe extern "system" fn input_query_interface<I: Interface>(
    this: *mut FUnknown,
    iid: *const TUID,
    obj: *mut *mut c_void,
) -> tresult {
    if iid.is_null() || obj.is_null() {
        return kInvalidArgument;
    }
    // SAFETY: `iid` is 16 readable bytes and `obj` a pointer out-parameter.
    unsafe {
        if iid.read().iter().map(|&b| b as u8).ne(I::IID) {
            *obj = ptr::null_mut();
            return kNoInterface;
        }
        *obj = this.cast();
        kResultTrue
    }
}

unsafe extern "system" fn input_add_ref(_this: *mut FUnknown) -> uint32 {
    1
}

unsafe extern "system" fn input_release(_this: *mut FUnknown) -> uint32 {
    1
}

unsafe extern "system" fn input_event_count(this: *mut IEventList) -> int32 {
    // SAFETY: `this` is an `InputEvents` the host built for the call.
    unsafe { (&*this.cast::<InputEvents<'_>>()).events.len() as int32 }
}

unsafe extern "system" fn input_get_event(
    this: *mut IEventList,
    index: int32,
    event: *mut Event,
) -> tresult {
    // SAFETY: as above; `event` is the plugin's writable `Event`.
    unsafe {
        let list = &*this.cast::<InputEvents<'_>>();
        match (list.events.get(index as usize), event.is_null()) {
            (Some(found), false) => {
                event.write(*found);
                kResultTrue
            }
            _ => kResultFalse,
        }
    }
}

unsafe extern "system" fn input_refuse_event(
    _this: *mut IEventList,
    _event: *mut Event,
) -> tresult {
    kResultFalse
}

unsafe extern "system" fn input_param_count(this: *mut IParameterChanges) -> int32 {
    // SAFETY: `this` is an `InputParams` the host built for the call.
    unsafe { (*this.cast::<InputParams<'_>>()).used as int32 }
}

unsafe extern "system" fn input_param_data(
    this: *mut IParameterChanges,
    index: int32,
) -> *mut IParamValueQueue {
    // SAFETY: as above.
    unsafe {
        let params = &*this.cast::<InputParams<'_>>();
        match params.queues.get(index as usize) {
            Some(queue) if (index as usize) < params.used => queue.as_ptr(),
            _ => ptr::null_mut(),
        }
    }
}

unsafe extern "system" fn input_refuse_queue(
    _this: *mut IParameterChanges,
    _id: *const ParamID,
    _index: *mut int32,
) -> *mut IParamValueQueue {
    ptr::null_mut()
}

unsafe extern "system" fn input_queue_id(this: *mut IParamValueQueue) -> ParamID {
    // SAFETY: `this` is a `ParamQueue` the host built for the call.
    unsafe { (*this.cast::<ParamQueue<'_>>()).id }
}

unsafe extern "system" fn input_queue_len(this: *mut IParamValueQueue) -> int32 {
    // SAFETY: as above.
    unsafe { (&*this.cast::<ParamQueue<'_>>()).points.len() as int32 }
}

unsafe extern "system" fn input_queue_point(
    this: *mut IParamValueQueue,
    index: int32,
    sample_offset: *mut int32,
    value: *mut ParamValue,
) -> tresult {
    // SAFETY: as above; the two out-parameters are writable for the call.
    unsafe {
        let queue = &*this.cast::<ParamQueue<'_>>();
        match (
            queue.points.get(index as usize),
            sample_offset.is_null(),
            value.is_null(),
        ) {
            (Some(&(offset, found)), false, false) => {
                sample_offset.write(offset);
                value.write(found);
                kResultTrue
            }
            _ => kResultFalse,
        }
    }
}

unsafe extern "system" fn input_refuse_point(
    _this: *mut IParamValueQueue,
    _sample_offset: int32,
    _value: ParamValue,
    _index: *mut int32,
) -> tresult {
    kResultFalse
}

impl<'a> InputEvents<'a> {
    pub fn new(events: &'a [Event]) -> Self {
        Self {
            vtbl: &INPUT_EVENTS_VTBL,
            events,
        }
    }
}

impl<'a> InputParams<'a> {
    /// Only the first `used` of `queues` are visible to the plugin.
    pub fn new(queues: &'a [ParamQueue<'a>], used: usize) -> Self {
        Self {
            vtbl: &INPUT_PARAMS_VTBL,
            queues,
            used: used.min(queues.len()),
        }
    }
}

impl<'a> ParamQueue<'a> {
    pub fn new(id: ParamID, points: &'a [(int32, ParamValue)]) -> Self {
        Self {
            vtbl: &PARAM_QUEUE_VTBL,
            id,
            points,
        }
    }
    /// This queue's `IParamValueQueue` pointer.
    pub fn as_ptr(&self) -> *mut IParamValueQueue {
        (self as *const Self).cast_mut().cast()
    }
}

/// A host-made event: the header every VST3 event shares, on bus 0.
pub fn event(kind: uint16, sample_offset: int32, payload: Event__type0) -> Event {
    Event {
        busIndex: 0,
        sampleOffset: sample_offset,
        ppqPosition: 0.0,
        flags: 0,
        r#type: kind,
        __field0: payload,
    }
}

#[cfg(all(test, unix))]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use vst3::{ComRef, com_scrape_types::Unknown};

    /// Every COM method is `unsafe` because the compiler cannot see that a
    /// host-made object is valid; the tests say so once.
    macro_rules! call {
        ($($call:tt)*) => {
            unsafe { $($call)* }
        };
    }

    /// A class ID argument, as the raw pointer `createInstance` takes.
    fn tuid(value: &TUID) -> *mut TUID {
        value as *const TUID as *mut TUID
    }

    /// Bytes as the `*mut c_void` a stream's `write` reads from.
    fn bytes(data: &'static [u8]) -> *mut c_void {
        data.as_ptr() as *const c_void as *mut c_void
    }

    fn reading(data: &[u8]) -> ComWrapper<ByteStream> {
        ByteStream::reading(data.to_vec())
    }

    #[test]
    fn a_stream_reads_in_order_seeks_and_reports_its_end() {
        let stream = reading(b"abcd");
        let raw = stream.as_com_ref::<IBStream>().unwrap();
        let mut buffer = [0u8; 3];
        let mut got = 0;
        assert_eq!(
            call!(raw.read(buffer.as_mut_ptr().cast(), 3, &mut got)),
            kResultTrue
        );
        assert_eq!((&buffer[..got as usize], got), (&b"abc"[..], 3));
        let mut at = -1;
        assert_eq!(call!(raw.seek(0, SEEK_SET, &mut at)), kResultTrue);
        assert_eq!(at, 0);
        assert_eq!(call!(raw.seek(5, SEEK_SET, ptr::null_mut())), kResultFalse);
        assert_eq!(call!(raw.seek(-4, SEEK_END, &mut at)), kResultTrue);
        assert_eq!(at, 0);
        assert_eq!(call!(raw.seek(2, SEEK_CUR, &mut at)), kResultTrue);
        assert_eq!(at, 2);
        assert_eq!(call!(raw.seek(0, SEEK_END, &mut at)), kResultTrue);
        assert_eq!(at, 4);
        assert_eq!(
            call!(raw.read(buffer.as_mut_ptr().cast(), 1, &mut got)),
            kResultFalse
        );
        assert_eq!(got, 0);
        let mut told = 0;
        assert_eq!(call!(raw.tell(&mut told)), kResultTrue);
        assert_eq!(told, 4);
    }

    #[test]
    fn stream_backpatch_preserves_payload_and_advances_cursor() {
        let stream = ByteStream::writing();
        let raw = stream.as_com_ref::<IBStream>().unwrap();
        let mut at = -1;
        assert_eq!(
            call!(raw.write(bytes(b"0000DATA"), 8, ptr::null_mut())),
            kResultTrue
        );
        assert_eq!(call!(raw.tell(&mut at)), kResultTrue);
        assert_eq!(at, 8);
        assert_eq!(call!(raw.seek(0, SEEK_SET, ptr::null_mut())), kResultTrue);
        assert_eq!(
            call!(raw.write(bytes(b"0004"), 4, ptr::null_mut())),
            kResultTrue
        );
        assert_eq!(call!(raw.tell(&mut at)), kResultTrue);
        assert_eq!(at, 4);
        assert_eq!(stream.written().unwrap(), b"0004DATA");
    }

    #[test]
    fn a_write_stream_stops_at_its_bound_and_a_read_stream_refuses_writes() {
        let stream = ByteStream::writing();
        let raw = stream.as_com_ref::<IBStream>().unwrap();
        assert_eq!(
            call!(raw.write(bytes(b"hello"), 5, ptr::null_mut())),
            kResultTrue
        );
        assert_eq!(stream.written().unwrap(), b"hello");
        locked!(stream.bytes).resize(MAX_STREAM_BYTES, 0);
        assert_eq!(call!(raw.seek(-1, SEEK_END, ptr::null_mut())), kResultTrue);
        assert_eq!(
            call!(raw.write(bytes(b"x"), 1, ptr::null_mut())),
            kResultTrue
        );
        assert_eq!(
            call!(raw.write(bytes(b"!"), 1, ptr::null_mut())),
            kResultFalse
        );
        assert!(stream.written().is_none());
        let read_only = reading(&[]).as_com_ref::<IBStream>().unwrap().to_com_ptr();
        assert_eq!(
            call!(read_only.write(bytes(b"x"), 1, ptr::null_mut())),
            kResultFalse
        );
    }

    #[test]
    fn a_stream_hands_out_its_own_attribute_list() {
        let stream = ByteStream::writing();
        let attributes = stream.as_com_ref::<IStreamAttributes>().unwrap();
        let list = call!(ComRef::<IAttributeList>::from_raw(
            attributes.getAttributes()
        ))
        .unwrap();
        let key = CString::new("StateType").unwrap();
        assert_eq!(call!(list.setInt(key.as_ptr(), 7)), kResultTrue);
        let direct = stream.as_com_ref::<IAttributeList>().unwrap();
        assert_eq!(direct.as_ptr(), list.as_ptr());
    }

    #[test]
    fn attributes_hold_each_kind_and_refuse_a_bad_identifier() {
        let list = ComWrapper::new(AttributeList {
            attributes: Attributes::default(),
        })
        .to_com_ptr::<IAttributeList>()
        .unwrap();
        let key = CString::new("JuceVST3EditController").unwrap();
        let mut found = 0;
        assert_eq!(call!(list.setInt(key.as_ptr(), 42)), kResultTrue);
        assert_eq!(call!(list.getInt(key.as_ptr(), &mut found)), kResultTrue);
        assert_eq!(found, 42);
        assert_eq!(call!(list.getFloat(key.as_ptr(), &mut 0.0)), kResultFalse);
        assert_eq!(call!(list.setInt(ptr::null(), 1)), kInvalidArgument);
        let text = CString::new("txt").unwrap();
        assert_eq!(
            call!(list.setString(text.as_ptr(), [0x00E9, 0x2764, 0].as_ptr())),
            kResultTrue
        );
        let mut units = [0u16; 4];
        assert_eq!(
            call!(list.getString(text.as_ptr(), units.as_mut_ptr(), 8)),
            kResultTrue
        );
        assert_eq!(&units[..3], &[0x00E9, 0x2764, 0]);
        assert_eq!(
            call!(list.setBinary(key.as_ptr(), ptr::null(), 4)),
            kInvalidArgument
        );
        let blob = [9u8, 9];
        assert_eq!(
            call!(list.setBinary(text.as_ptr(), blob.as_ptr().cast(), 2)),
            kResultTrue
        );
        let (mut data, mut size) = (ptr::null(), 0u32);
        assert_eq!(
            call!(list.getBinary(text.as_ptr(), &mut data, &mut size)),
            kResultTrue
        );
        // SAFETY: `data` points into the list's own blob, two bytes long.
        assert_eq!((size, unsafe { *data.cast::<u8>() }), (2, 9));
    }

    #[test]
    fn a_message_is_its_own_attribute_list() {
        let message = new_message().unwrap();
        call!(message.setMessageID(c"JuceMessage".as_ptr()));
        assert_eq!(
            call!(CStr::from_ptr(message.getMessageID())),
            c"JuceMessage"
        );
        assert!(!call!(message.getAttributes()).is_null());
    }

    #[test]
    fn input_objects_answer_only_what_the_host_filled_in() {
        let note = event(
            kNoteOnEvent as uint16,
            7,
            Event__type0 {
                noteOn: NoteOnEvent {
                    channel: 0,
                    pitch: 60,
                    tuning: 0.0,
                    velocity: 0.5,
                    length: 0,
                    noteId: 3,
                },
            },
        );
        let list = InputEvents::new(std::slice::from_ref(&note));
        // SAFETY: the list is complete and outlives every call below.
        let raw = unsafe {
            ComRef::<IEventList>::from_raw_unchecked(
                (&list as *const InputEvents<'_>).cast_mut().cast(),
            )
        };
        // SAFETY: all-zero is a valid bit pattern for an event.
        let mut copy: Event = unsafe { std::mem::zeroed() };
        assert_eq!(call!(raw.getEventCount()), 1);
        assert_eq!(call!(raw.getEvent(0, &mut copy)), kResultTrue);
        // SAFETY: `copy` holds the note-on event written above.
        assert_eq!(unsafe { copy.__field0.noteOn.velocity }, 0.5);
        assert_eq!(call!(raw.getEvent(1, &mut copy)), kResultFalse);
        assert_eq!(call!(raw.addEvent(&mut copy)), kResultFalse);
        let ask = |iid: &[u8; 16]| unsafe {
            IEventList::query_interface(raw.as_ptr(), iid).map(|found| found as usize)
        };
        assert_eq!(ask(&IEventList::IID), Some(raw.as_ptr() as usize));
        assert_eq!(ask(&IParamValueQueue::IID), None);

        let points = [(0, 0.25f64), (10, 0.5)];
        let queues = [
            ParamQueue {
                vtbl: &PARAM_QUEUE_VTBL,
                id: 99,
                points: &points,
            },
            ParamQueue {
                vtbl: &PARAM_QUEUE_VTBL,
                id: 0,
                points: &[],
            },
        ];
        let params = InputParams::new(&queues, 1);
        // SAFETY: as for the events.
        let raw = unsafe {
            ComRef::<IParameterChanges>::from_raw_unchecked(
                (&params as *const InputParams<'_>).cast_mut().cast(),
            )
        };
        let queue = call!(ComRef::<IParamValueQueue>::from_raw(
            raw.getParameterData(0)
        ))
        .unwrap();
        assert_eq!(call!(queue.getParameterId()), 99);
        assert_eq!(call!(queue.getPointCount()), 2);
        let (mut offset, mut value) = (-1, 0.0);
        assert_eq!(
            call!(queue.getPoint(1, &mut offset, &mut value)),
            kResultTrue
        );
        assert_eq!((offset, value), (10, 0.5));
        assert!(call!(raw.getParameterData(1)).is_null());
        assert_eq!(call!(raw.getParameterCount()), 1);
        assert_eq!(call!(queue.addPoint(0, 0.0, &mut 0)), kResultFalse);
    }

    #[test]
    fn host_edits_are_not_echoed_back_into_the_queue() {
        let state = HostState::default();
        state.host_edit(7, 0.5);
        assert_eq!(state.take_pending(), vec![(7, 0.5)]);
        assert!(state.forget_host_edit(7, 0.5 + 1e-12));
        assert!(!state.forget_host_edit(7, 0.5));
        state.automate(7, 0.25);
        assert_eq!(state.take_pending(), vec![(7, 0.25)]);
        assert!(state.take_notices().is_empty());
    }

    #[test]
    fn the_component_handler_queues_plugin_edits_and_refuses_a_reload() {
        let state = Arc::new(HostState::default());
        let handler = ComWrapper::new(ComponentHandler {
            state: state.clone(),
        })
        .to_com_ptr::<IComponentHandler2>()
        .unwrap();
        let base = handler.cast::<IComponentHandler>().unwrap();
        assert_eq!(call!(base.performEdit(3, 0.75)), kResultTrue);
        assert_eq!(call!(base.performEdit(3, f64::NAN)), kResultFalse);
        assert_eq!(
            call!(base.restartComponent(kParamTitlesChanged)),
            kResultTrue
        );
        assert_eq!(call!(base.restartComponent(kReloadComponent)), kResultFalse);
        assert_eq!(call!(handler.setDirty(1)), kResultTrue);
        assert!(state.take_dirty());
        assert!(!state.take_dirty());
        assert_eq!(call!(handler.startGroupEdit()), kNotImplemented);
        assert_eq!(state.take_pending(), vec![(3, 0.75)]);
        assert_eq!(
            state.take_notices(),
            vec![
                Notice::Param { id: 3, value: 0.75 },
                Notice::Restart(kParamTitlesChanged),
                Notice::Dirty(true),
            ]
        );
    }

    #[test]
    fn the_host_application_names_itself_and_makes_messages() {
        let host = ComWrapper::new(HostApplication)
            .to_com_ptr::<IHostApplication>()
            .unwrap();
        let mut name = [0u16; 128];
        assert_eq!(call!(host.getName(&mut name)), kResultTrue);
        assert_eq!(fixed16(&name), "Brownnote");
        let mut made: *mut c_void = ptr::null_mut();
        assert_eq!(
            call!(host.createInstance(tuid(&IMessage_iid), tuid(&IMessage_iid), &mut made)),
            kResultTrue
        );
        // SAFETY: the host made this message and gave the caller its
        // reference; dropping the pointer returns it.
        drop(unsafe { ComPtr::from_raw(made.cast::<IMessage>()) });
        assert_eq!(
            call!(host.createInstance(
                tuid(&IAttributeList_iid),
                tuid(&IAttributeList_iid),
                &mut made
            )),
            kResultTrue
        );
        // SAFETY: as above.
        drop(unsafe { ComPtr::from_raw(made.cast::<IAttributeList>()) });
        assert_eq!(
            call!(host.createInstance(tuid(&IPlugView_iid), tuid(&IPlugView_iid), &mut made)),
            kResultFalse
        );
        assert!(made.is_null());
        assert_eq!(
            call!(host.createInstance(ptr::null_mut(), tuid(&IPlugView_iid), &mut made)),
            kInvalidArgument
        );
    }

    #[test]
    fn the_plug_frame_bounds_what_a_view_may_ask_for() {
        let state = Arc::new(HostState::default());
        let frame = ComWrapper::new(PlugFrame {
            state: state.clone(),
        })
        .to_com_ptr::<IPlugFrame>()
        .unwrap();
        let size = ViewRect {
            left: 10,
            top: 20,
            right: 630,
            bottom: 340,
        };
        assert_eq!(
            call!(frame.resizeView(ptr::null_mut(), &size as *const _ as *mut _)),
            kResultTrue
        );
        assert_eq!(
            call!(frame.resizeView(ptr::null_mut(), ptr::null_mut())),
            kInvalidArgument
        );
        assert_eq!(
            state.take_notices(),
            vec![Notice::Resize {
                width: 620,
                height: 320
            }]
        );
        let upside_down = ViewRect {
            left: 50,
            top: 50,
            right: 10,
            bottom: 10,
        };
        assert_eq!(
            call!(frame.resizeView(ptr::null_mut(), &upside_down as *const _ as *mut _)),
            kResultFalse
        );
        assert!(state.take_notices().is_empty());
    }

    #[test]
    fn class_ids_are_written_like_moduleinfo() {
        assert_eq!(
            class_id(&IComponent_iid),
            "E831FF31F2D54301928EBBEE25697802"
        );
        assert_eq!(fixed16(&[0x41, 0x42, 0, 0x43]), "AB");
    }
}
