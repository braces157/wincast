use std::mem::size_of;
use std::sync::mpsc;

use windows::Win32::Graphics::Gdi::{BI_BITFIELDS, BI_RGB, BITMAPINFOHEADER, BITMAPV5HEADER};

use super::cache::extension_cache_key;
use super::disk::{disk_cache_path, load_png_file, save_png_file};
use super::shell::{bgra_to_rgba_in_place, is_local_app_icon_path};
use super::*;

#[test]
fn dib_rejects_invalid_layouts() {
    let mut dib = vec![0; 40];
    dib[..4].copy_from_slice(&40u32.to_le_bytes());
    dib[4..8].copy_from_slice(&1i32.to_le_bytes());
    dib[12..14].copy_from_slice(&1u16.to_le_bytes());
    dib[14..16].copy_from_slice(&24u16.to_le_bytes());
    dib.extend_from_slice(&[3, 2, 1, 99, 6, 5, 4, 88]);
    for (height, expected) in [
        (-2i32, [1, 2, 3, 255, 4, 5, 6, 255]),
        (2, [4, 5, 6, 255, 1, 2, 3, 255]),
    ] {
        dib[8..12].copy_from_slice(&height.to_le_bytes());
        let (png, w, h) = dib_to_png(&dib).unwrap();
        assert_eq!((w, h), (1, 2));
        let mut reader = png::Decoder::new(&png[..]).read_info().unwrap();
        let mut pixels = [0; 8];
        reader.next_frame(&mut pixels).unwrap();
        assert_eq!(pixels, expected);
        assert!(dib_to_png(&dib[..dib.len() - 1]).is_none());
    }
    for (offset, value) in [
        (0, 39u32),
        (0, 49),
        (32, u32::MAX),
        (16, BI_BITFIELDS.0),
        (4, 16_385),
        (8, 16_385),
        (8, i32::MIN as u32),
    ] {
        let mut invalid = dib.clone();
        invalid[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        assert!(
            dib_to_png(&invalid).is_none(),
            "offset {offset}, value {value}"
        );
    }
}

#[test]
fn bgra_to_rgba_flips_channels_and_fixes_zero_alpha() {
    let mut px = vec![10, 20, 30, 128];
    bgra_to_rgba_in_place(&mut px);
    assert_eq!(px, vec![30, 20, 10, 128]);

    let mut legacy = vec![5, 15, 25, 0];
    bgra_to_rgba_in_place(&mut legacy);
    assert_eq!(legacy, vec![25, 15, 5, 255]);
}

#[test]
fn png_disk_cache_round_trip() {
    let dir = std::env::temp_dir().join(format!("wincast-icon-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let path = disk_cache_path(&dir, "C:\\Windows\\notepad.exe");
    let icon = RgbaIcon {
        width: 2,
        height: 2,
        rgba: vec![
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 128,
        ],
    };
    save_png_file(&path, &icon).unwrap();
    let loaded = load_png_file(&path).unwrap();
    assert_eq!((loaded.width, loaded.height), (2, 2));
    assert_eq!(loaded.rgba, icon.rgba);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn dibv5_decodes_to_valid_png() {
    let header = BITMAPV5HEADER {
        bV5Size: size_of::<BITMAPV5HEADER>() as u32,
        bV5Width: 1,
        bV5Height: -1,
        bV5Planes: 1,
        bV5BitCount: 32,
        bV5Compression: BI_RGB,
        ..Default::default()
    };
    let mut dib = unsafe {
        std::slice::from_raw_parts(
            (&header as *const BITMAPV5HEADER).cast::<u8>(),
            size_of::<BITMAPV5HEADER>(),
        )
    }
    .to_vec();
    dib.extend_from_slice(&[30, 20, 10, 255]);
    let (png_bytes, w, h) = dibv5_to_png(&dib).unwrap();
    assert_eq!((w, h), (1, 1));
    assert!(png_bytes.starts_with(b"\x89PNG"));
}

#[test]
fn dibv5_honors_bitfields_masks_and_forces_opaque_without_alpha_mask() {
    let build = |pixel: [u8; 4], r: u32, g: u32, b: u32, a: u32| {
        let header = BITMAPV5HEADER {
            bV5Size: size_of::<BITMAPV5HEADER>() as u32,
            bV5Width: 1,
            bV5Height: -1,
            bV5Planes: 1,
            bV5BitCount: 32,
            bV5Compression: BI_BITFIELDS,
            bV5RedMask: r,
            bV5GreenMask: g,
            bV5BlueMask: b,
            bV5AlphaMask: a,
            ..Default::default()
        };
        let mut dib = unsafe {
            std::slice::from_raw_parts(
                (&header as *const BITMAPV5HEADER).cast::<u8>(),
                size_of::<BITMAPV5HEADER>(),
            )
        }
        .to_vec();
        dib.extend_from_slice(&pixel);
        dib
    };
    let decode_pixel = |dib: &[u8]| -> Vec<u8> {
        let (png_bytes, w, h) = dibv5_to_png(dib).unwrap();
        assert_eq!((w, h), (1, 1));
        let mut reader = png::Decoder::new(&png_bytes[..]).read_info().unwrap();
        let mut buf = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).unwrap();
        buf[..info.buffer_size()].to_vec()
    };

    // RGBA byte order with an explicit alpha mask keeps the alpha channel.
    let rgba_dib = build(
        [10, 20, 30, 40],
        0x0000_00FF,
        0x0000_FF00,
        0x00FF_0000,
        0xFF00_0000,
    );
    assert_eq!(decode_pixel(&rgba_dib), vec![10, 20, 30, 40]);

    // Zero alpha mask means the alpha byte is meaningless and must be forced opaque.
    let opaque_dib = build([30, 20, 10, 0], 0x00FF_0000, 0x0000_FF00, 0x0000_00FF, 0);
    assert_eq!(decode_pixel(&opaque_dib), vec![10, 20, 30, 255]);
}

#[test]
fn cf_dib_24bit_and_32bit_decode_to_valid_png() {
    // 24-bit bottom-up 2x1 BITMAPINFOHEADER (stride padded to 8 bytes: 6 pixel bytes + 2 pad).
    let header24 = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: 2,
        biHeight: 1,
        biPlanes: 1,
        biBitCount: 24,
        biCompression: BI_RGB.0,
        ..Default::default()
    };
    let mut dib24 = unsafe {
        std::slice::from_raw_parts(
            (&header24 as *const BITMAPINFOHEADER).cast::<u8>(),
            size_of::<BITMAPINFOHEADER>(),
        )
    }
    .to_vec();
    // BGR pixels: (10, 20, 30) and (40, 50, 60) + 2 padding bytes.
    dib24.extend_from_slice(&[10, 20, 30, 40, 50, 60, 0, 0]);
    let (png24, w24, h24) = dib_to_png(&dib24).unwrap();
    assert_eq!((w24, h24), (2, 1));
    assert!(png24.starts_with(b"\x89PNG"));
    let mut reader = png::Decoder::new(&png24[..]).read_info().unwrap();
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!(
        &buf[..info.buffer_size()],
        &[30, 20, 10, 255, 60, 50, 40, 255]
    );

    // 32-bit top-down 1x1 BITMAPINFOHEADER (alpha byte ignored -> forced opaque 255).
    let header32 = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: 1,
        biHeight: -1,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };
    let mut dib32 = unsafe {
        std::slice::from_raw_parts(
            (&header32 as *const BITMAPINFOHEADER).cast::<u8>(),
            size_of::<BITMAPINFOHEADER>(),
        )
    }
    .to_vec();
    dib32.extend_from_slice(&[5, 15, 25, 0]);
    let (png32, w32, h32) = dib_to_png(&dib32).unwrap();
    assert_eq!((w32, h32), (1, 1));
    let mut reader = png::Decoder::new(&png32[..]).read_info().unwrap();
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!(&buf[..info.buffer_size()], &[25, 15, 5, 255]);
}

#[test]
fn lanczos3_resampler_preserves_uniform_color_and_avoids_dark_halo() {
    let uniform = RgbaIcon {
        width: 16,
        height: 16,
        rgba: [200, 100, 50, 255].repeat(256),
    };
    let dst = resample_rgba_lanczos3(&uniform, 7, false);
    assert_eq!((dst.width, dst.height), (7, 7));
    assert_eq!(&dst.rgba[0..4], &[200, 100, 50, 255]);

    // White rounded badge on fully transparent background downscaled to 175% DPI size (256 -> 84).
    let mut badge = vec![0u8; 256 * 256 * 4];
    for y in 0..256 {
        for x in 0..256 {
            let dx = x as f32 - 127.5;
            let dy = y as f32 - 127.5;
            if dx * dx + dy * dy <= 100.0 * 100.0 {
                let i = (y * 256 + x) * 4;
                badge[i..i + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
    }
    let icon = RgbaIcon {
        width: 256,
        height: 256,
        rgba: badge,
    };
    let scaled = resample_rgba_lanczos3(&icon, 84, true);
    assert_eq!((scaled.width, scaled.height), (84, 84));
    let mut semi_count = 0usize;
    for px in scaled.rgba.as_chunks::<4>().0 {
        if px[3] > 20 && px[3] < 235 {
            semi_count += 1;
            // Premultiplied Lanczos must keep white straight RGB on semi-transparent edges (no dark halo).
            assert!(
                px[0] >= 250 && px[1] >= 250 && px[2] >= 250,
                "dark halo on edge: {px:?}"
            );
        }
    }
    assert!(
        semi_count >= 40,
        "expected smooth anti-aliased edge pixels, got {semi_count}"
    );
}

#[test]
fn lanczos3_resampler_handles_exact_and_upscale_flags() {
    let small = RgbaIcon {
        width: 32,
        height: 32,
        rgba: [64, 160, 240, 255].repeat(32 * 32),
    };
    let no_up = resample_rgba_lanczos3(&small, 84, false);
    assert_eq!((no_up.width, no_up.height), (32, 32));
    let up = resample_rgba_lanczos3(&small, 84, true);
    assert_eq!((up.width, up.height), (84, 84));
    assert_eq!(
        &up.rgba[(42 * 84 + 42) * 4..(42 * 84 + 42) * 4 + 4],
        &[64, 160, 240, 255]
    );
}

#[test]
fn unc_app_icon_paths_are_not_treated_as_local() {
    assert!(!is_local_app_icon_path(r"\\server\share\app.exe"));
    assert!(!is_local_app_icon_path(r"\\server\share\shortcut.lnk"));
    assert!(is_local_app_icon_path(r"C:\Program Files\App\app.exe"));
    assert!(is_local_app_icon_path(
        "shell:AppsFolder\\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"
    ));
}

#[test]
fn extension_cache_groups_general_files_but_keeps_apps_and_images_per_path() {
    let dir = std::env::temp_dir().join(format!("wincast-ext-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let rs_file = dir.join("sample.RS");
    std::fs::write(&rs_file, b"fn main() {}").unwrap();
    assert_eq!(
        extension_cache_key(&rs_file.to_string_lossy()),
        Some("ext:.rs".to_string())
    );

    let exe_file = dir.join("app.EXE");
    std::fs::write(&exe_file, b"x").unwrap();
    assert_eq!(extension_cache_key(&exe_file.to_string_lossy()), None);

    let image_file = dir.join("photo.PNG");
    std::fs::write(&image_file, b"x").unwrap();
    assert_eq!(extension_cache_key(&image_file.to_string_lossy()), None);

    let folder = dir.join("folder.rs");
    std::fs::create_dir_all(&folder).unwrap();
    assert_eq!(extension_cache_key(&folder.to_string_lossy()), None);

    assert_eq!(
        extension_cache_key(r"\\server\share\notes.txt"),
        Some("ext:.txt".to_string())
    );
    assert_eq!(
        extension_cache_key("shell:AppsFolder\\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"),
        None
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn prune_disk_cache_removes_legacy_files_and_enforces_file_budget() {
    let dir = std::env::temp_dir().join(format!("wincast-prune-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("v1_old.png"), b"legacy").unwrap();
    std::fs::write(dir.join("v2_old.png"), b"legacy").unwrap();
    for name in ["v3_a.png", "v3_b.png", "v3_c.png", "v3_d.png"] {
        std::fs::write(dir.join(name), b"0123456789").unwrap();
    }

    prune_disk_cache(&dir, 2, 1024);
    assert!(!dir.join("v1_old.png").exists());
    assert!(!dir.join("v2_old.png").exists());
    let remaining = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("v3_"))
        .count();
    assert_eq!(remaining, 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn large_screenshot_predecimation_and_async_png_loader_work_cleanly() {
    // 2868x1844 (5.3M px) high-DPI screenshot downscales cleanly via fast pre-decimation + Lanczos-3.
    let large = RgbaIcon {
        width: 2868,
        height: 1844,
        rgba: [42, 128, 220, 255].repeat(2868 * 1844),
    };
    let thumb = resample_rgba_lanczos3(&large, 128, false);
    assert_eq!((thumb.width, thumb.height), (128, 82));
    assert_eq!(
        &thumb.rgba[(40 * 128 + 64) * 4..(40 * 128 + 64) * 4 + 4],
        &[42, 128, 220, 255]
    );

    let dir = std::env::temp_dir().join(format!("wincast-png-async-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let src_png = dir.join("clip_sample.png");
    let sample = RgbaIcon {
        width: 320,
        height: 180,
        rgba: [90, 180, 250, 255].repeat(320 * 180),
    };
    save_png_file(&src_png, &sample).unwrap();

    let loader = IconLoader::start(dir.join("cache"));
    assert!(loader.get_cached_png_thumb(&src_png).is_none());
    let (tx, rx) = mpsc::channel();
    loader.request_png_thumb(
        src_png.clone(),
        Box::new(move |ic| {
            let _ = tx.send(ic);
        }),
    );
    let got_thumb = rx
        .recv_timeout(std::time::Duration::from_secs(3))
        .unwrap()
        .unwrap();
    assert_eq!((got_thumb.width, got_thumb.height), (128, 72));
    assert!(loader.get_cached_png_thumb(&src_png).is_some());

    let gen1 = loader.next_preview_gen();
    assert!(loader.is_preview_gen_current(gen1));
    let (ptx, prx) = mpsc::channel();
    loader.request_png_preview(
        gen1,
        src_png.clone(),
        200,
        Box::new(move |g, bmp| {
            let _ = ptx.send((g, bmp));
        }),
    );
    let (done_g, bmp) = prx.recv_timeout(std::time::Duration::from_secs(3)).unwrap();
    assert_eq!(done_g, gen1);
    let bmp = bmp.unwrap();
    assert_eq!((bmp.icon.width, bmp.icon.height), (200, 113));
    assert!(bmp.meta_text.contains("320 × 180"));
    assert!(loader.get_cached_png_preview(&src_png, 200).is_some());

    let gen2 = loader.next_preview_gen();
    assert!(!loader.is_preview_gen_current(gen1));
    assert!(loader.is_preview_gen_current(gen2));
    let _ = std::fs::remove_dir_all(&dir);
}
