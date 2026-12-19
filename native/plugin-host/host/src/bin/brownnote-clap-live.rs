//! Live CLAP instrument helper: one instrument instance per process for the
//! native app's live worker. The wire protocol is specified in
//! `native/src/plugins/LIVE_PROTOCOL.md`.
//!
//! Usage: `brownnote-clap-live`
use brownnote_plugin_host::{clap_live, protocol_output};
use std::{io, process::ExitCode};

fn main() -> ExitCode {
    let output = match protocol_output() {
        Ok(output) => output,
        Err(error) => {
            eprintln!("brownnote-clap-live: {error}");
            return ExitCode::from(2);
        }
    };
    ExitCode::from(clap_live::serve(io::stdin().lock(), output))
}
