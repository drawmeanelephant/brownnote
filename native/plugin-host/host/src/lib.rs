//! The library behind the helper binaries: the plugin FFI modules, the wire
//! types they share, and the stdout handoff that keeps plugin output out of
//! the protocol stream.
//!
//! `brownnote-plugin-host` and `brownnote-clap-live` are thin entry points
//! over these modules. `vst3-host` depends on the crate for [`protocol`] and
//! [`protocol_output`], so no binary carries its own copy of either.
//!
//! This is a separate Cargo workspace because the native crate denies
//! `unsafe` code. All plugin FFI lives here.
pub mod clap;
pub mod clap_helper;
pub mod clap_live;
pub mod ladspa;
pub mod ladspa_helper;
pub mod protocol;
mod stdout;

pub use stdout::protocol_output;
