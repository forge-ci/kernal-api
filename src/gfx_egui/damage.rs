//! Compare egui shapes before tessellation so static regions generate no vertices.
use egui::{epaint::ClippedShape, Rect, Shape};

#[derive(Default)]
pub(crate) struct History {
    previous: Vec<ClippedShape>,
    pub(super) common: usize,
    background: Option<([u32; 4], u32)>,
}

impl History {
    pub(crate) fn invalidate(&mut self) {
        self.background = None;
    }

    pub(crate) fn update(
        &mut self,
        shapes: Vec<ClippedShape>,
        ppp: f32,
        clear: [f32; 4],
        textures_changed: bool,
    ) -> Rect {
        let key = (clear.map(f32::to_bits), ppp.to_bits());
        self.common = 0;
        let dirty = if textures_changed || self.background != Some(key) {
            Rect::EVERYTHING
        } else {
            changes(&self.previous, &shapes, &mut self.common)
        };
        self.background = Some(key);
        self.previous = shapes;
        dirty
    }

    fn intersecting(
        &self,
        skip: usize,
        clip: Rect,
        ppp: f32,
    ) -> impl Iterator<Item = ClippedShape> + '_ {
        // A tessellated edge can contribute one antialiased pixel outside
        // the geometric bounds. Preserve it at the repair boundary.
        let fringe = clip.expand(1. / ppp);
        self.previous
            .iter()
            .skip(skip)
            .filter(move |s| bounds(s).intersects(fringe) && s.clip_rect.intersects(clip))
            .cloned()
    }
    #[allow(dead_code, reason = "used by the Linux OpenGL host")]
    pub(crate) fn visible(&self, clip: Rect, ppp: f32) -> Vec<ClippedShape> {
        self.intersecting(0, clip, ppp)
            .map(|mut s| {
                s.clip_rect = s.clip_rect.intersect(clip);
                s
            })
            .collect()
    }

    #[allow(clippy::cast_precision_loss, reason = "screen coordinates fit in f32")]
    pub(super) fn repair(
        &self,
        skip: usize,
        [x0, y0, x1, y1]: [usize; 4],
        ppp: f32,
    ) -> Vec<ClippedShape> {
        let clip = Rect::from_min_max(
            egui::pos2(x0 as f32, y0 as f32) / ppp,
            egui::pos2(x1 as f32, y1 as f32) / ppp,
        );
        // Keep original clips during tessellation and restrict writes at exact pixel boundaries.
        self.intersecting(skip, clip, ppp).collect()
    }

    pub(super) fn prefix(&self) -> Vec<ClippedShape> {
        self.previous[..self.common].to_vec()
    }

    pub(crate) fn all(&self) -> Vec<ClippedShape> {
        self.previous.clone()
    }
}

/// Empty bounds skip all painting. A missing rectangle means full repaint.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "physical bounds are clamped to the framebuffer"
)]
pub(super) fn physical(rect: Rect, ppp: f32, [w, h]: [u32; 2]) -> Option<[usize; 4]> {
    if rect.is_negative() {
        return Some([0; 4]);
    }
    // Include antialiasing and fractional clip rounding on both sides.
    let lo = |x: f32| (x * ppp - 1.).floor() as usize;
    let hi = |x: f32| (x * ppp + 1.).ceil() as usize;
    let (w, h) = (w as usize, h as usize);
    let (x, y) = (lo(rect.left()), lo(rect.top()));
    let (r, b) = (hi(rect.right()).min(w), hi(rect.bottom()).min(h));
    if x >= r || y >= b {
        Some([0; 4])
    } else if [x, y, r, b] == [0, 0, w, h] {
        None
    } else {
        Some([x, y, r, b])
    }
}

fn bounds(s: &ClippedShape) -> Rect {
    s.shape.visual_bounding_rect().intersect(s.clip_rect)
}

fn same(a: &ClippedShape, b: &ClippedShape) -> bool {
    a.clip_rect == b.clip_rect && a.shape == b.shape
}

fn changes(old: &[ClippedShape], new: &[ClippedShape], common: &mut usize) -> Rect {
    if old
        .iter()
        .chain(new)
        .any(|s| matches!(s.shape, Shape::Callback(_)))
    {
        return Rect::EVERYTHING;
    }
    // A blinking cursor inserts one shape in front of otherwise unchanged chrome.
    let front = old.iter().zip(new).take_while(|(a, b)| same(a, b)).count();
    *common = front;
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
    fn physical_damage_covers_fringe_and_clips_at_frame_edges() {
        let to_pixels = |rect| physical(rect, 1.5, [32, 16]);
        assert_eq!(to_pixels(Rect::EVERYTHING), None);
        assert_eq!(to_pixels(Rect::NOTHING), Some([0; 4]));
        let rect = Rect::from_min_max(egui::pos2(2.5, 3.), egui::pos2(8.5, 20.));
        assert_eq!(to_pixels(rect), Some([2, 3, 14, 16]));
        assert_eq!(to_pixels(rect.translate(egui::vec2(30., 0.))), Some([0; 4]));
    }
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
