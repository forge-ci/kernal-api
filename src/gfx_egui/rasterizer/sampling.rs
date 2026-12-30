//! Byte-exact bilinear filtering of premultiplied atlas texels.
use super::Texture;

#[inline]
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "normalized coordinates on a nonempty texture"
)]
fn axis(position: f32, size: usize) -> (usize, usize, f32) {
    let coord = position * size as f32 - 0.5;
    let index = coord as usize;
    // Truncation equals floor inside the texture. Beyond 2^24, adding
    // one to a float can round to a different neighbour than index + 1.
    if coord >= 0.0 && index < size - 1 && index < 1 << 24 {
        return (index, index + 1, coord - index as f32);
    }
    let base = coord.floor();
    let last = size - 1;
    let lo = (base.clamp(0.0, last as f32) as usize).min(last);
    let hi = ((base + 1.0).clamp(0.0, last as f32) as usize).min(last);
    (lo, hi, (coord - base).clamp(0.0, 1.0))
}

#[inline]
fn rgb_difference(pixel: [u8; 4]) -> u32 {
    let packed = u32::from_le_bytes(pixel);
    (packed ^ (packed >> 8)) & 0xffff
}

#[inline]
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "float-to-u8 casts saturate after rounding"
)]
pub(super) fn bilinear(texture: &Texture, u: f32, v: f32) -> [u8; 4] {
    let (left, right, tx) = axis(u, texture.width);
    let (top, bottom, ty) = axis(v, texture.height);
    let first = top * texture.width;
    let second = bottom * texture.width;
    // At 1:1 scale, glyph samples land at texel centers up to f32 error.
    // The other three weights sum to dx + dy - dx*dy. At this cutoff
    // even a black/white edge moves a channel by at most 255/512, leaving
    // more than 0.0019 for f32 rounding before the nearest byte changes.
    if tx.min(1.0 - tx) + ty.min(1.0 - ty) <= 1.0 / 512.0 {
        let row = if ty < 0.5 { first } else { second };
        let col = if tx < 0.5 { left } else { right };
        return texture.pixels[row + col].to_array();
    }
    let a = texture.pixels[first + left].to_array();
    let b = texture.pixels[first + right].to_array();
    let c = texture.pixels[second + left].to_array();
    let d = texture.pixels[second + right].to_array();
    if a == b && a == c && a == d && tx.is_finite() && ty.is_finite() {
        return a;
    }

    // Keep the scalar evaluation order. Reassociating as two linear
    // interpolations changes which side of a half-integer a glyph lands on.
    let wa = (1.0 - tx) * (1.0 - ty);
    let wb = tx * (1.0 - ty);
    let wc = (1.0 - tx) * ty;
    let wd = tx * ty;
    let channel = |i: usize| {
        let value = f32::from(a[i]) * wa
            + f32::from(b[i]) * wb
            + f32::from(c[i]) * wc
            + f32::from(d[i]) * wd;
        super::round_channel(value)
    };
    // Antialiased fonts can use a different transfer function for alpha.
    if rgb_difference(a) | rgb_difference(b) | rgb_difference(c) | rgb_difference(d) == 0 {
        let gray = channel(0);
        return [gray, gray, gray, channel(3)];
    }
    std::array::from_fn(channel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Color32, TextureOptions};

    #[allow(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "reference sampler on small test textures"
    )]
    fn reference(tex: &Texture, u: f32, v: f32) -> [u8; 4] {
        let x = u * tex.width as f32 - 0.5;
        let y = v * tex.height as f32 - 0.5;
        let tx = (x - x.floor()).clamp(0.0, 1.0);
        let ty = (y - y.floor()).clamp(0.0, 1.0);
        let a = x.floor() as usize;
        let b = (x.floor() + 1.0) as usize;
        let c = y.floor() as usize;
        let d = (y.floor() + 1.0) as usize;
        std::array::from_fn(|i| {
            let value = f32::from(tex.texel(a, c)[i]) * ((1.0 - tx) * (1.0 - ty))
                + f32::from(tex.texel(b, c)[i]) * (tx * (1.0 - ty))
                + f32::from(tex.texel(a, d)[i]) * ((1.0 - tx) * ty)
                + f32::from(tex.texel(b, d)[i]) * (tx * ty);
            value.round().clamp(0.0, 255.0) as u8
        })
    }

    #[test]
    fn texel_center_cutoff_preserves_maximum_contrast_and_rounding_ties() {
        let mut texture = Texture {
            width: 4,
            height: 4,
            pixels: vec![Color32::TRANSPARENT; 16],
            options: TextureOptions::LINEAR,
        };
        let offsets = [0., 1. / 1024., 1. / 512., 1. / 510., 1. / 508.];
        for (i, center) in [(0, 0.125), (5, 0.375), (15, 0.875)] {
            let samples = offsets.map(|delta| [center + delta / 4., center - delta / 4.]);
            for (inside, outside) in [
                (Color32::WHITE, Color32::TRANSPARENT),
                (Color32::TRANSPARENT, Color32::WHITE),
                (Color32::GREEN, Color32::RED),
            ] {
                texture.pixels.fill(outside);
                texture.pixels[i] = inside;
                for &u in samples.as_flattened() {
                    for &v in samples.as_flattened() {
                        assert_eq!(bilinear(&texture, u, v), reference(&texture, u, v));
                    }
                }
            }
        }
    }

    #[test]
    fn bilinear_matches_scalar_at_edges_glyphs_and_colored_texels() {
        let gray = Color32::from_rgba_premultiplied(79, 79, 79, 120);
        let color = Color32::from_rgba_premultiplied(2, 7, 5, 17);
        for (width, height) in [(1, 1), (1, 4), (4, 1), (4, 4)] {
            let texture = Texture {
                width,
                height,
                pixels: [Color32::WHITE, gray, gray, color]
                    .into_iter()
                    .cycle()
                    .take(width * height)
                    .collect(),
                options: TextureOptions::LINEAR,
            };
            for i in 0..=128_u16 {
                for j in 0..=37_u16 {
                    let u = f32::from(i) / 128.0;
                    let v = f32::from(j) / 37.0;
                    assert_eq!(bilinear(&texture, u, v), reference(&texture, u, v));
                }
            }
        }
    }
}
