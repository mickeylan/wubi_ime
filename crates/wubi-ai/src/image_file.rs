//! Bounded local-image import for drag and drop.
//!
//! Only a path the user explicitly dropped is inspected. Network/device paths,
//! links, directories, unsupported extensions and oversized files are rejected
//! before decoding. WIC decodes into a bounded BGRA buffer and the result is
//! converted to the same top-down RGB snapshot used by screen capture.

use std::os::windows::ffi::OsStrExt;
use std::path::{Component, Path, Prefix};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{GENERIC_READ, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::Storage::FileSystem::GetDriveTypeW;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};

pub const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_SIDE: u32 = 16_384;
pub const MAX_PIXELS: u64 = 40_000_000;

const EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "bmp", "gif"];
// GetDriveTypeW's documented DRIVE_REMOTE value.
const DRIVE_REMOTE: u32 = 4;

#[derive(Debug)]
pub struct Decoded {
    pub width: u32,
    pub height: u32,
    pub rgb: Vec<u8>,
}

/// Check names and metadata without decoding any pixels.
pub fn validate_path(path: &Path) -> Result<(), String> {
    if let Some(problem) = name_problem(path) {
        return Err(problem);
    }
    let meta = std::fs::symlink_metadata(path)
        .map_err(|_| "无法读取图片文件，文件可能不存在或不可访问".to_string())?;
    if meta.file_type().is_symlink() {
        return Err("不支持符号链接或快捷方式，请拖入图片文件本身".into());
    }
    if meta.is_dir() {
        return Err("不支持拖入文件夹，请拖入单张图片文件".into());
    }
    if !meta.is_file() {
        return Err("拖入的不是普通图片文件".into());
    }
    if meta.len() == 0 {
        return Err("图片文件为空".into());
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(format!(
            "图片文件过大（上限 {} MB）",
            MAX_FILE_BYTES / 1024 / 1024
        ));
    }
    reject_remote(path)
}

fn name_problem(path: &Path) -> Option<String> {
    let raw = path.to_string_lossy();
    if raw.trim().is_empty() {
        return Some("没有可读取的图片路径".into());
    }
    if raw.starts_with(r"\\") || raw.starts_with("//") {
        return Some("不支持网络路径或设备路径，请拖入本机图片文件".into());
    }
    if raw.contains("://") {
        return Some("不支持网址，请拖入本机图片文件".into());
    }
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_default();
    if !EXTENSIONS.contains(&extension.as_str()) {
        return Some("不支持的图片格式（仅支持 PNG、BMP、JPEG、GIF）".into());
    }
    None
}

pub(crate) fn reject_remote(path: &Path) -> Result<(), String> {
    let root = match path.components().next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => {
                Some(format!("{}:\\", letter as char))
            }
            _ => None,
        },
        _ => None,
    };
    if let Some(root) = root {
        let wide: Vec<u16> = root.encode_utf16().chain(Some(0)).collect();
        let kind = unsafe { GetDriveTypeW(PCWSTR(wide.as_ptr())) };
        if kind == DRIVE_REMOTE {
            return Err("不支持网络驱动器上的图片，请先保存到本机".into());
        }
    }
    Ok(())
}

fn dimensions_ok(width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && width <= MAX_SIDE
        && height <= MAX_SIDE
        && u64::from(width) * u64::from(height) <= MAX_PIXELS
}

/// Decode exactly one already-validated local file. Nothing is written.
pub fn decode(path: &Path) -> Result<Decoded, String> {
    validate_path(path)?;
    let wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let uninitialize = com.is_ok();
    if !uninitialize && com.0 != RPC_E_CHANGED_MODE.0 {
        return Err("无法初始化图片解码环境".into());
    }
    let result = decode_inner(&wide);
    if uninitialize {
        unsafe { CoUninitialize() };
    }
    result
}

fn decode_inner(wide: &[u16]) -> Result<Decoded, String> {
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .map_err(|_| "无法加载系统图片解码器".to_string())?;
        let decoder = factory
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .map_err(|_| "无法解码图片：文件可能损坏或格式不受支持".to_string())?;
        let frame = decoder
            .GetFrame(0)
            .map_err(|_| "图片没有可读取的帧".to_string())?;
        let mut width = 0u32;
        let mut height = 0u32;
        frame
            .GetSize(&mut width, &mut height)
            .map_err(|_| "无法读取图片尺寸".to_string())?;
        if !dimensions_ok(width, height) {
            return Err(format!(
                "图片尺寸过大（上限 {} × {} 或 {} 万像素）",
                MAX_SIDE,
                MAX_SIDE,
                MAX_PIXELS / 10_000
            ));
        }
        let converter = factory
            .CreateFormatConverter()
            .map_err(|_| "无法创建图片格式转换器".to_string())?;
        converter
            .Initialize(
                &frame,
                &GUID_WICPixelFormat32bppBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .map_err(|_| "无法转换图片像素格式".to_string())?;
        let stride = width
            .checked_mul(4)
            .ok_or_else(|| "图片尺寸无效".to_string())?;
        let bytes = stride
            .checked_mul(height)
            .ok_or_else(|| "图片尺寸无效".to_string())?;
        let mut bgra = Vec::new();
        bgra.try_reserve_exact(bytes as usize)
            .map_err(|_| "无法分配图片内存".to_string())?;
        bgra.resize(bytes as usize, 0);
        converter
            .CopyPixels(std::ptr::null(), stride, &mut bgra)
            .map_err(|_| "无法读取图片像素".to_string())?;
        let pixels = width as usize * height as usize;
        let mut rgb = Vec::new();
        rgb.try_reserve_exact(pixels * 3)
            .map_err(|_| "无法分配图片内存".to_string())?;
        for pixel in bgra.chunks_exact(4) {
            let alpha = u32::from(pixel[3]);
            // Composite straight alpha over white; screen snapshots are opaque.
            let blend = |value: u8| -> u8 {
                ((u32::from(value) * alpha + 255 * (255 - alpha)) / 255) as u8
            };
            rgb.push(blend(pixel[2]));
            rgb.push(blend(pixel[1]));
            rgb.push(blend(pixel[0]));
        }
        Ok(Decoded {
            width,
            height,
            rgb,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_remote_urls_and_unsupported_names_without_touching_files() {
        for (path, expected) in [
            (r"\\server\share\a.png", "网络"),
            (r"\\?\C:\a.png", "网络"),
            ("https://example.invalid/a.png", "网址"),
            ("C:\\temp\\a.txt", "格式"),
            ("C:\\temp\\a", "格式"),
            ("C:\\temp\\a.png.exe", "格式"),
        ] {
            let problem = name_problem(Path::new(path)).unwrap_or_default();
            assert!(problem.contains(expected), "{path}: {problem}");
        }
        assert!(name_problem(Path::new("C:\\temp\\a.PNG")).is_none());
        assert!(name_problem(Path::new("C:\\temp\\a.jpeg")).is_none());
        assert!(name_problem(Path::new("C:\\temp\\a.bmp")).is_none());
        assert!(name_problem(Path::new("C:\\temp\\a.gif")).is_none());
    }

    #[test]
    fn dimension_budget_rejects_zero_sides_giants_and_too_many_pixels() {
        assert!(dimensions_ok(1920, 1080));
        assert!(dimensions_ok(MAX_SIDE, MAX_SIDE / 16));
        assert!(!dimensions_ok(0, 10));
        assert!(!dimensions_ok(10, 0));
        assert!(!dimensions_ok(MAX_SIDE + 1, 10));
        assert!(!dimensions_ok(4096, 10_000));
        assert!(!dimensions_ok(u32::MAX, u32::MAX));
    }

    #[test]
    fn decodes_synthetic_png_and_rejects_corrupt_or_directory_sources() {
        let base = std::env::current_dir().unwrap().join("target");
        let _ = std::fs::create_dir_all(&base);
        let stem = format!("wubi-ai-drag-{}", std::process::id());
        let png = base.join(format!("{stem}.png"));
        let corrupt = base.join(format!("{stem}-bad.png"));
        let directory = base.join(format!("{stem}-dir.png"));
        let rgb = [255u8, 0, 0, 0, 255, 0];
        std::fs::write(&png, crate::screen_png::encode_rgb(2, 1, &rgb).unwrap()).unwrap();
        std::fs::write(&corrupt, [0u8; 16]).unwrap();
        std::fs::create_dir_all(&directory).unwrap();
        let decoded = decode(&png).unwrap();
        assert_eq!((decoded.width, decoded.height), (2, 1));
        assert_eq!(decoded.rgb, rgb);
        assert!(decode(&corrupt).is_err());
        assert!(validate_path(&directory).unwrap_err().contains("文件夹"));
        let _ = std::fs::remove_file(&png);
        let _ = std::fs::remove_file(&corrupt);
        let _ = std::fs::remove_dir(&directory);
    }
}
