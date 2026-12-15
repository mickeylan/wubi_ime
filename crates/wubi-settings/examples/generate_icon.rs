//! Rebuild the original seal without fonts, image libraries or network access:
//! cargo run -p wubi-settings --example generate_icon --offline
use std::{fs, path::Path};

const SOURCE: &str = include_str!("../../../assets/mulong.svg");
const SIZES: [usize; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];

fn polygons() -> Vec<Vec<(f64, f64)>> {
    assert!(SOURCE.contains("viewBox=\"0 0 128 128\""));
    let shapes: Vec<_> = SOURCE
        .split("<polygon points=\"")
        .skip(1)
        .map(|part| {
            part.split('"').next().unwrap().split_whitespace().map(|pair| {
                let (x, y) = pair.split_once(',').expect("coordinate pair");
                (x.parse().unwrap(), y.parse().unwrap())
            }).collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(shapes.len(), 5, "five original strokes");
    assert!(shapes.iter().all(|p| p.len() >= 3));
    shapes
}

fn inside_polygon(x: f64, y: f64, points: &[(f64, f64)]) -> bool {
    let mut inside = false;
    let mut previous = points[points.len() - 1];
    for &(bx, by) in points {
        let (ax, ay) = previous;
        if (ay > y) != (by > y) && x < (bx - ax) * (y - ay) / (by - ay) + ax {
            inside = !inside;
        }
        previous = (bx, by);
    }
    inside
}

fn rounded(x: f64, y: f64, low: f64, high: f64, radius: f64) -> bool {
    if x < low || y < low || x > high || y > high { return false; }
    let cx = x.clamp(low + radius, high - radius);
    let cy = y.clamp(low + radius, high - radius);
    (x - cx).powi(2) + (y - cy).powi(2) <= radius * radius
}

fn raster(size: usize) -> Vec<u8> {
    let shapes = polygons();
    // The source's two rounded rectangles and five polygons are the entire artwork.
    assert!(SOURCE.contains("x=\"4\" y=\"4\" width=\"120\" height=\"120\" rx=\"10\" fill=\"#c63727\""));
    assert!(SOURCE.contains("x=\"10\" y=\"10\" width=\"108\" height=\"108\" rx=\"5\""));
    let mut rgba = vec![0; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let mut sum = [0u32; 4];
            for sy in 0..4 {
                for sx in 0..4 {
                    let px = (x as f64 + (sx as f64 + 0.5) / 4.0) * 128.0 / size as f64;
                    let py = (y as f64 + (sy as f64 + 0.5) / 4.0) * 128.0 / size as f64;
                    if rounded(px, py, 4.0, 124.0, 10.0) {
                        let border = rounded(px, py, 9.0, 119.0, 6.0)
                            && !rounded(px, py, 11.0, 117.0, 4.0);
                        let white = border || shapes.iter().any(|p| inside_polygon(px, py, p));
                        let rgb = if white { [255, 255, 255] } else { [198, 55, 39] };
                        for i in 0..3 { sum[i] += rgb[i]; }
                        sum[3] += 255;
                    }
                }
            }
            let pixel = &mut rgba[(y * size + x) * 4..][..4];
            if sum[3] > 0 {
                for i in 0..3 { pixel[i] = (sum[i] * 255 / sum[3]) as u8; }
                pixel[3] = (sum[3] / 16) as u8;
            }
        }
    }
    rgba
}

fn u16le(out: &mut Vec<u8>, n: u16) { out.extend_from_slice(&n.to_le_bytes()); }
fn u32le(out: &mut Vec<u8>, n: u32) { out.extend_from_slice(&n.to_le_bytes()); }

fn dib(size: usize, rgba: &[u8]) -> Vec<u8> {
    let mask_stride = size.div_ceil(32) * 4;
    let mut out = Vec::new();
    for n in [40, size as u32, (size * 2) as u32] { u32le(&mut out, n); }
    u16le(&mut out, 1);
    u16le(&mut out, 32);
    for n in [0, (size * size * 4 + mask_stride * size) as u32, 0, 0, 0, 0] {
        u32le(&mut out, n);
    }
    for y in (0..size).rev() {
        for x in 0..size {
            let p = &rgba[(y * size + x) * 4..][..4];
            out.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    for y in (0..size).rev() {
        let mut row = vec![0; mask_stride];
        for x in 0..size {
            if rgba[(y * size + x) * 4 + 3] == 0 { row[x / 8] |= 0x80 >> (x % 8); }
        }
        out.extend(row);
    }
    out
}

fn icon() -> Vec<u8> {
    let frames: Vec<_> = SIZES.iter().map(|&size| dib(size, &raster(size))).collect();
    let mut out = Vec::new();
    u16le(&mut out, 0);
    u16le(&mut out, 1);
    u16le(&mut out, SIZES.len() as u16);
    let mut offset = 6 + SIZES.len() * 16;
    for (&size, frame) in SIZES.iter().zip(&frames) {
        out.extend_from_slice(&[size as u8, size as u8, 0, 0]);
        u16le(&mut out, 1);
        u16le(&mut out, 32);
        u32le(&mut out, frame.len() as u32);
        u32le(&mut out, offset as u32);
        offset += frame.len();
    }
    for frame in frames { out.extend(frame); }
    assert_eq!(out.len(), offset);
    out
}

// A dependency-free PNG preview, stored under target/ rather than distributed.
fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = !0u32;
    for &byte in &out[start..] {
        crc ^= byte as u32;
        for _ in 0..8 { crc = (crc >> 1) ^ (0xedb88320 & (0u32.wrapping_sub(crc & 1))); }
    }
    out.extend_from_slice(&(!crc).to_be_bytes());
}

fn preview() -> Vec<u8> {
    let rgba = raster(256);
    let raw: Vec<u8> = rgba.chunks_exact(256 * 4).flat_map(|row| {
        std::iter::once(0).chain(row.iter().copied())
    }).collect();
    let mut zlib = vec![0x78, 0x01];
    let blocks: Vec<_> = raw.chunks(65535).collect();
    for (i, block) in blocks.iter().enumerate() {
        zlib.push(u8::from(i == blocks.len() - 1));
        u16le(&mut zlib, block.len() as u16);
        u16le(&mut zlib, !(block.len() as u16));
        zlib.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw { a = (a + byte as u32) % 65521; b = (b + a) % 65521; }
    zlib.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::new();
    header.extend_from_slice(&256u32.to_be_bytes());
    header.extend_from_slice(&256u32.to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut png, b"IHDR", &header);
    chunk(&mut png, b"IDAT", &zlib);
    chunk(&mut png, b"IEND", &[]);
    png
}

fn main() -> std::io::Result<()> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let generated = icon();
    fs::write(root.join("assets/mulong.ico"), &generated)?;
    fs::create_dir_all(root.join("target"))?;
    fs::write(root.join("target/mulong-preview.png"), preview())?;
    assert_eq!(fs::read(root.join("assets/mulong.ico"))?, generated);
    println!("Validated SVG and wrote {}-frame ICO ({} bytes): {SIZES:?}", SIZES.len(), generated.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_and_every_frame_have_transparency_and_seal_colors() {
        assert_eq!(polygons().len(), 5);
        for size in SIZES {
            let pixels = raster(size);
            assert!(pixels.chunks_exact(4).any(|p| p == [198, 55, 39, 255]));
            assert!(pixels.chunks_exact(4).any(|p| p == [255, 255, 255, 255]));
            // Subpixel coverage at 16px can touch the corner; it must not be opaque.
            assert!(pixels[3] < 255);
            assert_eq!(dib(size, &pixels).len(), 40 + size * size * 4 + size.div_ceil(32) * 4 * size);
        }
    }
    #[test]
    fn committed_icon_is_reproducible() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        assert_eq!(fs::read(root.join("assets/mulong.ico")).unwrap(), icon());
    }
}
