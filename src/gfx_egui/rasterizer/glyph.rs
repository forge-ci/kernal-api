//! Pixel-aligned epaint atlas quads. Every other mesh takes the triangle path.
use super::{blend_premultiplied, mul_rgba8, Texture, Vertex};

#[inline]
#[allow(
    clippy::too_many_arguments,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    reason = "bounded integer coordinates in the software mesh loop"
)]
pub(super) fn paint<const BGRA: bool>(
    triangles: &[[u32; 3]],
    vertices: &[Vertex],
    texture: Option<&Texture>,
    ppp: f32,
    [cx0, cy0, cx1, cy1]: [usize; 4],
    stride: usize,
    out: &mut [u8],
    origin_y: usize,
) -> bool {
    // epaint::Mesh::add_rect_with_uv shares the TR-BL diagonal.
    let [[tl, tr, bl], [bl2, tr2, br], ..] = triangles else {
        return false;
    };
    if bl != bl2 || tr != tr2 {
        return false;
    }
    let (Some(a), Some(b), Some(c), Some(d)) = (
        vertices.get(*tl as usize),
        vertices.get(*tr as usize),
        vertices.get(*bl as usize),
        vertices.get(*br as usize),
    ) else {
        return false;
    };
    if a.pos.y != b.pos.y || c.pos.y != d.pos.y {
        return false;
    }
    let top = a.pos.y * ppp;
    let bottom = d.pos.y * ppp;
    // Most quads are outside a worker's row band.
    if (top >= cy1 as f32 && bottom >= cy1 as f32) || (top <= cy0 as f32 && bottom <= cy0 as f32) {
        return true;
    }
    let Some(tex) = texture else { return false };
    if a.pos.x != c.pos.x
        || b.pos.x != d.pos.x
        || a.uv.x != c.uv.x
        || b.uv.x != d.uv.x
        || a.uv.y != b.uv.y
        || c.uv.y != d.uv.y
        || a.color != b.color
        || a.color != c.color
        || a.color != d.color
        || !tex.width.is_power_of_two()
        || !tex.height.is_power_of_two()
    {
        return false;
    }
    let left = a.pos.x * ppp;
    let right = d.pos.x * ppp;
    // Integer coordinates and small extents make every half-pixel edge
    // product and its difference exactly representable in f32.
    let w = right - left;
    let h = bottom - top;
    if !(1.0..=2048.0).contains(&w)
        || !(1.0..=2048.0).contains(&h)
        || [left, right, top, bottom]
            .iter()
            .any(|&v| v.abs() > 4_194_304.0 || v as i32 as f32 != v)
    {
        return false;
    }
    let u = a.uv.x * tex.width as f32;
    let v = a.uv.y * tex.height as f32;
    let u1 = d.uv.x * tex.width as f32;
    let v1 = d.uv.y * tex.height as f32;
    // The atlas scale is exact. Each nonnegative term in the scalar UV
    // sum goes through at most five roundings (reciprocal, weight, product,
    // two adds). 6144 * ((1 + 2^-24)^5 - 1) < 1/512 texel in L1, inside
    // sampling::bilinear's byte-exact texel-center cutoff.
    if u as usize as f32 != u
        || v as usize as f32 != v
        || u + w != u1
        || v + h != v1
        || u1 > tex.width as f32
        || v1 > tex.height as f32
        || u1 + v1 > 6144.0
    {
        return false;
    }

    let x0 = cx0.max(left as usize);
    let x1 = cx1.min(right as usize);
    let y0 = cy0.max(top as usize);
    let y1 = cy1.min(bottom as usize);
    if x0 >= x1 || y0 >= y1 {
        return true;
    }
    let dx = (x0 as f32 - left) as usize;
    let dy = (y0 as f32 - top) as usize;
    let (w, h) = (w as usize, h as usize);
    let tint = a.color.to_array();
    let pixels = out.as_chunks_mut::<4>().0;
    for (j, y) in (y0..y1).enumerate() {
        let start = (y - origin_y) * stride + x0;
        let dst = &mut pixels[start..start + x1 - x0];
        let first = (v as usize + dy + j) * tex.width + u as usize + dx;
        let src = &tex.pixels[first..first + dst.len()];
        // Both triangles include a pixel center on their shared diagonal.
        let diagonal = (2 * (h - dy - j) - 1) * w;
        for (i, (pixel, texel)) in dst.iter_mut().zip(src).enumerate() {
            let color = super::ordered::<BGRA>(mul_rgba8(tint, texel.to_array()));
            blend_premultiplied(pixel, color);
            if (2 * (dx + i) + 1) * h == diagonal {
                blend_premultiplied(pixel, color);
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx_egui::rasterizer::rasterize_triangle;
    use egui::{pos2, vec2, Color32, Mesh, Rect, TextureOptions};

    #[test]
    fn atlas_quad_matches_scalar_in_clipped_bands() {
        let tex = Texture {
            width: 2048,
            height: 32,
            pixels: [
                Color32::TRANSPARENT,
                Color32::WHITE,
                Color32::RED,
                Color32::from_rgba_premultiplied(104, 64, 90, 139),
                Color32::GREEN,
            ]
            .into_iter()
            .cycle()
            .take(2048 * 32)
            .collect(),
            options: TextureOptions::LINEAR,
        };
        for (x, y, w, h, scale) in [
            (3., 4., 15., 15., 1.),
            (-3., -2., 17., 13., 1.),
            (6., 6., 21., 18., 1.5),
            (9., 9., 1., 1., 1.),
        ] {
            let mut mesh = Mesh::default();
            let rect = Rect::from_min_max(pos2(x, y) / scale, pos2(x + w, y + h) / scale);
            let uv = Rect::from_min_size(pos2(1. - w / 2048., 0.), vec2(w / 2048., h / 32.));
            mesh.add_rect_with_uv(rect, uv, Color32::from_rgba_premultiplied(148, 62, 31, 209));
            let tris = mesh.indices.as_chunks::<3>().0;
            let clip = [2, 5, 24, 21];
            let mut scalar = vec![64; 27 * 16 * 4];
            let mut fast = scalar.clone();
            for tri in tris {
                let [a, b, c] = tri.map(|i| &mesh.vertices[i as usize]);
                rasterize_triangle::<false>(a, b, c, Some(&tex), scale, clip, 27, &mut scalar, 5);
            }
            assert!(
                paint::<false>(
                    tris,
                    &mesh.vertices,
                    Some(&tex),
                    scale,
                    clip,
                    27,
                    &mut fast,
                    5
                ),
                "{tris:?} {:?}",
                mesh.vertices
            );
            assert_eq!(fast, scalar);
            assert!(!paint::<false>(
                &tris[..1],
                &mesh.vertices,
                Some(&tex),
                scale,
                clip,
                27,
                &mut fast,
                5
            ));
            mesh.vertices[0].uv.x += 0.125 / 2048.;
            assert!(!paint::<false>(
                tris,
                &mesh.vertices,
                Some(&tex),
                scale,
                clip,
                27,
                &mut fast,
                5
            ));
        }
    }
}
