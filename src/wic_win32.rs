//! Nativní Win32 operace (CopyFileW, Koš Windows SHFileOperationW, volné místo na disku)
//! a SIMD / Windows Imaging Component (WIC) dekodér obrázků (JPEG, PNG, WebP, TIFF, HEIC i RAW).

use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use image::{DynamicImage, GrayImage, RgbaImage};
use sha2::{Digest, Sha256};
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;

#[cfg(windows)]
fn to_wide_null(s: &std::ffi::OsStr) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_wide().collect();
    v.push(0);
    v
}

/// Rychlé jaderné kopírování na Windows (CopyFileW zachovává časová razítka i atributy a díky FailIfExists=true nikdy nepřepíše cizí soubor).
pub fn fast_copy_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::CopyFileW;

        let s_str = src.as_os_str();
        let d_str = dst.as_os_str();
        if s_str.len() < 248 && d_str.len() < 248 {
            let sw = to_wide_null(s_str);
            let dw = to_wide_null(d_str);
            let ok = unsafe { CopyFileW(PCWSTR(sw.as_ptr()), PCWSTR(dw.as_ptr()), true) };
            if ok.is_ok() {
                return Ok(());
            }
        }
    }
    if dst.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "Cílový soubor již existuje",
        ));
    }
    fs::copy(src, dst).map(|_| ())
}

/// Bezpečně přesune soubor do Koše Windows přes nativní Win32 SHFileOperationW.
pub fn send_to_recycle_bin(path: &Path) -> std::io::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    send_many_to_recycle_bin(&[path.to_path_buf()])
}

/// Dávkově přesune desítky až tisíce souborů do Koše Windows v jediném rychlém systémovém volání (po dávkách 200 cest).
pub fn send_many_to_recycle_bin(paths: &[std::path::PathBuf]) -> std::io::Result<()> {
    let existing: Vec<&Path> = paths
        .iter()
        .map(|p| p.as_path())
        .filter(|p| p.exists())
        .collect();
    if existing.is_empty() {
        return Ok(());
    }
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::Shell::{
            SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
            FO_DELETE, SHFILEOPSTRUCTW,
        };

        for chunk in existing.chunks(200) {
            let mut multi_wide: Vec<u16> = Vec::with_capacity(chunk.len() * 128 + 2);
            for p in chunk {
                let abs = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
                let clean_str = abs.to_string_lossy();
                let stripped = clean_str.strip_prefix(r"\\?\").unwrap_or(&clean_str);
                multi_wide.extend(std::ffi::OsStr::new(stripped).encode_wide());
                multi_wide.push(0);
            }
            multi_wide.push(0); // Dvojitá nula na konci seznamu pro SHFileOperationW

            let mut op = SHFILEOPSTRUCTW {
                hwnd: HWND(std::ptr::null_mut()),
                wFunc: FO_DELETE,
                pFrom: PCWSTR(multi_wide.as_ptr()),
                pTo: PCWSTR::null(),
                fFlags: (FOF_ALLOWUNDO.0 | FOF_NOCONFIRMATION.0 | FOF_SILENT.0 | FOF_NOERRORUI.0)
                    as u16,
                fAnyOperationsAborted: false.into(),
                hNameMappings: std::ptr::null_mut(),
                lpszProgressTitle: PCWSTR::null(),
            };

            let code = unsafe { SHFileOperationW(&mut op) };
            if code != 0 || op.fAnyOperationsAborted.as_bool() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Other,
                    format!("Nepodařilo se přesunout soubory do Koše Windows (kód {code})."),
                ));
            }
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        for p in existing {
            fs::remove_file(p)?;
        }
        Ok(())
    }
}

/// Zjistí volné místo na disku (v bajtech) pro danou cestu.
pub fn get_disk_free_bytes(path: &Path) -> Option<u64> {
    let mut probe = path.to_path_buf();
    while !probe.exists() {
        if let Some(p) = probe.parent() {
            if p == probe {
                break;
            }
            probe = p.to_path_buf();
        } else {
            break;
        }
    }
    #[cfg(windows)]
    {
        use windows::core::PCWSTR;
        use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

        let wide = to_wide_null(probe.as_os_str());
        let mut free_avail = 0u64;
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                PCWSTR(wide.as_ptr()),
                Some(&mut free_avail),
                None,
                None,
            )
        };
        if ok.is_ok() {
            return Some(free_avail);
        }
    }
    None
}

/// Aplikuje EXIF orientaci (1..=8) na DynamicImage.
pub fn apply_exif_orientation_rgba(img: DynamicImage, orientation: u32) -> RgbaImage {
    let oriented = match orientation {
        2 => img.fliph(),
        3 => img.rotate180(),
        4 => img.flipv(),
        5 => img.rotate90().fliph(),
        6 => img.rotate90(),
        7 => img.rotate270().fliph(),
        8 => img.rotate270(),
        _ => img,
    };
    oriented.into_rgba8()
}

pub fn apply_exif_orientation_gray(img: GrayImage, orientation: u32) -> GrayImage {
    match orientation {
        2 => image::imageops::flip_horizontal(&img),
        3 => image::imageops::rotate180(&img),
        4 => image::imageops::flip_vertical(&img),
        5 => {
            let r = image::imageops::rotate90(&img);
            image::imageops::flip_horizontal(&r)
        }
        6 => image::imageops::rotate90(&img),
        7 => {
            let r = image::imageops::rotate270(&img);
            image::imageops::flip_horizontal(&r)
        }
        8 => image::imageops::rotate270(&img),
        _ => img,
    }
}

/// Nativní Windows Imaging Component (WIC) dekodér — přečte i Apple HEIC/HEIF a RAW (.CR2, .CR3, .NEF, .ARW, .DNG)
/// pomocí systémových kodeků Windows 10/11 přímo v C++/COM rychlosti!
#[cfg(windows)]
pub fn wic_decode_rgba(path: &Path, max_side: Option<u32>) -> Option<(RgbaImage, u32, u32)> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_WICPixelFormat32bppRGBA, IWICImagingFactory,
        WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant,
        WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
    };

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;

        let wide = to_wide_null(path.as_os_str());
        let decoder = factory
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .ok()?;

        let frame = decoder.GetFrame(0).ok()?;
        let mut orig_w = 0u32;
        let mut orig_h = 0u32;
        frame.GetSize(&mut orig_w, &mut orig_h).ok()?;
        if orig_w == 0 || orig_h == 0 {
            return None;
        }

        let converter = factory.CreateFormatConverter().ok()?;

        if let Some(limit) = max_side {
            let max_dim = orig_w.max(orig_h);
            if max_dim > limit && limit > 0 {
                let scale = (limit as f64) / (max_dim as f64);
                let dst_w = ((orig_w as f64) * scale).round().max(1.0) as u32;
                let dst_h = ((orig_h as f64) * scale).round().max(1.0) as u32;
                let scaler = factory.CreateBitmapScaler().ok()?;
                scaler
                    .Initialize(&frame, dst_w, dst_h, WICBitmapInterpolationModeFant)
                    .ok()?;
                converter
                    .Initialize(
                        &scaler,
                        &GUID_WICPixelFormat32bppRGBA,
                        WICBitmapDitherTypeNone,
                        None,
                        0.0,
                        WICBitmapPaletteTypeCustom,
                    )
                    .ok()?;
                let stride = dst_w * 4;
                let mut buf = vec![0u8; (stride * dst_h) as usize];
                converter.CopyPixels(std::ptr::null(), stride, &mut buf).ok()?;
                let img = RgbaImage::from_raw(dst_w, dst_h, buf)?;
                return Some((img, orig_w, orig_h));
            }
        }

        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppRGBA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;
        let stride = orig_w * 4;
        let mut buf = vec![0u8; (stride * orig_h) as usize];
        converter.CopyPixels(std::ptr::null(), stride, &mut buf).ok()?;
        let img = RgbaImage::from_raw(orig_w, orig_h, buf)?;
        Some((img, orig_w, orig_h))
    }
}

#[cfg(not(windows))]
pub fn wic_decode_rgba(_path: &Path, _max_side: Option<u32>) -> Option<(RgbaImage, u32, u32)> {
    None
}

/// Bleskové celočíselné (box-area) zmenšení šedotónového obrázku bez plovoucí čárky a bez mezibufferů!
pub fn fast_downscale_gray(src: &GrayImage, dst_w: u32, dst_h: u32) -> GrayImage {
    let (sw, sh) = (src.width() as usize, src.height() as usize);
    let (dw, dh) = (dst_w.max(1) as usize, dst_h.max(1) as usize);
    if sw == dw && sh == dh {
        return src.clone();
    }
    let raw = src.as_raw();
    let mut out = vec![0u8; dw * dh];

    for dy in 0..dh {
        let y0 = (dy * sh) / dh;
        let y1 = (((dy + 1) * sh) / dh).max(y0 + 1).min(sh);
        for dx in 0..dw {
            let x0 = (dx * sw) / dw;
            let x1 = (((dx + 1) * sw) / dw).max(x0 + 1).min(sw);
            let mut sum = 0u32;
            for sy in y0..y1 {
                let row_off = sy * sw;
                for sx in x0..x1 {
                    sum += raw[row_off + sx] as u32;
                }
            }
            let count = ((y1 - y0) * (x1 - x0)) as u32;
            out[dy * dw + dx] = ((sum + (count >> 1)) / count) as u8;
        }
    }

    GrayImage::from_raw(dw as u32, dh as u32, out).unwrap()
}

fn compute_pixel_sha256_gray(gray: &GrayImage) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut hasher = Sha256::new();
    hasher.update(gray.width().to_le_bytes());
    hasher.update(gray.height().to_le_bytes());
    hasher.update(gray.as_raw());
    let digest = hasher.finalize();
    let mut s = String::with_capacity(64);
    for &b in &digest {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0F) as usize] as char);
    }
    s
}

/// Extrémně rychlé dekódování z paměťového bufferu do šedotónu (SIMD zune-jpeg pro JPEG, jinak image / WIC).
/// Volitelně přímo v paměti spočítá i přesný SHA-256 nad dekódovanými pixely (zcela nezávislý na EXIF/XMP hlavičce!).
/// Vrací `(GrayImage, orig_width, orig_height, pixel_sha256)`.
pub fn decode_gray_from_bytes_or_path(
    bytes: &[u8],
    path: &Path,
    orientation: u32,
    max_side: u32,
    want_pixel_hash: bool,
) -> Option<(GrayImage, u32, u32, Option<String>)> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    // 1) Nejrychlejší cesta: AVX2 SIMD zune-jpeg přímo do Luma (1 kanál místo 3× RGB!)
    if ext == "jpg" || ext == "jpeg" {
        let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::Luma);
        let mut dec = JpegDecoder::new_with_options(bytes, opts);
        if dec.decode_headers().is_ok() {
            if let Some((w, h)) = dec.dimensions() {
                if let Ok(pixels) = dec.decode() {
                    if let Some(mut gray) = GrayImage::from_raw(w as u32, h as u32, pixels) {
                        let mut oriented = false;
                        let pix_hash = if want_pixel_hash {
                            if orientation > 1 {
                                gray = apply_exif_orientation_gray(gray, orientation);
                                oriented = true;
                            }
                            Some(compute_pixel_sha256_gray(&gray))
                        } else {
                            None
                        };
                        if max_side > 0 {
                            let (gw, gh) = gray.dimensions();
                            let m = gw.max(gh);
                            if m > max_side {
                                let scale = (max_side as f32) / (m as f32);
                                let nw = ((gw as f32) * scale).round().max(8.0) as u32;
                                let nh = ((gh as f32) * scale).round().max(8.0) as u32;
                                gray = fast_downscale_gray(&gray, nw, nh);
                            }
                        }
                        if orientation > 1 && !oriented {
                            gray = apply_exif_orientation_gray(gray, orientation);
                        }
                        let (ow, oh) = oriented_dims(w as u32, h as u32, orientation);
                        return Some((gray, ow, oh, pix_hash));
                    }
                }
            }
        }
    }

    // 2) Běžné rastrové formáty v čistém Rustu (PNG, WebP, BMP, GIF, TIFF)
    if matches!(ext.as_str(), "png" | "webp" | "bmp" | "gif" | "tif" | "tiff") {
        if let Ok(dyn_img) = image::load_from_memory(bytes) {
            let (orig_w, orig_h) = (dyn_img.width(), dyn_img.height());
            let mut gray = dyn_img.into_luma8();
            let mut oriented = false;
            let pix_hash = if want_pixel_hash {
                if orientation > 1 {
                    gray = apply_exif_orientation_gray(gray, orientation);
                    oriented = true;
                }
                Some(compute_pixel_sha256_gray(&gray))
            } else {
                None
            };
            if max_side > 0 {
                let (gw, gh) = gray.dimensions();
                let m = gw.max(gh);
                if m > max_side {
                    let scale = (max_side as f32) / (m as f32);
                    let nw = ((gw as f32) * scale).round().max(8.0) as u32;
                    let nh = ((gh as f32) * scale).round().max(8.0) as u32;
                    gray = fast_downscale_gray(&gray, nw, nh);
                }
            }
            if orientation > 1 && !oriented {
                gray = apply_exif_orientation_gray(gray, orientation);
            }
            let (ow, oh) = oriented_dims(orig_w, orig_h, orientation);
            return Some((gray, ow, oh, pix_hash));
        }
    }

    // 3) Záložní cesta přes Windows Imaging Component (Apple HEIC/HEIF a RAW formáty)
    let wic_limit = if want_pixel_hash {
        Some(1024)
    } else if max_side > 0 {
        Some(max_side.max(64))
    } else {
        None
    };
    if let Some((rgba, raw_w, raw_h)) = wic_decode_rgba(path, wic_limit) {
        let mut gray = DynamicImage::ImageRgba8(rgba).into_luma8();
        if orientation > 1 {
            gray = apply_exif_orientation_gray(gray, orientation);
        }
        let pix_hash = if want_pixel_hash {
            Some(compute_pixel_sha256_gray(&gray))
        } else {
            None
        };
        if max_side > 0 {
            let (gw, gh) = gray.dimensions();
            let m = gw.max(gh);
            if m > max_side {
                let scale = (max_side as f32) / (m as f32);
                let nw = ((gw as f32) * scale).round().max(8.0) as u32;
                let nh = ((gh as f32) * scale).round().max(8.0) as u32;
                gray = fast_downscale_gray(&gray, nw, nh);
            }
        }
        let (ow, oh) = oriented_dims(raw_w, raw_h, orientation);
        return Some((gray, ow, oh, pix_hash));
    }

    None
}

pub fn decode_gray_fast(path: &Path, max_side: u32) -> Option<GrayImage> {
    let bytes = fs::read(path).ok()?;
    let orientation = crate::metadata::quick_exif_orientation(&bytes);
    decode_gray_from_bytes_or_path(&bytes, path, orientation, max_side, false).map(|(g, _, _, _)| g)
}

/// Bleskové celočíselné zmenšení RGBA obrázku pro miniatury a filmový pás bez alokace plovoucích mezibufferů.
pub fn fast_downscale_rgba(src: &RgbaImage, dst_w: u32, dst_h: u32) -> RgbaImage {
    let (sw, sh) = (src.width() as usize, src.height() as usize);
    let (dw, dh) = (dst_w.max(1) as usize, dst_h.max(1) as usize);
    if sw == dw && sh == dh {
        return src.clone();
    }
    let raw = src.as_raw();
    let mut out = vec![0u8; dw * dh * 4];

    for dy in 0..dh {
        let y0 = (dy * sh) / dh;
        let y1 = (((dy + 1) * sh) / dh).max(y0 + 1).min(sh);
        // Pro obří fotky (např. 6000×4000 -> 160×106) vzorkujeme uvnitř bloku s krokem max 4 body pro mikrosekundovou rychlost
        let step_y = ((y1 - y0) / 4).max(1);
        for dx in 0..dw {
            let x0 = (dx * sw) / dw;
            let x1 = (((dx + 1) * sw) / dw).max(x0 + 1).min(sw);
            let step_x = ((x1 - x0) / 4).max(1);
            let mut r_sum = 0u32;
            let mut g_sum = 0u32;
            let mut b_sum = 0u32;
            let mut a_sum = 0u32;
            let mut cnt = 0u32;

            let mut sy = y0;
            while sy < y1 {
                let row_off = sy * sw * 4;
                let mut sx = x0;
                while sx < x1 {
                    let p = row_off + sx * 4;
                    r_sum += raw[p] as u32;
                    g_sum += raw[p + 1] as u32;
                    b_sum += raw[p + 2] as u32;
                    a_sum += raw[p + 3] as u32;
                    cnt += 1;
                    sx += step_x;
                }
                sy += step_y;
            }
            let out_p = (dy * dw + dx) * 4;
            let half = cnt >> 1;
            out[out_p] = ((r_sum + half) / cnt) as u8;
            out[out_p + 1] = ((g_sum + half) / cnt) as u8;
            out[out_p + 2] = ((b_sum + half) / cnt) as u8;
            out[out_p + 3] = ((a_sum + half) / cnt) as u8;
        }
    }

    RgbaImage::from_raw(dw as u32, dh as u32, out).unwrap()
}

fn oriented_dims(w: u32, h: u32, orientation: u32) -> (u32, u32) {
    if matches!(orientation, 5..=8) {
        (h, w)
    } else {
        (w, h)
    }
}

fn read_header_exif_orientation(path: &Path) -> u32 {
    let Ok(mut f) = File::open(path) else {
        return 1;
    };
    let mut head = vec![0u8; 64 * 1024];
    let n = f.read(&mut head).unwrap_or(0);
    head.truncate(n);
    crate::metadata::quick_exif_orientation(&head)
}

/// Načte RGBA obrázek (otočený podle EXIF orientace) pro GPU náhled nebo vestavěný Prohlížeč fotek!
pub fn decode_rgba_for_viewer(path: &Path, max_side: Option<u32>) -> Option<(RgbaImage, u32, u32)> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if matches!(
        ext.as_str(),
        "jpg" | "jpeg" | "png" | "webp" | "bmp" | "gif" | "tif" | "tiff"
    ) {
        if let Ok(bytes) = fs::read(path) {
            let orientation = crate::metadata::quick_exif_orientation(&bytes);
            if (ext == "jpg" || ext == "jpeg") && bytes.len() > 4 {
                let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
                let mut dec = JpegDecoder::new_with_options(&bytes, opts);
                if dec.decode_headers().is_ok() {
                    if let Some((w, h)) = dec.dimensions() {
                        if let Ok(pixels) = dec.decode() {
                            if let Some(mut rgba) = RgbaImage::from_raw(w as u32, h as u32, pixels) {
                                if let Some(limit) = max_side {
                                    let m = rgba.width().max(rgba.height());
                                    if m > limit && limit > 0 {
                                        let scale = (limit as f32) / (m as f32);
                                        let nw = ((rgba.width() as f32) * scale).round().max(1.0) as u32;
                                        let nh = ((rgba.height() as f32) * scale).round().max(1.0) as u32;
                                        rgba = fast_downscale_rgba(&rgba, nw, nh);
                                    }
                                }
                                let final_rgba = apply_exif_orientation_rgba(
                                    DynamicImage::ImageRgba8(rgba),
                                    orientation,
                                );
                                let (dw, dh) = oriented_dims(w as u32, h as u32, orientation);
                                return Some((final_rgba, dw, dh));
                            }
                        }
                    }
                }
            }
            if let Ok(dyn_img) = image::load_from_memory(&bytes) {
                let (ow, oh) = (dyn_img.width(), dyn_img.height());
                let mut rgba = dyn_img.into_rgba8();
                if let Some(limit) = max_side {
                    let m = rgba.width().max(rgba.height());
                    if m > limit && limit > 0 {
                        let scale = (limit as f32) / (m as f32);
                        let nw = ((rgba.width() as f32) * scale).round().max(1.0) as u32;
                        let nh = ((rgba.height() as f32) * scale).round().max(1.0) as u32;
                        rgba = fast_downscale_rgba(&rgba, nw, nh);
                    }
                }
                let final_rgba =
                    apply_exif_orientation_rgba(DynamicImage::ImageRgba8(rgba), orientation);
                let (dw, dh) = oriented_dims(ow, oh, orientation);
                return Some((final_rgba, dw, dh));
            }
        }
    }

    // HEIC, HEIF, RAW (.CR2, .CR3, .NEF, .ARW, .DNG, .ORF, .RW2...) přes WIC kodeky Windows
    if let Some((rgba, ow, oh)) = wic_decode_rgba(path, max_side) {
        let orient = read_header_exif_orientation(path);
        let final_rgba = if orient > 1 {
            apply_exif_orientation_rgba(DynamicImage::ImageRgba8(rgba), orient)
        } else {
            rgba
        };
        let (dw, dh) = oriented_dims(ow, oh, orient);
        return Some((final_rgba, dw, dh));
    }

    None
}
