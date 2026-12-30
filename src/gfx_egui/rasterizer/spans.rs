//! Solid triangles keep the rasterizer's inclusive edges, including a second
//! alpha blend when two triangles share a diagonal through pixel centers.
use super::{blend_premultiplied, edge};

type Point = (f32, f32);

/// For fixed y, each half-plane removes either a prefix or a suffix. Guess
/// the crossing analytically, then use the original f32 edge test to resolve
/// rounding at the boundary. An exact zero is inside for either orientation.
#[inline(always)]
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "pixel centers match the original f32 rasterizer, estimates are clipped"
)]
pub(super) fn clip(
    (ax, ay): Point,
    (bx, by): Point,
    y: f32,
    left: &mut usize,
    right: &mut usize,
) -> bool {
    let outside = |x: usize| edge(ax, ay, bx, by, x as u32 as f32 + 0.5, y) < 0.0;
    let lower = ay > by;
    let near = if lower { *left } else { *right - 1 };
    if !outside(near) {
        return true;
    }
    let far = if lower { *right - 1 } else { *left };
    if outside(far) {
        return false;
    }

    let crossing = ax + (bx - ax) * (y - ay) / (by - ay) - 0.5;
    let mut split = if lower {
        (crossing as usize) + usize::from(crossing > (crossing as usize) as f32)
    } else {
        (crossing as usize).saturating_add(1)
    }
    .clamp(*left + 1, *right - 1);
    while split > *left + 1 && outside(split - 1) != lower {
        split -= 1;
    }
    while split < *right - 1 && outside(split) == lower {
        split += 1;
    }
    if lower {
        *left = split;
    } else {
        *right = split;
    }
    true
}

#[allow(clippy::cast_precision_loss, reason = "match f32 pixel centers")]
pub(super) fn paint(
    [a, b, c]: [Point; 3],
    [min_x, min_y, max_x, max_y]: [usize; 4],
    src: [u8; 4],
    stride: usize,
    out: &mut [u8],
    origin_y: usize,
) {
    if src == [0; 4] {
        return;
    }
    let pixels = out.as_chunks_mut::<4>().0;
    for py in min_y..max_y {
        let fy = py as f32 + 0.5;
        let (mut left, mut right) = (min_x, max_x);
        if !clip(a, b, fy, &mut left, &mut right)
            || !clip(b, c, fy, &mut left, &mut right)
            || !clip(c, a, fy, &mut left, &mut right)
        {
            continue;
        }
        let row = (py - origin_y) * stride;
        let span = &mut pixels[row + left..row + right];
        if src[3] == 255 {
            span.fill(src);
        } else {
            for pixel in span {
                blend_premultiplied(pixel, src);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipped_bands_match_scalar_edges_and_blending() {
        let mut actual = vec![97; 42 * 16 * 4];
        let mut expected = actual.clone();
        for [a, b, c] in [
            [(0., 0.), (32., 0.), (32., 32.)],
            [(0., 0.), (32., 32.), (0., 32.)],
            [(-5.2, 7.875), (28.375, 6.7), (14.25, 33.5)],
            [(15.5, 1.), (15.501, 30.), (15.499, 30.)],
            [(2.5, 12.5), (37.5, 12.5), (5.5, 19.5)],
        ] {
            for src in [[13, 25, 88, 127], [7, 1, 0, 0], [0; 4], [90, 99, 18, 255]] {
                paint([a, b, c], [4, 8, 38, 23], src, 42, &mut actual, 7);
                for y in 8_u16..23 {
                    for x in 4_u16..38 {
                        let fx = f32::from(x) + 0.5;
                        let fy = f32::from(y) + 0.5;
                        if [(a, b), (b, c), (c, a)]
                            .iter()
                            .all(|&(p, q)| edge(p.0, p.1, q.0, q.1, fx, fy) >= 0.)
                        {
                            let i = usize::from((y - 7) * 42 + x) * 4;
                            blend_premultiplied(&mut expected[i..i + 4], src);
                        }
                    }
                }
                assert_eq!(actual, expected);
            }
        }
    }
}
