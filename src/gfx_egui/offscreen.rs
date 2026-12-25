//! Windowless rendering for [`crate::gfx::snapshot`]: egui laid out over a
//! fixed screen rect and painted by [`super::rasterizer::SoftwareRenderer`]
//! into an offscreen RGBA8 buffer, so no compositor, GPU, or frame callback
//! is involved.

use super::rasterizer::SoftwareRenderer;
use super::{apply_theme, draw, screenshot_event, Shared};
use crate::gfx::{App, Event, GfxError, Snapshot, SnapshotOptions, WindowOptions};

/// Frames laid out before painting: enough for egui's first-frame sizing
/// pass, text-field focus and scroll-to-selection to settle.
const SETTLE_FRAMES: usize = 3;

pub(crate) fn snapshot(
    options: &WindowOptions,
    snapshot_options: &SnapshotOptions,
    app: &mut dyn App,
) -> Result<Snapshot, GfxError> {
    let ppp = snapshot_options.scale_factor;
    let (width, height) = pixel_size((options.size.0 * ppp, options.size.1 * ppp));
    let ctx = egui::Context::default();
    ctx.set_pixels_per_point(ppp);
    let mut theme = options.theme;
    apply_theme(&ctx, theme);

    let mut renderer = SoftwareRenderer::new();
    let mut output = None;
    for frame_index in 0..SETTLE_FRAMES {
        let frame_time = if frame_index + 1 == SETTLE_FRAMES {
            snapshot_options.time_secs.unwrap_or(0.0)
        } else {
            0.0
        };
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(options.size.0, options.size.1),
            )),
            time: Some(frame_time),
            focused: true,
            ..egui::RawInput::default()
        };
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(ppp);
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
    let jobs = ctx.tessellate(output.shapes, ppp);
    let clear = super::clear_color(&ctx, theme, options.transparent);
    renderer.paint(width, height, ppp, &jobs, clear);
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
    fn chat_fixture_renders_markdown_in_both_palettes() {
        for mode in [crate::gfx::ThemeMode::Dark, crate::gfx::ThemeMode::Light] {
            let options = WindowOptions::new("chat")
                .size(460.0, 640.0)
                .theme(crate::gfx::Theme::with_mode(mode));
            let mut chat = super::widget_fixture::ChatPanel::new();
            let shot = crate::gfx::snapshot(&options, &mut chat).expect("software snapshot");
            assert_eq!((shot.width(), shot.height()), (460, 640));
            let bg = &shot.rgba()[..4];
            let painted = shot
                .rgba()
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| *px != bg)
                .count();
            assert!(painted > 8000, "{mode:?}: {painted} painted pixels");
            assert!(chat.waker.is_some(), "the scene took its repaint handle");
            // A shorter stream state of the same reply renders too.
            chat.shown = super::widget_fixture::CHAT_REPLY.len() / 2;
            crate::gfx::snapshot(&options, &mut chat).expect("mid-stream snapshot");
        }
    }

    #[test]
    fn pixel_size_rounds_and_clamps() {
        assert_eq!(pixel_size((640.4, 479.6)), (640, 480));
        assert_eq!(pixel_size((0.2, 1.0e9)), (1, 16384));
    }

    #[test]
    fn snapshot_with_supports_hidpi_scale_factors_150_and_200() {
        for (scale, expected_w, expected_h) in [(1.5_f32, 300_u32, 150_u32), (2.0, 400, 200)] {
            let mut app = Ui(0);
            let options = WindowOptions::new("hidpi").size(200.0, 100.0);
            let snap_opts = crate::gfx::SnapshotOptions::new().scale_factor(scale);
            let shot = crate::gfx::snapshot_with(&options, &snap_opts, &mut app)
                .expect("HiDPI software snapshot");
            assert_eq!((shot.width(), shot.height()), (expected_w, expected_h));
            assert_eq!(shot.rgba().len(), (expected_w * expected_h * 4) as usize);
            let bg = &shot.rgba()[..4];
            let painted = shot
                .rgba()
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| *px != bg)
                .count();
            assert!(
                painted > 200,
                "expected scaled UI pixels at {scale}x, got {painted}"
            );
        }
    }

    #[test]
    fn snapshot_with_injected_clock_toggles_secret_caret_blink() {
        struct SecretUi(String);
        impl App for SecretUi {
            fn frame(&mut self, frame: &mut Frame<'_>) {
                frame.secret_input_labelled("Password", &mut self.0, false);
            }
        }
        let options = WindowOptions::new("caret").size(260.0, 80.0);
        let mut app_on = SecretUi(String::new());
        let shot_on = crate::gfx::snapshot_with(
            &options,
            &crate::gfx::SnapshotOptions::new().time_secs(0.0),
            &mut app_on,
        )
        .expect("caret-on snapshot");
        let mut app_off = SecretUi(String::new());
        let shot_off = crate::gfx::snapshot_with(
            &options,
            &crate::gfx::SnapshotOptions::new().time_secs(1.2),
            &mut app_off,
        )
        .expect("caret-off snapshot");
        assert_eq!(
            (shot_on.width(), shot_on.height()),
            (shot_off.width(), shot_off.height())
        );
        let diff_pixels = shot_on
            .rgba()
            .as_chunks::<4>()
            .0
            .iter()
            .zip(shot_off.rgba().as_chunks::<4>().0.iter())
            .filter(|(a, b)| a != b)
            .count();
        assert!(
            diff_pixels > 10 && diff_pixels < 400,
            "expected caret blink diff (solid t=0.0 vs off t=1.2), got {diff_pixels} differing pixels"
        );
    }

    #[test]
    fn snapshot_with_rejects_invalid_scale_or_time() {
        let mut app = Ui(0);
        let options = WindowOptions::new("bad").size(200.0, 100.0);
        for bad_scale in [0.0_f32, -1.0, f32::NAN, 16.0] {
            let err = crate::gfx::snapshot_with(
                &options,
                &crate::gfx::SnapshotOptions::new().scale_factor(bad_scale),
                &mut app,
            )
            .unwrap_err();
            assert_eq!(err.kind(), crate::gfx::GfxErrorKind::InvalidOptions);
        }
        for bad_time in [-0.1_f64, f64::NAN, f64::INFINITY] {
            let err = crate::gfx::snapshot_with(
                &options,
                &crate::gfx::SnapshotOptions::new().time_secs(bad_time),
                &mut app,
            )
            .unwrap_err();
            assert_eq!(err.kind(), crate::gfx::GfxErrorKind::InvalidOptions);
        }
    }
}

#[cfg(test)]
use crate::gfx;

#[cfg(test)]
#[path = "../../tests/support/gfx_widgets.rs"]
mod widget_fixture;
