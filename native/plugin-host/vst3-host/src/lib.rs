//! VST3 hosting for Brownnote: one plugin per process, spoken to over a
//! pipe. `brownnote-vst3` is the binary; `native/docs/vst3-hosting.md` is
//! the architecture and `decisions.md` D23–D32 the decisions.
//!
//! This is a separate Cargo workspace because the native crate denies
//! `unsafe` code. Every dereference of plugin code is here, in [`com`]
//! (objects the plugin calls) and [`instance`] (calls into the plugin).
#![deny(unsafe_op_in_unsafe_fn)]

pub mod bundle;
pub mod com;
pub mod editor;
pub mod factory;
pub mod instance;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod scan;
mod sys;
