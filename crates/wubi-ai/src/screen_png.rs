//! Bounded, lossless RGB PNG export. No filesystem, clipboard, COM or model access.
//! Like the icon generator, uses zlib stored blocks: no new codec dependency.
//! Rows and blocks are streamed into one output buffer, without a second full image.

const MAX_SIDE: u32 = 16_384;
const MAX_PIXELS: u64 = 40_000_000;
const BLOCK: usize = 65_535;

#[derive(Debug, PartialEq, Eq)]
pub enum PngError {
    InvalidImage,
    Allocation,
}

const fn crc_table() -> [u32; 256] {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const CRC_TABLE: [u32; 256] = crc_table();

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc = (crc >> 8) ^ CRC_TABLE[((crc ^ u32::from(byte)) & 255) as usize];
    }
    !crc
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(bytes);
    out.extend_from_slice(&crc32(&out[start..]).to_be_bytes());
}

struct Adler {
    a: u32,
    b: u32,
}

impl Adler {
    fn update(&mut self, bytes: &[u8]) {
        // RFC 1950 Adler-32; 5552 bytes keep both accumulators within u32.
        for part in bytes.chunks(5552) {
            for &byte in part {
                self.a += u32::from(byte);
                self.b += self.a;
            }
            self.a %= 65521;
            self.b %= 65521;
        }
    }

    fn value(&self) -> u32 {
        (self.b << 16) | self.a
    }
}

/// Top-down packed RGB, 8 bits/channel. Output contains only IHDR, IDAT and IEND:
/// no paths, timestamps, recognized text or other screenshot metadata.
pub fn encode_rgb(width: u32, height: u32, rgb: &[u8]) -> Result<Vec<u8>, PngError> {
    let pixels = u64::from(width) * u64::from(height);
    if width == 0
        || height == 0
        || width > MAX_SIDE
        || height > MAX_SIDE
        || pixels > MAX_PIXELS
        || pixels * 3 != rgb.len() as u64
    {
        return Err(PngError::InvalidImage);
    }
    // The bounds above make all following arithmetic safe even on 32-bit hosts.
    let row_bytes = width as usize * 3;
    let stride = row_bytes + 1; // PNG filter byte, followed by the original RGB row.
    let raw_len = stride * height as usize;
    let zlib_len = 2 + raw_len + raw_len.div_ceil(BLOCK) * 5 + 4;
    let output_len = 8 + 25 + 12 + zlib_len + 12;
    let mut out = Vec::new();
    out.try_reserve_exact(output_len)
        .map_err(|_| PngError::Allocation)?;
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut header = [0u8; 13];
    header[..4].copy_from_slice(&width.to_be_bytes());
    header[4..8].copy_from_slice(&height.to_be_bytes());
    header[8] = 8;
    header[9] = 2; // Truecolour RGB, no alpha, no interlacing.
    chunk(&mut out, b"IHDR", &header);

    out.extend_from_slice(&(zlib_len as u32).to_be_bytes());
    let idat_start = out.len();
    out.extend_from_slice(b"IDAT");
    out.extend_from_slice(&[0x78, 0x01]);
    let mut adler = Adler { a: 1, b: 0 };
    let mut position = 0;
    while position < raw_len {
        let len = (raw_len - position).min(BLOCK);
        out.push(u8::from(position + len == raw_len)); // BFINAL, BTYPE=00.
        out.extend_from_slice(&(len as u16).to_le_bytes());
        out.extend_from_slice(&(!(len as u16)).to_le_bytes());
        let end = position + len;
        while position < end {
            let column = position % stride;
            if column == 0 {
                out.push(0); // Filter None preserves every original pixel.
                adler.update(&[0]);
                position += 1;
            } else {
                let count = (stride - column).min(end - position);
                let source = position / stride * row_bytes + column - 1;
                let bytes = &rgb[source..source + count];
                out.extend_from_slice(bytes);
                adler.update(bytes);
                position += count;
            }
        }
    }
    out.extend_from_slice(&adler.value().to_be_bytes());
    out.extend_from_slice(&crc32(&out[idat_start..]).to_be_bytes());
    chunk(&mut out, b"IEND", &[]);
    debug_assert_eq!(out.len(), output_len);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Independent, deliberately slow checksum oracle, used only on synthetic data.
    fn reference_crc(bytes: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 == 0 {
                    crc >> 1
                } else {
                    (crc >> 1) ^ 0xedb88320
                };
            }
        }
        !crc
    }

    fn reference_adler(bytes: &[u8]) -> u32 {
        let (mut a, mut b) = (1u64, 0u64);
        for &byte in bytes {
            a = (a + u64::from(byte)) % 65521;
            b = (b + a) % 65521;
        }
        ((b << 16) | a) as u32
    }

    // Parse PNG framing and inflate stored DEFLATE independently of the encoder.
    fn decode(png: &[u8], width: u32, height: u32) -> (Vec<u8>, Vec<usize>) {
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let mut rest = &png[8..];
        let mut idat = Vec::new();
        for expected in [b"IHDR", b"IDAT", b"IEND"] {
            let len = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
            assert_eq!(&rest[4..8], expected);
            assert_eq!(
                u32::from_be_bytes(rest[8 + len..12 + len].try_into().unwrap()),
                reference_crc(&rest[4..8 + len])
            );
            let data = &rest[8..8 + len];
            match expected {
                b"IHDR" => {
                    assert_eq!(len, 13);
                    assert_eq!(&data[..4], &width.to_be_bytes());
                    assert_eq!(&data[4..8], &height.to_be_bytes());
                    assert_eq!(&data[8..], &[8, 2, 0, 0, 0]);
                }
                b"IDAT" => idat.extend_from_slice(data),
                _ => assert!(data.is_empty()),
            }
            rest = &rest[12 + len..];
        }
        assert!(rest.is_empty(), "no metadata or trailing bytes");
        assert_eq!(&idat[..2], &[0x78, 0x01]);
        let mut rest = &idat[2..];
        let mut raw = Vec::new();
        let mut blocks = Vec::new();
        loop {
            assert!(rest[0] <= 1, "only byte-aligned stored blocks");
            let final_block = rest[0] == 1;
            let len = u16::from_le_bytes(rest[1..3].try_into().unwrap());
            let complement = u16::from_le_bytes(rest[3..5].try_into().unwrap());
            assert_eq!(len, !complement);
            blocks.push(usize::from(len));
            raw.extend_from_slice(&rest[5..5 + usize::from(len)]);
            rest = &rest[5 + usize::from(len)..];
            if final_block {
                break;
            }
        }
        assert_eq!(rest.len(), 4);
        assert_eq!(
            u32::from_be_bytes(rest.try_into().unwrap()),
            reference_adler(&raw)
        );
        assert_eq!(raw.len(), (width as usize * 3 + 1) * height as usize);
        let mut rgb = Vec::new();
        for row in raw.chunks_exact(width as usize * 3 + 1) {
            assert_eq!(row[0], 0);
            rgb.extend_from_slice(&row[1..]);
        }
        (rgb, blocks)
    }

    #[test]
    fn checksum_standard_vectors() {
        assert_eq!(crc32(b"123456789"), 0xcbf43926);
        assert_eq!(reference_crc(b"123456789"), 0xcbf43926);
        let mut adler = Adler { a: 1, b: 0 };
        adler.update(b"Wikipedia");
        assert_eq!(adler.value(), 0x11e60398);
        assert_eq!(reference_adler(b"Wikipedia"), 0x11e60398);
    }

    #[test]
    fn single_red_pixel_has_expected_zlib_payload() {
        let png = encode_rgb(1, 1, &[255, 0, 0]).unwrap();
        // Fixed RFC 1950/1951 payload: header, final block, LEN/NLEN, row, Adler.
        assert_eq!(
            &png[41..56],
            &[0x78, 1, 1, 4, 0, 0xfb, 0xff, 0, 255, 0, 0, 3, 1, 1, 0]
        );
        assert_eq!(decode(&png, 1, 1), (vec![255, 0, 0], vec![4]));
    }

    #[test]
    fn preserves_top_down_rgb_rows_without_padding_or_channel_swap() {
        let rgb = [
            255, 0, 0, 0, 255, 0, 0, 0, 255, 1, 2, 3, 254, 253, 252, 0, 0, 0,
        ];
        let png = encode_rgb(3, 2, &rgb).unwrap();
        assert_eq!(decode(&png, 3, 2).0, rgb);
        assert_eq!(
            png,
            encode_rgb(3, 2, &rgb).unwrap(),
            "deterministic, no timestamps"
        );
    }

    #[test]
    fn roundtrips_block_boundaries_and_split_rows() {
        for (width, height) in [(10922, 2), (1456, 15), (1456, 16), (16384, 2), (2, 16384)] {
            let rgb: Vec<_> = (0..width as usize * height as usize * 3)
                .map(|i| ((i * 73 + 19) % 256) as u8)
                .collect();
            let png = encode_rgb(width, height, &rgb).unwrap();
            let (decoded, blocks) = decode(&png, width, height);
            assert_eq!(decoded, rgb);
            let raw_len = (width as usize * 3 + 1) * height as usize;
            assert_eq!(blocks.len(), raw_len.div_ceil(65535));
            assert!(blocks.iter().all(|&n| n > 0 && n <= 65535));
        }
    }

    #[test]
    fn rejects_invalid_dimensions_lengths_and_pixel_budgets() {
        for (width, height, rgb) in [
            (0, 1, &[][..]),
            (1, 0, &[][..]),
            (1, 1, &[][..]),
            (1, 1, &[0, 0, 0, 0][..]),
            (16385, 1, &[][..]),
            (1, 16385, &[][..]),
            (4096, 10000, &[][..]),
            (u32::MAX, u32::MAX, &[][..]),
        ] {
            assert_eq!(encode_rgb(width, height, rgb), Err(PngError::InvalidImage));
        }
    }
}
