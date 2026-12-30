//! Reuse a pane's display list when the pointer and keyboard are elsewhere.
//! All clickable IDs are registered even on a cache hit, so a press arriving
//! with the first motion event is still resolved against last frame's widgets.
use std::sync::Arc;

use super::FrameImp;
use egui::{epaint::ClippedShape, Id, Rect};

const GENERATION: &str = "kernal-paint-generation";

pub(crate) fn invalidate_retained(ctx: &egui::Context) {
    let id = Id::new(GENERATION);
    ctx.data_mut(|data| {
        let generation = data.get_temp::<u64>(id).unwrap_or_default();
        data.insert_temp(id, generation.wrapping_add(1));
    });
}

pub(super) struct Target {
    pub rect: Rect,
    pub clip: Rect,
    pub id: Id,
}

#[derive(PartialEq)]
struct Geometry {
    generation: u64,
    start: Id,
    available: Rect,
    clip: Rect,
    scale: f32,
    enabled: bool,
}

struct List {
    geometry: Geometry,
    extent: Rect,
    shapes: Vec<ClippedShape>,
    targets: Vec<Target>,
}

impl List {
    fn replay(&self, ui: &mut egui::Ui) {
        let layer = ui.layer_id();
        ui.ctx().graphics_mut(|layers| {
            let paint = layers.entry(layer);
            for shape in &self.shapes {
                paint.add(shape.clip_rect, shape.shape.clone());
            }
        });
        let clip = ui.clip_rect();
        for target in &self.targets {
            ui.set_clip_rect(target.clip);
            ui.interact(target.rect, target.id, egui::Sense::click());
        }
        ui.set_clip_rect(clip);
        ui.expand_to_include_rect(self.extent);
    }
}

impl FrameImp<'_> {
    pub(crate) fn retained(
        &mut self,
        id: &str,
        refresh: bool,
        body: &mut dyn FnMut(FrameImp<'_>),
    ) -> bool {
        let ui = &mut *self.ui;
        let key = Id::new(("kernal-retained", id));
        let layer = ui.layer_id();
        let (generation, previous) = ui.ctx().data(|data| {
            (
                data.get_temp::<u64>(Id::new(GENERATION))
                    .unwrap_or_default(),
                data.get_temp::<Arc<List>>(key),
            )
        });
        let geometry = Geometry {
            generation,
            start: ui.next_auto_id(),
            available: ui.available_rect_before_wrap(),
            clip: ui.clip_rect(),
            scale: ui.ctx().pixels_per_point(),
            enabled: ui.is_enabled(),
        };
        let (pointer, input) = ui.input(|i| {
            (
                i.pointer.interact_pos(),
                i.pointer.any_down()
                    || i.events.iter().any(|e| {
                        matches!(
                            e,
                            egui::Event::Key { .. } | egui::Event::PointerButton { .. }
                        )
                    }),
            )
        });
        // A bottom-docked child can be outside the parent's measured content.
        // Hover must clear there too, including on the first frame after moving away.
        let hovered = |rect: Rect, targets: &[Target]| {
            pointer.is_some_and(|p| {
                rect.expand(8.).contains(p)
                    || targets
                        .iter()
                        .any(|target| target.rect.expand(8.).contains(p))
            })
        };
        if let Some(list) = &previous {
            if !refresh
                && !input
                && !hovered(list.extent, &list.targets)
                && geometry == list.geometry
            {
                list.replay(ui);
                return true;
            }
        }

        let shared = &mut *self.shared;
        let start = ui.ctx().graphics_mut(|g| g.entry(layer).next_idx().0);
        shared.recording = Some(Vec::new());
        body(FrameImp { ui, shared });
        let targets = shared.recording.take().unwrap_or_default();
        let extent = ui.min_rect();
        if input || hovered(extent, &targets) || ui.ctx().cumulative_frame_nr() < 3 {
            ui.ctx().data_mut(|d| d.remove::<Arc<List>>(key));
        } else {
            let shapes = ui
                .ctx()
                .graphics_mut(|g| g.entry(layer).all_entries().skip(start).cloned().collect());
            let list = Arc::new(List {
                geometry,
                extent,
                shapes,
                targets,
            });
            ui.ctx().data_mut(|d| d.insert_temp(key, list));
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use crate::gfx::{
        App, Frame, Harness, Key, Modifiers, PointerButton, RegionStyle, WindowOptions,
    };

    #[derive(Default)]
    struct Menu {
        active: bool,
        refreshed: bool,
        replayed: bool,
    }

    impl App for Menu {
        fn frame(&mut self, f: &mut Frame<'_>) {
            self.replayed = f.retained("menu", std::mem::take(&mut self.refreshed), |f| {
                let title = if self.active { "Dashboard" } else { "Settings" };
                if f.clickable_region(&RegionStyle::new().padding(6.), |f| f.label(title)) {
                    self.active = !self.active;
                    self.refreshed = true;
                }
            });
        }
    }

    #[test]
    fn static_paint_replays_identically_and_keeps_click_ids_live() {
        let mut menu = Menu::default();
        let mut h = Harness::new(&WindowOptions::new("menu").size(240., 140.)).unwrap();
        h.run(&mut menu, 4);
        let before = h.snapshot();
        h.step(&mut menu);
        assert!(menu.replayed);
        assert!(before.rgba() == h.snapshot().rgba());
        let (x, y) = h.find_text("Settings").unwrap().center();
        h.pointer_move(x, y);
        h.pointer_button(PointerButton::Primary, true, x, y);
        h.step(&mut menu);
        assert!(!menu.replayed);
        h.pointer_button(PointerButton::Primary, false, x, y);
        h.run(&mut menu, 2);
        assert!(menu.active);
        assert!(h.find_text("Dashboard").is_some());
    }

    #[test]
    fn explicit_changes_and_keyboard_input_rebuild_the_menu() {
        let mut menu = Menu::default();
        let mut h = Harness::new(&WindowOptions::new("menu").size(240., 140.)).unwrap();
        h.run(&mut menu, 5);
        assert!(menu.replayed);
        menu.active = true;
        menu.refreshed = true;
        h.step(&mut menu);
        assert!(!menu.replayed);
        assert!(h.find_text("Dashboard").is_some());
        h.step(&mut menu);
        assert!(menu.replayed);
        h.key(Key::Enter, Modifiers::default());
        h.step(&mut menu);
        assert!(!menu.replayed);
    }
}
