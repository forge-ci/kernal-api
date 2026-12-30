//! egui input to facade [`Event`]s.

use crate::gfx::{Event, Key, Modifiers, PointerButton};

/// Logical pixels per wheel line, matching egui's own line-to-point scale.
const LINE_HEIGHT: f32 = 24.0;

pub(crate) fn translate(events: &[egui::Event], out: &mut Vec<Event>) {
    out.extend(events.iter().filter_map(translate_one));
}

fn translate_one(event: &egui::Event) -> Option<Event> {
    Some(match event {
        egui::Event::Key {
            key,
            pressed,
            repeat,
            modifiers,
            ..
        } => Event::Key {
            key: key_of(*key),
            pressed: *pressed,
            repeat: *repeat,
            modifiers: modifiers_of(*modifiers),
        },
        egui::Event::Text(text) => Event::Text(text.clone()),
        egui::Event::PointerMoved(pos) => Event::PointerMoved { x: pos.x, y: pos.y },
        egui::Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers,
        } => Event::PointerButton {
            button: button_of(*button),
            pressed: *pressed,
            x: pos.x,
            y: pos.y,
            modifiers: modifiers_of(*modifiers),
        },
        egui::Event::PointerGone => Event::PointerLeft,
        egui::Event::MouseWheel { unit, delta, .. } => {
            let scale = match unit {
                egui::MouseWheelUnit::Point => 1.0,
                egui::MouseWheelUnit::Line => LINE_HEIGHT,
                egui::MouseWheelUnit::Page => LINE_HEIGHT * 20.0,
            };
            Event::Scroll {
                dx: delta.x * scale,
                dy: delta.y * scale,
            }
        }
        egui::Event::WindowFocused(focused) => Event::Focused(*focused),
        _ => return None,
    })
}

/// A facade input event as the egui event a native host would deliver, for
/// the headless harness. Events that never come from input have none.
pub(crate) fn to_egui(event: &Event) -> Option<egui::Event> {
    Some(match event {
        Event::Key {
            key,
            pressed,
            repeat,
            modifiers,
        } => egui::Event::Key {
            key: egui_key(*key)?,
            physical_key: None,
            pressed: *pressed,
            repeat: *repeat,
            modifiers: egui_modifiers(*modifiers),
        },
        Event::Text(text) => egui::Event::Text(text.clone()),
        Event::PointerMoved { x, y } => egui::Event::PointerMoved(egui::pos2(*x, *y)),
        Event::PointerButton {
            button,
            pressed,
            x,
            y,
            modifiers,
        } => egui::Event::PointerButton {
            pos: egui::pos2(*x, *y),
            button: match button {
                PointerButton::Primary => egui::PointerButton::Primary,
                PointerButton::Secondary => egui::PointerButton::Secondary,
                PointerButton::Middle => egui::PointerButton::Middle,
                PointerButton::Other => egui::PointerButton::Extra1,
            },
            pressed: *pressed,
            modifiers: egui_modifiers(*modifiers),
        },
        Event::PointerLeft => egui::Event::PointerGone,
        Event::Scroll { dx, dy } => egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(*dx, *dy),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        },
        Event::Focused(focused) => egui::Event::WindowFocused(*focused),
        _ => return None,
    })
}

fn egui_modifiers(modifiers: Modifiers) -> egui::Modifiers {
    egui::Modifiers {
        alt: modifiers.alt,
        ctrl: modifiers.ctrl,
        shift: modifiers.shift,
        mac_cmd: false,
        command: modifiers.command,
    }
}

/// The inverse of [`key_of`]; `None` for a key egui has no name for.
fn egui_key(key: Key) -> Option<egui::Key> {
    use egui::Key as K;
    Some(match key {
        Key::Enter => K::Enter,
        Key::Escape => K::Escape,
        Key::Tab => K::Tab,
        Key::Backspace => K::Backspace,
        Key::Delete => K::Delete,
        Key::Space => K::Space,
        Key::ArrowUp => K::ArrowUp,
        Key::ArrowDown => K::ArrowDown,
        Key::ArrowLeft => K::ArrowLeft,
        Key::ArrowRight => K::ArrowRight,
        Key::Home => K::Home,
        Key::End => K::End,
        Key::PageUp => K::PageUp,
        Key::PageDown => K::PageDown,
        Key::F(number) => K::from_name(&format!("F{number}"))?,
        Key::Char(c) => K::from_name(c.to_ascii_uppercase().encode_utf8(&mut [0; 4]))?,
        _ => return None,
    })
}

fn modifiers_of(modifiers: egui::Modifiers) -> Modifiers {
    Modifiers {
        shift: modifiers.shift,
        ctrl: modifiers.ctrl,
        alt: modifiers.alt,
        command: modifiers.command,
    }
}

fn button_of(button: egui::PointerButton) -> PointerButton {
    match button {
        egui::PointerButton::Primary => PointerButton::Primary,
        egui::PointerButton::Secondary => PointerButton::Secondary,
        egui::PointerButton::Middle => PointerButton::Middle,
        _ => PointerButton::Other,
    }
}

fn key_of(key: egui::Key) -> Key {
    use egui::Key as K;
    match key {
        K::Enter => Key::Enter,
        K::Escape => Key::Escape,
        K::Tab => Key::Tab,
        K::Backspace => Key::Backspace,
        K::Delete => Key::Delete,
        K::Space => Key::Space,
        K::ArrowUp => Key::ArrowUp,
        K::ArrowDown => Key::ArrowDown,
        K::ArrowLeft => Key::ArrowLeft,
        K::ArrowRight => Key::ArrowRight,
        K::Home => Key::Home,
        K::End => Key::End,
        K::PageUp => Key::PageUp,
        K::PageDown => Key::PageDown,
        other => named_key(other.name()),
    }
}

/// Function keys by name (`"F7"`), printable keys by their one-char symbol.
fn named_key(name: &str) -> Key {
    if let Some(number) = name.strip_prefix('F').and_then(|n| n.parse::<u8>().ok()) {
        return Key::F(number);
    }
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => Key::Char(c.to_ascii_lowercase()),
        _ => Key::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_map_to_neutral_names() {
        assert_eq!(key_of(egui::Key::Enter), Key::Enter);
        assert_eq!(key_of(egui::Key::A), Key::Char('a'));
        assert_eq!(key_of(egui::Key::Num1), Key::Char('1'));
        assert_eq!(key_of(egui::Key::F7), Key::F(7));
    }

    #[test]
    fn facade_events_round_trip_through_egui() {
        let ctrl = Modifiers {
            ctrl: true,
            command: true,
            ..Modifiers::default()
        };
        let events = [
            Event::Key {
                key: Key::Char('c'),
                pressed: true,
                repeat: false,
                modifiers: ctrl,
            },
            Event::Key {
                key: Key::F(5),
                pressed: false,
                repeat: false,
                modifiers: Modifiers::default(),
            },
            Event::Key {
                key: Key::Backspace,
                pressed: true,
                repeat: true,
                modifiers: Modifiers::default(),
            },
            Event::Text("hé".to_owned()),
            Event::PointerMoved { x: 3.0, y: 4.5 },
            Event::PointerButton {
                button: PointerButton::Secondary,
                pressed: true,
                x: 1.0,
                y: 2.0,
                modifiers: Modifiers::default(),
            },
            Event::PointerLeft,
            Event::Scroll { dx: 0.0, dy: -30.0 },
            Event::Focused(false),
        ];
        let native: Vec<egui::Event> = events.iter().filter_map(to_egui).collect();
        assert_eq!(native.len(), events.len());
        let mut back = Vec::new();
        translate(&native, &mut back);
        assert_eq!(back, events);
        assert!(to_egui(&Event::PanelDismissed).is_none());
        assert!(to_egui(&Event::Key {
            key: Key::Other,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::default(),
        })
        .is_none());
    }

    #[test]
    fn line_scroll_is_converted_to_pixels() {
        let mut out = Vec::new();
        translate(
            &[egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: egui::vec2(0.0, -2.0),
                phase: egui::TouchPhase::Move,
                modifiers: egui::Modifiers::NONE,
            }],
            &mut out,
        );
        assert_eq!(out, [Event::Scroll { dx: 0.0, dy: -48.0 }]);
    }
}
