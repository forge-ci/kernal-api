//! Pure-Rust software rasterizer for `egui::ClippedPrimitive` meshes.
//!
//! Renders `egui`'s tessellated 2D triangle meshes and texture atlas updates
//! directly into an RGBA8 premultiplied framebuffer without requiring `wgpu`,
//! Vulkan, OpenGL, or Metal. This makes both windowed presentation and
//! offscreen [`crate::gfx::snapshot`] deterministic and GPU-independent.

mod glyph;
mod sampling;
mod spans;

use std::collections::HashMap;
use std::sync::LazyLock;

use rayon_core::{ThreadPool, ThreadPoolBuilder};

// Limit the worker count even on large hosts. A failed thread allocation
// leaves the same scan converter available on the calling thread.
static WORKERS: LazyLock<Option<ThreadPool>> = LazyLock::new(|| {
    let n = std::thread::available_parallelism().ok()?.get().min(24);
    if n < 2 {
        return None;
    }
    ThreadPoolBuilder::new().num_threads(n).build().ok()
});

use egui::epaint::{
    ClippedPrimitive, Color32, ColorImage, ImageData, ImageDelta, Mesh, Primitive, TextureId,
    Vertex,
};
use egui::{TextureFilter, TextureOptions, TextureWrapMode};

/// Stored RGBA8 premultiplied texture atlas.
struct Texture {
    width: usize,
    height: usize,
    pixels: Vec<Color32>,
    options: TextureOptions,
}

impl Texture {
    fn from_image(image: &ImageData, options: TextureOptions) -> Self {
        match image {
            ImageData::Color(color) => Self {
                width: color.size[0],
                height: color.size[1],
                pixels: color.pixels.clone(),
                options,
            },
        }
    }

    fn apply_patch(&mut self, pos: [usize; 2], image: &ImageData, options: TextureOptions) {
        self.options = options;
        let ImageData::Color(patch) = image;
        let [px, py] = pos;
        let [pw, ph] = patch.size;
        for row in 0..ph {
            let dst_y = py + row;
            if dst_y >= self.height {
                break;
            }
            let src_start = row * pw;
            let dst_start = dst_y * self.width + px;
            let copy_w = pw.min(self.width.saturating_sub(px));
            if copy_w > 0 {
                self.pixels[dst_start..dst_start + copy_w]
                    .copy_from_slice(&patch.pixels[src_start..src_start + copy_w]);
            }
        }
    }

    #[inline]
    fn sample(&self, u: f32, v: f32) -> [u8; 4] {
        if self.width == 0 || self.height == 0 {
            return [255, 255, 255, 255];
        }
        let u = wrap_coord(u, self.options.wrap_mode);
        let v = wrap_coord(v, self.options.wrap_mode);
        match self.options.magnification {
            TextureFilter::Nearest => self.sample_nearest(u, v),
            TextureFilter::Linear => sampling::bilinear(self, u, v),
        }
    }

    #[inline]
    fn texel(&self, x: usize, y: usize) -> [u8; 4] {
        let x = x.min(self.width - 1);
        let y = y.min(self.height - 1);
        self.pixels[y * self.width + x].to_array()
    }

    #[inline]
    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "clamped normalized texture coordinates"
    )]
    fn sample_nearest(&self, u: f32, v: f32) -> [u8; 4] {
        let x = (u * self.width as f32)
            .floor()
            .clamp(0.0, (self.width - 1) as f32) as usize;
        let y = (v * self.height as f32)
            .floor()
            .clamp(0.0, (self.height - 1) as f32) as usize;
        self.texel(x, y)
    }
}

#[inline]
fn wrap_coord(coord: f32, mode: TextureWrapMode) -> f32 {
    match mode {
        TextureWrapMode::ClampToEdge => coord.clamp(0.0, 1.0),
        TextureWrapMode::Repeat => coord.rem_euclid(1.0),
        TextureWrapMode::MirroredRepeat => {
            let t = coord.rem_euclid(2.0);
            if t <= 1.0 {
                t
            } else {
                2.0 - t
            }
        }
    }
}

/// Persistent texture atlas + reusable RGBA8 software framebuffer for `egui`.
#[derive(Default)]
pub(crate) struct SoftwareRenderer {
    textures: HashMap<TextureId, Texture>,
    rgba: Vec<u8>,
}

impl SoftwareRenderer {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn update_texture(&mut self, id: TextureId, delta: &ImageDelta) {
        if let Some(pos) = delta.pos {
            if let Some(existing) = self.textures.get_mut(&id) {
                existing.apply_patch(pos, &delta.image, delta.options);
                return;
            }
        }
        self.textures
            .insert(id, Texture::from_image(&delta.image, delta.options));
    }

    pub(crate) fn free_texture(&mut self, id: &TextureId) {
        self.textures.remove(id);
    }

    /// Paint `jobs` into an internal premultiplied RGBA8 framebuffer of size
    /// `width x height` and return the pixel slice.
    pub(crate) fn paint(
        &mut self,
        width: u32,
        height: u32,
        pixels_per_point: f32,
        jobs: &[ClippedPrimitive],
        clear: [f32; 4],
    ) -> &[u8] {
        self.paint_region(
            width,
            height,
            pixels_per_point,
            jobs,
            clear,
            [0, 0, width as usize, height as usize],
            None,
            None,
        )
    }

    pub(crate) fn save_background(
        &mut self,
        [w, h]: [u32; 2],
        ppp: f32,
        jobs: &[ClippedPrimitive],
        clear: [f32; 4],
        background: &mut Vec<u8>,
        native: bool,
    ) {
        if native {
            background.resize(w as usize * h as usize * 4, 0);
            self.paint_region(
                w,
                h,
                ppp,
                jobs,
                clear,
                [0, 0, w as usize, h as usize],
                None,
                Some(background),
            );
        } else {
            std::mem::swap(&mut self.rgba, background);
            self.paint(w, h, ppp, jobs, clear);
            std::mem::swap(&mut self.rgba, background);
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "physical dimensions and optional retained layer"
    )]
    pub(crate) fn paint_region(
        &mut self,
        width: u32,
        height: u32,
        pixels_per_point: f32,
        jobs: &[ClippedPrimitive],
        clear: [f32; 4],
        [left, top, right, bottom]: [usize; 4],
        background: Option<&[u8]>,
        target: Option<&mut [u8]>,
    ) -> &[u8] {
        let w = width as usize;
        let h = height as usize;
        let byte_len = w.saturating_mul(h).saturating_mul(4);
        let bgra = target.is_some();
        let destination = target.unwrap_or_else(|| {
            self.rgba.resize(byte_len, 0);
            &mut self.rgba
        });
        let clear_px = clear_to_rgba8(clear);
        if left >= right || top >= bottom {
            return &self.rgba;
        }
        let ppp = if pixels_per_point.is_finite() && pixels_per_point > 0.0 {
            pixels_per_point
        } else {
            1.0
        };
        let scene = Scene {
            jobs,
            textures: &self.textures,
            w,
            h,
            ppp,
            clear_px,
            columns: [left, right],
            bgra,
            background,
        };
        let out = &mut destination[top * w * 4..bottom * w * 4];
        let pixels = (right - left) * (bottom - top);
        let pool = (pixels >= 32 * 1024).then(|| WORKERS.as_ref()).flatten();
        if let Some(pool) = pool {
            let rows = (bottom - top)
                .div_ceil(pool.current_num_threads() * 2)
                .max(16);
            pool.in_place_scope(|scope| {
                for (i, band) in out.chunks_mut(rows * w * 4).enumerate() {
                    let scene = &scene;
                    scope.spawn(move |_| scene.paint_band(top + i * rows, band));
                }
            });
        } else {
            scene.paint_band(top, out);
        }
        &self.rgba
    }

    pub(crate) fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    /// Convert the most recently painted framebuffer into an `egui::ColorImage`.
    pub(crate) fn snapshot_image(&self, width: u32, height: u32) -> ColorImage {
        let pixels = self
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|px| Color32::from_rgba_premultiplied(px[0], px[1], px[2], px[3]))
            .collect();
        ColorImage::new([width as usize, height as usize], pixels)
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped 0..=255 color channel"
)]
fn clear_to_rgba8(clear: [f32; 4]) -> [u8; 4] {
    [
        (clear[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (clear[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (clear[2].clamp(0.0, 1.0) * 255.0).round() as u8,
        (clear[3].clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "clamped clip rectangle coordinates"
)]
fn clip_bounds(rect: egui::Rect, ppp: f32, w: usize, h: usize) -> Option<[usize; 4]> {
    let min_x = (rect.min.x * ppp).floor().clamp(0.0, w as f32) as usize;
    let min_y = (rect.min.y * ppp).floor().clamp(0.0, h as f32) as usize;
    let max_x = (rect.max.x * ppp).ceil().clamp(0.0, w as f32) as usize;
    let max_y = (rect.max.y * ppp).ceil().clamp(0.0, h as f32) as usize;
    (min_x < max_x && min_y < max_y).then_some([min_x, min_y, max_x, max_y])
}

struct Scene<'a> {
    jobs: &'a [ClippedPrimitive],
    textures: &'a HashMap<TextureId, Texture>,
    w: usize,
    h: usize,
    ppp: f32,
    clear_px: [u8; 4],
    columns: [usize; 2],
    bgra: bool,
    background: Option<&'a [u8]>,
}

impl Scene<'_> {
    // Keep screen-space coordinates throughout. Translating vertices to the
    // band origin would change rounding at shared edges and glyph samples.
    fn paint_band(&self, origin_y: usize, out: &mut [u8]) {
        if self.bgra {
            self.draw::<true>(origin_y, out);
        } else {
            self.draw::<false>(origin_y, out);
        }
    }
    fn draw<const BGRA: bool>(&self, origin_y: usize, out: &mut [u8]) {
        let [left, right] = self.columns;
        for (i, row) in out
            .as_chunks_mut::<4>()
            .0
            .chunks_exact_mut(self.w)
            .enumerate()
        {
            if let Some(background) = self.background {
                let first = (origin_y + i) * self.w;
                row[left..right]
                    .copy_from_slice(&background.as_chunks::<4>().0[first + left..first + right]);
            } else {
                row[left..right].fill(ordered::<BGRA>(self.clear_px));
            }
        }
        let bottom = origin_y + out.len() / 4 / self.w;
        for job in self.jobs {
            let Primitive::Mesh(mesh) = &job.primitive else {
                continue;
            };
            let Some(mut clip) = clip_bounds(job.clip_rect, self.ppp, self.w, self.h) else {
                continue;
            };
            clip[0] = clip[0].max(left);
            clip[2] = clip[2].min(right);
            clip[1] = clip[1].max(origin_y);
            clip[3] = clip[3].min(bottom);
            if clip[0] < clip[2] && clip[1] < clip[3] {
                rasterize_mesh::<BGRA>(
                    mesh,
                    self.textures.get(&mesh.texture_id),
                    self.ppp,
                    clip,
                    self.w,
                    out,
                    origin_y,
                );
            }
        }
    }
}

// Alpha is identical in both formats. Convert each source color before
// blending to avoid walking an entire presentation buffer a second time.
#[inline]
fn ordered<const BGRA: bool>([r, g, b, a]: [u8; 4]) -> [u8; 4] {
    if BGRA {
        [b, g, r, a]
    } else {
        [r, g, b, a]
    }
}

fn rasterize_mesh<const BGRA: bool>(
    mesh: &Mesh,
    texture: Option<&Texture>,
    ppp: f32,
    clip: [usize; 4],
    stride: usize,
    out: &mut [u8],
    origin_y: usize,
) {
    let verts = &mesh.vertices;
    let mut triangles = mesh.indices.as_chunks::<3>().0;
    while let Some((tri, rest)) = triangles.split_first() {
        if glyph::paint::<BGRA>(triangles, verts, texture, ppp, clip, stride, out, origin_y) {
            triangles = &triangles[2..];
            continue;
        }
        triangles = rest;
        let (Some(v0), Some(v1), Some(v2)) = (
            verts.get(tri[0] as usize),
            verts.get(tri[1] as usize),
            verts.get(tri[2] as usize),
        ) else {
            continue;
        };
        rasterize_triangle::<BGRA>(v0, v1, v2, texture, ppp, clip, stride, out, origin_y);
    }
}

#[inline]
fn edge(ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32) -> f32 {
    (bx - ax) * (py - ay) - (by - ay) * (px - ax)
}

#[allow(
    clippy::too_many_arguments,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "tight triangle rasterizer inner loop"
)]
fn rasterize_triangle<const BGRA: bool>(
    v0: &Vertex,
    v1: &Vertex,
    v2: &Vertex,
    texture: Option<&Texture>,
    ppp: f32,
    [clip_x0, clip_y0, clip_x1, clip_y1]: [usize; 4],
    stride: usize,
    out: &mut [u8],
    origin_y: usize,
) {
    let (x0, y0) = (v0.pos.x * ppp, v0.pos.y * ppp);
    let (x1, y1) = (v1.pos.x * ppp, v1.pos.y * ppp);
    let (x2, y2) = (v2.pos.x * ppp, v2.pos.y * ppp);

    // Most triangles in a clipped mesh belong to a different row band.
    if (y0 >= clip_y1 as f32 && y1 >= clip_y1 as f32 && y2 >= clip_y1 as f32)
        || (y0 <= clip_y0 as f32 && y1 <= clip_y0 as f32 && y2 <= clip_y0 as f32)
    {
        return;
    }
    let area = edge(x0, y0, x1, y1, x2, y2);
    if area.abs() < 1e-6 {
        return;
    }
    let (x1, y1, v1, x2, y2, v2, inv_area) = if area > 0.0 {
        (x1, y1, v1, x2, y2, v2, 1.0 / area)
    } else {
        (x2, y2, v2, x1, y1, v1, -1.0 / area)
    };

    let min_x = x0.min(x1).min(x2).floor().max(clip_x0 as f32) as usize;
    let min_y = y0.min(y1).min(y2).floor().max(clip_y0 as f32) as usize;
    let max_x = x0.max(x1).max(x2).ceil().min(clip_x1 as f32) as usize;
    let max_y = y0.max(y1).max(y2).ceil().min(clip_y1 as f32) as usize;
    if min_x >= max_x || min_y >= max_y {
        return;
    }

    let uniform_color = v0.color == v1.color && v1.color == v2.color;
    let uniform_uv = v0.uv == v1.uv && v1.uv == v2.uv;
    if uniform_color && (uniform_uv || texture.is_none()) {
        let tex = texture.map_or([255; 4], |t| t.sample(v0.uv.x, v0.uv.y));
        let src = ordered::<BGRA>(mul_rgba8(v0.color.to_array(), tex));
        spans::paint(
            [(x0, y0), (x1, y1), (x2, y2)],
            [min_x, min_y, max_x, max_y],
            src,
            stride,
            out,
            origin_y,
        );
        return;
    }

    // Antialiased edges use varying vertex alpha but the same white texel.
    let flat = (uniform_uv && v0.uv == egui::Pos2::ZERO)
        .then(|| texture.map_or([255; 4], |t| t.sample(0., 0.)));
    let c0 = v0.color.to_array();
    let c1 = v1.color.to_array();
    let c2 = v2.color.to_array();

    for py in min_y..max_y {
        let fy = py as u32 as f32 + 0.5;
        let row_offset = (py - origin_y) * stride;
        let (mut start, mut end) = (min_x, max_x);
        if end - start >= 32
            && (!spans::clip((x0, y0), (x1, y1), fy, &mut start, &mut end)
                || !spans::clip((x1, y1), (x2, y2), fy, &mut start, &mut end)
                || !spans::clip((x2, y2), (x0, y0), fy, &mut start, &mut end))
        {
            continue;
        }
        for px in start..end {
            let fx = px as u32 as f32 + 0.5;
            let w0 = edge(x1, y1, x2, y2, fx, fy);
            let w1 = edge(x2, y2, x0, y0, fx, fy);
            let w2 = edge(x0, y0, x1, y1, fx, fy);
            if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                continue;
            }
            let src = {
                let b0 = w0 * inv_area;
                let b1 = w1 * inv_area;
                let b2 = w2 * inv_area;
                let vc = if uniform_color {
                    c0
                } else {
                    interp_rgba8(c0, c1, c2, b0, b1, b2)
                };
                let tex = match (flat, texture) {
                    (Some(tex), _) => tex,
                    (None, Some(t)) => {
                        let u = v0.uv.x * b0 + v1.uv.x * b1 + v2.uv.x * b2;
                        let v = v0.uv.y * b0 + v1.uv.y * b1 + v2.uv.y * b2;
                        t.sample(u, v)
                    }
                    (None, None) => [255; 4],
                };
                ordered::<BGRA>(mul_rgba8(vc, tex))
            };
            let idx = (row_offset + px) * 4;
            blend_premultiplied(&mut out[idx..idx + 4], src);
        }
    }
}

// Multiplication by two is exact for finite color channels. Truncating
// first keeps values immediately below 0.5 on the correct side of the tie.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "saturating unsigned color conversion"
)]
#[inline]
fn round_channel(v: f32) -> u8 {
    ((v * 2.) as u16).min(510).div_ceil(2) as u8
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped barycentric color channel"
)]
#[inline]
fn interp_rgba8(c0: [u8; 4], c1: [u8; 4], c2: [u8; 4], b0: f32, b1: f32, b2: f32) -> [u8; 4] {
    let mut out = [0u8; 4];
    for ch in 0..4 {
        let val = f32::from(c0[ch]) * b0 + f32::from(c1[ch]) * b1 + f32::from(c2[ch]) * b2;
        out[ch] = round_channel(val);
    }
    out
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "product of u8 channels divided by 255 fits in u8"
)]
#[inline(always)]
fn mul_rgba8(a: [u8; 4], b: [u8; 4]) -> [u8; 4] {
    [
        ((u16::from(a[0]) * u16::from(b[0]) + 127) / 255) as u8,
        ((u16::from(a[1]) * u16::from(b[1]) + 127) / 255) as u8,
        ((u16::from(a[2]) * u16::from(b[2]) + 127) / 255) as u8,
        ((u16::from(a[3]) * u16::from(b[3]) + 127) / 255) as u8,
    ]
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "alpha-blended channel saturates to u8"
)]
#[inline(always)]
fn blend_premultiplied(dst: &mut [u8], src: [u8; 4]) {
    if src[3] == 255 {
        dst.copy_from_slice(&src);
        return;
    }
    if src[0] == 0 && src[1] == 0 && src[2] == 0 && src[3] == 0 {
        return;
    }
    let inv_a = u16::from(255 - src[3]);
    for ch in 0..4 {
        let blended = u16::from(src[ch]) + (u16::from(dst[ch]) * inv_a + 127) / 255;
        dst[ch] = blended.min(255) as u8;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn split_rows_preserve_global_samples_and_primitive_order() {
        let textures = HashMap::new();
        let jobs = [0.25, 5.75].map(|offset| {
            let mut mesh = Mesh::default();
            let color = Color32::from_rgba_premultiplied(35, 65, 115, 145);
            mesh.add_colored_rect(
                egui::Rect::from_min_max(egui::pos2(offset, -1.25), egui::pos2(23.5, 27.5)),
                color,
            );
            mesh.vertices[0].color = Color32::from_rgb(70, 25, 40);
            ClippedPrimitive {
                clip_rect: egui::Rect::from_min_max(egui::pos2(0., offset), egui::pos2(24., 26.)),
                primitive: Primitive::Mesh(mesh),
            }
        });
        let scene = Scene {
            jobs: &jobs,
            textures: &textures,
            w: 36,
            h: 43,
            ppp: 1.5,
            clear_px: [21; 4],
            columns: [0, 36],
            bgra: false,
            background: None,
        };
        let mut full = vec![0; scene.w * scene.h * 4];
        scene.paint_band(0, &mut full);
        let mut split = vec![0; full.len()];
        for (i, rows) in split.chunks_mut(7 * scene.w * 4).enumerate() {
            scene.paint_band(i * 7, rows);
        }
        assert_eq!(full, split);
    }

    use super::*;

    #[test]
    fn clear_and_solid_quad_with_clipping() {
        let mut renderer = SoftwareRenderer::new();
        let mut mesh = Mesh::default();
        let red = Color32::from_rgba_premultiplied(200, 40, 20, 255);
        mesh.vertices = vec![
            Vertex {
                pos: egui::pos2(2.0, 2.0),
                uv: egui::pos2(0.0, 0.0),
                color: red,
            },
            Vertex {
                pos: egui::pos2(8.0, 2.0),
                uv: egui::pos2(0.0, 0.0),
                color: red,
            },
            Vertex {
                pos: egui::pos2(8.0, 8.0),
                uv: egui::pos2(0.0, 0.0),
                color: red,
            },
            Vertex {
                pos: egui::pos2(2.0, 8.0),
                uv: egui::pos2(0.0, 0.0),
                color: red,
            },
        ];
        mesh.indices = vec![0, 1, 2, 0, 2, 3];
        let jobs = [ClippedPrimitive {
            clip_rect: egui::Rect::from_min_max(egui::pos2(4.0, 4.0), egui::pos2(6.0, 6.0)),
            primitive: Primitive::Mesh(mesh),
        }];
        let rgba = renderer.paint(10, 10, 1.0, &jobs, [0.0, 0.0, 0.0, 1.0]);
        // Inside clip (4, 4) -> red.
        let inside = (4 * 10 + 4) * 4;
        assert_eq!(&rgba[inside..inside + 4], &[200, 40, 20, 255]);
        // Outside clip (2, 2) -> clear black.
        let outside = (2 * 10 + 2) * 4;
        assert_eq!(&rgba[outside..outside + 4], &[0, 0, 0, 255]);
    }
}
