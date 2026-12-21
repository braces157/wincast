use super::RgbaIcon;

fn lanczos3_weight(x: f32) -> f32 {
    let ax = x.abs();
    if ax < 1e-6 {
        1.0
    } else if ax >= 3.0 {
        0.0
    } else {
        let pix = std::f32::consts::PI * ax;
        let pix3 = pix / 3.0;
        (pix.sin() / pix) * (pix3.sin() / pix3)
    }
}

fn build_lanczos3_taps(src_len: usize, dst_len: usize) -> Vec<(usize, Vec<f32>)> {
    let ratio = src_len as f32 / dst_len as f32;
    let filter_scale = ratio.max(1.0);
    let support = 3.0 * filter_scale;
    let max_idx = (src_len - 1) as f32;
    let mut taps = Vec::with_capacity(dst_len);
    for d in 0..dst_len {
        let center = (d as f32 + 0.5) * ratio - 0.5;
        let left = (center - support).floor().max(0.0) as usize;
        let right = (center + support).ceil().min(max_idx) as usize;
        let mut weights = Vec::with_capacity(right - left + 1);
        let mut sum = 0.0f32;
        for s in left..=right {
            let w = lanczos3_weight((s as f32 - center) / filter_scale);
            weights.push(w);
            sum += w;
        }
        if sum.abs() > 1e-6 {
            let inv = 1.0 / sum;
            for w in &mut weights {
                *w *= inv;
            }
        }
        taps.push((left, weights));
    }
    taps
}

fn predecimate_rgba_box(icon: &RgbaIcon, tw: usize, th: usize) -> RgbaIcon {
    let (ow, oh) = (icon.width as usize, icon.height as usize);
    let mut out = vec![0u8; tw * th * 4];
    for dy in 0..th {
        let sy0 = dy * oh / th;
        let sy1 = ((dy + 1) * oh / th).max(sy0 + 1).min(oh);
        for dx in 0..tw {
            let sx0 = dx * ow / tw;
            let sx1 = ((dx + 1) * ow / tw).max(sx0 + 1).min(ow);
            let mut sum_r = 0u64;
            let mut sum_g = 0u64;
            let mut sum_b = 0u64;
            let mut sum_a = 0u64;
            let mut count = 0u64;
            for sy in sy0..sy1 {
                let row = sy * ow;
                for sx in sx0..sx1 {
                    let i = (row + sx) * 4;
                    let a = u64::from(icon.rgba[i + 3]);
                    sum_r += u64::from(icon.rgba[i]) * a;
                    sum_g += u64::from(icon.rgba[i + 1]) * a;
                    sum_b += u64::from(icon.rgba[i + 2]) * a;
                    sum_a += a;
                    count += 1;
                }
            }
            let di = (dy * tw + dx) * 4;
            let avg_a = (sum_a + count / 2) / count;
            if let Some(nz_a) = std::num::NonZeroU64::new(sum_a) {
                let half = nz_a.get() / 2;
                out[di] = ((sum_r + half) / nz_a).min(255) as u8;
                out[di + 1] = ((sum_g + half) / nz_a).min(255) as u8;
                out[di + 2] = ((sum_b + half) / nz_a).min(255) as u8;
                out[di + 3] = avg_a.min(255) as u8;
            }
        }
    }
    RgbaIcon {
        width: tw as u32,
        height: th as u32,
        rgba: out,
    }
}

/// Separable two-pass premultiplied-alpha Lanczos-3 resampler so icons match
/// Slint's physical target pixels 1:1 without nearest-neighbor aliasing or dark fringes.
/// Large multi-megapixel images (>256x256, >2x shrink) pre-decimate in O(W*H) to 2x target
/// before applying Lanczos-3 so 4K clipboard screenshots scale in a few milliseconds.
pub fn resample_rgba_lanczos3(icon: &RgbaIcon, max_dim: u32, allow_upscale: bool) -> RgbaIcon {
    if max_dim == 0 || icon.width == 0 || icon.height == 0 {
        return icon.clone();
    }
    let long_edge = icon.width.max(icon.height);
    if long_edge == max_dim || (!allow_upscale && long_edge < max_dim) {
        return icon.clone();
    }
    let (ow, oh) = (icon.width as usize, icon.height as usize);
    let (tw, th) = if ow >= oh {
        (
            max_dim as usize,
            ((oh as f64 * f64::from(max_dim) / ow as f64).round() as usize).max(1),
        )
    } else {
        (
            ((ow as f64 * f64::from(max_dim) / oh as f64).round() as usize).max(1),
            max_dim as usize,
        )
    };

    let predecimated;
    let src = if ow * oh > 256 * 256 && (ow > tw * 2 || oh > th * 2) {
        predecimated = predecimate_rgba_box(icon, (tw * 2).min(ow), (th * 2).min(oh));
        &predecimated
    } else {
        icon
    };
    let (sw, sh) = (src.width as usize, src.height as usize);

    let x_taps = build_lanczos3_taps(sw, tw);
    let y_taps = build_lanczos3_taps(sh, th);

    let mut horiz = vec![[0.0f32; 4]; sh * tw];
    for sy in 0..sh {
        let src_row = sy * sw;
        let dst_row = sy * tw;
        for (dx, (left, weights)) in x_taps.iter().enumerate() {
            let mut acc = [0.0f32; 4];
            for (k, &w) in weights.iter().enumerate() {
                let si = (src_row + left + k) * 4;
                let a = f32::from(src.rgba[si + 3]) * (1.0 / 255.0);
                let aw = a * w;
                acc[0] += f32::from(src.rgba[si]) * (1.0 / 255.0) * aw;
                acc[1] += f32::from(src.rgba[si + 1]) * (1.0 / 255.0) * aw;
                acc[2] += f32::from(src.rgba[si + 2]) * (1.0 / 255.0) * aw;
                acc[3] += aw;
            }
            horiz[dst_row + dx] = acc;
        }
    }

    let mut out = vec![0u8; tw * th * 4];
    for (dy, (top, weights)) in y_taps.iter().enumerate() {
        let dst_row = dy * tw;
        for dx in 0..tw {
            let mut acc = [0.0f32; 4];
            for (k, &w) in weights.iter().enumerate() {
                let px = horiz[(top + k) * tw + dx];
                acc[0] += px[0] * w;
                acc[1] += px[1] * w;
                acc[2] += px[2] * w;
                acc[3] += px[3] * w;
            }
            let a = acc[3].clamp(0.0, 1.0);
            let di = (dst_row + dx) * 4;
            if a > 1e-5 {
                let inv_a = 1.0 / a;
                out[di] = ((acc[0] * inv_a).clamp(0.0, 1.0) * 255.0).round() as u8;
                out[di + 1] = ((acc[1] * inv_a).clamp(0.0, 1.0) * 255.0).round() as u8;
                out[di + 2] = ((acc[2] * inv_a).clamp(0.0, 1.0) * 255.0).round() as u8;
                out[di + 3] = (a * 255.0).round() as u8;
            }
        }
    }

    RgbaIcon {
        width: tw as u32,
        height: th as u32,
        rgba: out,
    }
}
