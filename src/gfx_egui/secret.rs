//! Append-only masked editing: never hand plaintext to egui's TextEdit.
use crate::gfx::{Event, SecretInput};
use std::time::Duration;
use zeroize::{Zeroize, Zeroizing};

const LIMIT: usize = 65_536;
/// The caret is solid this long after an edit, then blinks.
const SOLID_SECS: f64 = 0.5;
/// Half of the blink period: on for this long, then off for this long.
const HALF_BLINK_SECS: f64 = 0.53;

/// Per-field state kept in egui's temp memory.
#[derive(Clone, Copy)]
struct FieldState {
    /// `Context::input().time` of the last edit, or of the first draw.
    last_edit: f64,
}

/// Whether the caret is drawn `since_edit` seconds after the last edit, and
/// how long until that changes.
fn caret_phase(since_edit: f64) -> (bool, Duration) {
    let since_edit = since_edit.max(0.0);
    if since_edit < SOLID_SECS {
        return (true, Duration::from_secs_f64(SOLID_SECS - since_edit));
    }
    let phase = (since_edit - SOLID_SECS) % (2.0 * HALF_BLINK_SECS);
    if phase < HALF_BLINK_SECS {
        (true, Duration::from_secs_f64(HALF_BLINK_SECS - phase))
    } else {
        (
            false,
            Duration::from_secs_f64(2.0 * HALF_BLINK_SECS - phase),
        )
    }
}

pub(super) fn field(
    ui: &mut egui::Ui,
    events: &mut Vec<Event>,
    value: &mut String,
    multiline: bool,
    label: Option<&str>,
) -> SecretInput {
    prepare(value);
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let (field, label_rect, masked) = draw_masked(ui, value, multiline, &font);
    let response = ui.interact(field.rect, field.id.with("secret"), egui::Sense::click());
    describe(&response, label, ui.is_enabled());
    let state_id = response.id.with("state");
    let previous = ui.ctx().data(|d| d.get_temp::<FieldState>(state_id));
    // The first frame the field is drawn it takes focus outright, even from
    // another widget: a prompt window is opened to be typed into.
    if ui.is_enabled()
        && (previous.is_none() || response.clicked() || ui.ctx().memory(|m| m.focused().is_none()))
    {
        response.request_focus();
    }
    let focused = ui.is_enabled() && response.has_focus();
    // An inactive window draws no caret (it cannot take keys): the caller shows
    // why instead, and `focused` tells it which case it is in.
    let window_focused = ui.ctx().input(|i| i.focused);
    let mut outcome = SecretInput {
        focused: focused && window_focused,
        ..SecretInput::default()
    };
    ui.ctx().input_mut(|input| {
        for event in &mut input.events {
            match event {
                egui::Event::Text(text)
                | egui::Event::Paste(text)
                | egui::Event::Ime(egui::ImeEvent::Commit(text)) => {
                    if focused && value.len() + text.len() <= LIMIT {
                        for c in text
                            .chars()
                            .filter(|c| !c.is_control() || (*c == '\n' && multiline))
                        {
                            value.push(c);
                            outcome.changed = true;
                        }
                    }
                    text.zeroize();
                }
                egui::Event::Ime(egui::ImeEvent::Preedit { text, .. }) => text.zeroize(),
                egui::Event::Key {
                    key: egui::Key::Backspace,
                    pressed: true,
                    ..
                } if focused => {
                    if let Some((index, _)) = value.char_indices().last() {
                        let old = Zeroizing::new(value.clone());
                        value.zeroize();
                        value.push_str(&old[..index]);
                        outcome.changed = true;
                    }
                }
                egui::Event::Key {
                    key: egui::Key::Enter,
                    pressed: true,
                    repeat,
                    modifiers,
                    ..
                } if focused => {
                    if !multiline || modifiers.command || modifiers.ctrl || modifiers.mac_cmd {
                        outcome.submitted |= !*repeat;
                    } else if value.len() < LIMIT {
                        value.push('\n');
                        outcome.changed = true;
                    }
                }
                _ => {}
            }
        }
        for event in &mut input.raw.events {
            scrub(event);
        }
        // Field-owned keys must never also activate a button, including on retry.
        if focused {
            input.events.retain(|e| {
                !matches!(
                    e,
                    egui::Event::Key {
                        key: egui::Key::Enter | egui::Key::Space | egui::Key::Backspace,
                        ..
                    }
                )
            });
        }
    });
    scrub_facade(events);
    if outcome.changed {
        ui.ctx().request_repaint();
    }
    let since_edit = note_edit(ui.ctx(), state_id, previous, outcome.changed);
    if outcome.focused {
        paint_caret(ui, &masked, &font, label_rect, since_edit);
    }
    outcome
}

/// The framed field with its bullets; returns the frame response, the
/// bullets' rectangle and the bullets themselves.
fn draw_masked(
    ui: &mut egui::Ui,
    value: &str,
    multiline: bool,
    font: &egui::FontId,
) -> (egui::Response, egui::Rect, String) {
    let color = ui.visuals().text_color();
    let framed = egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_min_size(egui::vec2(
            ui.available_width(),
            if multiline { 90.0 } else { 28.0 },
        ));
        // Painted, not a Label: a Label is an accessibility node whose text
        // would hand the value's length to every screen reader client.
        let masked = mask(value, ui, font, ui.available_width());
        let galley = ui
            .painter()
            .layout_no_wrap(masked.clone(), font.clone(), color);
        let (rect, _) = ui.allocate_exact_size(galley.size(), egui::Sense::hover());
        ui.painter().galley(rect.min, galley, color);
        (rect, masked)
    });
    let (rect, masked) = framed.inner;
    (framed.response, rect, masked)
}

/// The dots to draw: one per character, keeping only the tail of each line
/// that fits in `width`, so a long token never runs past the frame and the
/// caret always sits at the visible end.
fn mask(value: &str, ui: &egui::Ui, font: &egui::FontId, width: f32) -> String {
    let dot = ui
        .painter()
        .layout_no_wrap("•".to_owned(), font.clone(), egui::Color32::WHITE)
        .size()
        .x
        .max(1.0);
    // Leave room for the caret after the last dot.
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a non-negative pixel count divided by a positive glyph width"
    )]
    let fit = (((width - 3.0) / dot).floor().max(1.0)) as usize;
    value
        .split('\n')
        .map(|line| "•".repeat(line.chars().count().min(fit)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Expose the field to assistive technology as a password input named by
/// `label`, with no value: the accessibility tree never carries the secret
/// or its length.
fn describe(response: &egui::Response, label: Option<&str>, enabled: bool) {
    let name = label.unwrap_or("Password");
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::PasswordInput, enabled, name));
    response.ctx.accesskit_node_builder(response.id, |node| {
        node.set_role(egui::accesskit::Role::PasswordInput);
        node.set_label(name);
        node.clear_value();
    });
}

/// Record an edit (or the first draw) and return the seconds since the last one.
fn note_edit(
    ctx: &egui::Context,
    id: egui::Id,
    previous: Option<FieldState>,
    changed: bool,
) -> f64 {
    let now = ctx.input(|i| i.time);
    let last_edit = match previous {
        Some(state) if !changed => state.last_edit,
        _ => now,
    };
    ctx.data_mut(|d| d.insert_temp(id, FieldState { last_edit }));
    now - last_edit
}

/// Draw the caret after the last masked character and schedule the repaint at
/// which its visibility next flips.
fn paint_caret(
    ui: &egui::Ui,
    masked: &str,
    font: &egui::FontId,
    label_rect: egui::Rect,
    since_edit: f64,
) {
    let (visible, next) = caret_phase(since_edit);
    ui.ctx().request_repaint_after(next);
    if !visible {
        return;
    }
    let color = ui.visuals().text_color();
    let line_height = ui
        .painter()
        .layout_no_wrap("•".to_owned(), font.clone(), color)
        .size()
        .y;
    let line_count = masked.split('\n').count();
    let last = masked.rsplit('\n').next().unwrap_or("");
    let width = if last.is_empty() {
        0.0
    } else {
        ui.painter()
            .layout_no_wrap(last.to_owned(), font.clone(), color)
            .size()
            .x
    };
    let x = label_rect.left() + width + 1.0;
    let top = label_rect.top() + line_height * (line_count - 1) as f32;
    ui.painter().line_segment(
        [egui::pos2(x, top), egui::pos2(x, top + line_height)],
        egui::Stroke::new(1.5, color),
    );
}

// Move the old allocation into a zeroizing owner before growing a prefilled field.
fn prepare(value: &mut String) {
    if value.capacity() < LIMIT {
        let old = Zeroizing::new(std::mem::replace(value, String::with_capacity(LIMIT)));
        value.push_str(&old);
    }
}

fn scrub_facade(events: &mut Vec<Event>) {
    for event in events.iter_mut() {
        if let Event::Text(text) = event {
            text.zeroize();
        }
    }
    events.retain(|e| !matches!(e, Event::Text(_)));
}

fn scrub(event: &mut egui::Event) {
    if let egui::Event::Text(text)
    | egui::Event::Paste(text)
    | egui::Event::Ime(egui::ImeEvent::Commit(text))
    | egui::Event::Ime(egui::ImeEvent::Preedit { text, .. }) = event
    {
        text.zeroize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Run {
        outcome: SecretInput,
        repaint_after: Duration,
        carets: usize,
        escape_survived: bool,
        space_survived: bool,
    }

    fn key(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    /// One headless frame at `time` over `events`, drawing a secret field.
    fn run(
        ctx: &egui::Context,
        time: f64,
        events: Vec<egui::Event>,
        value: &mut String,
        multiline: bool,
        enabled: bool,
    ) -> Run {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, 300.0),
            )),
            time: Some(time),
            events,
            ..egui::RawInput::default()
        };
        let mut outcome = SecretInput::default();
        let mut escape_survived = false;
        let mut space_survived = false;
        let mut output = ctx.run_ui(input, |ui| {
            ui.add_enabled_ui(enabled, |ui| {
                outcome = field(ui, &mut Vec::new(), value, multiline, None);
            });
            ui.ctx().input(|i| {
                for e in &i.events {
                    match e {
                        egui::Event::Key {
                            key: egui::Key::Escape,
                            ..
                        } => escape_survived = true,
                        egui::Event::Key {
                            key: egui::Key::Space,
                            ..
                        } => space_survived = true,
                        _ => {}
                    }
                }
            });
        });
        output.textures_delta.clear();
        let carets = output
            .shapes
            .iter()
            .filter(|s| matches!(s.shape, egui::epaint::Shape::LineSegment { .. }))
            .count();
        let repaint_after = output
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map_or(Duration::MAX, |v| v.repaint_delay);
        Run {
            outcome,
            repaint_after,
            carets,
            escape_survived,
            space_survived,
        }
    }

    fn typed(text: &str) -> egui::Event {
        egui::Event::Text(text.to_owned())
    }

    #[test]
    fn caret_is_solid_after_an_edit_then_blinks_on_a_530ms_cycle() {
        assert!(caret_phase(0.0).0);
        assert!(caret_phase(0.49).0);
        // Solid window ends at 0.5 s, then 530 ms on, 530 ms off.
        assert!(caret_phase(0.6).0);
        assert!(!caret_phase(0.5 + 0.54).0);
        assert!(caret_phase(0.5 + 1.07).0);
        let (_, next) = caret_phase(0.5 + 0.1);
        assert!((next.as_secs_f64() - 0.43).abs() < 1e-6, "{next:?}");
    }

    #[test]
    fn field_takes_focus_when_the_window_opens_and_typing_appends() {
        let ctx = egui::Context::default();
        let mut value = String::new();
        // No click and no key: the very first frame must already own focus.
        run(&ctx, 0.0, vec![], &mut value, false, true);
        let r = run(&ctx, 0.1, vec![typed("hu")], &mut value, false, true);
        assert!(r.outcome.changed && !r.outcome.submitted);
        let r = run(&ctx, 0.2, vec![typed("nter2")], &mut value, false, true);
        assert!(r.outcome.changed);
        assert_eq!(value, "hunter2");
    }

    #[test]
    fn field_steals_focus_from_another_widget_on_its_first_frame() {
        let ctx = egui::Context::default();
        ctx.memory_mut(|m| m.request_focus(egui::Id::unique("some button")));
        let mut value = String::new();
        run(&ctx, 0.0, vec![], &mut value, false, true);
        run(&ctx, 0.1, vec![typed("x")], &mut value, false, true);
        assert_eq!(value, "x");
    }

    #[test]
    fn enter_submits_and_is_consumed_but_escape_is_left_for_the_caller() {
        let ctx = egui::Context::default();
        let mut value = String::new();
        run(&ctx, 0.0, vec![], &mut value, false, true);
        run(&ctx, 0.1, vec![typed("pw")], &mut value, false, true);
        let r = run(
            &ctx,
            0.2,
            vec![
                key(egui::Key::Enter, egui::Modifiers::NONE),
                key(egui::Key::Space, egui::Modifiers::NONE),
                key(egui::Key::Escape, egui::Modifiers::NONE),
            ],
            &mut value,
            false,
            true,
        );
        assert!(r.outcome.submitted);
        assert!(!r.outcome.changed);
        assert_eq!(value, "pw", "Enter must not edit a single-line value");
        assert!(r.escape_survived, "Escape must stay visible to the caller");
        assert!(!r.space_survived, "Space must not reach a button");
    }

    #[test]
    fn backspace_deletes_and_is_consumed() {
        let ctx = egui::Context::default();
        let mut value = String::new();
        run(&ctx, 0.0, vec![], &mut value, false, true);
        run(&ctx, 0.1, vec![typed("abc")], &mut value, false, true);
        let r = run(
            &ctx,
            0.2,
            vec![key(egui::Key::Backspace, egui::Modifiers::NONE)],
            &mut value,
            false,
            true,
        );
        assert!(r.outcome.changed && !r.outcome.submitted);
        assert_eq!(value, "ab");
    }

    #[test]
    fn multiline_enter_adds_a_line_and_ctrl_enter_submits() {
        let ctx = egui::Context::default();
        let mut value = String::new();
        run(&ctx, 0.0, vec![], &mut value, true, true);
        let r = run(
            &ctx,
            0.1,
            vec![
                typed("a"),
                key(egui::Key::Enter, egui::Modifiers::NONE),
                egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: None,
                    pressed: false,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                },
                typed("b"),
            ],
            &mut value,
            true,
            true,
        );
        assert!(r.outcome.changed && !r.outcome.submitted);
        assert_eq!(value, "a\nb");
        let r = run(
            &ctx,
            0.2,
            vec![key(egui::Key::Enter, egui::Modifiers::CTRL)],
            &mut value,
            true,
            true,
        );
        assert!(r.outcome.submitted);
        assert_eq!(value, "a\nb");
    }

    #[test]
    fn a_disabled_field_ignores_input_and_never_submits() {
        let ctx = egui::Context::default();
        let mut value = String::new();
        run(&ctx, 0.0, vec![], &mut value, false, false);
        let r = run(
            &ctx,
            0.1,
            vec![typed("no"), key(egui::Key::Enter, egui::Modifiers::NONE)],
            &mut value,
            false,
            false,
        );
        assert!(!r.outcome.changed && !r.outcome.submitted);
        assert!(value.is_empty());
        assert_eq!(r.carets, 0);
    }

    #[test]
    fn caret_blinks_through_request_repaint_after() {
        let ctx = egui::Context::default();
        let mut value = String::new();
        let first = run(&ctx, 0.0, vec![], &mut value, false, true);
        assert_eq!(first.carets, 1, "an empty focused field still has a caret");
        assert!(
            first.repaint_after <= Duration::from_millis(530),
            "{:?}",
            first.repaint_after
        );
        // Mid-blink with no edits since the first draw: 0.5 + 0.53 + 0.1 s.
        let off = run(&ctx, 1.13, vec![], &mut value, false, true);
        assert_eq!(off.carets, 0, "the caret must be hidden in the off phase");
        assert!(off.repaint_after <= Duration::from_millis(530));
        let on = run(&ctx, 1.7, vec![], &mut value, false, true);
        assert_eq!(on.carets, 1, "and back on in the next on phase");
        // A keystroke makes it solid again immediately.
        let edit = run(&ctx, 1.13, vec![typed("a")], &mut value, false, true);
        assert_eq!(edit.carets, 1);
    }
}

#[cfg(test)]
mod focus_and_access_tests {
    use super::*;

    fn frame(
        ctx: &egui::Context,
        time: f64,
        window_focused: bool,
        events: Vec<egui::Event>,
        value: &mut String,
    ) -> (SecretInput, egui::FullOutput) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, 300.0),
            )),
            time: Some(time),
            focused: window_focused,
            events,
            ..egui::RawInput::default()
        };
        let mut outcome = SecretInput::default();
        let mut output = ctx.run_ui(input, |ui| {
            outcome = field(
                ui,
                &mut Vec::new(),
                value,
                false,
                Some("Password for alice"),
            );
        });
        output.textures_delta.clear();
        (outcome, output)
    }

    fn carets(output: &egui::FullOutput) -> usize {
        output
            .shapes
            .iter()
            .filter(|s| matches!(s.shape, egui::epaint::Shape::LineSegment { .. }))
            .count()
    }

    #[test]
    fn an_inactive_window_draws_no_caret_and_reports_unfocused() {
        let ctx = egui::Context::default();
        let mut value = String::new();
        let (outcome, output) = frame(&ctx, 0.0, false, vec![], &mut value);
        assert!(!outcome.focused);
        assert_eq!(carets(&output), 0);
        // Activation (one click on the window) brings the caret back.
        let (outcome, output) = frame(&ctx, 0.1, true, vec![], &mut value);
        assert!(outcome.focused);
        assert_eq!(carets(&output), 1);
    }

    #[test]
    fn accessibility_tree_names_a_password_input_and_never_carries_the_value() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut value = String::new();
        frame(&ctx, 0.0, true, vec![], &mut value);
        let (_, output) = frame(
            &ctx,
            0.1,
            true,
            vec![egui::Event::Text("hunter2".into())],
            &mut value,
        );
        assert_eq!(value, "hunter2");
        let update = output
            .platform_output
            .accesskit_update
            .expect("accesskit enabled");
        let password = update
            .nodes
            .iter()
            .find(|(_, node)| node.role() == egui::accesskit::Role::PasswordInput)
            .expect("a password input node");
        assert_eq!(password.1.label(), Some("Password for alice"));
        assert_eq!(password.1.value(), None);
        let dump = format!("{:?}", update.nodes);
        assert!(!dump.contains("hunter2"));
        assert!(!dump.contains('•'), "no node may reveal the masked length");
    }

    #[test]
    fn a_long_value_is_masked_to_what_fits() {
        let ctx = egui::Context::default();
        let mut value = "x".repeat(500);
        let (_, output) = frame(&ctx, 0.0, true, vec![], &mut value);
        let right = output
            .shapes
            .iter()
            .map(|s| s.shape.visual_bounding_rect().right())
            .fold(0.0_f32, f32::max);
        assert!(right <= 400.0, "masked text ran to x={right}");
    }
}
