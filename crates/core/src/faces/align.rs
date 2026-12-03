//! Face alignment: rotate/scale/shift a face so its eyes, nose and mouth land
//! where the recognition model expects them (the standard 112×112 layout).

use image::{Rgb, RgbImage};

/// Landmark positions in the 112×112 aligned face (ArcFace/SFace layout).
const TARGET: [[f32; 2]; 5] = [[38.2946, 51.6963], [73.5318, 51.5014], [56.0252, 71.7366], [41.5493, 92.3655], [70.7299, 92.2041]];

/// Least-squares similarity transform (scale + rotation + shift) taking
/// `src` onto `dst`: returns (a, b, tx, ty) with
/// `dst = [[a, -b], [b, a]] · src + t`.
pub fn similarity(src: &[[f32; 2]; 5], dst: &[[f32; 2]; 5]) -> (f32, f32, f32, f32) {
    let mean = |p: &[[f32; 2]; 5]| {
        let (x, y) = p.iter().fold((0.0, 0.0), |(x, y), q| (x + q[0], y + q[1]));
        (x / 5.0, y / 5.0)
    };
    let (sx, sy) = mean(src);
    let (dx, dy) = mean(dst);
    let (mut num_a, mut num_b, mut den) = (0.0, 0.0, 0.0);
    for (s, d) in src.iter().zip(dst) {
        let (px, py, qx, qy) = (s[0] - sx, s[1] - sy, d[0] - dx, d[1] - dy);
        num_a += px * qx + py * qy;
        num_b += px * qy - py * qx;
        den += px * px + py * py;
    }
    let den = den.max(1e-6);
    let (a, b) = (num_a / den, num_b / den);
    (a, b, dx - (a * sx - b * sy), dy - (b * sx + a * sy))
}

pub fn align(img: &RgbImage, landmarks: &[[f32; 2]; 5]) -> RgbImage {
    let (a, b, tx, ty) = similarity(landmarks, &TARGET);
    // Inverse: src = M⁻¹ (dst − t), with M⁻¹ = 1/(a²+b²) · [[a, b], [−b, a]].
    let k = 1.0 / (a * a + b * b).max(1e-12);
    RgbImage::from_fn(112, 112, |u, v| {
        let (qx, qy) = (u as f32 - tx, v as f32 - ty);
        sample(img, k * (a * qx + b * qy), k * (-b * qx + a * qy))
    })
}

/// Bilinear sample; black outside the image.
fn sample(img: &RgbImage, x: f32, y: f32) -> Rgb<u8> {
    let (w, h) = (img.width() as i64, img.height() as i64);
    let (x0, y0) = (x.floor() as i64, y.floor() as i64);
    let (fx, fy) = (x - x0 as f32, y - y0 as f32);
    let px =
        |x: i64, y: i64| if x < 0 || y < 0 || x >= w || y >= h { [0f32; 3] } else { img.get_pixel(x as u32, y as u32).0.map(f32::from) };
    let (p00, p10, p01, p11) = (px(x0, y0), px(x0 + 1, y0), px(x0, y0 + 1), px(x0 + 1, y0 + 1));
    let mut out = [0u8; 3];
    for c in 0..3 {
        let top = p00[c] * (1.0 - fx) + p10[c] * fx;
        let bottom = p01[c] * (1.0 - fx) + p11[c] * fx;
        out[c] = (top * (1.0 - fy) + bottom * fy).round().clamp(0.0, 255.0) as u8;
    }
    Rgb(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovers_a_known_transform() {
        // Target points rotated by 30°, scaled by 2.5 and shifted.
        let (s, r): (f32, f32) = (2.5, 30f32.to_radians());
        let (a, b) = (s * r.cos(), s * r.sin());
        let src = TARGET.map(|[x, y]| [a * x - b * y + 100.0, b * x + a * y - 40.0]);
        // src → TARGET is the inverse transform.
        let (ia, ib, tx, ty) = similarity(&src, &TARGET);
        for (p, q) in src.iter().zip(TARGET) {
            let (x, y) = (ia * p[0] - ib * p[1] + tx, ib * p[0] + ia * p[1] + ty);
            assert!((x - q[0]).abs() < 1e-2 && (y - q[1]).abs() < 1e-2, "{x},{y} vs {q:?}");
        }
    }
}
