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
    /// `true` after Ctrl/Cmd+A until the next edit or click.
    all_selected: bool,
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
    let id = ui
        .make_persistent_id(label.unwrap_or("secret_input"))
        .with("secret");
    let state_id = id.with("state");
    let previous = ui.ctx().data(|d| d.get_temp::<FieldState>(state_id));
    let mut all_selected = previous.is_some_and(|s| s.all_selected) && !value.is_empty();

    // Reserve the input box and resolve interaction/focus before painting its border
    // so the focus ring appears on the very first focused frame.
    let height = if multiline { 92.0 } else { 36.0 };
    let width = ui.available_width().max(80.0);
    let (box_rect, response) =
        ui.allocate_exact_size(egui::vec2(width, height), egui::Sense::click());
    let response = response.on_hover_cursor(egui::CursorIcon::Text);
    describe(&response, label, ui.is_enabled());

    // The first frame the field is drawn it takes focus outright, even from
    // another widget: a prompt window is opened to be typed into.
    // An app that directs focus itself turned that off.
    let first_frame = previous.is_none() && super::layout::auto_focus(ui.ctx());
    if ui.is_enabled() && (first_frame || response.clicked() || super::layout::wants_focus(ui)) {
        response.request_focus();
    }
    if response.clicked() {
        all_selected = false;
    }
    if ui.is_enabled() {
        super::widgets::paste_menu(&response);
    }
    let focused = ui.is_enabled() && response.has_focus();
    let window_focused = ui.ctx().input(|i| i.focused);
    let mut outcome = SecretInput {
        focused: focused && window_focused,
        ..SecretInput::default()
    };

    process_events(
        ui,
        value,
        multiline,
        focused,
        &mut all_selected,
        &mut outcome,
    );
    scrub_facade(events);
    if outcome.changed {
        ui.ctx().request_repaint();
    }
    let since_edit = note_edit(ui.ctx(), state_id, previous, outcome.changed, all_selected);

    let (text_origin, masked) = paint_field(
        ui,
        box_rect,
        value,
        multiline,
        &font,
        outcome.focused,
        response.hovered() && ui.is_enabled(),
        all_selected,
    );
    if outcome.focused {
        paint_caret(ui, &masked, &font, text_origin, since_edit);
    }
    outcome
}

fn process_events(
    ui: &mut egui::Ui,
    value: &mut String,
    multiline: bool,
    focused: bool,
    all_selected: &mut bool,
    outcome: &mut SecretInput,
) {
    ui.ctx().input_mut(|input| {
        for event in &mut input.events {
            handle_secret_event(event, value, multiline, focused, all_selected, outcome);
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
}

fn handle_secret_event(
    event: &mut egui::Event,
    value: &mut String,
    multiline: bool,
    focused: bool,
    all_selected: &mut bool,
    outcome: &mut SecretInput,
) {
    match event {
        egui::Event::Text(text)
        | egui::Event::Paste(text)
        | egui::Event::Ime(egui::ImeEvent::Commit(text)) => {
            if focused {
                let filtered: Zeroizing<String> = Zeroizing::new(
                    text.chars()
                        .filter(|c| !c.is_control() || (*c == '\n' && multiline))
                        .collect(),
                );
                if !filtered.is_empty() {
                    if *all_selected {
                        clear_secret(value);
                        *all_selected = false;
                    }
                    if value.len() + filtered.len() <= LIMIT {
                        value.push_str(&filtered);
                        outcome.changed = true;
                    }
                }
            }
            text.zeroize();
        }
        egui::Event::Ime(egui::ImeEvent::Preedit(text)) => text.zeroize(),
        egui::Event::Key {
            key: egui::Key::A,
            pressed: true,
            modifiers,
            ..
        } if focused && (modifiers.command || modifiers.ctrl || modifiers.mac_cmd) => {
            *all_selected = !value.is_empty();
        }
        egui::Event::Key {
            key: egui::Key::U,
            pressed: true,
            modifiers,
            ..
        } if focused && modifiers.ctrl && !modifiers.alt && !value.is_empty() => {
            clear_secret(value);
            *all_selected = false;
            outcome.changed = true;
        }
        egui::Event::Key {
            key: egui::Key::Backspace,
            pressed: true,
            modifiers,
            ..
        } if focused => {
            let clear_all =
                *all_selected || modifiers.command || modifiers.ctrl || modifiers.mac_cmd;
            if clear_all {
                if !value.is_empty() {
                    clear_secret(value);
                    outcome.changed = true;
                }
                *all_selected = false;
            } else if let Some((index, _)) = value.char_indices().last() {
                let old = Zeroizing::new(value.clone());
                clear_secret(value);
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
                if *all_selected {
                    clear_secret(value);
                    *all_selected = false;
                }
                value.push('\n');
                outcome.changed = true;
            }
        }
        _ => {}
    }
}

fn clear_secret(value: &mut String) {
    // Zeroize the existing bytes without shrinking the preallocated capacity.
    value.zeroize();
    prepare(value);
}

#[allow(clippy::too_many_arguments, reason = "internal paint helper")]
fn paint_field(
    ui: &egui::Ui,
    box_rect: egui::Rect,
    value: &str,
    multiline: bool,
    font: &egui::FontId,
    active_focus: bool,
    hovered: bool,
    all_selected: bool,
) -> (egui::Pos2, String) {
    let visuals = ui.visuals();
    let painter = ui.painter();
    let radius = egui::CornerRadius::same(6);
    let accent = visuals.selection.bg_fill;

    // Prominent focus halo + crisp border so the user immediately sees where to type.
    if active_focus {
        painter.rect_stroke(
            box_rect.expand(2.0),
            egui::CornerRadius::same(8),
            egui::Stroke::new(2.0_f32, accent.gamma_multiply(0.32)),
            egui::StrokeKind::Outside,
        );
    }
    let fill = visuals.extreme_bg_color;
    let border = if active_focus {
        egui::Stroke::new(2.0_f32, accent)
    } else if hovered {
        visuals.widgets.hovered.bg_stroke
    } else {
        visuals.widgets.inactive.bg_stroke
    };
    painter.rect(box_rect, radius, fill, border, egui::StrokeKind::Inside);

    let pad_x = 10.0;
    let pad_y = 8.0;
    let inner_width = (box_rect.width() - pad_x * 2.0).max(8.0);
    let masked = mask(value, ui, font, inner_width);
    let color = if ui.is_enabled() {
        visuals.text_color()
    } else {
        visuals.weak_text_color()
    };
    let line_height = painter
        .layout_no_wrap("•".to_owned(), font.clone(), color)
        .size()
        .y;
    let text_y = if multiline {
        box_rect.top() + pad_y
    } else {
        box_rect.center().y - line_height * 0.5
    };
    let origin = egui::pos2(box_rect.left() + pad_x, text_y);
    if !masked.is_empty() {
        let galley = painter.layout_no_wrap(masked.clone(), font.clone(), color);
        if all_selected {
            let sel = egui::Rect::from_min_size(origin, galley.size()).expand(1.5);
            painter.rect_filled(
                sel,
                egui::CornerRadius::same(2),
                accent.gamma_multiply(0.35),
            );
        }
        painter.galley(origin, galley, color);
    }
    (origin, masked)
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
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "a non-negative pixel count divided by a positive glyph width"
    )]
    let fit = (((width - 4.0) / dot).floor().max(1.0)) as usize;
    value
        .split('\n')
        .map(|line| "•".repeat(line.chars().count().min(fit)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Expose the field to assistive technology as a password input without ever
/// leaking value or length.
fn describe(response: &egui::Response, label: Option<&str>, enabled: bool) {
    let name = label.unwrap_or("Password");
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, enabled, name));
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
    all_selected: bool,
) -> f64 {
    let now = ctx.input(|i| i.time);
    let last_edit = match previous {
        Some(state) if !changed => state.last_edit,
        _ => now,
    };
    ctx.data_mut(|d| {
        d.insert_temp(
            id,
            FieldState {
                last_edit,
                all_selected,
            },
        )
    });
    now - last_edit
}

/// Draw the caret after the last masked character and schedule the repaint at
/// which its visibility next flips.
fn paint_caret(
    ui: &egui::Ui,
    masked: &str,
    font: &egui::FontId,
    origin: egui::Pos2,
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
    let x = origin.x + width + 1.5;
    let top = origin.y + line_height * (line_count - 1) as f32;
    ui.painter().line_segment(
        [egui::pos2(x, top), egui::pos2(x, top + line_height)],
        egui::Stroke::new(2.0_f32, color),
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
    | egui::Event::Ime(egui::ImeEvent::Preedit(text)) = event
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
        ctx.memory_mut(|m| m.request_focus(egui::Id::new("some button")));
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

    #[test]
    fn ctrl_a_then_typing_replaces_and_ctrl_backspace_clears() {
        let ctx = egui::Context::default();
        let mut value = String::new();
        run(&ctx, 0.0, vec![], &mut value, false, true);
        run(&ctx, 0.1, vec![typed("secret123")], &mut value, false, true);
        assert_eq!(value, "secret123");
        run(
            &ctx,
            0.2,
            vec![key(egui::Key::A, egui::Modifiers::CTRL), typed("new")],
            &mut value,
            false,
            true,
        );
        assert_eq!(value, "new");
        let r = run(
            &ctx,
            0.3,
            vec![key(egui::Key::Backspace, egui::Modifiers::CTRL)],
            &mut value,
            false,
            true,
        );
        assert!(r.outcome.changed);
        assert!(value.is_empty());
    }

    #[test]
    fn inactive_window_draws_no_caret_and_reports_unfocused() {
        let ctx = egui::Context::default();
        let mut value = String::new();
        let run_focus = |time: f64, window_focused: bool, value: &mut String| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 300.0),
                )),
                time: Some(time),
                focused: window_focused,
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
            let carets = output
                .shapes
                .iter()
                .filter(|s| matches!(s.shape, egui::epaint::Shape::LineSegment { .. }))
                .count();
            (outcome, carets)
        };
        let (outcome, carets) = run_focus(0.0, false, &mut value);
        assert!(!outcome.focused);
        assert_eq!(carets, 0);
        let (outcome, carets) = run_focus(0.1, true, &mut value);
        assert!(outcome.focused);
        assert_eq!(carets, 1);
    }

    #[test]
    fn long_value_is_masked_to_fit_inside_box() {
        let ctx = egui::Context::default();
        let mut value = "x".repeat(500);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, 300.0),
            )),
            time: Some(0.0),
            focused: true,
            ..egui::RawInput::default()
        };
        let mut output = ctx.run_ui(input, |ui| {
            field(ui, &mut Vec::new(), &mut value, false, Some("Password"));
        });
        output.textures_delta.clear();
        let right = output
            .shapes
            .iter()
            .map(|s| s.shape.visual_bounding_rect().right())
            .fold(0.0_f32, f32::max);
        assert!(right <= 405.0, "masked text ran to x={right}");
    }

    #[test]
    fn accessibility_tree_exposes_password_input_without_value_or_bullets() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut value = String::new();
        let run_ak = |time: f64, events: Vec<egui::Event>, value: &mut String| {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(400.0, 300.0),
                )),
                time: Some(time),
                focused: true,
                events,
                ..egui::RawInput::default()
            };
            let mut output = ctx.run_ui(input, |ui| {
                field(
                    ui,
                    &mut Vec::new(),
                    value,
                    false,
                    Some("Password for alice"),
                );
            });
            output.textures_delta.clear();
            output
        };
        run_ak(0.0, vec![], &mut value);
        let output = run_ak(0.1, vec![typed("hunter2")], &mut value);
        assert_eq!(value, "hunter2");
        let update = output
            .platform_output
            .accesskit_update
            .expect("accesskit enabled");
        let password = update
            .nodes
            .iter()
            .find(|(_, node)| node.role() == egui::accesskit::Role::PasswordInput)
            .expect("a PasswordInput accesskit node");
        assert_eq!(password.1.label(), Some("Password for alice"));
        assert_eq!(password.1.value(), None);
        let dump = format!("{:?}", update.nodes);
        assert!(!dump.contains("hunter2"));
        assert!(!dump.contains('•'), "no node may reveal masked length");
    }

    /// One accesskit-enabled frame of an unlabelled secret field.
    fn run_menu(
        ctx: &egui::Context,
        time: f64,
        events: Vec<egui::Event>,
        value: &mut String,
    ) -> (egui::FullOutput, SecretInput) {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, 300.0),
            )),
            time: Some(time),
            focused: true,
            events,
            ..egui::RawInput::default()
        };
        let mut outcome = SecretInput::default();
        let mut output = ctx.run_ui(input, |ui| {
            outcome = field(ui, &mut Vec::new(), value, false, None);
        });
        output.textures_delta.clear();
        (output, outcome)
    }

    fn click(pos: egui::Pos2, button: egui::PointerButton) -> Vec<egui::Event> {
        let press = |pressed| egui::Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        vec![egui::Event::PointerMoved(pos), press(true), press(false)]
    }

    fn button_labels(output: &egui::FullOutput) -> Vec<(String, egui::Pos2)> {
        let update = output
            .platform_output
            .accesskit_update
            .as_ref()
            .expect("accesskit enabled");
        update
            .nodes
            .iter()
            .filter(|(_, node)| node.role() == egui::accesskit::Role::Button)
            .filter_map(|(_, node)| {
                let bounds = node.bounds()?;
                let center = egui::pos2(
                    ((bounds.x0 + bounds.x1) / 2.0) as f32,
                    ((bounds.y0 + bounds.y1) / 2.0) as f32,
                );
                Some((node.label()?.to_owned(), center))
            })
            .collect()
    }

    #[test]
    fn right_click_offers_only_paste_and_requests_the_clipboard() {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let mut value = "ab".to_owned();
        let (first, _) = run_menu(&ctx, 0.0, vec![], &mut value);
        let field_center = first
            .platform_output
            .accesskit_update
            .as_ref()
            .and_then(|update| {
                update
                    .nodes
                    .iter()
                    .find(|(_, node)| node.role() == egui::accesskit::Role::PasswordInput)
                    .and_then(|(_, node)| node.bounds())
            })
            .map(|b| egui::pos2(((b.x0 + b.x1) / 2.0) as f32, ((b.y0 + b.y1) / 2.0) as f32))
            .expect("password field bounds");
        assert!(
            button_labels(&first).is_empty(),
            "no menu before a right-click"
        );

        run_menu(
            &ctx,
            0.1,
            click(field_center, egui::PointerButton::Secondary),
            &mut value,
        );
        let (menu, _) = run_menu(&ctx, 0.2, vec![], &mut value);
        let buttons = button_labels(&menu);
        let labels: Vec<&str> = buttons.iter().map(|(label, _)| label.as_str()).collect();
        assert_eq!(
            labels,
            ["Paste"],
            "the menu offers Paste and nothing that reveals the value"
        );

        let (clicked, _) = run_menu(
            &ctx,
            0.3,
            click(buttons[0].1, egui::PointerButton::Primary),
            &mut value,
        );
        let commands = &clicked.viewport_output[&egui::ViewportId::ROOT].commands;
        assert!(
            commands.contains(&egui::ViewportCommand::RequestPaste),
            "{commands:?}"
        );
        assert_eq!(value, "ab", "the menu itself types nothing");

        let (closed, outcome) =
            run_menu(&ctx, 0.4, vec![egui::Event::Paste("cd".into())], &mut value);
        assert!(
            button_labels(&closed).is_empty(),
            "the menu closes after Paste"
        );
        assert!(outcome.focused, "the field keeps focus for the pasted text");
        assert_eq!(value, "abcd");
    }
}
