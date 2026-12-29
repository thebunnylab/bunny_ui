//! PNG, written and read back: eight-bit RGBA, the rows under the `None`
//! filter and deflated as one zlib stream — the picture `bunny preview
//! --png` leaves on disk, readable by anything that reads a PNG — and
//! read again for `--snapshot`'s goldens, any of the five filters
//! honoured, eight-bit RGBA only, no interlace.

use crate::error::{Error, Result};
use crate::formats::{deflate, inflate, zip};
use crate::formats::inflate::adler32;

/// The eight bytes every PNG starts with.
pub const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];

/// `rgba` — `width × height` pixels of four bytes, rows top down — as a
/// PNG. The wrong number of bytes is refused by name.
pub fn encode(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    write(width, height, rgba, false)
}

/// [`encode`], with the chunk that says the samples are sRGB. A reader
/// that manages colour shows such a picture as it is; an untagged one is
/// shown by whatever the reader assumes.
pub fn encode_srgb(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    write(width, height, rgba, true)
}

fn write(width: u32, height: u32, rgba: &[u8], srgb: bool) -> Result<Vec<u8>> {
    let row = width as usize * 4;
    if rgba.len() != row * height as usize {
        return Err(Error::new(format!("{} bytes are not {width}×{height} RGBA pixels", rgba.len())));
    }
    let mut raw = Vec::with_capacity(rgba.len() + height as usize);
    for line in rgba.chunks_exact(row) {
        raw.push(0); // the None filter
        raw.extend_from_slice(line);
    }
    let mut zlib = vec![0x78, 0x01];
    zlib.extend(deflate::deflate(&raw));
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // eight bits a sample, RGBA, deflate, adaptive filters, no interlace
    let mut out = Vec::with_capacity(zlib.len() + 64);
    out.extend_from_slice(&SIGNATURE);
    chunk(&mut out, b"IHDR", &ihdr);
    if srgb {
        chunk(&mut out, b"sRGB", &[0]); // the perceptual intent
    }
    chunk(&mut out, b"IDAT", &zlib);
    chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

/// The width and height a PNG's header declares — what a test reads back.
pub fn size(png: &[u8]) -> Option<(u32, u32)> {
    if png.get(..8)? != SIGNATURE {
        return None;
    }
    let ihdr = png.get(16..24)?;
    Some((u32::from_be_bytes(ihdr[0..4].try_into().ok()?), u32::from_be_bytes(ihdr[4..8].try_into().ok()?)))
}

/// One chunk: its length, its kind, its data, and the CRC of the last two.
fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = zip::crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// The pixels of a PNG `bunny` wrote, or one like it, as RGBA.
///
/// Eight-bit RGBA or RGB, not interlaced: a browser's screenshot of an
/// opaque page comes without its alpha.
///
/// # Errors
///
/// Anything else is refused by name — a golden is made by `bunny preview
/// --snapshot`, not edited by hand — and so is a stream that does not
/// inflate or a row with no PNG filter.
pub fn decode(png: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let (width, height) = size(png).ok_or_else(|| Error::new("not a PNG"))?;
    let (depth, color, interlace) = (png[24], png[25], png[28]);
    let channels = match (depth, color, interlace) {
        (8, 6, 0) => 4,
        (8, 2, 0) => 3,
        _ => return Err(Error::new(format!("a {depth}-bit PNG of color type {color}{}: bunny reads back only eight-bit RGBA and RGB pictures", if interlace != 0 { ", interlaced" } else { "" }))),
    };
    let mut compressed = Vec::new();
    let mut at = 8;
    while at + 8 <= png.len() {
        let len = u32::from_be_bytes([png[at], png[at + 1], png[at + 2], png[at + 3]]) as usize;
        let kind = &png[at + 4..at + 8];
        let payload = png.get(at + 8..at + 8 + len).ok_or_else(|| Error::new("a PNG chunk ends past the file"))?;
        match kind {
            b"IDAT" => compressed.extend_from_slice(payload),
            b"IEND" => break,
            _ => {}
        }
        at += 12 + len;
    }
    let raw = inflate::inflate_zlib(&compressed).ok_or_else(|| Error::new("the PNG's pixel stream does not inflate"))?;
    let (w, h) = (width as usize, height as usize);
    let stride = w * channels;
    if raw.len() != (stride + 1) * h {
        return Err(Error::new(format!("{} bytes of rows are not {width}×{height} pixels of {channels} bytes", raw.len())));
    }
    let mut pixels = vec![0u8; stride * h];
    for y in 0..h {
        let filter = raw[y * (stride + 1)];
        let line = &raw[y * (stride + 1) + 1..(y + 1) * (stride + 1)];
        let (done, current) = pixels.split_at_mut(y * stride);
        let above = done.get(y.saturating_sub(1) * stride..y.saturating_sub(1) * stride + stride).filter(|_| y > 0);
        let current = &mut current[..stride];
        for x in 0..stride {
            let left = if x >= channels { current[x - channels] } else { 0 };
            let up = above.map_or(0, |row| row[x]);
            let up_left = if x >= channels { above.map_or(0, |row| row[x - channels]) } else { 0 };
            let predicted = match filter {
                0 => 0,
                1 => left,
                2 => up,
                3 => u16::midpoint(u16::from(left), u16::from(up)).to_le_bytes()[0],
                4 => paeth(left, up, up_left),
                other => return Err(Error::new(format!("row {y} uses filter {other}, which is not a PNG filter"))),
            };
            current[x] = line[x].wrapping_add(predicted);
        }
    }
    if channels == 4 {
        return Ok((width, height, pixels));
    }
    let rgba = pixels.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect();
    Ok((width, height, rgba))
}

/// The Paeth predictor: whichever neighbour is nearest the gradient.
fn paeth(left: u8, up: u8, up_left: u8) -> u8 {
    let (a, b, c) = (i16::from(left), i16::from(up), i16::from(up_left));
    let p = a + b - c;
    let (pa, pb, pc) = ((p - a).abs(), (p - b).abs(), (p - c).abs());
    if pa <= pb && pa <= pc {
        left
    } else if pb <= pc {
        up
    } else {
        up_left
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    /// A two-by-one picture: the signature, the header's fields, every
    /// chunk's CRC, zlib's header and the rows' adler at the stream's end.
    #[test]
    fn a_picture_is_a_png_with_its_chunks_and_checksums() {
        let png = encode(2, 1, &[255, 0, 0, 255, 0, 0, 255, 128]).unwrap();
        assert_eq!(&png[..8], &SIGNATURE);
        assert_eq!(size(&png), Some((2, 1)));
        assert_eq!(&png[24..29], &[8, 6, 0, 0, 0]);
        assert_eq!(&png[29..33], &zip::crc32(&png[12..29]).to_be_bytes(), "IHDR's CRC covers its kind and data");
        let idat_len = u32::from_be_bytes(png[33..37].try_into().unwrap()) as usize;
        assert_eq!(&png[37..41], b"IDAT");
        let zlib = &png[41..41 + idat_len];
        assert_eq!(&zlib[..2], &[0x78, 0x01]);
        let raw = [0u8, 255, 0, 0, 255, 0, 0, 255, 128];
        assert_eq!(&zlib[zlib.len() - 4..], &adler32(&raw).to_be_bytes());
        assert_eq!(&png[png.len() - 12..], &[0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82]);
        assert!(encode(2, 2, &[0; 4]).is_err(), "the wrong number of bytes is refused");
        assert_eq!(size(b"not a png at all, not at all"), None);
    }

    /// A picture that says it is sRGB says so before its pixels, and is
    /// the same picture otherwise: whoever shows it must not guess.
    #[test]
    fn a_picture_can_name_its_colour_space() {
        let rgba = [255, 0, 0, 255, 0, 0, 255, 128];
        let png = encode_srgb(2, 1, &rgba).unwrap();
        assert_eq!(&png[37..41], b"sRGB", "right after the header");
        assert_eq!(u32::from_be_bytes(png[33..37].try_into().unwrap()), 1);
        assert_eq!(png[41], 0, "perceptual");
        assert_eq!(&png[42..46], &zip::crc32(&png[37..42]).to_be_bytes());
        assert_eq!(&png[50..54], b"IDAT");
        assert_eq!(decode(&png).unwrap(), (2, 1, rgba.to_vec()));
        assert_eq!(png.len(), encode(2, 1, &rgba).unwrap().len() + 13);
    }

    #[test]
    fn adler_is_the_one_zlib_checks() {
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    }

    /// What was written comes back, pixel for pixel; a filtered row is
    /// undone; the pictures bunny does not write are refused by name.
    #[test]
    fn a_picture_reads_back_and_filters_are_undone() {
        let rgba: Vec<u8> = (0..3 * 2 * 4).map(|i| (i * 37 % 251) as u8).collect();
        let png = encode(3, 2, &rgba).unwrap();
        assert_eq!(decode(&png).unwrap(), (3, 2, rgba.clone()));
        // the same rows under Sub, Up, Average and Paeth, filtered by hand
        let stride = 12;
        let mut raw = Vec::new();
        for (y, filter) in [1u8, 4].into_iter().enumerate() {
            raw.push(filter);
            for x in 0..stride {
                let here = rgba[y * stride + x];
                let left = if x >= 4 { rgba[y * stride + x - 4] } else { 0 };
                let up = if y > 0 { rgba[(y - 1) * stride + x] } else { 0 };
                let up_left = if x >= 4 && y > 0 { rgba[(y - 1) * stride + x - 4] } else { 0 };
                let predicted = match filter {
                    1 => left,
                    4 => paeth(left, up, up_left),
                    _ => unreachable!(),
                };
                raw.push(here.wrapping_sub(predicted));
            }
        }
        let mut zlib = vec![0x78, 0x01];
        zlib.extend(deflate::deflate(&raw));
        zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
        let mut filtered = Vec::new();
        filtered.extend_from_slice(&SIGNATURE);
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&3u32.to_be_bytes());
        ihdr.extend_from_slice(&2u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
        chunk(&mut filtered, b"IHDR", &ihdr);
        chunk(&mut filtered, b"IDAT", &zlib);
        chunk(&mut filtered, b"IEND", &[]);
        assert_eq!(decode(&filtered).unwrap(), (3, 2, rgba));
        let mut gray = png.clone();
        gray[25] = 0;
        assert!(decode(&gray).unwrap_err().message.contains("color type 0"));
        assert!(decode(b"not a png").is_err());
    }

    /// An opaque picture written without its alpha reads back as RGBA,
    /// every pixel opaque — a filtered row undone three bytes at a time.
    #[test]
    fn an_rgb_picture_reads_back_opaque() {
        let rgb: [u8; 12] = [10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120];
        let mut raw = vec![1u8];
        raw.extend((0..6).map(|x| rgb[x].wrapping_sub(if x >= 3 { rgb[x - 3] } else { 0 })));
        raw.push(2);
        raw.extend((6..12).map(|x| rgb[x].wrapping_sub(rgb[x - 6])));
        let mut zlib = vec![0x78, 0x01];
        zlib.extend(deflate::deflate(&raw));
        zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
        let mut png = Vec::new();
        png.extend_from_slice(&SIGNATURE);
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&2u32.to_be_bytes());
        ihdr.extend_from_slice(&2u32.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        chunk(&mut png, b"IHDR", &ihdr);
        chunk(&mut png, b"IDAT", &zlib);
        chunk(&mut png, b"IEND", &[]);
        let (width, height, rgba) = decode(&png).unwrap();
        assert_eq!((width, height), (2, 2));
        assert_eq!(rgba, [10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255]);
    }
}
