//! Compare egui shapes before tessellation so static regions generate no vertices.
use egui::{epaint::ClippedShape, Rect, Shape};

#[derive(Default)]
pub(super) struct History {
    previous: Vec<ClippedShape>,
    background: Option<([u32; 4], u32)>,
}

impl History {
    pub(super) fn invalidate(&mut self) {
        self.background = None;
    }

    pub(super) fn update(
        &mut self,
        shapes: Vec<ClippedShape>,
        ppp: f32,
        clear: [f32; 4],
        textures_changed: bool,
    ) -> Rect {
        let key = (clear.map(f32::to_bits), ppp.to_bits());
        let dirty = if textures_changed || self.background != Some(key) {
            Rect::EVERYTHING
        } else {
            changes(&self.previous, &shapes)
        };
        self.background = Some(key);
        self.previous = shapes;
        dirty
    }

    pub(super) fn visible(&self, clip: Rect, ppp: f32) -> Vec<ClippedShape> {
        // A tessellated edge can contribute one antialiased pixel outside
        // the geometric bounds. Preserve it at the repair boundary.
        let fringe = clip.expand(1. / ppp);
        self.previous
            .iter()
            .filter(|s| bounds(s).intersects(fringe) && s.clip_rect.intersects(clip))
            .cloned()
            .map(|mut s| {
                s.clip_rect = s.clip_rect.intersect(clip);
                s
            })
            .collect()
    }

    pub(super) fn all(&self) -> Vec<ClippedShape> {
        self.previous.clone()
    }
}

fn bounds(s: &ClippedShape) -> Rect {
    s.shape.visual_bounding_rect().intersect(s.clip_rect)
}

fn same(a: &ClippedShape, b: &ClippedShape) -> bool {
    a.clip_rect == b.clip_rect && a.shape == b.shape
}

fn changes(old: &[ClippedShape], new: &[ClippedShape]) -> Rect {
    if old
        .iter()
        .chain(new)
        .any(|s| matches!(s.shape, Shape::Callback(_)))
    {
        return Rect::EVERYTHING;
    }
    // A blinking cursor inserts one shape in front of otherwise unchanged chrome.
    let front = old.iter().zip(new).take_while(|(a, b)| same(a, b)).count();
    let old = &old[front..];
    let new = &new[front..];
    let back = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take_while(|(a, b)| same(a, b))
        .count();
    let old = &old[..old.len() - back];
    let new = &new[..new.len() - back];
    let mut dirty = Rect::NOTHING;
    for i in 0..old.len().max(new.len()) {
        if let (Some(a), Some(b)) = (old.get(i), new.get(i)) {
            if same(a, b) {
                continue;
            }
        }
        for shape in [old.get(i), new.get(i)].into_iter().flatten() {
            dirty = dirty.union(bounds(shape));
        }
    }
    dirty
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn caret_damage_covers_insertions_removals_and_moves() {
        let mut history = History::default();
        let shape = |x| ClippedShape {
            clip_rect: Rect::EVERYTHING,
            shape: Shape::rect_filled(
                Rect::from_min_size(egui::pos2(x, 70.), egui::vec2(1., 16.)),
                0,
                egui::Color32::WHITE,
            ),
        };
        let mut next = |x: Option<f32>, texture| {
            let mut shapes = vec![shape(2.)];
            shapes.extend(x.map(shape));
            shapes.push(shape(500.));
            history.update(shapes, 1., [0.; 4], texture)
        };
        let caret = bounds(&shape(24.));
        assert_eq!(next(None, false), Rect::EVERYTHING);
        assert_eq!(next(None, false), Rect::NOTHING);
        assert_eq!(next(Some(24.), false), caret);
        assert_eq!(next(Some(32.), false), caret.union(bounds(&shape(32.))));
        assert_eq!(next(None, false), bounds(&shape(32.)));
        assert_eq!(next(None, true), Rect::EVERYTHING);
        assert_eq!(history.visible(bounds(&shape(2.)), 1.).len(), 1);
        assert_eq!(history.all().len(), 2);
    }
}
