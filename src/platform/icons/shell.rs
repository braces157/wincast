use std::mem::size_of;

use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC, GetDIBits,
    GetObjectW, HBITMAP, HDC, HGDIOBJ, ReleaseDC,
};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY,
    SIIGBF_INCACHEONLY,
};
use windows::core::PCWSTR;

use super::{RgbaIcon, resample_rgba_lanczos3};

const ICON_SIZE_PX: i32 = 256;
const DOWNSCALE_THRESHOLD_PX: u32 = 96;
const CACHED_MAX_PX: u32 = 64;

struct BitmapGuard(HBITMAP);

impl Drop for BitmapGuard {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0.0));
            }
        }
    }
}

struct ScreenDcGuard(HDC);

impl Drop for ScreenDcGuard {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = ReleaseDC(None, self.0);
            }
        }
    }
}

pub(super) fn is_local_app_icon_path(path: &str) -> bool {
    if path.starts_with("\\\\") || path.starts_with("//") {
        return false;
    }
    let lower = path.to_ascii_lowercase();
    lower.starts_with("shell:appsfolder\\")
        || lower.ends_with(".lnk")
        || lower.ends_with(".exe")
        || lower.ends_with(".ico")
        || lower.ends_with(".msc")
        || lower.ends_with(".cpl")
}

/// The icon at the size Wincast keeps.
pub(super) fn small_shell_icon(path: &str) -> Option<RgbaIcon> {
    extract_shell_icon(path).map(|icon| shrink_shell_icon(icon).0)
}

pub(super) fn shrink_shell_icon(icon: RgbaIcon) -> (RgbaIcon, bool) {
    if icon.width.max(icon.height) > DOWNSCALE_THRESHOLD_PX {
        (resample_rgba_lanczos3(&icon, CACHED_MAX_PX, false), true)
    } else {
        (icon, false)
    }
}

fn extract_shell_icon(path: &str) -> Option<RgbaIcon> {
    let wide = crate::core::to_wide_null(path);
    let factory: IShellItemImageFactory =
        unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None) }.ok()?;
    let size = SIZE {
        cx: ICON_SIZE_PX,
        cy: ICON_SIZE_PX,
    };

    // For local app shortcuts/executables, prefer direct 256px icon decode over stale cache;
    // for general files, keep INCACHEONLY first so OneDrive cloud files are never hydrated.
    let hbmp = unsafe {
        if is_local_app_icon_path(path) {
            factory
                .GetImage(size, SIIGBF_ICONONLY)
                .or_else(|_| factory.GetImage(size, SIIGBF_INCACHEONLY | SIIGBF_ICONONLY))
                .or_else(|_| factory.GetImage(size, SIIGBF_INCACHEONLY | SIIGBF_BIGGERSIZEOK))
        } else {
            factory
                .GetImage(size, SIIGBF_INCACHEONLY | SIIGBF_ICONONLY)
                .or_else(|_| factory.GetImage(size, SIIGBF_ICONONLY))
                .or_else(|_| factory.GetImage(size, SIIGBF_INCACHEONLY | SIIGBF_BIGGERSIZEOK))
        }
    }
    .ok()?;

    let _bmp_guard = BitmapGuard(hbmp);
    hbitmap_to_rgba(hbmp)
}

fn hbitmap_to_rgba(hbmp: HBITMAP) -> Option<RgbaIcon> {
    let mut bm = BITMAP::default();
    let got = unsafe {
        GetObjectW(
            HGDIOBJ(hbmp.0),
            size_of::<BITMAP>() as i32,
            Some((&mut bm as *mut BITMAP).cast()),
        )
    };
    if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
        return None;
    }

    let width = bm.bmWidth as u32;
    let height = bm.bmHeight as u32;
    let hdc = unsafe { GetDC(None) };
    if hdc.0.is_null() {
        return None;
    }
    let _dc_guard = ScreenDcGuard(hdc);

    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: bm.bmWidth,
            biHeight: -bm.bmHeight,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut pixels = vec![0u8; (width as usize) * (height as usize) * 4];
    let lines = unsafe {
        GetDIBits(
            hdc,
            hbmp,
            0,
            height,
            Some(pixels.as_mut_ptr().cast()),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    if lines == 0 {
        return None;
    }

    bgra_to_rgba_in_place(&mut pixels);
    Some(RgbaIcon {
        width,
        height,
        rgba: pixels,
    })
}

pub(super) fn bgra_to_rgba_in_place(pixels: &mut [u8]) {
    let mut any_alpha = false;
    let mut any_rgb = false;
    for px in pixels.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
        any_alpha |= px[3] != 0;
        any_rgb |= (px[0] | px[1] | px[2]) != 0;
    }
    if !any_alpha && any_rgb {
        for px in pixels.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }
}
