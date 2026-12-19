//! `brownnote-vst3`: the VST3 helper. One role per process, one plugin per
//! process, spoken to over stdin and stdout.
//!
//! Usage: `brownnote-vst3 scan <bundle>` (reads the factory and exits),
//! `brownnote-vst3 live` (a live instrument) or `brownnote-vst3 offline`
//! (an effect in an offline render). The wire protocols are specified in
//! `native/src/plugins/LIVE_PROTOCOL.md` and
//! `native/src/pedals/offline/PROTOCOL.md`.
use brownnote_plugin_host::clap::InputEvent;
use brownnote_plugin_host::protocol_output;
use brownnote_plugin_host::{
    clap_live::{self, Message},
    protocol::{self, FromHelper, ToHelper},
};
use brownnote_vst3_host::instance::Audio;
use brownnote_vst3_host::{
    editor::{self, Editor},
    instance::{Result, Session},
    scan,
};
use std::{io, path::PathBuf, process::ExitCode};
use std::{io::Write, sync::mpsc, thread, time::Duration};

const USAGE: &str = "usage: brownnote-vst3 scan <bundle>\n       brownnote-vst3 live\n       brownnote-vst3 offline";
const USAGE_ERROR: u8 = 2;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(role) = args.first() else {
        eprintln!("{USAGE}");
        return ExitCode::from(USAGE_ERROR);
    };
    let output = match protocol_output() {
        Ok(output) => output,
        Err(error) => {
            eprintln!("brownnote-vst3: {error}");
            return ExitCode::from(USAGE_ERROR);
        }
    };
    let code = match (role.as_str(), args.get(1)) {
        ("scan", Some(path)) => scan::run(&PathBuf::from(path), &mut io::BufWriter::new(output)),
        ("live" | "offline", None) => {
            let mut out = io::BufWriter::new(output);
            match serve(role == "live", &mut out) {
                Ok(()) => 0,
                Err(code) => {
                    let _ = protocol::write(
                        &mut out,
                        FromHelper::Error {
                            code,
                            message: code,
                        },
                    );
                    3
                }
            }
        }
        _ => {
            eprintln!("{USAGE}");
            USAGE_ERROR
        }
    };
    ExitCode::from(code)
}

enum Request {
    Save,
    Editor,
    Edit(u32, f64),
}

type Response = Result<Vec<u8>>;

fn serve(live: bool, out: &mut (impl Write + Send)) -> Result<()> {
    let mut input = io::BufReader::new(io::stdin());
    let Some(ToHelper::Open(open, state)) =
        protocol::read(&mut input).map_err(|_| "bad-message")?
    else {
        return Err("bad-message");
    };
    let gui = live && editor::init();
    let session = Session::open(&open, state, live)?;
    protocol::write(out, FromHelper::Ready(&session.info)).map_err(|_| "write-error")?;
    let mut view: Option<Editor> = None;
    thread::scope(|scope| {
        let (send, recv) = mpsc::sync_channel(1);
        let (respond, reply) = mpsc::sync_channel(1);
        let audio = session.audio();
        let worker = scope.spawn(move || {
            let request = move |message| {
                send.send(message).map_err(|_| "helper-closed")?;
                reply.recv().map_err(|_| "helper-closed")?
            };
            stream(live, audio, input, out, request)
        });
        let mut refreshed = std::time::Instant::now();
        loop {
            if gui && view.is_some() {
                editor::pump();
                if refreshed.elapsed() >= Duration::from_millis(100) {
                    let _ = session.refresh();
                    refreshed = std::time::Instant::now();
                }
            }
            let result = match recv.recv_timeout(Duration::from_millis(8)) {
                Ok(Request::Edit(id, value)) => session.edit(id, value).map(|_| vec![]),
                Ok(Request::Save) => session.save().map(|state| {
                    let mut data = vec![u8::from(state.is_some())];
                    data.extend(state.unwrap_or_default());
                    data
                }),
                Ok(Request::Editor) => open_view(gui, &session, &mut view),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            if respond.send(result).is_err() {
                break;
            }
        }
        worker.join().map_err(|_| "process-failed")?
    })
}

fn open_view(gui: bool, session: &Session, view: &mut Option<Editor>) -> Response {
    if let Some(editor) = view.as_ref() {
        editor.focus();
    } else if let Some(c) = &session.controller
        && gui
    {
        *view = Some(Editor::open(c).map_err(|msg| {
            eprintln!("{msg}");
            "unsupported"
        })?);
    } else {
        return Err("unsupported");
    }
    Ok(vec![])
}

fn stream(
    live: bool,
    mut audio: Audio<'_>,
    mut input: impl io::Read,
    out: &mut impl Write,
    request: impl Fn(Request) -> Response,
) -> Result<()> {
    loop {
        let reply = if live {
            match clap_live::read(&mut input).map_err(|_| "bad-message")? {
                Some(Message::Process { frames, events }) => {
                    for event in &events {
                        if let InputEvent::Param { id, value, .. } = event {
                            request(Request::Edit(*id, *value))?;
                        }
                    }
                    let samples = audio.process(frames, events, &[])?;
                    clap_live::write_block(out, frames, &samples, &[])
                }
                Some(Message::SaveState) => {
                    let tag = if audio.take_dirty() { b'U' } else { b'T' };
                    clap_live::frame(out, tag, &request(Request::Save)?)
                }
                Some(command @ (Message::Query | Message::Editor)) => {
                    let (tag, response) = if matches!(command, Message::Query) {
                        (b'Q', audio.query())
                    } else {
                        (b'G', request(Request::Editor))
                    };
                    match response {
                        Ok(data) => clap_live::frame(out, tag, &data),
                        Err(code) => protocol::write(
                            out,
                            FromHelper::Error {
                                code,
                                message: code,
                            },
                        ),
                    }
                }
                Some(Message::End) => break,
                Some(Message::Open(..)) => return Err("bad-message"),
                None => return Ok(()),
            }
        } else {
            match protocol::read(&mut input).map_err(|_| "bad-message")? {
                Some(ToHelper::Process { frames, samples }) => {
                    let block = audio.process(frames, vec![], &samples)?;
                    protocol::write(out, FromHelper::Block(&block))
                }
                Some(ToHelper::End) => break,
                Some(ToHelper::Open(..)) => return Err("bad-message"),
                None => return Ok(()),
            }
        };
        reply.map_err(|_| "write-error")?;
    }
    clap_live::frame(out, b'D', &request(Request::Save)?).map_err(|_| "write-error")
}
