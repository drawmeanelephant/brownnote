//! Native readback fixture for tests/check_damage.py. Advance only after
//! capturing each frame so that GPU speed cannot change the pictures.
use brownnote_native::look::{
    fx::{self, Look, Settling},
    theme::{GlowKind, Hex},
};
use rune::{App, AppSpec, Cx, El, Tx, col};

#[derive(Default)]
struct Scene {
    step: usize,
    pending: bool,
    directory: std::path::PathBuf,
}

impl Settling for Scene {
    fn settling(&self, _: f64) -> bool {
        true
    }
}

const POSITIONS: [Option<f32>; 7] = [
    None,
    Some(24.),
    Some(76.),
    Some(108.),
    Some(160.),
    Some(208.),
    None,
];

fn view(s: &Scene, _: &mut Cx<Scene>) -> El {
    let mut panel = col().fill(Hex(0x152334).color());
    if let Some(x) = POSITIONS[s.step % POSITIONS.len()] {
        panel = panel.child(
            col()
                .absolute(x, 90.)
                .w(24.)
                .h(48.)
                .fill(Hex(0xffb020).color()),
        );
    }
    let mut overlay = col()
        .absolute(100., 70.)
        .w(100.)
        .h(90.)
        .fill(Hex(0x3388cc).alpha(0.35))
        .child(fx::glow(GlowKind::Soft, Hex(0xaaddff), 0.8, 8., 1., 5.));
    if s.step / POSITIONS.len() == 1 {
        overlay = overlay.child(fx::glass(0.35, Hex(0xaaddff), 0.2, 5.));
    }
    panel.child(overlay).child(fx::grain(0.08, 0.))
}

fn poll(s: &mut Scene, _: f64, tx: &mut Tx) -> bool {
    if s.pending {
        return false;
    }
    s.pending = true;
    tx.capture_frame(|s: &mut Scene, result, tx| {
        let Ok(frame) = result else {
            panic!("window readback failed: {result:?}");
        };
        if let Err(err) = std::fs::write(s.directory.join(format!("{}.rgba", s.step)), &frame.rgba)
        {
            panic!("cannot write capture: {err}");
        }
        s.step += 1;
        if s.step == POSITIONS.len() * 3 {
            tx.quit();
        } else {
            s.pending = false;
        }
    });
    true
}

fn main() {
    let Some(directory) = std::env::var_os("BROWNNOTE_CAPTURE_DIR") else {
        panic!("run through tests/check_damage.py");
    };
    let partial = rune::extra_args().iter().any(|a| a == "--partial-frames");
    let look = if rune::extra_args().iter().any(|a| a == "--probe") {
        Look::probed("damage")
    } else {
        Look::default()
    };
    App::new(AppSpec {
        poll: Some(poll),
        ..AppSpec::new("Damage check", (360., 240.), Scene::default, view)
    })
    .init(move || Scene {
        directory: directory.into(),
        ..Scene::default()
    })
    .compositor(look.with_partial_frames(partial))
    .on_frame_drawn(|rt| {
        let mode = match rt.frame_damage().presented {
            Some(rune::PresentedDamage::Rects(rects)) if !rects.is_empty() => "partial",
            Some(rune::PresentedDamage::Whole(_)) => "whole",
            _ => "empty",
        };
        println!("step {} {mode}", rt.state.step);
    })
    .run();
}
