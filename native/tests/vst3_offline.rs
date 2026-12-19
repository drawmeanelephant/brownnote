//! Real Airwindows Consolidated VST3 via the application's offline renderer.
//! Set BROWNNOTE_VST3_HELPER to brownnote-vst3 and BROWNNOTE_VST3_EFFECT to
//! the extracted bundle. BROWNNOTE_REQUIRE_VST3_EFFECT=1 forbids skipping.
#![allow(clippy::unwrap_used)]

use brownnote_native::pedals::offline::{
    self, Backend, Cancel, HelperCommand, Helpers, Layout, Limits, Param, RenderPolicy, Request,
    Source, Stage,
};
use std::path::PathBuf;

const AIRWINDOWS: &str = "ABCDEF019182FAEB44746872616C4658";
const RATE: u32 = 48_000;

#[test]
fn airwindows_vst3_renders_wet_stereo_tail_edits_and_reloads_state() {
    let Some(bundle) = std::env::var_os("BROWNNOTE_VST3_EFFECT").map(PathBuf::from) else {
        assert!(
            std::env::var_os("BROWNNOTE_REQUIRE_VST3_EFFECT").is_none(),
            "BROWNNOTE_VST3_EFFECT must point to Airwindows Consolidated.vst3"
        );
        println!("SKIP: BROWNNOTE_VST3_EFFECT not supplied");
        return;
    };
    let helpers = Helpers::new().with(
        Backend::Vst3,
        HelperCommand {
            program: std::env::var_os("BROWNNOTE_VST3_HELPER")
                .expect("set BROWNNOTE_VST3_HELPER")
                .into(),
            args: vec!["offline".into()],
        },
    );
    let limits = Limits::default();
    let cancel = Cancel::new();
    let info = offline::probe(
        &helpers,
        Backend::Vst3,
        AIRWINDOWS,
        &bundle,
        RATE,
        Layout::Stereo,
        &limits,
        &cancel,
    )
    .unwrap();
    assert_eq!(info.plugin.backend, Backend::Vst3);
    assert_eq!(info.plugin.id, AIRWINDOWS);
    let mix = info
        .params
        .iter()
        .find(|p| p.name == "Dry/Wet")
        .expect("the default Galactic reverb exposes Dry/Wet");
    let input: Vec<f32> = (0..12_000)
        .map(|n| 0.5 * (std::f32::consts::TAU * 440.0 * n as f32 / RATE as f32).sin())
        .collect();
    let mut request = Request {
        source: Source {
            channels: 1,
            rate: RATE,
            samples: input.into(),
        },
        chain: vec![Stage {
            plugin: info.plugin,
            location: bundle,
            params: vec![],
            state: None,
        }],
        policy: RenderPolicy::standard(Layout::Stereo, RATE),
    };
    let render = |req: &Request| {
        let out = offline::render(req, &helpers, &limits, &cancel).unwrap();
        assert_eq!((out.rate, out.layout), (RATE, Layout::Stereo));
        assert_eq!(out.stages[0].plugin, req.chain[0].plugin);
        assert!(out.samples.iter().all(|s| s.is_finite()));
        assert!(out.samples.iter().any(|s| s.abs() > 0.001));
        out
    };
    let wet = render(&request);
    let report = &wet.stages[0];
    println!(
        "{} {}: {} frames, {} tail",
        report.name,
        report.plugin.version,
        wet.frames(),
        report.tail_frames
    );
    assert!(report.tail_frames > RATE as usize);
    assert!(!report.tail_capped);
    assert!(
        wet.samples[wet.source_frames * 2..]
            .iter()
            .any(|s| s.abs() > 0.001)
    );
    request.chain[0].params.push(Param {
        id: mix.id,
        value: 0.5,
    });
    let half = render(&request);
    assert_ne!(wet.identity, half.identity);
    let changed = wet
        .samples
        .iter()
        .zip(half.samples.iter())
        .any(|(a, b)| (a - b).abs() > 0.001);
    assert!(changed, "the mix edit should change audible samples");
    let state = half.stages[0]
        .state
        .clone()
        .expect("the plugin saves state");
    assert!(!state.is_empty());
    request.chain[0].state = Some(state);
    request.chain[0].params.clear();
    let restored = render(&request);
    assert_ne!(restored.identity, wet.identity);
    // Check the direct signal before the first reflection. The reverb
    // tail uses random modulation and need not be byte-identical.
    let onset = |out: &offline::Rendered| {
        out.samples[..128]
            .iter()
            .copied()
            .map(f32::abs)
            .fold(0.0, f32::max)
    };
    assert!(onset(&wet) < 0.001);
    assert!(onset(&half) > 0.01);
    assert!((onset(&restored) - onset(&half)).abs() < 0.00001);
    assert!(restored.stages[0].state.is_some());
}
