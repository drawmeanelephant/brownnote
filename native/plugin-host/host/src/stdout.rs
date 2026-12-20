//! The protocol's private stdout.
//!
//! Plugins may print to stdout. Keep a private copy of stdout for the
//! protocol and point the process's standard output at stderr, so stray
//! output cannot corrupt a frame.
use std::{
    fs::File,
    io::{self, Write},
};

#[cfg(unix)]
use std::os::fd::AsFd;
#[cfg(windows)]
use std::os::windows::io::{AsHandle, AsRawHandle};

#[cfg(unix)]
unsafe extern "C" {
    fn dup2(old: i32, new: i32) -> i32;
}

#[cfg(windows)]
unsafe extern "system" {
    fn SetStdHandle(which: u32, handle: *mut std::ffi::c_void) -> i32;
}

#[cfg(windows)]
unsafe extern "C" {
    fn _dup2(old: i32, new: i32) -> i32;
}

#[cfg(unix)]
pub fn protocol_output() -> io::Result<File> {
    let protocol = io::stdout().as_fd().try_clone_to_owned()?;
    io::stdout().flush()?;
    // SAFETY: dup2 on the process's own standard descriptors.
    if unsafe { dup2(2, 1) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(File::from(protocol))
}

/// Both layers need redirecting on Windows: `_dup2` retargets the C
/// runtime's descriptor table, which caches the original stdout handle at
/// startup, for plugin `printf`; `SetStdHandle` retargets the Win32 handle
/// that Rust's `stdout()` resolves per call.
#[cfg(windows)]
pub fn protocol_output() -> io::Result<File> {
    const STD_OUTPUT_HANDLE: u32 = -11_i32 as u32;
    let protocol = io::stdout().as_handle().try_clone_to_owned()?;
    io::stdout().flush()?;
    // SAFETY: defined operations on the process's own standard streams.
    if unsafe { _dup2(2, 1) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: SetStdHandle on the process's own standard handles; the
    // stderr handle is valid for the process's lifetime.
    if unsafe { SetStdHandle(STD_OUTPUT_HANDLE, io::stderr().as_handle().as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(File::from(protocol))
}
