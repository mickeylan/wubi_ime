//! Render translated PaddleOCR spotting output over an RGB screenshot.

use std::{ffi::c_void, mem::size_of, ptr::null_mut};
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::*;

#[derive(Debug, PartialEq)]
struct Spot {
    text: String,
    rect: RECT,
}

fn parse(raw: &str, width: u32, height: u32) -> Result<Vec<Spot>, String> {
    if width == 0 || height == 0 {
        return Err("overlay dimensions must be non-zero".into());
    }
    let mut result = Vec::new();
    for (line_no, line) in raw.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let marker = "<|LOC_";
        let first = line
            .find(marker)
            .ok_or_else(|| format!("line {} has no location", line_no + 1))?;
        let text = line[..first].trim();
        if text.is_empty() {
            return Err(format!("line {} has empty text", line_no + 1));
        }
        let mut tail = &line[first..];
        let mut values = Vec::with_capacity(8);
        while !tail.is_empty() {
            if !tail.starts_with(marker) {
                return Err(format!("line {} has malformed location", line_no + 1));
            }
            let end = tail
                .find("|>")
                .ok_or_else(|| format!("line {} has unterminated location", line_no + 1))?;
            let value = tail[marker.len()..end]
                .parse::<u32>()
                .map_err(|_| format!("line {} has invalid location", line_no + 1))?;
            if value > 1000 || values.len() == 8 {
                return Err(format!("第 {} 行定位坐标异常", line_no + 1));
            }
            values.push(value);
            tail = &tail[end + 2..];
        }
        if values.len() != 8 {
            return Err(format!("line {} needs exactly four points", line_no + 1));
        }
        let xs = [values[0], values[2], values[4], values[6]];
        let ys = [values[1], values[3], values[5], values[7]];
        let scale = |v: u32, n: u32| -> i32 { ((v as u64 * n as u64) / 1000) as i32 };
        let left = scale(*xs.iter().min().unwrap(), width);
        let top = scale(*ys.iter().min().unwrap(), height);
        let right = scale(*xs.iter().max().unwrap(), width).min(width as i32);
        let bottom = scale(*ys.iter().max().unwrap(), height).min(height as i32);
        if left >= right || top >= bottom {
            return Err(format!("line {} has an empty location", line_no + 1));
        }
        result.push(Spot {
            text: text.into(),
            rect: RECT {
                left,
                top,
                right,
                bottom,
            },
        });
    }
    if result.is_empty() || result.len() > 128 {
        return Err("定位行数异常，请重新框选".into());
    }
    Ok(result)
}

fn colors(rgb: &[u8], width: usize, r: RECT) -> (COLORREF, COLORREF) {
    let mut sums = [0u64; 3];
    let mut count = 0u64;
    // The corners are normally background and avoid most glyph strokes.
    for &(x, y) in &[
        (r.left, r.top),
        (r.right - 1, r.top),
        (r.left, r.bottom - 1),
        (r.right - 1, r.bottom - 1),
    ] {
        let i = (y as usize * width + x as usize) * 3;
        for c in 0..3 {
            sums[c] += rgb[i + c] as u64;
        }
        count += 1;
    }
    let bg = [sums[0] / count, sums[1] / count, sums[2] / count];
    let mut far = bg;
    let mut far_d = 0u64;
    for y in r.top..r.bottom {
        for x in r.left..r.right {
            let i = (y as usize * width + x as usize) * 3;
            let p = [rgb[i] as u64, rgb[i + 1] as u64, rgb[i + 2] as u64];
            let d = p.iter().zip(bg).map(|(a, b)| a.abs_diff(b).pow(2)).sum();
            if d > far_d {
                far_d = d;
                far = p;
            }
        }
    }
    let cref = |p: [u64; 3]| COLORREF((p[0] | p[1] << 8 | p[2] << 16) as u32);
    if far_d < 6400 {
        far = if bg.iter().sum::<u64>() > 382 {
            [0; 3]
        } else {
            [255; 3]
        };
    }
    (cref(bg), cref(far))
}

/// Translate every spotted line and paint it into its original location.
pub fn render(
    raw: &str,
    width: u32,
    height: u32,
    rgb: &[u8],
    mut translate: impl FnMut(&str) -> Result<String, String>,
) -> Result<Vec<u8>, String> {
    let len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| "overlay dimensions overflow".to_string())?;
    if rgb.len() != len {
        return Err(format!("RGB length is {}, expected {len}", rgb.len()));
    }
    if width > 16384 || height > 16384 || len > 120_000_000 {
        return Err("overlay dimensions are too large".into());
    }
    let spots = parse(raw, width, height)?;
    let translated = spots
        .iter()
        .map(|s| translate(&s.text))
        .collect::<Result<Vec<_>, _>>()?;

    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return Err("CreateCompatibleDC failed".into());
        }
        let mut bits: *mut c_void = null_mut();
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width as i32,
                biHeight: -(height as i32),
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let bmp = match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(v) => v,
            Err(e) => {
                let _ = DeleteDC(dc);
                return Err(format!("CreateDIBSection: {e}"));
            }
        };
        let old_bmp = SelectObject(dc, bmp.into());
        let dib =
            std::slice::from_raw_parts_mut(bits.cast::<u8>(), width as usize * height as usize * 4);
        for (src, dst) in rgb.chunks_exact(3).zip(dib.chunks_exact_mut(4)) {
            dst.copy_from_slice(&[src[2], src[1], src[0], 255]);
        }
        SetBkMode(dc, TRANSPARENT);
        for (spot, text) in spots.iter().zip(translated) {
            let (bg, fg) = colors(rgb, width as usize, spot.rect);
            let brush = CreateSolidBrush(bg);
            FillRect(dc, &spot.rect, brush);
            let _ = DeleteObject(brush.into());
            SetTextColor(dc, fg);
            let mut wide: Vec<u16> = text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .encode_utf16()
                .collect();
            let box_h = spot.rect.bottom - spot.rect.top;
            let mut font_h = box_h.clamp(1, 256);
            while font_h > 5 {
                let font = CreateFontW(
                    -font_h,
                    0,
                    0,
                    0,
                    FW_NORMAL.0 as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    ANTIALIASED_QUALITY,
                    DEFAULT_PITCH.0.into(),
                    windows::core::w!("Microsoft YaHei"),
                );
                let old = SelectObject(dc, font.into());
                let mut measured = RECT {
                    left: 0,
                    top: 0,
                    right: spot.rect.right - spot.rect.left,
                    bottom: 0,
                };
                let fit = DrawTextW(
                    dc,
                    &mut wide,
                    &mut measured,
                    DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
                ) > 0
                    && measured.bottom <= box_h
                    && measured.right <= spot.rect.right - spot.rect.left;
                SelectObject(dc, old);
                let _ = DeleteObject(font.into());
                if fit {
                    break;
                }
                font_h -= 1;
            }
            let font = CreateFontW(
                -font_h,
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY,
                DEFAULT_PITCH.0.into(),
                windows::core::w!("Microsoft YaHei"),
            );
            let old = SelectObject(dc, font.into());
            let mut rect = spot.rect;
            DrawTextW(
                dc,
                &mut wide,
                &mut rect,
                DT_END_ELLIPSIS | DT_NOPREFIX | DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            SelectObject(dc, old);
            let _ = DeleteObject(font.into());
        }
        let _ = GdiFlush();
        let out = dib
            .chunks_exact(4)
            .flat_map(|p| [p[2], p[1], p[0]])
            .collect();
        SelectObject(dc, old_bmp);
        let _ = DeleteObject(bmp.into());
        let _ = DeleteDC(dc);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_multiline_and_translates_each_line() {
        let raw = "one<|LOC_0|><|LOC_0|><|LOC_500|><|LOC_0|><|LOC_500|><|LOC_500|><|LOC_0|><|LOC_500|>\ntwo<|LOC_500|><|LOC_500|><|LOC_999|><|LOC_500|><|LOC_999|><|LOC_999|><|LOC_500|><|LOC_999|>";
        let mut seen = Vec::new();
        let out = render(raw, 20, 20, &[255; 1200], |s| {
            seen.push(s.to_owned());
            Ok(s.to_uppercase())
        })
        .unwrap();
        assert_eq!(seen, ["one", "two"]);
        assert_eq!(out.len(), 1200);
    }
    #[test]
    fn overlay_changes_only_the_spotted_rectangle() {
        let raw =
            "one<|LOC_0|><|LOC_0|><|LOC_500|><|LOC_0|><|LOC_500|><|LOC_500|><|LOC_0|><|LOC_500|>";
        let out = render(raw, 200, 100, &[255; 60000], |_| Ok("Hello".into())).unwrap();
        assert!(out.iter().any(|&c| c < 128));
        for (y, row) in out.chunks_exact(600).enumerate() {
            let offset = if y < 50 { 300 } else { 0 };
            assert!(row[offset..].iter().all(|&c| c == 255));
        }
    }
    #[test]
    fn rejects_bad_input_before_translation() {
        let mut called = false;
        assert!(render("x<|LOC_1000|>", 2, 2, &[0; 12], |_| {
            called = true;
            Ok(String::new())
        })
        .is_err());
        assert!(!called);
        assert!(render("", 2, 2, &[0; 11], |_| Ok(String::new())).is_err());
    }
}
