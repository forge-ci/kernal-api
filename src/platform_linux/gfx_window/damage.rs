//! EGL swaps rotate buffers, so redraw the back buffer on change and restrict
//! compositor damage to the changed triangles. Never assume preserved contents.
use egui::{
    epaint::{Mesh, Primitive, Vertex},
    ClippedPrimitive, Rect,
};

#[derive(Default)]
pub(super) struct History {
    previous: Vec<ClippedPrimitive>,
    background: Option<([u32; 4], u32)>,
}

impl History {
    pub(super) fn retain(&mut self, jobs: Vec<ClippedPrimitive>) {
        self.previous = jobs;
    }
    pub(super) fn invalidate(&mut self) {
        self.background = None;
    }

    pub(super) fn compare(
        &mut self,
        jobs: &[ClippedPrimitive],
        ppp: f32,
        clear: [f32; 4],
        textures_changed: bool,
    ) -> Rect {
        let key = (clear.map(f32::to_bits), ppp.to_bits());
        let dirty = if textures_changed || self.background != Some(key) {
            Rect::EVERYTHING
        } else {
            changes(&self.previous, jobs)
        };

        self.background = Some(key);
        dirty
    }
}

fn triangles(mesh: &Mesh) -> impl DoubleEndedIterator<Item = [Vertex; 3]> + '_ {
    mesh.indices
        .as_chunks::<3>()
        .0
        .iter()
        .map(|tri| tri.map(|i| mesh.vertices[i as usize]))
}

fn changed_bounds(a: &Mesh, b: &Mesh) -> Rect {
    if a == b {
        return Rect::NOTHING;
    }
    // Inserting a caret can renumber every later index. Compare actual triangles.
    let front = triangles(a)
        .zip(triangles(b))
        .take_while(|(x, y)| x == y)
        .count();
    let back = triangles(a)
        .rev()
        .zip(triangles(b).rev())
        .take(a.indices.len().min(b.indices.len()) / 3 - front)
        .take_while(|(x, y)| x == y)
        .count();
    let mut bounds = Rect::NOTHING;
    for mesh in [a, b] {
        for vertex in triangles(mesh)
            .skip(front)
            .take(mesh.indices.len() / 3 - front - back)
            .flatten()
        {
            bounds.extend_with(vertex.pos);
        }
    }
    bounds
}

fn changes(old: &[ClippedPrimitive], new: &[ClippedPrimitive]) -> Rect {
    // A separately clipped caret inserts a whole job before the composer chrome.
    // Align the unchanged suffix before comparing the affected job range.
    let suffix = if old.len() == new.len() {
        0
    } else {
        old.iter()
            .rev()
            .zip(new.iter().rev())
            .take_while(|(a, b)| {
                a.clip_rect == b.clip_rect
                    && matches!((&a.primitive,&b.primitive),
                (Primitive::Mesh(x), Primitive::Mesh(y)) if x==y)
            })
            .count()
    };
    let old = &old[..old.len() - suffix];
    let new = &new[..new.len() - suffix];
    let mut dirty = Rect::NOTHING;
    for i in 0..old.len().max(new.len()) {
        let pair = (old.get(i), new.get(i));
        if let (Some(a), Some(b)) = pair {
            if let (Primitive::Mesh(x), Primitive::Mesh(y)) = (&a.primitive, &b.primitive) {
                if a.clip_rect == b.clip_rect && x.texture_id == y.texture_id {
                    dirty = dirty.union(changed_bounds(x, y).intersect(a.clip_rect));
                    continue;
                }
            }
        }
        for job in [pair.0, pair.1].into_iter().flatten() {
            let Primitive::Mesh(mesh) = &job.primitive else {
                return Rect::EVERYTHING;
            };
            dirty = dirty.union(mesh.calc_bounds().intersect(job.clip_rect));
        }
    }
    dirty
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn caret_damage_covers_insertions_and_removals() {
        let mut history = History::default();
        let caret = Rect::from_min_size(egui::pos2(24., 70.), egui::vec2(1., 16.));
        let frame = |show| {
            let mut mesh = Mesh::default();
            if show {
                mesh.add_colored_rect(caret, egui::Color32::WHITE);
            }
            mesh.add_colored_rect(
                Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(900., 600.)),
                egui::Color32::BLACK,
            );
            vec![ClippedPrimitive {
                clip_rect: Rect::EVERYTHING,
                primitive: Primitive::Mesh(mesh),
            }]
        };
        let mut next = |show, texture| {
            let jobs = frame(show);
            let d = history.compare(&jobs, 1., [0.; 4], texture);
            history.retain(jobs);
            d
        };
        assert_eq!(next(false, false), Rect::EVERYTHING);
        assert_eq!(next(false, false), Rect::NOTHING);
        assert_eq!(next(true, false), caret);
        assert_eq!(next(false, false), caret);
        assert_eq!(next(false, true), Rect::EVERYTHING);
        let mut separate = frame(false);
        let mut cursor = Mesh::default();
        cursor.add_colored_rect(caret, egui::Color32::WHITE);
        separate.insert(
            0,
            ClippedPrimitive {
                clip_rect: caret,
                primitive: Primitive::Mesh(cursor),
            },
        );
        assert_eq!(changes(&frame(false), &separate), caret);
        assert_eq!(changes(&separate, &frame(false)), caret);
    }
}
