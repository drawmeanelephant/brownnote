//! Loading a plugin file and reading its factory. This is where plugin code
//! first runs: the library's initializers, `bundleEntry`, then
//! `GetPluginFactory`. Nothing here makes an instance.
use super::{
    bundle::{self, BundleError, Resolved},
    com::{HostApplication, class_id, fixed8, fixed16},
};
use crate::sys::*;
use libloading::Library;
use serde::{Deserialize, Serialize};
use std::{ffi::c_void, ptr};
use vst3::{ComRef, ComWrapper};

/// Classes one factory may declare before the helper stops reading it.
const MAX_CLASSES: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    Bundle(BundleError),
    /// The loader refused the file.
    Dlopen(String),
    /// A library without `GetPluginFactory`.
    NoEntry,
    /// `bundleEntry` refused to initialize.
    EntryFailed,
    /// `GetPluginFactory` returned nothing.
    NoFactory,
}

impl LoadError {
    /// The protocol error code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Bundle(error) => error.code(),
            Self::Dlopen(_) => "dlopen-failed",
            Self::NoEntry => "no-entry",
            Self::EntryFailed => "entry-failed",
            Self::NoFactory => "no-plugin-factory",
        }
    }
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Bundle(error) => error.fmt(f),
            Self::Dlopen(message) => write!(f, "the plugin library did not load: {message}"),
            Self::NoEntry => f.write_str("the file exports no GetPluginFactory"),
            Self::EntryFailed => f.write_str("the plugin's bundleEntry refused to start"),
            Self::NoFactory => f.write_str("GetPluginFactory returned nothing"),
        }
    }
}

impl From<BundleError> for LoadError {
    fn from(error: BundleError) -> Self {
        Self::Bundle(error)
    }
}

/// Which host role a class can fill.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Instrument,
    Effect,
    /// Neither, for example a component's controller class.
    Other,
}

/// One class the factory declares.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClassInfo {
    /// The class ID, 32 uppercase hex digits.
    pub id: String,
    pub name: String,
    pub category: String,
    /// `|`-separated in the factory; split here.
    pub subcategories: Vec<String>,
    pub vendor: String,
    pub version: String,
    pub sdk_version: String,
    pub flags: u32,
    pub cardinality: i32,
    pub kind: Kind,
}

impl ClassInfo {
    fn wide(info: &PClassInfoW) -> Self {
        Self {
            id: class_id(&info.cid),
            name: fixed16(&info.name),
            category: fixed8(&info.category),
            subcategories: split(&fixed8(&info.subCategories)),
            vendor: fixed16(&info.vendor),
            version: fixed16(&info.version),
            sdk_version: fixed16(&info.sdkVersion),
            flags: info.classFlags,
            cardinality: info.cardinality,
            kind: Kind::of(&fixed8(&info.category), &fixed8(&info.subCategories)),
        }
    }

    fn ascii(info: &PClassInfo2) -> Self {
        Self {
            id: class_id(&info.cid),
            name: fixed8(&info.name),
            category: fixed8(&info.category),
            subcategories: split(&fixed8(&info.subCategories)),
            vendor: fixed8(&info.vendor),
            version: fixed8(&info.version),
            sdk_version: fixed8(&info.sdkVersion),
            flags: info.classFlags,
            cardinality: info.cardinality,
            kind: Kind::of(&fixed8(&info.category), &fixed8(&info.subCategories)),
        }
    }

    /// A VST 3.0 factory: a name and a category, nothing else.
    fn basic(info: &PClassInfo) -> Self {
        let category = fixed8(&info.category);
        Self {
            kind: Kind::of(&category, ""),
            id: class_id(&info.cid),
            name: fixed8(&info.name),
            subcategories: Vec::new(),
            category,
            vendor: String::new(),
            version: String::new(),
            sdk_version: "VST 3.0.0".into(),
            flags: 0,
            cardinality: info.cardinality,
        }
    }
}

fn split(subcategories: &str) -> Vec<String> {
    subcategories
        .split('|')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect()
}

impl Kind {
    /// A class is an instrument when its category or a subcategory says so,
    /// an effect when either names `Fx` or the audio module class, and
    /// nothing this host can open on its own otherwise. A component's
    /// controller class repeats the component's subcategories but is never
    /// opened by itself: the host reaches it through its component.
    fn of(category: &str, subcategories: &str) -> Self {
        if category == "Component Controller Class" {
            return Self::Other;
        }
        let top = |name: &str| subcategories.split('|').any(|part| part.trim() == name);
        if category == "MusicalInstrument" || top("Instrument") || top("Synth") || top("Generator")
        {
            return Self::Instrument;
        }
        let fx = ["Fx", "Spatial", "SpatialFx", "Vst", "Audio Module Class"];
        if fx.contains(&category) || subcategories.split('|').any(|p| p.trim() == "Fx") {
            return Self::Effect;
        }
        Self::Other
    }
}

/// The vendor behind every class in the file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FactoryInfo {
    pub vendor: String,
    pub url: String,
    pub email: String,
    pub flags: i32,
}

/// A loaded plugin library and its factory. The library is never unloaded
/// and the factory is never released: plugin runtimes are not guaranteed to
/// shut down cleanly, and this process hosts one instance and exits.
pub struct Factory {
    resolved: Resolved,
    artifact: String,
    factory: *mut IPluginFactory,
    info: FactoryInfo,
    classes: Vec<ClassInfo>,
    #[cfg(target_os = "macos")]
    bundle: *mut c_void,
    _host: ComWrapper<HostApplication>,
}

type GetPluginFactory = unsafe extern "C" fn() -> *mut IPluginFactory;
type BundleEntry = unsafe extern "C" fn(*const c_void) -> u8;

fn symbol<T: Copy>(library: &Library, name: &[u8]) -> Option<T> {
    // SAFETY: the caller names a function pointer type a plugin may export.
    unsafe { library.get::<T>(name).ok().map(|symbol| *symbol) }
}

impl Factory {
    /// Resolve, hash and load `path`, then read its factory. Runs plugin
    /// initializers, so it belongs on the helper's main thread.
    pub fn open(resolved: &Resolved) -> Result<Self, LoadError> {
        let artifact = bundle::sha256_file(&resolved.executable)?;
        // SAFETY: loading plugin code is the point of this process. Its
        // static initializers run here, inside this disposable helper.
        let library = unsafe { Library::new(&resolved.executable) }
            .map_err(|error| LoadError::Dlopen(error.to_string()))?;
        #[cfg(target_os = "macos")]
        let bundle = crate::macos::bundle_ref(&resolved.path);
        #[cfg(not(target_os = "macos"))]
        let bundle = ptr::null::<c_void>();
        let entry: Option<BundleEntry> = symbol(&library, b"bundleEntry\0");
        if let Some(entry) = entry {
            // SAFETY: the exported entry takes the bundle reference a host
            // passes on macOS, or null elsewhere.
            if unsafe { entry(bundle) } == 0 {
                #[cfg(target_os = "macos")]
                crate::macos::release(bundle);
                return Err(LoadError::EntryFailed);
            }
        }
        let get: GetPluginFactory =
            symbol(&library, b"GetPluginFactory\0").ok_or(LoadError::NoEntry)?;
        // SAFETY: the export was found above.
        let factory = unsafe { get() };
        if factory.is_null() {
            return Err(LoadError::NoFactory);
        }
        // Never `dlclose`: the factory and every vtable point into it.
        std::mem::forget(library);

        let host = ComWrapper::new(HostApplication);
        // `IHostApplication` is in `HostApplication`'s own interface list.
        let host_ptr = host
            .as_com_ref::<IHostApplication>()
            .map_or(ptr::null_mut(), |host| host.as_ptr());
        // SAFETY: `factory` is the non-null pointer `GetPluginFactory`
        // returned, valid for the process's life.
        let any = unsafe { ComRef::from_raw_unchecked(factory) };
        let newest = any.cast::<IPluginFactory3>();
        if let Some(newest) = &newest {
            // SAFETY: `setHostContext` is a factory call before any instance.
            unsafe { newest.setHostContext(host_ptr.cast()) };
        }
        let mut raw = PFactoryInfo {
            vendor: [0; 64],
            url: [0; 256],
            email: [0; 128],
            flags: 0,
        };
        // SAFETY: a plain factory query with a writable out-parameter.
        unsafe { any.getFactoryInfo(&mut raw) };
        let info = FactoryInfo {
            vendor: fixed8(&raw.vendor),
            url: fixed8(&raw.url),
            email: fixed8(&raw.email),
            flags: raw.flags,
        };
        let newer = any.cast::<IPluginFactory2>();
        let mut classes = Vec::new();
        // SAFETY: a plain factory query.
        let count = unsafe { any.countClasses() }.clamp(0, MAX_CLASSES as int32);
        for index in 0..count {
            // SAFETY: each is a factory query with a zeroed out-parameter;
            // all-zero is a valid value for these plain structs.
            let found = unsafe {
                if let Some(newest) = &newest {
                    let mut wide: PClassInfoW = std::mem::zeroed();
                    if newest.getClassInfoUnicode(index, &mut wide) == kResultTrue {
                        Some(ClassInfo::wide(&wide))
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            let found = found.or_else(|| {
                // SAFETY: as above.
                unsafe {
                    newer.as_ref().and_then(|newer| {
                        let mut ascii: PClassInfo2 = std::mem::zeroed();
                        (newer.getClassInfo2(index, &mut ascii) == kResultTrue)
                            .then(|| ClassInfo::ascii(&ascii))
                    })
                }
            });
            // SAFETY: as above.
            let found = found.or_else(|| unsafe {
                let mut basic: PClassInfo = std::mem::zeroed();
                (any.getClassInfo(index, &mut basic) == kResultTrue)
                    .then(|| ClassInfo::basic(&basic))
            });
            classes.extend(found);
        }
        Ok(Self {
            resolved: resolved.clone(),
            artifact,
            factory,
            info,
            classes,
            bundle,
            _host: host,
        })
    }

    pub fn artifact(&self) -> &str {
        &self.artifact
    }

    pub fn resolved(&self) -> &Resolved {
        &self.resolved
    }

    pub fn info(&self) -> &FactoryInfo {
        &self.info
    }

    pub fn classes(&self) -> &[ClassInfo] {
        &self.classes
    }

    /// The class with this ID, as the app spells it.
    pub fn class(&self, id: &str) -> Option<&ClassInfo> {
        self.classes.iter().find(|class| class.id == id)
    }

    /// The factory's `IPluginFactory` pointer, for `createInstance`.
    pub fn as_ptr(&self) -> *mut IPluginFactory {
        self.factory
    }
}

impl Drop for Factory {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        crate::macos::release(self.bundle);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_class_is_an_instrument_or_an_effect_by_category_or_subcategory() {
        assert_eq!(
            Kind::of("Audio Module Class", "Instrument|Piano"),
            Kind::Instrument
        );
        assert_eq!(Kind::of("MusicalInstrument", ""), Kind::Instrument);
        assert_eq!(
            Kind::of("Audio Module Class", "Instrument|Synth"),
            Kind::Instrument
        );
        assert_eq!(
            Kind::of("Audio Module Class", "Fx|Distortion"),
            Kind::Effect
        );
        assert_eq!(Kind::of("Fx", ""), Kind::Effect);
        assert_eq!(Kind::of("Vst", ""), Kind::Effect);
        assert_eq!(
            Kind::of("Component Controller Class", "Instrument|Piano"),
            Kind::Other
        );
        assert_eq!(Kind::of("Audio Module Class", ""), Kind::Effect);
    }

    #[test]
    fn class_info_reads_wide_and_ascii_fields() {
        let mut wide: PClassInfoW = unsafe { std::mem::zeroed() };
        wide.cid = IComponent_iid;
        wide.name[0] = 0x00E9;
        wide.name[1] = 0x41;
        wide.category[..6].copy_from_slice(&[80, 105, 97, 110, 111, 0].map(|b: u8| b as int8));
        wide.sdkVersion[..9]
            .copy_from_slice("VST 3.8.0".encode_utf16().collect::<Vec<_>>().as_slice());
        let info = ClassInfo::wide(&wide);
        assert_eq!(info.name, "éA");
        assert_eq!(info.category, "Piano");
        assert_eq!(info.sdk_version, "VST 3.8.0");
        assert_eq!(info.id, "E831FF31F2D54301928EBBEE25697802");
        assert!(info.subcategories.is_empty());
    }

    #[test]
    fn a_basic_factory_class_reports_the_oldest_sdk() {
        let mut basic: PClassInfo = unsafe { std::mem::zeroed() };
        basic.cid = IComponent_iid;
        basic.category[..3].copy_from_slice(&[70, 120, 0].map(|b: u8| b as int8));
        let info = ClassInfo::basic(&basic);
        assert_eq!(
            (info.kind, info.sdk_version.as_str()),
            (Kind::Effect, "VST 3.0.0")
        );
        assert!(info.vendor.is_empty());
    }

    #[test]
    fn load_errors_have_stable_codes() {
        assert_eq!(LoadError::NoEntry.code(), "no-entry");
        assert_eq!(
            LoadError::from(BundleError::Missing).code(),
            "bundle-missing"
        );
        assert_eq!(
            LoadError::Dlopen("bad".into()).to_string(),
            "the plugin library did not load: bad"
        );
    }
}
