use std::mem::size_of;

use windows::Win32::Graphics::Gdi::{BI_BITFIELDS, BI_RGB, BITMAPINFOHEADER};

use super::write_rgba_png;

const MAX_DIB_DIM: usize = 16_384;
const MAX_DIB_RGBA_BYTES: usize = 128 * 1024 * 1024;

pub(crate) fn dib_to_png(dib: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    if dib.len() < size_of::<BITMAPINFOHEADER>() {
        return None;
    }
    let hdr_size = read_u32_le(dib, 0)? as usize;
    let width = i32::from_le_bytes(dib[4..8].try_into().ok()?);
    let height_raw = i32::from_le_bytes(dib[8..12].try_into().ok()?);
    let bpp = u16::from_le_bytes(dib[14..16].try_into().ok()?);
    let comp = read_u32_le(dib, 16)?;
    let clr_used = read_u32_le(dib, 32)? as usize;
    if hdr_size < size_of::<BITMAPINFOHEADER>()
        || hdr_size > dib.len()
        || width <= 0
        || height_raw == 0
        || (bpp != 32 && bpp != 24)
        || (comp != BI_RGB.0 && comp != BI_BITFIELDS.0)
    {
        return None;
    }
    let (w, h) = (width as usize, height_raw.unsigned_abs() as usize);
    if w > MAX_DIB_DIM || h > MAX_DIB_DIM {
        return None;
    }
    let extra = if hdr_size == size_of::<BITMAPINFOHEADER>() && comp == BI_BITFIELDS.0 {
        12
    } else if hdr_size == size_of::<BITMAPINFOHEADER>() && comp == BI_RGB.0 {
        clr_used.checked_mul(4)?
    } else {
        0
    };
    let offset = hdr_size.checked_add(extra)?;
    let stride = w
        .checked_mul(usize::from(bpp))?
        .div_ceil(32)
        .checked_mul(4)?;
    let pixel_bytes = stride.checked_mul(h)?;
    let rgba_len = w.checked_mul(h)?.checked_mul(4)?;
    if rgba_len > MAX_DIB_RGBA_BYTES {
        return None;
    }
    if dib.len() < offset.checked_add(pixel_bytes)? {
        return None;
    }

    // A 40-byte BITFIELDS header stores masks immediately after the header.
    // Larger headers include them inline, with optional alpha at byte 52.
    let has_masks = hdr_size >= 52 || (hdr_size == 40 && comp == BI_BITFIELDS.0);
    let (r_mask, g_mask, b_mask) = if has_masks {
        (
            read_u32_le(dib, 40)?,
            read_u32_le(dib, 44)?,
            read_u32_le(dib, 48)?,
        )
    } else {
        (0, 0, 0)
    };
    let (r_mask, g_mask, b_mask) = if r_mask | g_mask | b_mask == 0 {
        (0x00FF_0000, 0x0000_FF00, 0x0000_00FF)
    } else {
        (r_mask, g_mask, b_mask)
    };
    let a_mask = if hdr_size >= 56 {
        read_u32_le(dib, 52)?
    } else {
        0
    };

    let mut rgba = vec![0u8; rgba_len];
    let step = usize::from(bpp / 8);
    for row in 0..h {
        let src_row = if height_raw < 0 { row } else { h - 1 - row };
        let start = offset + src_row * stride;
        let src = &dib[start..start + w * step];
        let dst = &mut rgba[row * w * 4..(row + 1) * w * 4];
        for (pixel, out) in src.chunks_exact(step).zip(dst.chunks_exact_mut(4)) {
            let color = if bpp == 24 {
                [pixel[2], pixel[1], pixel[0], 255]
            } else {
                let value = u32::from_le_bytes(pixel.try_into().ok()?);
                [
                    channel_from_mask(value, r_mask),
                    channel_from_mask(value, g_mask),
                    channel_from_mask(value, b_mask),
                    if a_mask == 0 {
                        255
                    } else {
                        channel_from_mask(value, a_mask)
                    },
                ]
            };
            out.copy_from_slice(&color);
        }
    }
    let mut out = Vec::new();
    write_rgba_png(&mut out, w as u32, h as u32, &rgba)?;
    Some((out, w as u32, h as u32))
}

fn read_u32_le(dib: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let bytes = dib.get(offset..end)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn channel_from_mask(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = mask.count_ones();
    let value = (pixel & mask) >> shift;
    if bits >= 8 {
        (value >> (bits - 8)) as u8
    } else {
        ((value * 255) / ((1u32 << bits) - 1)) as u8
    }
}
