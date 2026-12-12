//! Windowless rendering for [`crate::gfx::snapshot`]: egui laid out over a
//! fixed screen rect and painted by [`super::rasterizer::SoftwareRenderer`]
//! into an offscreen RGBA8 buffer, so no compositor, GPU, or frame callback
//! is involved.

use super::rasterizer::SoftwareRenderer;
use super::{apply_theme, draw, screenshot_event, Shared};
use crate::gfx::{App, Event, GfxError, Snapshot, WindowOptions};

/// Frames laid out before painting: enough for egui's first-frame sizing
/// pass, text-field focus and scroll-to-selection to settle.
const SETTLE_FRAMES: usize = 3;

pub(crate) fn snapshot(options: &WindowOptions, app: &mut dyn App) -> Result<Snapshot, GfxError> {
    let (width, height) = pixel_size(options.size);
    let ctx = egui::Context::default();
    let mut theme = options.theme;
    apply_theme(&ctx, theme);

    let mut renderer = SoftwareRenderer::new();
    let mut output = None;
    for _ in 0..SETTLE_FRAMES {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(options.size.0, options.size.1),
            )),
            ..egui::RawInput::default()
        };
        let mut shared = Shared::new(Vec::new());
        let mut full = ctx.run_ui(input, |ui| {
            draw(ui, options.transparent, &mut shared, &mut |frame| {
                app.frame(frame)
            });
        });
        for (id, delta) in &full.textures_delta.set {
            renderer.update_texture(*id, delta);
        }
        for id in &full.textures_delta.free {
            renderer.free_texture(id);
        }
        full.textures_delta.clear();
        output = Some(full);
        if let Some(next) = shared.theme {
            theme = next;
            apply_theme(&ctx, theme);
        }
    }
    let Some(output) = output else {
        unreachable!("SETTLE_FRAMES is non-zero");
    };
    let jobs = ctx.tessellate(output.shapes, output.pixels_per_point);
    let clear = super::clear_color(&ctx, theme, options.transparent);
    renderer.paint(width, height, 1.0, &jobs, clear);
    let image = renderer.snapshot_image(width, height);
    match screenshot_event(&image) {
        Event::Screenshot {
            width,
            height,
            rgba,
        } => Ok(Snapshot::new(width, height, rgba)),
        _ => unreachable!("screenshot_event builds Event::Screenshot"),
    }
}

/// Logical size to whole pixels at one pixel per point, at least 1x1.
fn pixel_size((width, height): (f32, f32)) -> (u32, u32) {
    let clamp = |value: f32| {
        // Validated finite and positive by `WindowOptions::validate`.
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped"
        )]
        let pixels = value.round().clamp(1.0, 16384.0) as u32;
        pixels
    };
    (clamp(width), clamp(height))
}

#[cfg(test)]
mod tests {
    use super::pixel_size;
    use crate::gfx::{App, Frame, WindowOptions};

    struct Ui(u32);
    impl App for Ui {
        fn frame(&mut self, frame: &mut Frame<'_>) {
            self.0 += 1;
            frame.heading("snapshot");
            frame.button("a button");
        }
    }

    #[test]
    fn snapshot_paints_the_ui_without_a_window() {
        let mut app = Ui(0);
        let options = WindowOptions::new("t").size(200.0, 100.0);
        let shot = crate::gfx::snapshot(&options, &mut app).expect("software snapshot");
        assert_eq!(app.0, 3, "settling frames");
        assert_eq!((shot.width(), shot.height()), (200, 100));
        assert_eq!(shot.rgba().len(), 200 * 100 * 4);
        let first = &shot.rgba()[..4];
        assert_eq!(first[3], 255, "opaque panel");
        assert!(
            shot.rgba().as_chunks::<4>().0.iter().any(|px| px != first),
            "text was drawn over the panel"
        );
    }

    #[test]
    fn utility_panel_fixture_renders_both_palettes() {
        for mode in [crate::gfx::ThemeMode::Dark, crate::gfx::ThemeMode::Light] {
            let options = WindowOptions::new("widgets")
                .size(360.0, 340.0)
                .theme(crate::gfx::Theme::with_mode(mode));
            let shot = crate::gfx::snapshot(&options, &mut super::widget_fixture::StatusPanel)
                .expect("software snapshot");
            assert_eq!((shot.width(), shot.height()), (360, 340));
            let bg = &shot.rgba()[..4];
            let painted = shot
                .rgba()
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| *px != bg)
                .count();
            assert!(painted > 2000, "fixture contains text, bar and sparkline");
            // No pixels should reach the last four rows: all content fits.
            assert!(shot.rgba()[(360 * 336 * 4)..]
                .as_chunks::<4>()
                .0
                .iter()
                .all(|px| px == bg));
        }
    }

    #[test]
    fn pixel_size_rounds_and_clamps() {
        assert_eq!(pixel_size((640.4, 479.6)), (640, 480));
        assert_eq!(pixel_size((0.2, 1.0e9)), (1, 16384));
    }
}

#[cfg(test)]
use crate::gfx;

#[cfg(test)]
#[path = "../../tests/support/gfx_widgets.rs"]
mod widget_fixture;
