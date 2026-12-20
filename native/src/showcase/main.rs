//! A visual showcase of the native instrument on the real engine: three looks over one
//! instrument, an effect lab, and measurement switches. Same samples, keys, velocity, choke and
//! panic as `brownnote-native`; nothing here touches the audio callback.

mod lab;
mod latency;
#[cfg(test)]
mod motion_tests;
mod params;
mod state;
#[cfg(test)]
mod tests;
mod view;

use brownnote_native::{
    kit::{DEFAULT_SAMPLES, Kit},
    look::{
        controls::Skin,
        fx::{self, KINDS, Look},
        theme::{FxLevel, Metal, ThemeId},
    },
    output::Output,
};
use state::{Options, State, View};
use std::path::PathBuf;

struct Args {
    options: Options,
    samples: PathBuf,
    no_audio: bool,
    probe: bool,
    partial: bool,
    report_damage: bool,
}

fn args(args: Vec<String>) -> Result<Args, String> {
    let mut out = Args {
        options: Options::default(),
        samples: DEFAULT_SAMPLES.into(),
        no_audio: false,
        probe: false,
        partial: false,
        report_damage: false,
    };
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("{name} requires a value"));
        match arg.as_str() {
            "--look" => {
                let name = value("--look")?;
                out.options.theme = ThemeId::parse(&name)
                    .ok_or(format!("Unknown look {name}: bunker, space or afterhours"))?;
            }
            "--fx" => {
                let name = value("--fx")?;
                out.options.fx = FxLevel::parse(&name)
                    .ok_or(format!("Unknown --fx {name}: full, light or off"))?;
            }
            "--only" => {
                let mut mask = 0;
                for name in value("--only")?.split(',') {
                    let kind = KINDS
                        .iter()
                        .find(|(_, n)| n.eq_ignore_ascii_case(name))
                        .ok_or(format!("Unknown effect {name}"))?;
                    mask |= 1 << kind.0;
                }
                out.options.mask = mask;
            }
            "--reduced-motion" => out.options.reduced_motion = true,
            "--lab" => out.options.view = View::Lab,
            "--partial-frames" => out.partial = true,
            "--report-damage" => out.report_damage = true,
            "--probe" => out.probe = true,
            "--samples" => out.samples = value("--samples")?.into(),
            "--no-audio" => out.no_audio = true,
            _ => return Err(format!("Unknown showcase option: {arg}")),
        }
    }
    Ok(out)
}

fn warm_kinds(options: &Options) -> impl Iterator<Item = u32> {
    let skin = Skin {
        theme: options.theme.theme(),
        fx: options.fx,
        reduced_motion: options.reduced_motion,
        mask: options.mask,
    };
    KINDS
        .into_iter()
        .map(|(kind, _)| kind)
        .filter(move |&kind| {
            // The lab uses its own full-tier sample cells, including a frosted lens.
            if options.view == View::Lab {
                return kind != fx::RIPPLE || !skin.reduced_motion;
            }
            skin.uses(kind)
                && match kind {
                    fx::GLASS => false,
                    fx::GRAIN => skin.theme.surfaces.display_grain > 0.0,
                    fx::METAL => skin.theme.materials.trim != Metal::None,
                    _ => true,
                }
        })
}

fn main() {
    let args = match args(rune::extra_args().to_vec()) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let mut look = if args.probe {
        let label = format!(
            "{}/{}{}",
            args.options.theme.slug(),
            args.options.fx.slug(),
            if args.options.mask == fx::ALL_KINDS {
                String::new()
            } else {
                format!("/mask {:#x}", args.options.mask)
            }
        );
        Look::probed(&label)
    } else {
        Look::default()
    };
    look = look.with_partial_frames(args.partial);
    look.prewarm(warm_kinds(&args.options));
    let kit = Kit::load(&args.samples);
    let samples = kit.samples.clone();
    let output = if rune::is_headless() || args.no_audio {
        Output::virtual_driver(
            samples,
            if rune::is_headless() {
                "Headless: no audio device".into()
            } else {
                "Audio off (--no-audio)".into()
            },
            false,
        )
    } else {
        Output::open(samples)
            .unwrap_or_else(|e| Output::virtual_driver(kit.samples.clone(), e.to_string(), true))
    };
    let options = args.options;
    let app = rune::App::new(rune::AppSpec {
        min_size: Some((820.0, 600.0)),
        on_key: Some(state::on_key),
        poll: Some(state::poll),
        setup: Some(state::setup),
        scenes: state::SCENES,
        ..rune::AppSpec::new(
            "Brownnote · Look showcase",
            (1120.0, 800.0),
            || State::headless(&Options::default()),
            view::view,
        )
    })
    .init(move || State::new(kit, output, &options))
    .compositor(look);
    let app = if args.report_damage {
        app.on_frame_drawn(|rt| match rt.frame_damage().presented {
            Some(rune::PresentedDamage::Rects(rects)) if !rects.is_empty() => {
                println!("damage partial")
            }
            Some(rune::PresentedDamage::Whole(reason)) => println!("damage whole {reason}"),
            _ => println!("damage empty"),
        })
    } else {
        app
    };
    if args.probe {
        app.on_frame_encoded(latency::frame).run();
    } else {
        app.run();
    }
}
