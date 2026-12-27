//! Pixel size of a raster file read from its header — no decoding, no
//! dependencies. Covers the formats Open CAD Studio displays: PNG, JPEG,
//! GIF, BMP, TIFF, WebP and JPEG 2000 (JP2).

use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

/// Extensions offered in file pickers (lower case, no dot).
pub const EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "jpe", "gif", "bmp", "dib", "tif", "tiff", "webp", "jp2", "ecw",
];

/// Whether a path names a raster file this plugin understands.
pub fn is_raster_name(name: &str) -> bool {
    name.rsplit_once('.')
        .map(|(_, ext)| EXTENSIONS.iter().any(|e| e.eq_ignore_ascii_case(ext)))
        .unwrap_or(false)
}

/// A PNG `pHYs` chunk: pixels per unit along x and y.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Phys {
    pub x: u32,
    pub y: u32,
    /// The unit is the metre; otherwise only the ratio `x : y` is meaningful.
    pub metre: bool,
}

impl Phys {
    /// Height of a pixel divided by its width (`x / y`), when the pixels are
    /// visibly not square. Rounding of 72 / 96 / 300 DPI to whole pixels per
    /// metre (a 0.04 % difference between the axes) does not count.
    pub fn aspect(&self) -> Option<f64> {
        let a = self.x as f64 / self.y as f64;
        ((a - 1.0).abs() > 1e-3 && (1.0 / 64.0..=64.0).contains(&a)).then_some(a)
    }

    /// Dots per inch along x and y, when the unit is the metre.
    pub fn dpi(&self) -> Option<(f64, f64)> {
        self.metre.then(|| (self.x as f64 * 0.0254, self.y as f64 * 0.0254))
    }
}

/// The `pHYs` of the PNG at `path`; `None` for other formats, no chunk, or
/// a chunk that is not usable.
pub fn png_phys(path: &Path) -> Option<Phys> {
    png_phys_from_reader(&mut BufReader::new(File::open(path).ok()?))
}

/// [`png_phys`] from any seekable byte source. `pHYs` must come before the
/// first `IDAT`, so only the chunk headers up to there are read.
pub fn png_phys_from_reader<R: Read + Seek>(r: &mut R) -> Option<Phys> {
    let mut sig = [0u8; 8];
    r.read_exact(&mut sig).ok()?;
    if &sig != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    for _ in 0..64 {
        let mut head = [0u8; 8];
        r.read_exact(&mut head).ok()?;
        let len = be32(&head[0..4]);
        match &head[4..8] {
            b"pHYs" if len == 9 => {
                let mut d = [0u8; 9];
                r.read_exact(&mut d).ok()?;
                let (x, y) = (be32(&d[0..4]), be32(&d[4..8]));
                return (x > 0 && y > 0).then_some(Phys { x, y, metre: d[8] == 1 });
            }
            b"IDAT" | b"IEND" => return None,
            _ => {
                r.seek(SeekFrom::Current(len as i64 + 4)).ok()?;
            }
        }
    }
    None
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

/// `(width, height)` in pixels of the image at `path`.
pub fn read_dims(path: &Path) -> io::Result<(u32, u32)> {
    if crate::ecw::is_ecw(path) {
        return crate::ecw::dims(path);
    }
    let mut r = BufReader::new(File::open(path)?);
    dims_from_reader(&mut r)
}

/// `(width, height)` from any seekable byte source.
pub fn dims_from_reader<R: Read + Seek>(r: &mut R) -> io::Result<(u32, u32)> {
    let mut head = [0u8; 32];
    let n = read_up_to(r, &mut head)?;
    let head = &head[..n];
    if head.starts_with(b"\x89PNG\r\n\x1a\n") {
        if n < 24 {
            return Err(bad("truncated PNG"));
        }
        return Ok((be32(&head[16..20]), be32(&head[20..24])));
    }
    if head.starts_with(b"GIF87a") || head.starts_with(b"GIF89a") {
        if n < 10 {
            return Err(bad("truncated GIF"));
        }
        return Ok((le16(&head[6..8]) as u32, le16(&head[8..10]) as u32));
    }
    if head.starts_with(b"BM") {
        if n < 26 {
            return Err(bad("truncated BMP"));
        }
        let header_size = le32(&head[14..18]);
        if header_size == 12 {
            // OS/2 BITMAPCOREHEADER: 16-bit width/height.
            return Ok((le16(&head[18..20]) as u32, le16(&head[20..22]) as u32));
        }
        let w = le32(&head[18..22]) as i32;
        let h = le32(&head[22..26]) as i32;
        return Ok((w.unsigned_abs(), h.unsigned_abs()));
    }
    if head.starts_with(b"\xff\xd8") {
        return jpeg_dims(r);
    }
    if head.starts_with(b"II*\0") || head.starts_with(b"MM\0*") {
        return tiff_dims(r, head[0] == b'I');
    }
    if crate::jp2::is_jp2(head) {
        return crate::jp2::dims_from_reader(r);
    }
    if let Some(d) = crate::jp2::codestream_dims(head) {
        return Ok(d);
    }
    if n >= 30 && head.starts_with(b"RIFF") && &head[8..12] == b"WEBP" {
        return webp_dims(head);
    }
    Err(bad("unrecognised image format"))
}

fn read_up_to<R: Read>(r: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

fn be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}
fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}
fn le16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}
fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// Walk JPEG segments to the first SOFn frame header.
fn jpeg_dims<R: Read + Seek>(r: &mut R) -> io::Result<(u32, u32)> {
    r.seek(SeekFrom::Start(2))?;
    let mut b = [0u8; 1];
    loop {
        // Find the 0xFF marker prefix (skip fill bytes).
        r.read_exact(&mut b)?;
        if b[0] != 0xFF {
            continue;
        }
        let mut marker = 0xFFu8;
        while marker == 0xFF {
            r.read_exact(&mut b)?;
            marker = b[0];
        }
        match marker {
            // Standalone markers: no length.
            0x01 | 0xD0..=0xD7 => continue,
            0xD9 | 0xDA => return Err(bad("JPEG without a frame header")),
            _ => {}
        }
        let mut len = [0u8; 2];
        r.read_exact(&mut len)?;
        let len = be16(&len) as i64;
        if len < 2 {
            return Err(bad("JPEG: invalid segment"));
        }
        let is_sof = matches!(marker, 0xC0..=0xCF) && !matches!(marker, 0xC4 | 0xC8 | 0xCC);
        if is_sof {
            let mut sof = [0u8; 5];
            r.read_exact(&mut sof)?;
            let h = be16(&sof[1..3]) as u32;
            let w = be16(&sof[3..5]) as u32;
            return Ok((w, h));
        }
        r.seek(SeekFrom::Current(len - 2))?;
    }
}

/// First IFD's ImageWidth (256) / ImageLength (257).
fn tiff_dims<R: Read + Seek>(r: &mut R, little: bool) -> io::Result<(u32, u32)> {
    let u16_ = |b: &[u8]| if little { le16(b) } else { be16(b) };
    let u32_ = |b: &[u8]| if little { le32(b) } else { be32(b) };
    r.seek(SeekFrom::Start(4))?;
    let mut off = [0u8; 4];
    r.read_exact(&mut off)?;
    r.seek(SeekFrom::Start(u32_(&off) as u64))?;
    let mut cnt = [0u8; 2];
    r.read_exact(&mut cnt)?;
    let (mut w, mut h) = (None, None);
    for _ in 0..u16_(&cnt) {
        let mut e = [0u8; 12];
        r.read_exact(&mut e)?;
        let tag = u16_(&e[0..2]);
        let ty = u16_(&e[2..4]);
        let val = match ty {
            3 => u16_(&e[8..10]) as u32, // SHORT, left-justified in the value field
            4 => u32_(&e[8..12]),        // LONG
            _ => continue,
        };
        match tag {
            256 => w = Some(val),
            257 => h = Some(val),
            _ => {}
        }
        if let (Some(w), Some(h)) = (w, h) {
            return Ok((w, h));
        }
    }
    Err(bad("TIFF without dimensions"))
}

fn webp_dims(head: &[u8]) -> io::Result<(u32, u32)> {
    let chunk = &head[12..16];
    let d = &head[20..];
    match chunk {
        b"VP8 " => {
            // 3-byte frame tag, 3-byte start code, then 14-bit w/h.
            if d.len() < 10 || d[3..6] != [0x9d, 0x01, 0x2a] {
                return Err(bad("invalid WebP VP8"));
            }
            Ok(((le16(&d[6..8]) & 0x3fff) as u32, (le16(&d[8..10]) & 0x3fff) as u32))
        }
        b"VP8L" => {
            if d.len() < 5 || d[0] != 0x2f {
                return Err(bad("invalid WebP VP8L"));
            }
            let bits = le32(&d[1..5]);
            Ok(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1))
        }
        b"VP8X" => {
            if d.len() < 10 {
                return Err(bad("truncated WebP VP8X"));
            }
            let w = 1 + (d[4] as u32 | (d[5] as u32) << 8 | (d[6] as u32) << 16);
            let h = 1 + (d[7] as u32 | (d[8] as u32) << 8 | (d[9] as u32) << 16);
            Ok((w, h))
        }
        _ => Err(bad("WebP: unknown chunk")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn dims(bytes: Vec<u8>) -> (u32, u32) {
        dims_from_reader(&mut Cursor::new(bytes)).unwrap()
    }

    #[test]
    fn png() {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        b.extend_from_slice(&640u32.to_be_bytes());
        b.extend_from_slice(&480u32.to_be_bytes());
        b.extend_from_slice(&[8, 2, 0, 0, 0]);
        assert_eq!(dims(b), (640, 480));
    }

    /// A PNG header followed by the given chunks (type, data), CRCs zeroed.
    fn png_with(chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let mut b = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut all = vec![(b"IHDR", {
            let mut d = 640u32.to_be_bytes().to_vec();
            d.extend_from_slice(&480u32.to_be_bytes());
            d.extend_from_slice(&[8, 2, 0, 0, 0]);
            d
        })];
        all.extend(chunks.iter().map(|(t, d)| (*t, d.clone())));
        for (t, d) in all {
            b.extend_from_slice(&(d.len() as u32).to_be_bytes());
            b.extend_from_slice(t);
            b.extend_from_slice(&d);
            b.extend_from_slice(&[0; 4]);
        }
        b
    }

    fn phys_data(x: u32, y: u32, unit: u8) -> Vec<u8> {
        let mut d = x.to_be_bytes().to_vec();
        d.extend_from_slice(&y.to_be_bytes());
        d.push(unit);
        d
    }

    fn phys(bytes: Vec<u8>) -> Option<Phys> {
        png_phys_from_reader(&mut Cursor::new(bytes))
    }

    #[test]
    fn png_phys_asymmetric_and_square() {
        // 300 x 150 DPI (11811 x 5906 pixels per metre): pixels twice as tall as wide.
        let p = phys(png_with(&[(b"gAMA", vec![0; 4]), (b"pHYs", phys_data(11811, 5906, 1)), (b"IDAT", vec![0; 4])])).unwrap();
        assert_eq!(p, Phys { x: 11811, y: 5906, metre: true });
        assert!((p.aspect().unwrap() - 2.0).abs() < 1e-3);
        let (dx, dy) = p.dpi().unwrap();
        assert!((dx - 300.0).abs() < 0.05 && (dy - 150.0).abs() < 0.05);
        // taller than wide the other way, unit unknown: ratio only
        let p = phys(png_with(&[(b"pHYs", phys_data(1, 2, 0))])).unwrap();
        assert_eq!((p.aspect(), p.dpi()), (Some(0.5), None));
        // square, and square to within rounding: no correction
        for (x, y) in [(2835, 2835), (2835, 2834)] {
            assert_eq!(phys(png_with(&[(b"pHYs", phys_data(x, y, 1))])).unwrap().aspect(), None);
        }
    }

    #[test]
    fn png_phys_absent_or_unusable() {
        // no chunk, chunk after IDAT, zero value, wrong length, truncated, not a PNG
        assert_eq!(phys(png_with(&[(b"IDAT", vec![0; 4])])), None);
        assert_eq!(phys(png_with(&[(b"IDAT", vec![0; 4]), (b"pHYs", phys_data(1, 2, 1))])), None);
        assert_eq!(phys(png_with(&[(b"pHYs", phys_data(0, 2, 1))])), None);
        assert_eq!(phys(png_with(&[(b"pHYs", vec![0; 8])])), None);
        let mut cut = png_with(&[(b"tEXt", vec![0; 50])]);
        cut.truncate(60);
        assert_eq!(phys(cut), None);
        assert_eq!(phys(b"GIF89a....".to_vec()), None);
        // an absurd ratio is not applied
        assert_eq!(phys(png_with(&[(b"pHYs", phys_data(1, 1000, 0))])).unwrap().aspect(), None);
    }

    #[test]
    fn gif() {
        let mut b = b"GIF89a".to_vec();
        b.extend_from_slice(&300u16.to_le_bytes());
        b.extend_from_slice(&200u16.to_le_bytes());
        b.extend_from_slice(&[0; 8]);
        assert_eq!(dims(b), (300, 200));
    }

    #[test]
    fn bmp_top_down() {
        let mut b = b"BM".to_vec();
        b.extend_from_slice(&[0; 12]);
        b.extend_from_slice(&40u32.to_le_bytes());
        b.extend_from_slice(&1024i32.to_le_bytes());
        b.extend_from_slice(&(-768i32).to_le_bytes());
        b.extend_from_slice(&[0; 8]);
        assert_eq!(dims(b), (1024, 768));
    }

    #[test]
    fn jpeg_after_app_segment() {
        let mut b = vec![0xFF, 0xD8];
        // APP1 with 6 bytes of payload.
        b.extend_from_slice(&[0xFF, 0xE1, 0x00, 0x08, 1, 2, 3, 4, 5, 6]);
        // SOF2 (progressive): len, precision, height, width.
        b.extend_from_slice(&[0xFF, 0xC2, 0x00, 0x11, 8]);
        b.extend_from_slice(&1080u16.to_be_bytes());
        b.extend_from_slice(&1920u16.to_be_bytes());
        b.extend_from_slice(&[0; 20]);
        assert_eq!(dims(b), (1920, 1080));
    }

    #[test]
    fn jpeg_dht_is_not_a_frame() {
        let mut b = vec![0xFF, 0xD8, 0xFF, 0xC4, 0x00, 0x04, 9, 9];
        b.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x11, 8]);
        b.extend_from_slice(&50u16.to_be_bytes());
        b.extend_from_slice(&70u16.to_be_bytes());
        b.extend_from_slice(&[0; 20]);
        assert_eq!(dims(b), (70, 50));
    }

    #[test]
    fn tiff_little_and_big_endian() {
        // II: IFD at 8, two entries: width LONG 5000, height SHORT 3000.
        let mut b = b"II*\0".to_vec();
        b.extend_from_slice(&8u32.to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&256u16.to_le_bytes());
        b.extend_from_slice(&4u16.to_le_bytes());
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&5000u32.to_le_bytes());
        b.extend_from_slice(&257u16.to_le_bytes());
        b.extend_from_slice(&3u16.to_le_bytes());
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(&3000u16.to_le_bytes());
        b.extend_from_slice(&[0, 0]);
        assert_eq!(dims(b), (5000, 3000));

        let mut b = b"MM\0*".to_vec();
        b.extend_from_slice(&8u32.to_be_bytes());
        b.extend_from_slice(&2u16.to_be_bytes());
        b.extend_from_slice(&256u16.to_be_bytes());
        b.extend_from_slice(&3u16.to_be_bytes());
        b.extend_from_slice(&1u32.to_be_bytes());
        b.extend_from_slice(&800u16.to_be_bytes());
        b.extend_from_slice(&[0, 0]);
        b.extend_from_slice(&257u16.to_be_bytes());
        b.extend_from_slice(&3u16.to_be_bytes());
        b.extend_from_slice(&1u32.to_be_bytes());
        b.extend_from_slice(&600u16.to_be_bytes());
        b.extend_from_slice(&[0, 0]);
        assert_eq!(dims(b), (800, 600));
    }

    #[test]
    fn webp_variants() {
        let riff = |chunk: &[u8], data: &[u8]| {
            let mut b = b"RIFF\0\0\0\0WEBP".to_vec();
            b.extend_from_slice(chunk);
            b.extend_from_slice(&[0; 4]);
            b.extend_from_slice(data);
            b.extend_from_slice(&[0; 16]);
            b
        };
        let mut vp8 = vec![0, 0, 0, 0x9d, 0x01, 0x2a];
        vp8.extend_from_slice(&400u16.to_le_bytes());
        vp8.extend_from_slice(&300u16.to_le_bytes());
        assert_eq!(dims(riff(b"VP8 ", &vp8)), (400, 300));

        let bits: u32 = (640 - 1) | ((480 - 1) << 14);
        let mut vp8l = vec![0x2f];
        vp8l.extend_from_slice(&bits.to_le_bytes());
        assert_eq!(dims(riff(b"VP8L", &vp8l)), (640, 480));

        let mut vp8x = vec![0; 4];
        vp8x.extend_from_slice(&[(1999 & 0xff) as u8, (1999 >> 8) as u8, 0]);
        vp8x.extend_from_slice(&[(999 & 0xff) as u8, (999 >> 8) as u8, 0]);
        assert_eq!(dims(riff(b"VP8X", &vp8x)), (2000, 1000));
    }

    #[test]
    fn names() {
        assert!(is_raster_name("C:\\foto\\Pianta.JPG"));
        assert!(is_raster_name("a.webp"));
        assert!(!is_raster_name("disegno.dwg"));
        assert!(!is_raster_name("senza_estensione"));
    }

    #[test]
    fn unknown_format_errors() {
        assert!(dims_from_reader(&mut Cursor::new(b"hello world, not an image".to_vec())).is_err());
    }
}
