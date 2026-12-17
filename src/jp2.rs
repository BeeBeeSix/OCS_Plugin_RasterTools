//! JPEG 2000 (`.jp2`) header reading — pixel size and georeferencing, no pixel
//! decoding, no dependencies.
//!
//! A JP2 file is a sequence of boxes (`LBox` u32 BE, `TBox` 4 chars, optional
//! 64-bit `XLBox` when `LBox == 1`, `LBox == 0` = to end of file). Georeferencing
//! lives in the header in one of two ways:
//!
//! * **GeoJP2** — a `uuid` box (`b14bf8bd-083d-4b43-a5ae-8cd7d5a6ce03`) whose
//!   payload is a small GeoTIFF; read with [`crate::geotiff::from_reader`];
//! * **GMLJP2** — GML in an `asoc` / `xml ` box: `gml:origin` (centre of the
//!   top-left pixel) and two `gml:offsetVector`s (column step, row step).
//!
//! The result is a [`World`], so everything downstream is shared with the
//! world-file and GeoTIFF paths.

use crate::world::World;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

pub const SIGNATURE: [u8; 12] = [0, 0, 0, 0x0c, b'j', b'P', b' ', b' ', 0x0d, 0x0a, 0x87, 0x0a];
const GEOJP2_UUID: [u8; 16] = [0xb1, 0x4b, 0xf8, 0xbd, 0x08, 0x3d, 0x4b, 0x43, 0xa5, 0xae, 0x8c, 0xd7, 0xd5, 0xa6, 0xce, 0x03];
/// Largest georeferencing box payload that is read into memory.
const MAX_META: u64 = 8 << 20;

/// A box header: type, offset of its payload, payload length (to EOF when unbounded).
struct BoxHead {
    ty: [u8; 4],
    data: u64,
    len: u64,
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

/// Boxes between `start` and `end`.
fn boxes<R: Read + Seek>(r: &mut R, start: u64, end: u64) -> io::Result<Vec<BoxHead>> {
    let mut out = Vec::new();
    let mut pos = start;
    while pos + 8 <= end && out.len() < 512 {
        r.seek(SeekFrom::Start(pos))?;
        let mut h = [0u8; 8];
        if r.read_exact(&mut h).is_err() {
            break;
        }
        let lbox = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as u64;
        let ty = [h[4], h[5], h[6], h[7]];
        let (hdr, total) = match lbox {
            0 => (8, end - pos),
            1 => {
                let mut x = [0u8; 8];
                r.read_exact(&mut x)?;
                (16, u64::from_be_bytes(x))
            }
            n => (8, n),
        };
        if total < hdr || pos + total > end {
            // damaged or truncated: keep what is readable up to the end
            if total >= hdr {
                out.push(BoxHead { ty, data: pos + hdr, len: end.saturating_sub(pos + hdr) });
            }
            break;
        }
        out.push(BoxHead { ty, data: pos + hdr, len: total - hdr });
        pos += total;
    }
    Ok(out)
}

fn file_len<R: Seek>(r: &mut R) -> io::Result<u64> {
    r.seek(SeekFrom::End(0))
}

pub fn is_jp2(head: &[u8]) -> bool {
    head.starts_with(&SIGNATURE)
}

/// `(width, height)` of the JP2 at `path`.
pub fn read_dims(path: &Path) -> io::Result<(u32, u32)> {
    dims_from_reader(&mut BufReader::new(File::open(path)?))
}

/// `(width, height)` from the `ihdr` box inside `jp2h`.
pub fn dims_from_reader<R: Read + Seek>(r: &mut R) -> io::Result<(u32, u32)> {
    let end = file_len(r)?;
    for b in boxes(r, 0, end)? {
        if &b.ty == b"jp2h" {
            for c in boxes(r, b.data, b.data + b.len)? {
                if &c.ty == b"ihdr" && c.len >= 8 {
                    r.seek(SeekFrom::Start(c.data))?;
                    let mut d = [0u8; 8];
                    r.read_exact(&mut d)?;
                    let h = u32::from_be_bytes([d[0], d[1], d[2], d[3]]);
                    let w = u32::from_be_bytes([d[4], d[5], d[6], d[7]]);
                    return Ok((w, h));
                }
            }
        }
    }
    Err(bad("JP2 without an image header (ihdr)"))
}

/// Width/height of a raw JPEG 2000 codestream (`FF4F FF51 …`, the SIZ marker).
pub fn codestream_dims(head: &[u8]) -> Option<(u32, u32)> {
    if head.len() < 24 || head[0..4] != [0xff, 0x4f, 0xff, 0x51] {
        return None;
    }
    let be = |i: usize| u32::from_be_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]);
    let (x, y, xo, yo) = (be(8), be(12), be(16), be(20));
    Some((x.checked_sub(xo)?, y.checked_sub(yo)?))
}

fn read_box<R: Read + Seek>(r: &mut R, b: &BoxHead, skip: u64) -> io::Result<Vec<u8>> {
    let len = b.len.saturating_sub(skip);
    if len > MAX_META {
        return Err(bad("metadata box too large"));
    }
    r.seek(SeekFrom::Start(b.data + skip))?;
    let mut v = vec![0u8; len as usize];
    r.read_exact(&mut v)?;
    Ok(v)
}

/// Georeference of the JP2 at `path`: `Ok(None)` when it has none.
pub fn read(path: &Path) -> Result<Option<World>, String> {
    let f = File::open(path).map_err(|e| e.to_string())?;
    from_reader(&mut BufReader::new(f))
}

pub fn from_reader<R: Read + Seek>(r: &mut R) -> Result<Option<World>, String> {
    let io = |e: io::Error| e.to_string();
    let end = file_len(r).map_err(io)?;
    let mut sig = [0u8; 12];
    r.seek(SeekFrom::Start(0)).map_err(io)?;
    if r.read_exact(&mut sig).is_err() || !is_jp2(&sig) {
        return Ok(None);
    }
    let all = boxes(r, 0, end).map_err(io)?;
    let mut err = None;
    // 1. GeoJP2
    for b in all.iter().filter(|b| &b.ty == b"uuid" && b.len > 16) {
        let d = read_box(r, b, 0).map_err(io)?;
        if d[..16] == GEOJP2_UUID {
            match crate::geotiff::from_reader(&mut io::Cursor::new(&d[16..])) {
                Ok(Some(w)) => return Ok(Some(w)),
                Ok(None) => {}
                Err(e) => err = Some(format!("GeoJP2: {e}")),
            }
        }
    }
    // 2. GMLJP2 (v1 `asoc` tree, or a bare `xml ` box)
    for b in all.iter().filter(|b| &b.ty == b"asoc" || &b.ty == b"xml ") {
        if b.len > MAX_META {
            continue;
        }
        let d = read_box(r, b, 0).map_err(io)?;
        let text = String::from_utf8_lossy(&d);
        if !text.contains("offsetVector") {
            continue;
        }
        match parse_gml(&text) {
            Ok(Some(w)) => return Ok(Some(w)),
            Ok(None) => {}
            Err(e) => err = Some(format!("GMLJP2: {e}")),
        }
    }
    match err {
        Some(e) => Err(e),
        None => Ok(None),
    }
}

/// Text of the first element whose local name is `local` (any prefix), plus
/// the position just after it.
fn element<'a>(s: &'a str, local: &str, from: usize) -> Option<(&'a str, usize)> {
    let mut i = from;
    while let Some(p) = s[i..].find('<') {
        let at = i + p + 1;
        let rest = &s[at..];
        let name_end = rest.find(|c: char| c.is_whitespace() || c == '>' || c == '/').unwrap_or(rest.len());
        let name = &rest[..name_end];
        if name == local || name.rsplit_once(':').is_some_and(|(_, l)| l == local) {
            let open_end = at + rest.find('>')?;
            if s[..open_end].ends_with('/') {
                return Some(("", open_end + 1));
            }
            let body = open_end + 1;
            let close = s[body..].find(&format!("</{name}>"))? + body;
            return Some((&s[body..close], close));
        }
        i = at;
    }
    None
}

fn numbers(t: &str) -> Vec<f64> {
    t.split(|c: char| c.is_whitespace() || c == ',').filter(|x| !x.is_empty()).filter_map(|x| x.parse().ok()).collect()
}

/// `gml:origin` (centre of the top-left pixel) + two `gml:offsetVector`s.
fn parse_gml(s: &str) -> Result<Option<World>, String> {
    let Some((origin, _)) = element(s, "origin", 0) else { return Ok(None) };
    let Some((pos, _)) = element(origin, "pos", 0).or_else(|| element(origin, "coordinates", 0)) else {
        return Ok(None);
    };
    let o = numbers(pos);
    let Some((v1, after)) = element(s, "offsetVector", 0) else { return Ok(None) };
    let Some((v2, _)) = element(s, "offsetVector", after) else { return Ok(None) };
    let (v1, v2) = (numbers(v1), numbers(v2));
    if o.len() < 2 || v1.len() < 2 || v2.len() < 2 {
        return Err("origin / offsetVector not readable".into());
    }
    // v1 = one pixel along the row (column step), v2 = one pixel down (row step)
    let w = World { a: v1[0], d: v1[1], b: v2[0], e: v2[1], c: o[0], f: o[1] };
    if ![w.a, w.b, w.c, w.d, w.e, w.f].iter().all(|v| v.is_finite()) || w.a * w.e - w.b * w.d == 0.0 {
        return Err("the transform is degenerate".into());
    }
    Ok(Some(w))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn bx(ty: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut v = ((data.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(ty);
        v.extend_from_slice(data);
        v
    }

    fn ihdr(w: u32, h: u32) -> Vec<u8> {
        let mut d = h.to_be_bytes().to_vec();
        d.extend_from_slice(&w.to_be_bytes());
        d.extend_from_slice(&[0, 3, 7, 7, 0, 0]);
        bx(b"jp2h", &bx(b"ihdr", &d))
    }

    fn head(w: u32, h: u32) -> Vec<u8> {
        let mut v = SIGNATURE.to_vec();
        v.extend(bx(b"ftyp", b"jp2 \0\0\0\0jp2 "));
        v.extend(ihdr(w, h));
        v
    }

    /// Little-endian one-IFD TIFF: PixelScale + one Tiepoint.
    fn geotiff(sx: f64, sy: f64, x: f64, y: f64) -> Vec<u8> {
        let d = |v: &[f64]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
        let mut out = b"II*\0".to_vec();
        out.extend(8u32.to_le_bytes());
        out.extend(2u16.to_le_bytes());
        let data0 = 8 + 2 + 24 + 4;
        for (tag, cnt, off) in [(33550u16, 3u32, data0), (33922, 6, data0 + 24)] {
            out.extend(tag.to_le_bytes());
            out.extend(12u16.to_le_bytes());
            out.extend(cnt.to_le_bytes());
            out.extend((off as u32).to_le_bytes());
        }
        out.extend(0u32.to_le_bytes());
        out.extend(d(&[sx, sy, 0.0]));
        out.extend(d(&[0.0, 0.0, 0.0, x, y, 0.0]));
        out
    }

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn dims_from_ihdr() {
        assert_eq!(dims_from_reader(&mut Cursor::new(head(5120, 3840))).unwrap(), (5120, 3840));
        assert!(dims_from_reader(&mut Cursor::new(SIGNATURE.to_vec())).is_err());
    }

    #[test]
    fn raw_codestream_dims() {
        let mut c = vec![0xff, 0x4f, 0xff, 0x51, 0, 41, 0, 0];
        c.extend(1000u32.to_be_bytes());
        c.extend(800u32.to_be_bytes());
        c.extend(0u32.to_be_bytes());
        c.extend(0u32.to_be_bytes());
        assert_eq!(codestream_dims(&c), Some((1000, 800)));
    }

    #[test]
    fn geojp2_pixel_is_area() {
        let mut f = head(100, 100);
        let mut u = GEOJP2_UUID.to_vec();
        u.extend(geotiff(0.1, 0.1, 636598.1672, 4269610.9415));
        f.extend(bx(b"uuid", &u));
        f.extend(bx(b"jp2c", &[0xff, 0x4f]));
        let w = from_reader(&mut Cursor::new(f)).unwrap().unwrap();
        // same corner as the .pgw / GeoTIFF samples
        assert!(close(w.c, 636598.2172) && close(w.f, 4269610.8915), "{w:?}");
        assert!(close(w.a, 0.1) && close(w.e, -0.1));
    }

    #[test]
    fn gmljp2_origin_and_offsets() {
        let gml = r#"<gml:FeatureCollection xmlns:gml="http://www.opengis.net/gml"><gml:RectifiedGrid dimension="2">
            <gml:origin><gml:Point srsName="urn:ogc:def:crs:EPSG::32633"><gml:pos>300005 5000035</gml:pos></gml:Point></gml:origin>
            <gml:offsetVector>10 0</gml:offsetVector><gml:offsetVector>0 -10</gml:offsetVector>
            </gml:RectifiedGrid></gml:FeatureCollection>"#;
        let mut f = head(100, 100);
        f.extend(bx(b"asoc", &bx(b"xml ", gml.as_bytes())));
        let w = from_reader(&mut Cursor::new(f)).unwrap().unwrap();
        assert_eq!((w.a, w.d, w.b, w.e, w.c, w.f), (10.0, 0.0, 0.0, -10.0, 300005.0, 5000035.0));
        let p = w.placement(100, 100);
        assert!(close(p.ins[0], 300000.0) && close(p.ins[1], 5000040.0 - 1000.0));
    }

    #[test]
    fn no_georeference_and_non_jp2() {
        assert_eq!(from_reader(&mut Cursor::new(head(10, 10))).unwrap(), None);
        assert_eq!(from_reader(&mut Cursor::new(b"\x89PNG....".to_vec())).unwrap(), None);
    }
}
