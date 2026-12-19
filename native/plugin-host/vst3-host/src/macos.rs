//! The macOS system calls the helper makes, kept in one place: reading a
//! bundle through CoreFoundation, and the bundle lifetime entry points.
//!
//! `CFBundleGetExecutableURL` is not exported by CoreFoundation on current
//! macOS, so the executable name is read from the bundle's information
//! dictionary, which handles XML and binary plists alike.
use std::{
    ffi::{CStr, c_void},
    os::raw::c_char,
    path::Path,
};

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFBundleCreate(allocator: *const c_void, bundle_url: *const c_void) -> *const c_void;
    fn CFBundleGetValueForInfoDictionaryKey(
        bundle: *const c_void,
        key: *const c_void,
    ) -> *const c_void;
    fn CFStringCreateWithCString(
        allocator: *const c_void,
        c_str: *const c_char,
        encoding: u32,
    ) -> *const c_void;
    fn CFStringGetFileSystemRepresentation(
        string: *const c_void,
        buffer: *mut u8,
        max_length: isize,
    ) -> u8;
    fn CFURLCreateFromFileSystemRepresentation(
        allocator: *const c_void,
        bytes: *const u8,
        length: isize,
        is_directory: u8,
    ) -> *const c_void;
    fn CFRelease(value: *const c_void);
}

/// `kCFStringEncodingUTF8`.
const UTF8: u32 = 0x0800_0100;
/// Longest path CoreFoundation may write back.
const PATH_BYTES: isize = 4096;
const EXECUTABLE_KEY: &CStr = c"CFBundleExecutable";

fn url_of(path: &Path) -> *mut c_void {
    use std::os::unix::ffi::OsStrExt;
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: the bytes are readable for `len` and the call only reads them.
    unsafe {
        CFURLCreateFromFileSystemRepresentation(
            std::ptr::null(),
            bytes.as_ptr(),
            bytes.len() as isize,
            u8::from(path.is_dir()),
        )
    }
    .cast_mut()
}

/// The bundle at `path` with a reference the caller releases with
/// [`release`]. Null when CoreFoundation cannot read it.
pub fn bundle_ref(bundle: &Path) -> *mut c_void {
    // SAFETY: the URL is released after the bundle has what it needs.
    unsafe {
        let url = url_of(bundle);
        if url.is_null() {
            return std::ptr::null_mut();
        }
        let plist = CFBundleCreate(std::ptr::null(), url);
        CFRelease(url);
        plist.cast_mut()
    }
}

/// Release a reference from [`bundle_ref`].
pub(crate) fn release(reference: *mut c_void) {
    // SAFETY: the caller passes back exactly what `bundle_ref` returned.
    if !reference.is_null() {
        unsafe { CFRelease(reference) };
    }
}

/// `CFBundleExecutable` from the bundle's `Info.plist`, when it has one.
pub fn bundle_executable(bundle: &Path) -> Option<String> {
    let plist = bundle_ref(bundle);
    if plist.is_null() {
        return None;
    }
    // SAFETY: `plist` is a live bundle reference until released below, the
    // key is created and released once, and the name buffer is ours.
    let name = unsafe {
        let key = CFStringCreateWithCString(std::ptr::null(), EXECUTABLE_KEY.as_ptr(), UTF8);
        let value = if key.is_null() {
            std::ptr::null()
        } else {
            CFBundleGetValueForInfoDictionaryKey(plist, key)
        };
        if !key.is_null() {
            CFRelease(key);
        }
        let mut name: Option<String> = None;
        if !value.is_null() {
            let mut buffer = [0u8; PATH_BYTES as usize];
            if CFStringGetFileSystemRepresentation(value, buffer.as_mut_ptr(), PATH_BYTES) != 0 {
                name = Some(
                    CStr::from_ptr(buffer.as_ptr().cast::<c_char>())
                        .to_string_lossy()
                        .into_owned(),
                );
            }
        }
        CFRelease(plist);
        name
    };
    // A name the dictionary gives is a file name; never accept a path.
    name.filter(|name| !name.is_empty() && !name.contains('/'))
}
