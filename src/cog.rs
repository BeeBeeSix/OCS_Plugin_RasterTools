//! Cloud-Optimized GeoTIFF (COG) reader for `RT_OSM`.
//!
//! A COG is a tiled GeoTIFF with overviews; only the tiles that cover the
//! wanted area are fetched (HTTP `Range` requests, or a local file), decoded
//! and resampled into the drawing's CRS. Used for LINZ aerial imagery
//! (NZTM2000, EPSG:2193, WebP-compressed) but not tied to it.
//!
//! Supported: classic TIFF and BigTIFF, either byte order; tiled images with
//! 8-bit samples (gray, gray+alpha, RGB, RGBA); compression none, LZW,
//! Deflate (+ horizontal predictor), JPEG (with or without `JPEGTables`) and
//! WebP; axis-aligned GeoTIFF georeferencing (tie point + pixel scale, or a
//! model transformation) in an EPSG-coded projected or geographic CRS.
//! Not supported (a clear error is returned): strips, 16-bit/float samples,
//! palette, planar-separate, ZSTD/LZMA, rotated rasters.
//!
//! The area is warped on a coarse grid like the tile mosaic of [`crate::osm`]
//! (every [`STEP`] output pixels, bilinear in between).

use crate::rangeio::RangeSource;
use image::ImageFormat;
use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const STEP: u32 = 16;

// TIFF tags
const T_SUBFILE: u16 = 254;
const T_WIDTH: u16 = 256;
const T_HEIGHT: u16 = 257;
const T_BITS: u16 = 258;
const T_COMPRESSION: u16 = 259;
const T_PHOTOMETRIC: u16 = 262;
const T_SPP: u16 = 277;
const T_PLANAR: u16 = 284;
const T_PREDICTOR: u16 = 317;
const T_TILE_W: u16 = 322;
const T_TILE_H: u16 = 323;
const T_TILE_OFFSETS: u16 = 324;
const T_TILE_COUNTS: u16 = 325;
const T_EXTRA: u16 = 338;
const T_SAMPLE_FORMAT: u16 = 339;
const T_JPEG_TABLES: u16 = 347;
const T_PIXEL_SCALE: u16 = 33550;
const T_TIEPOINT: u16 = 33922;
const T_TRANSFORM: u16 = 34264;
const T_GEOKEYS: u16 = 34735;
const T_NODATA: u16 = 42113;

#[derive(Debug, Clone)]
enum Val {
    Ints(Vec<u64>),
    Floats(Vec<f64>),
    Text(String),
    Bytes(Vec<u8>),
}

#[derive(Debug, Clone)]
pub struct Ifd {
    pub width: u32,
    pub height: u32,
    pub tile_w: u32,
    pub tile_h: u32,
    pub compression: u16,
    pub photometric: u16,
    pub spp: u16,
    pub predictor: u16,
    pub extra: Vec<u64>,
    pub offsets: Vec<u64>,
    pub counts: Vec<u64>,
    pub jpeg_tables: Option<Vec<u8>>,
    pub subfile: u64,
}

impl Ifd {
    pub fn tiles_across(&self) -> u32 {
        self.width.div_ceil(self.tile_w)
    }
    pub fn tiles_down(&self) -> u32 {
        self.height.div_ceil(self.tile_h)
    }
}

#[derive(Debug, Clone)]
pub struct GeoInfo {
    pub epsg: Option<u16>,
    /// Top-left corner of the pixel grid (CRS units).
    pub origin: [f64; 2],
    /// Pixel size at full resolution (CRS units, both positive).
    pub scale: [f64; 2],
    pub nodata: Option<f64>,
}

pub struct Cog {
    src: Arc<dyn RangeSource>,
    /// Full resolution first, then overviews from large to small.
    pub ifds: Vec<Ifd>,
    pub geo: GeoInfo,
    le: bool,
    big: bool,
}

// ── Opening ─────────────────────────────────────────────────────────────────

struct Rd {
    le: bool,
}

impl Rd {
    fn u16(&self, b: &[u8]) -> u16 {
        let a = [b[0], b[1]];
        if self.le { u16::from_le_bytes(a) } else { u16::from_be_bytes(a) }
    }
    fn u32(&self, b: &[u8]) -> u32 {
        let a = [b[0], b[1], b[2], b[3]];
        if self.le { u32::from_le_bytes(a) } else { u32::from_be_bytes(a) }
    }
    fn u64(&self, b: &[u8]) -> u64 {
        let a = [b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]];
        if self.le { u64::from_le_bytes(a) } else { u64::from_be_bytes(a) }
    }
    fn f32(&self, b: &[u8]) -> f32 {
        f32::from_bits(self.u32(b))
    }
    fn f64(&self, b: &[u8]) -> f64 {
        f64::from_bits(self.u64(b))
    }
}

fn type_size(t: u16) -> Option<usize> {
    Some(match t {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 | 11 => 4,
        5 | 10 | 12 | 16 | 17 | 18 => 8,
        _ => return None,
    })
}

impl Cog {
    /// Read the TIFF structure (headers and IFDs only) of a COG.
    pub fn open(src: Arc<dyn RangeSource>) -> Result<Cog, String> {
        let total = src.len()?;
        let head = src.read_at(0, 16.min(total as usize))?;
        if head.len() < 8 {
            return Err(format!("{}: too small to be a TIFF", src.name()));
        }
        let le = match &head[0..2] {
            b"II" => true,
            b"MM" => false,
            _ => return Err(format!("{}: not a TIFF file (no II/MM byte-order mark)", src.name())),
        };
        let rd = Rd { le };
        let big = match rd.u16(&head[2..4]) {
            42 => false,
            43 => true,
            m => return Err(format!("{}: not a TIFF file (magic {m})", src.name())),
        };
        let mut next = if big {
            if head.len() < 16 {
                return Err("truncated BigTIFF header".into());
            }
            rd.u64(&head[8..16])
        } else {
            u64::from(rd.u32(&head[4..8]))
        };
        let mut raw: Vec<HashMap<u16, Val>> = Vec::new();
        while next != 0 && raw.len() < 32 {
            let (tags, nx) = read_ifd(&*src, &rd, big, next, total)?;
            raw.push(tags);
            next = nx;
        }
        if raw.is_empty() {
            return Err(format!("{}: no image directory found", src.name()));
        }
        let geo = geo_info(&raw[0]).map_err(|e| format!("{}: {e}", src.name()))?;
        let mut ifds = Vec::new();
        for (i, t) in raw.iter().enumerate() {
            let ifd = to_ifd(t).map_err(|e| format!("{} (image {i}): {e}", src.name()))?;
            if ifd.subfile & 4 != 0 {
                continue; // transparency mask
            }
            ifds.push(ifd);
        }
        let full = ifds.first().ok_or("no image in the file")?.clone();
        ifds.retain(|i| i.subfile & 4 == 0 && i.spp == full.spp);
        let mut over: Vec<Ifd> = ifds.split_off(1);
        over.retain(|i| i.width < full.width);
        over.sort_by_key(|i| std::cmp::Reverse(i.width));
        ifds.extend(over);
        Ok(Cog { src, ifds, geo, le, big })
    }

    pub fn name(&self) -> String {
        self.src.name()
    }

    pub fn is_big(&self) -> bool {
        self.big
    }

    pub fn is_le(&self) -> bool {
        self.le
    }

    /// Pixel size (CRS units) of IFD `i`.
    pub fn level_res(&self, i: usize) -> [f64; 2] {
        let full = &self.ifds[0];
        let l = &self.ifds[i];
        [self.geo.scale[0] * f64::from(full.width) / f64::from(l.width), self.geo.scale[1] * f64::from(full.height) / f64::from(l.height)]
    }

    /// Extent `[min x, min y, max x, max y]` in the file's CRS.
    pub fn extent(&self) -> [f64; 4] {
        let f = &self.ifds[0];
        let (w, h) = (f64::from(f.width) * self.geo.scale[0], f64::from(f.height) * self.geo.scale[1]);
        [self.geo.origin[0], self.geo.origin[1] - h, self.geo.origin[0] + w, self.geo.origin[1]]
    }
}

fn read_ifd(src: &dyn RangeSource, rd: &Rd, big: bool, offset: u64, total: u64) -> Result<(HashMap<u16, Val>, u64), String> {
    let (count, entry_len, inline) = if big {
        let h = src.read_at(offset, 8)?;
        (rd.u64(&h), 20usize, 8usize)
    } else {
        let h = src.read_at(offset, 2)?;
        (u64::from(rd.u16(&h)), 12usize, 4usize)
    };
    if count == 0 || count > 4096 {
        return Err(format!("implausible number of TIFF tags ({count})"));
    }
    let hdr = if big { 8 } else { 2 };
    let body = src.read_at(offset + hdr as u64, count as usize * entry_len + if big { 8 } else { 4 })?;
    let mut tags = HashMap::new();
    for i in 0..count as usize {
        let e = &body[i * entry_len..(i + 1) * entry_len];
        let tag = rd.u16(&e[0..2]);
        let typ = rd.u16(&e[2..4]);
        let (n, field) = if big { (rd.u64(&e[4..12]), &e[12..20]) } else { (u64::from(rd.u32(&e[4..8])), &e[8..12]) };
        let Some(sz) = type_size(typ) else { continue };
        let bytes = (n as usize).checked_mul(sz).filter(|b| *b <= 256 * 1024 * 1024).ok_or("a TIFF tag is too large")?;
        let data = if bytes <= inline {
            field[..bytes].to_vec()
        } else {
            let off = if big { rd.u64(field) } else { u64::from(rd.u32(field)) };
            if off.saturating_add(bytes as u64) > total {
                return Err(format!("TIFF tag {tag} points past the end of the file"));
            }
            src.read_at(off, bytes)?
        };
        let n = n as usize;
        let val = match typ {
            1 | 6 | 7 => Val::Bytes(data),
            2 => Val::Text(String::from_utf8_lossy(&data).trim_end_matches('\0').to_string()),
            3 => Val::Ints((0..n).map(|k| u64::from(rd.u16(&data[k * 2..]))).collect()),
            4 => Val::Ints((0..n).map(|k| u64::from(rd.u32(&data[k * 4..]))).collect()),
            16 | 18 => Val::Ints((0..n).map(|k| rd.u64(&data[k * 8..])).collect()),
            8 => Val::Ints((0..n).map(|k| rd.u16(&data[k * 2..]) as i16 as i64 as u64).collect()),
            9 => Val::Ints((0..n).map(|k| rd.u32(&data[k * 4..]) as i32 as i64 as u64).collect()),
            17 => Val::Ints((0..n).map(|k| rd.u64(&data[k * 8..])).collect()),
            5 => Val::Floats((0..n).map(|k| f64::from(rd.u32(&data[k * 8..])) / f64::from(rd.u32(&data[k * 8 + 4..])).max(1.0)).collect()),
            10 => Val::Floats((0..n).map(|k| f64::from(rd.u32(&data[k * 8..]) as i32) / f64::from(rd.u32(&data[k * 8 + 4..]) as i32).max(1.0)).collect()),
            11 => Val::Floats((0..n).map(|k| f64::from(rd.f32(&data[k * 4..]))).collect()),
            12 => Val::Floats((0..n).map(|k| rd.f64(&data[k * 8..])).collect()),
            _ => continue,
        };
        tags.insert(tag, val);
    }
    let nx = &body[count as usize * entry_len..];
    let next = if big { rd.u64(nx) } else { u64::from(rd.u32(nx)) };
    Ok((tags, next))
}

fn ints<'a>(t: &'a HashMap<u16, Val>, k: u16) -> Option<&'a [u64]> {
    match t.get(&k) {
        Some(Val::Ints(v)) => Some(v),
        _ => None,
    }
}

fn int1(t: &HashMap<u16, Val>, k: u16) -> Option<u64> {
    ints(t, k).and_then(|v| v.first().copied())
}

fn floats<'a>(t: &'a HashMap<u16, Val>, k: u16) -> Option<&'a [f64]> {
    match t.get(&k) {
        Some(Val::Floats(v)) => Some(v),
        _ => None,
    }
}

fn to_ifd(t: &HashMap<u16, Val>) -> Result<Ifd, String> {
    let need = |k: u16, what: &str| int1(t, k).ok_or_else(|| format!("missing {what}"));
    let (width, height) = (need(T_WIDTH, "ImageWidth")? as u32, need(T_HEIGHT, "ImageLength")? as u32);
    let (Some(tile_w), Some(tile_h)) = (int1(t, T_TILE_W), int1(t, T_TILE_H)) else {
        return Err("the image is stored in strips, not tiles - this is not a Cloud-Optimized GeoTIFF (create one with `gdal_translate -of COG`)".into());
    };
    let spp = int1(t, T_SPP).unwrap_or(1) as u16;
    if let Some(bits) = ints(t, T_BITS) {
        if bits.iter().any(|b| *b != 8) {
            return Err(format!("{}-bit samples are not supported (8-bit only)", bits[0]));
        }
    }
    if let Some(sf) = ints(t, T_SAMPLE_FORMAT) {
        if sf.iter().any(|f| *f != 1) {
            return Err("floating-point / signed samples are not supported".into());
        }
    }
    if int1(t, T_PLANAR).unwrap_or(1) != 1 {
        return Err("separate-plane (planar) TIFFs are not supported".into());
    }
    let compression = int1(t, T_COMPRESSION).unwrap_or(1) as u16;
    let photometric = int1(t, T_PHOTOMETRIC).unwrap_or(1) as u16;
    if photometric == 3 {
        return Err("palette (indexed colour) TIFFs are not supported".into());
    }
    let offsets = ints(t, T_TILE_OFFSETS).ok_or("missing TileOffsets")?.to_vec();
    let counts = ints(t, T_TILE_COUNTS).ok_or("missing TileByteCounts")?.to_vec();
    let want = (width.div_ceil(tile_w as u32) as usize) * (height.div_ceil(tile_h as u32) as usize);
    if offsets.len() < want || counts.len() < want {
        return Err(format!("the tile table has {} entries, {want} expected", offsets.len()));
    }
    let jpeg_tables = match t.get(&T_JPEG_TABLES) {
        Some(Val::Bytes(b)) => Some(b.clone()),
        _ => None,
    };
    Ok(Ifd {
        width,
        height,
        tile_w: tile_w as u32,
        tile_h: tile_h as u32,
        compression,
        photometric,
        spp,
        predictor: int1(t, T_PREDICTOR).unwrap_or(1) as u16,
        extra: ints(t, T_EXTRA).map(<[u64]>::to_vec).unwrap_or_default(),
        offsets,
        counts,
        jpeg_tables,
        subfile: int1(t, T_SUBFILE).unwrap_or(0),
    })
}

fn geo_info(t: &HashMap<u16, Val>) -> Result<GeoInfo, String> {
    // GeoKeyDirectory: header (version, revision, minor, count) then 4 shorts per key
    let mut epsg = None;
    let mut point_pixels = false;
    if let Some(k) = ints(t, T_GEOKEYS) {
        let n = k.get(3).copied().unwrap_or(0) as usize;
        for i in 0..n {
            let Some(e) = k.get(4 + i * 4..8 + i * 4) else { break };
            let (id, loc, val) = (e[0], e[1], e[3]);
            if loc != 0 {
                continue;
            }
            match id {
                3072 if val != 32767 && val != 0 => epsg = Some(val as u16), // ProjectedCSType
                2048 if epsg.is_none() && val != 32767 && val != 0 => epsg = Some(val as u16), // GeographicType
                1025 => point_pixels = val == 2, // GTRasterType: 2 = PixelIsPoint
                _ => {}
            }
        }
    }
    let (origin, scale) = if let Some(m) = floats(t, T_TRANSFORM).filter(|m| m.len() >= 16) {
        if m[1].abs() > 1e-12 || m[4].abs() > 1e-12 {
            return Err("rotated / sheared rasters are not supported".into());
        }
        ([m[3], m[7]], [m[0].abs(), m[5].abs()])
    } else if let (Some(s), Some(tp)) = (floats(t, T_PIXEL_SCALE), floats(t, T_TIEPOINT)) {
        if s.len() < 2 || tp.len() < 6 {
            return Err("incomplete GeoTIFF tie point / pixel scale".into());
        }
        // tie point (i, j) -> (x, y): the grid origin is (x - i*sx, y + j*sy)
        ([tp[3] - tp[0] * s[0], tp[4] + tp[1] * s[1]], [s[0], s[1]])
    } else {
        return Err("the file has no GeoTIFF georeferencing (no tie point / pixel scale)".into());
    };
    let origin = if point_pixels { [origin[0] - scale[0] / 2.0, origin[1] + scale[1] / 2.0] } else { origin };
    if !(scale[0] > 0.0 && scale[1] > 0.0) {
        return Err("invalid pixel size".into());
    }
    let nodata = match t.get(&T_NODATA) {
        Some(Val::Text(s)) => s.trim().parse::<f64>().ok(),
        _ => None,
    };
    Ok(GeoInfo { epsg, origin, scale, nodata })
}

// ── Tile decoding ───────────────────────────────────────────────────────────

fn jpeg_stream(tile: &[u8], tables: Option<&[u8]>) -> Vec<u8> {
    match tables {
        Some(t) if t.len() > 4 && tile.len() > 2 && tile[0] == 0xFF && tile[1] == 0xD8 => {
            let t = &t[..t.len() - if t[t.len() - 2] == 0xFF && t[t.len() - 1] == 0xD9 { 2 } else { 0 }];
            let mut v = Vec::with_capacity(t.len() + tile.len());
            v.extend_from_slice(t); // SOI + tables
            v.extend_from_slice(&tile[2..]); // tile without its SOI
            v
        }
        _ => tile.to_vec(),
    }
}

impl Cog {
    /// Tile `(tx, ty)` of IFD `level` as RGBA (`tile_w × tile_h`).
    pub fn read_tile(&self, level: usize, tx: u32, ty: u32) -> Result<Vec<u8>, String> {
        let ifd = &self.ifds[level];
        let idx = (ty * ifd.tiles_across() + tx) as usize;
        let (off, cnt) = (ifd.offsets[idx], ifd.counts[idx]);
        let (tw, th) = (ifd.tile_w as usize, ifd.tile_h as usize);
        if cnt == 0 {
            return Ok(vec![0u8; tw * th * 4]); // sparse tile: empty
        }
        let raw = self.src.read_at(off, cnt as usize)?;
        let spp = ifd.spp as usize;
        let mut rgba = match ifd.compression {
            7 => {
                let stream = jpeg_stream(&raw, ifd.jpeg_tables.as_deref());
                let img = image::load_from_memory_with_format(&stream, ImageFormat::Jpeg).map_err(|e| format!("JPEG tile: {e}"))?;
                fit(img.to_rgba8().into_raw(), img.width() as usize, img.height() as usize, tw, th)
            }
            50001 => {
                let img = image::load_from_memory_with_format(&raw, ImageFormat::WebP).map_err(|e| format!("WebP tile: {e}"))?;
                fit(img.to_rgba8().into_raw(), img.width() as usize, img.height() as usize, tw, th)
            }
            1 | 5 | 8 | 32946 => {
                let mut data = match ifd.compression {
                    1 => raw,
                    5 => weezl::decode::Decoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8)
                        .decode(&raw)
                        .map_err(|e| format!("LZW tile: {e}"))?,
                    _ => {
                        let mut out = Vec::with_capacity(tw * th * spp);
                        flate2::read::ZlibDecoder::new(&raw[..]).read_to_end(&mut out).map_err(|e| format!("Deflate tile: {e}"))?;
                        out
                    }
                };
                data.resize(tw * th * spp, 0);
                match ifd.predictor {
                    1 => {}
                    2 => {
                        for row in data.chunks_exact_mut(tw * spp) {
                            for x in spp..row.len() {
                                row[x] = row[x].wrapping_add(row[x - spp]);
                            }
                        }
                    }
                    p => return Err(format!("TIFF predictor {p} is not supported")),
                }
                samples_to_rgba(&data, tw * th, spp, ifd.photometric, &ifd.extra)?
            }
            c => return Err(format!("TIFF compression {c} is not supported (supported: none, LZW, Deflate, JPEG, WebP)")),
        };
        if let Some(nd) = self.geo.nodata {
            apply_nodata(&mut rgba, nd, spp);
        }
        Ok(rgba)
    }
}

/// Copy a decoded `w × h` RGBA image into a `tw × th` tile buffer (pads or crops).
fn fit(src: Vec<u8>, w: usize, h: usize, tw: usize, th: usize) -> Vec<u8> {
    if w == tw && h == th {
        return src;
    }
    let mut out = vec![0u8; tw * th * 4];
    for y in 0..h.min(th) {
        let n = w.min(tw) * 4;
        out[y * tw * 4..y * tw * 4 + n].copy_from_slice(&src[y * w * 4..y * w * 4 + n]);
    }
    out
}

fn samples_to_rgba(data: &[u8], npx: usize, spp: usize, photometric: u16, extra: &[u64]) -> Result<Vec<u8>, String> {
    let mut out = vec![255u8; npx * 4];
    let has_alpha = !extra.is_empty() && matches!(extra[0], 1 | 2);
    match spp {
        1 | 2 => {
            for i in 0..npx {
                let mut g = data[i * spp];
                if photometric == 0 {
                    g = 255 - g;
                }
                out[i * 4..i * 4 + 3].fill(g);
                if spp == 2 {
                    out[i * 4 + 3] = data[i * 2 + 1];
                }
            }
        }
        3 | 4 => {
            if photometric != 2 {
                return Err(format!("photometric interpretation {photometric} with {spp} samples is not supported (RGB expected)"));
            }
            for i in 0..npx {
                out[i * 4..i * 4 + 3].copy_from_slice(&data[i * spp..i * spp + 3]);
                if spp == 4 && has_alpha {
                    out[i * 4 + 3] = data[i * 4 + 3];
                }
            }
        }
        n => return Err(format!("{n} samples per pixel is not supported")),
    }
    Ok(out)
}

/// Pixels equal to the nodata value in every colour sample become transparent.
fn apply_nodata(rgba: &mut [u8], nodata: f64, spp: usize) {
    if !(0.0..=255.0).contains(&nodata) || nodata.fract() != 0.0 || spp == 4 || spp == 2 {
        return;
    }
    let nd = nodata as u8;
    for p in rgba.chunks_exact_mut(4) {
        if p[0] == nd && p[1] == nd && p[2] == nd {
            p[3] = 0;
        }
    }
}

// ── CRS bridge ──────────────────────────────────────────────────────────────

/// Coordinate conversion between the drawing CRS (`a`) and the file's CRS (`b`).
pub struct Warp {
    a: proj4rs::Proj,
    b: proj4rs::Proj,
    same: bool,
}

fn tf(from: &proj4rs::Proj, to: &proj4rs::Proj, x: f64, y: f64) -> Option<(f64, f64)> {
    let mut p = if from.is_latlong() { (x.to_radians(), y.to_radians(), 0.0) } else { (x, y, 0.0) };
    proj4rs::transform::transform(from, to, &mut p).ok()?;
    let (ox, oy) = if to.is_latlong() { (p.0.to_degrees(), p.1.to_degrees()) } else { (p.0, p.1) };
    (ox.is_finite() && oy.is_finite()).then_some((ox, oy))
}

impl Warp {
    pub fn new(drawing_epsg: u16, file_epsg: u16) -> Result<Warp, String> {
        let get = |c: u16| proj4rs::Proj::from_epsg_code(c).map_err(|_| format!("EPSG:{c} is not in the projection table"));
        Ok(Warp { a: get(drawing_epsg)?, b: get(file_epsg)?, same: drawing_epsg == file_epsg })
    }
    /// Drawing CRS → file CRS.
    pub fn fwd(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        if self.same { Some((x, y)) } else { tf(&self.a, &self.b, x, y) }
    }
    /// File CRS → drawing CRS.
    pub fn inv(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        if self.same { Some((x, y)) } else { tf(&self.b, &self.a, x, y) }
    }
}

// ── Planning and painting ───────────────────────────────────────────────────

/// The output raster: north-up in the drawing CRS.
#[derive(Debug, Clone)]
pub struct Target {
    pub e0: f64,
    pub n_top: f64,
    pub pixel: f64,
    pub width: u32,
    pub height: u32,
}

/// Size the output raster for the area `[e0, n0, e1, n1]` (drawing CRS).
/// `pixel` = wanted CRS units per pixel (`None` = the file's own resolution).
pub fn plan_target(cog: &Cog, warp: &Warp, bbox: [f64; 4], pixel: Option<f64>, max_px: u32, notes: &mut Vec<String>) -> Result<Target, String> {
    let (de, dn) = (bbox[2] - bbox[0], bbox[3] - bbox[1]);
    if !(de.is_finite() && dn.is_finite() && de > 0.0 && dn > 0.0) {
        return Err("the rectangle has no area".into());
    }
    // the file's pixel size expressed in drawing units, measured at the centre of the area
    let (ce, cn) = ((bbox[0] + bbox[2]) / 2.0, (bbox[1] + bbox[3]) / 2.0);
    let (fx, fy) = warp.fwd(ce, cn).ok_or("the area is outside the valid range of the file's CRS")?;
    let native = match (warp.inv(fx, fy), warp.inv(fx + cog.geo.scale[0], fy)) {
        (Some(a), Some(b)) => (b.0 - a.0).hypot(b.1 - a.1),
        _ => cog.geo.scale[0],
    };
    let mut px = pixel.filter(|p| *p > 0.0).map_or(native, |p| p.max(native));
    let side_cap = de.max(dn) / f64::from(max_px.max(64));
    if px < side_cap {
        notes.push(format!("pixel size raised to {side_cap:.3} to stay within {max_px} px"));
        px = side_cap;
    }
    Ok(Target { e0: bbox[0], n_top: bbox[3], pixel: px, width: (de / px).ceil().max(1.0) as u32, height: (dn / px).ceil().max(1.0) as u32 })
}

#[derive(Debug, Default, Clone)]
pub struct Stats {
    /// Tiles fetched / failed, and the overview level used (0 = full resolution).
    pub tiles: u32,
    pub failed: u32,
    pub level: usize,
    pub first_error: Option<String>,
    pub notes: Vec<String>,
}

/// Source-pixel position (at `level`) of every STEP-th output pixel corner.
fn nodes(cog: &Cog, warp: &Warp, t: &Target, level: usize) -> (Vec<(f64, f64)>, usize, usize) {
    let (ncx, ncy) = (t.width.div_ceil(STEP) as usize, t.height.div_ceil(STEP) as usize);
    let res = cog.level_res(level);
    let mut v = vec![(f64::NAN, f64::NAN); (ncx + 1) * (ncy + 1)];
    for gy in 0..=ncy {
        for gx in 0..=ncx {
            let e = t.e0 + (gx as f64) * f64::from(STEP) * t.pixel;
            let n = t.n_top - (gy as f64) * f64::from(STEP) * t.pixel;
            if let Some((x, y)) = warp.fwd(e, n) {
                v[gy * (ncx + 1) + gx] = ((x - cog.geo.origin[0]) / res[0], (cog.geo.origin[1] - y) / res[1]);
            }
        }
    }
    (v, ncx, ncy)
}

/// Tile range `(tx0, ty0, tx1, ty1)` covering the source positions of `nodes`, `None` when the area misses the image.
fn tile_window(cog: &Cog, level: usize, nodes: &[(f64, f64)]) -> Option<(u32, u32, u32, u32)> {
    let ifd = &cog.ifds[level];
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for (x, y) in nodes.iter().filter(|(x, y)| x.is_finite() && y.is_finite()) {
        x0 = x0.min(*x);
        x1 = x1.max(*x);
        y0 = y0.min(*y);
        y1 = y1.max(*y);
    }
    if x0 > x1 {
        return None;
    }
    let (x0, y0, x1, y1) = (x0 - 2.0, y0 - 2.0, x1 + 2.0, y1 + 2.0);
    if x1 < 0.0 || y1 < 0.0 || x0 > f64::from(ifd.width) || y0 > f64::from(ifd.height) {
        return None;
    }
    let t = |v: f64, size: u32, n: u32| ((v.max(0.0) / f64::from(size)).floor() as u32).min(n - 1);
    Some((t(x0, ifd.tile_w, ifd.tiles_across()), t(y0, ifd.tile_h, ifd.tiles_down()), t(x1, ifd.tile_w, ifd.tiles_across()), t(y1, ifd.tile_h, ifd.tiles_down())))
}

fn over(dst: &mut [u8], src: [u8; 4]) {
    let sa = f32::from(src[3]) / 255.0;
    if sa <= 0.0 {
        return;
    }
    let da = f32::from(dst[3]) / 255.0;
    let oa = sa + da * (1.0 - sa);
    for c in 0..3 {
        let v = (f32::from(src[c]) * sa + f32::from(dst[c]) * da * (1.0 - sa)) / oa;
        dst[c] = v.round().clamp(0.0, 255.0) as u8;
    }
    dst[3] = (oa * 255.0).round().clamp(0.0, 255.0) as u8;
}

/// Paint this file into `canvas` (RGBA, `target.width × target.height`), over what is already there.
/// `max_tiles` caps the tiles read from this file: a coarser overview is used when needed.
pub fn paint(cog: &Cog, warp: &Warp, t: &Target, canvas: &mut [u8], max_tiles: u32) -> Result<Stats, String> {
    let mut st = Stats::default();
    // overview: the coarsest one that is still at least as fine as the output pixel
    let c = (t.e0 + f64::from(t.width) * t.pixel / 2.0, t.n_top - f64::from(t.height) * t.pixel / 2.0);
    let need = match (warp.fwd(c.0, c.1), warp.fwd(c.0 + t.pixel, c.1)) {
        (Some(a), Some(b)) => (b.0 - a.0).hypot(b.1 - a.1),
        _ => t.pixel,
    };
    let mut level = (0..cog.ifds.len()).rev().find(|i| cog.level_res(*i)[0] <= need * 1.001).unwrap_or(0);
    let (mut nd, mut ncx, mut ncy);
    let (win, _wanted) = loop {
        (nd, ncx, ncy) = nodes(cog, warp, t, level);
        let Some(w) = tile_window(cog, level, &nd) else { return Ok(st) }; // misses this file
        let n = (w.2 - w.0 + 1) * (w.3 - w.1 + 1);
        if n <= max_tiles.max(1) {
            break (w, n);
        }
        if level + 1 < cog.ifds.len() {
            level += 1;
            st.notes.push(format!("{}: detail reduced to overview {level} by the tile cap", short(&cog.name())));
        } else {
            return Err(format!("{}: the area needs {n} tiles even at the coarsest overview (cap {max_tiles}) - raise the cap or pick a smaller area", short(&cog.name())));
        }
    };
    st.level = level;
    let ifd = &cog.ifds[level];
    let (tw, th) = (ifd.tile_w as usize, ifd.tile_h as usize);
    let (wtx, wty) = ((win.2 - win.0 + 1) as usize, (win.3 - win.1 + 1) as usize);
    // fetch + decode in parallel
    let list: Vec<(u32, u32)> = (win.1..=win.3).flat_map(|y| (win.0..=win.2).map(move |x| (x, y))).collect();
    let next = AtomicUsize::new(0);
    let done: Mutex<Vec<(usize, Result<Vec<u8>, String>)>> = Mutex::new(Vec::new());
    let workers = list.len().clamp(1, 8);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                let Some((x, y)) = list.get(i) else { break };
                let r = cog.read_tile(level, *x, *y);
                done.lock().unwrap_or_else(|e| e.into_inner()).push((i, r));
            });
        }
    });
    let ww = wtx * tw;
    let mut window = vec![0u8; ww * wty * th * 4];
    for (i, r) in done.into_inner().unwrap_or_else(|e| e.into_inner()) {
        match r {
            Ok(px) => {
                let (tx, ty) = (i % wtx, i / wtx);
                for row in 0..th {
                    let d = ((ty * th + row) * ww + tx * tw) * 4;
                    window[d..d + tw * 4].copy_from_slice(&px[row * tw * 4..(row + 1) * tw * 4]);
                }
                st.tiles += 1;
            }
            Err(e) => {
                st.failed += 1;
                st.first_error.get_or_insert(e);
            }
        }
    }
    if st.tiles == 0 && st.failed > 0 {
        return Err(st.first_error.clone().unwrap_or_else(|| "no tiles could be read".into()));
    }
    let (wx0, wy0) = (f64::from(win.0 * ifd.tile_w), f64::from(win.1 * ifd.tile_h));
    let (iw, ih) = (f64::from(ifd.width), f64::from(ifd.height));
    let wh = wty * th;
    let sample = |sx: f64, sy: f64| -> [u8; 4] {
        let (gx, gy) = (sx - 0.5, sy - 0.5);
        if !(gx.is_finite() && gy.is_finite()) || gx < -0.5 || gy < -0.5 || gx > iw - 0.5 || gy > ih - 0.5 {
            return [0; 4];
        }
        let (fx0, fy0) = (gx.floor(), gy.floor());
        let (fx, fy) = (gx - fx0, gy - fy0);
        let cx = |v: f64| v.clamp(0.0, iw - 1.0) as i64;
        let cy = |v: f64| v.clamp(0.0, ih - 1.0) as i64;
        let (x0, x1, y0, y1) = (cx(fx0), cx(fx0 + 1.0), cy(fy0), cy(fy0 + 1.0));
        let px = |x: i64, y: i64| -> [f32; 4] {
            let (lx, ly) = (x - wx0 as i64, y - wy0 as i64);
            if lx < 0 || ly < 0 || lx as usize >= ww || ly as usize >= wh {
                return [0.0; 4];
            }
            let o = (ly as usize * ww + lx as usize) * 4;
            let a = f32::from(window[o + 3]);
            [f32::from(window[o]) * a, f32::from(window[o + 1]) * a, f32::from(window[o + 2]) * a, a]
        };
        let (p00, p10, p01, p11) = (px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1));
        let (fx, fy) = (fx as f32, fy as f32);
        let mut acc = [0f32; 4];
        for k in 0..4 {
            let top = p00[k] * (1.0 - fx) + p10[k] * fx;
            let bot = p01[k] * (1.0 - fx) + p11[k] * fx;
            acc[k] = top * (1.0 - fy) + bot * fy;
        }
        if acc[3] <= 0.0 {
            return [0; 4];
        }
        [(acc[0] / acc[3]).round() as u8, (acc[1] / acc[3]).round() as u8, (acc[2] / acc[3]).round() as u8, acc[3].round() as u8]
    };
    let (w, h) = (t.width as usize, t.height as usize);
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(16);
    let rows_per = h.div_ceil(threads).max(1);
    std::thread::scope(|s| {
        for (ci, chunk) in canvas.chunks_mut(rows_per * w * 4).enumerate() {
            let (nd, sample) = (&nd, &sample);
            s.spawn(move || {
                for (r, row) in chunk.chunks_mut(w * 4).enumerate() {
                    let j = ci * rows_per + r;
                    let v = (j as f64 + 0.5) / f64::from(STEP);
                    let gy = (v.floor() as usize).min(ncy - 1);
                    let fy = v - gy as f64;
                    for i in 0..w {
                        let u = (i as f64 + 0.5) / f64::from(STEP);
                        let gx = (u.floor() as usize).min(ncx - 1);
                        let fx = u - gx as f64;
                        let (n00, n10) = (nd[gy * (ncx + 1) + gx], nd[gy * (ncx + 1) + gx + 1]);
                        let (n01, n11) = (nd[(gy + 1) * (ncx + 1) + gx], nd[(gy + 1) * (ncx + 1) + gx + 1]);
                        let sx = n00.0 * (1.0 - fx) * (1.0 - fy) + n10.0 * fx * (1.0 - fy) + n01.0 * (1.0 - fx) * fy + n11.0 * fx * fy;
                        let sy = n00.1 * (1.0 - fx) * (1.0 - fy) + n10.1 * fx * (1.0 - fy) + n01.1 * (1.0 - fx) * fy + n11.1 * fx * fy;
                        let px = sample(sx, sy);
                        if px[3] > 0 {
                            over(&mut row[i * 4..i * 4 + 4], px);
                        }
                    }
                }
            });
        }
    });
    Ok(st)
}

fn short(name: &str) -> String {
    name.rsplit(['/', '\\']).next().unwrap_or(name).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn data(name: &str) -> String {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join(name).to_string_lossy().to_string()
    }

    fn open(name: &str) -> Cog {
        Cog::open(crate::rangeio::open(&data(name)).unwrap()).unwrap()
    }

    /// The test pattern: R = x*255/511, G = y*255/511, B = 128 (full resolution).
    fn expected(x: u32, y: u32) -> [u8; 3] {
        [(x * 255 / 511) as u8, (y * 255 / 511) as u8, 128]
    }

    fn near(a: &[u8], b: [u8; 3], tol: i32) -> bool {
        (0..3).all(|k| (i32::from(a[k]) - i32::from(b[k])).abs() <= tol)
    }

    const ALL: [(&str, i32); 7] = [
        ("cog_webp_lossless.tif", 2),
        ("cog_webp_lossy.tif", 10),
        ("cog_jpeg.tif", 10),
        ("cog_deflate.tif", 0),
        ("cog_lzw.tif", 0),
        ("cog_bigtiff.tif", 0),
        ("cog_rgba.tif", 0),
    ];

    #[test]
    fn structure_and_georeferencing() {
        for (name, _) in ALL {
            let c = open(name);
            assert_eq!(c.geo.epsg, Some(2193), "{name}");
            assert_eq!(c.geo.origin, [1_757_000.0, 5_920_000.0], "{name}");
            assert_eq!(c.geo.scale, [0.5, 0.5], "{name}");
            assert_eq!((c.ifds[0].width, c.ifds[0].height, c.ifds[0].tile_w), (512, 512, 128), "{name}");
            assert!(c.ifds.len() >= 2, "{name} has overviews");
            let w: Vec<u32> = c.ifds.iter().map(|i| i.width).collect();
            assert!(w.windows(2).all(|p| p[0] > p[1]), "{name}: {w:?}");
            assert_eq!(c.level_res(0), [0.5, 0.5]);
            assert_eq!(c.level_res(1)[0], 1.0, "{name}");
            assert_eq!(c.extent(), [1_757_000.0, 5_919_744.0, 1_757_256.0, 5_920_000.0]);
        }
        assert!(open("cog_bigtiff.tif").is_big());
        assert!(!open("cog_deflate.tif").is_big());
    }

    #[test]
    fn codecs_decode_the_known_pattern() {
        for (name, tol) in ALL {
            let c = open(name);
            // tile (1, 2) of the full-resolution image: pixels x 128.., y 256..
            let t = c.read_tile(0, 1, 2).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(t.len(), 128 * 128 * 4, "{name}");
            for (px, py) in [(0usize, 0usize), (50, 70), (127, 127)] {
                let o = (py * 128 + px) * 4;
                let want = expected(128 + px as u32, 256 + py as u32);
                assert!(near(&t[o..o + 3], want, tol), "{name} ({px},{py}): got {:?}, want {want:?}", &t[o..o + 3]);
                if name != "cog_rgba.tif" {
                    assert_eq!(t[o + 3], 255, "{name} alpha");
                }
            }
        }
    }

    #[test]
    fn lossless_codecs_are_exact() {
        for name in ["cog_deflate.tif", "cog_lzw.tif", "cog_bigtiff.tif", "cog_webp_lossless.tif"] {
            let c = open(name);
            let t = c.read_tile(0, 3, 3).unwrap();
            for py in (0..128).step_by(13) {
                for px in (0..128).step_by(11) {
                    let o = (py * 128 + px) * 4;
                    assert_eq!(&t[o..o + 3], &expected(384 + px as u32, 384 + py as u32), "{name} ({px},{py})");
                }
            }
        }
    }

    #[test]
    fn alpha_channel_is_kept() {
        let c = open("cog_rgba.tif");
        let left = c.read_tile(0, 0, 0).unwrap(); // x < 256: transparent
        let right = c.read_tile(0, 3, 0).unwrap();
        assert_eq!(left[3], 0);
        assert_eq!(right[3], 255);
    }

    #[test]
    fn overview_tiles_decode_too() {
        let c = open("cog_webp_lossy.tif");
        let t = c.read_tile(1, 0, 0).unwrap(); // 256x256 level: 2x2 tiles
        // level pixel (10,10) covers full-res (20..22, 20..22)
        let o = (10 * 128 + 10) * 4;
        assert!(near(&t[o..o + 3], expected(21, 21), 12), "{:?}", &t[o..o + 3]);
    }

    #[test]
    fn rendering_in_the_files_own_crs_matches_the_pattern() {
        let c = open("cog_lzw.tif");
        let warp = Warp::new(2193, 2193).unwrap();
        // the middle 128 m x 128 m: columns 128..384 of the 0.5 m grid
        let bbox = [1_757_064.0, 5_919_808.0, 1_757_192.0, 5_919_936.0];
        let mut notes = Vec::new();
        let t = plan_target(&c, &warp, bbox, None, 8192, &mut notes).unwrap();
        assert_eq!((t.pixel, t.width, t.height), (0.5, 256, 256));
        let mut canvas = vec![0u8; (t.width * t.height * 4) as usize];
        let st = paint(&c, &warp, &t, &mut canvas, 64).unwrap();
        assert_eq!((st.level, st.failed), (0, 0));
        // output pixel (i, j) is source pixel (128 + i, 128 + j): n_top 5919936 is 128 px below the file's top
        for (i, j) in [(0u32, 0u32), (10, 200), (255, 255), (100, 100)] {
            let o = ((j * t.width + i) * 4) as usize;
            let want = expected(128 + i, 128 + j);
            assert!(near(&canvas[o..o + 3], want, 1), "({i},{j}): {:?} vs {want:?}", &canvas[o..o + 3]);
            assert_eq!(canvas[o + 3], 255);
        }
    }

    #[test]
    fn coarser_pixels_use_an_overview() {
        let c = open("cog_webp_lossless.tif");
        let warp = Warp::new(2193, 2193).unwrap();
        let bbox = [1_757_000.0, 5_919_744.0, 1_757_256.0, 5_920_000.0];
        let t = plan_target(&c, &warp, bbox, Some(2.0), 8192, &mut Vec::new()).unwrap();
        assert_eq!((t.width, t.height), (128, 128));
        let mut canvas = vec![0u8; (t.width * t.height * 4) as usize];
        let st = paint(&c, &warp, &t, &mut canvas, 64).unwrap();
        assert_eq!(st.level, 2, "2 m pixels come from the 4x overview (2 m)");
        let o = ((64 * 128 + 64) * 4) as usize;
        assert!(near(&canvas[o..o + 3], expected(256, 256), 6), "{:?}", &canvas[o..o + 3]);
    }

    #[test]
    fn tile_cap_forces_a_coarser_overview() {
        let c = open("cog_deflate.tif");
        let warp = Warp::new(2193, 2193).unwrap();
        let bbox = [1_757_000.0, 5_919_744.0, 1_757_256.0, 5_920_000.0];
        let t = plan_target(&c, &warp, bbox, None, 8192, &mut Vec::new()).unwrap();
        let mut canvas = vec![0u8; (t.width * t.height * 4) as usize];
        // full resolution needs 4x4 = 16 tiles (+ margin); a cap of 6 forces the 256 px level (2x2 tiles)
        let st = paint(&c, &warp, &t, &mut canvas, 6).unwrap();
        assert!(st.level >= 1, "level {}", st.level);
        assert!(!st.notes.is_empty());
        // a cap of 1 at the coarsest level cannot hold the area
        let e = paint(&c, &warp, &t, &mut canvas.clone(), 0);
        assert!(e.is_ok() || e.unwrap_err().contains("tiles"));
    }

    #[test]
    fn area_outside_the_file_is_left_empty() {
        let c = open("cog_deflate.tif");
        let warp = Warp::new(2193, 2193).unwrap();
        let t = plan_target(&c, &warp, [1_800_000.0, 5_800_000.0, 1_800_050.0, 5_800_050.0], None, 8192, &mut Vec::new()).unwrap();
        let mut canvas = vec![0u8; (t.width * t.height * 4) as usize];
        let st = paint(&c, &warp, &t, &mut canvas, 64).unwrap();
        assert_eq!(st.tiles, 0);
        assert!(canvas.iter().all(|b| *b == 0));
    }

    #[test]
    fn reprojected_rendering_from_another_crs() {
        // draw in UTM 60S (EPSG:32760); the file is NZTM. Take the file's centre as the area.
        let c = open("cog_lzw.tif");
        let warp = Warp::new(32760, 2193).unwrap();
        let (cx, cy) = (1_757_128.0, 5_919_872.0);
        let (e, n) = warp.inv(cx, cy).unwrap();
        let bbox = [e - 40.0, n - 40.0, e + 40.0, n + 40.0];
        let mut notes = Vec::new();
        let t = plan_target(&c, &warp, bbox, None, 8192, &mut notes).unwrap();
        assert!((t.pixel - 0.5).abs() < 0.01, "{}", t.pixel);
        let mut canvas = vec![0u8; (t.width * t.height * 4) as usize];
        let st = paint(&c, &warp, &t, &mut canvas, 64).unwrap();
        assert!(st.tiles > 0);
        // the centre pixel is the file's centre: x = 256, y = 256 -> R ~ 127, G ~ 127
        let (mx, my) = (t.width / 2, t.height / 2);
        let o = ((my * t.width + mx) * 4) as usize;
        assert!(near(&canvas[o..o + 3], [127, 127, 128], 4), "{:?}", &canvas[o..o + 3]);
        assert_eq!(canvas[o + 3], 255);
    }

    #[test]
    fn errors_are_clear() {
        let strips = std::env::temp_dir().join(format!("ocs_cog_{}.tif", std::process::id()));
        // a minimal classic TIFF with strips and no tiles
        let mut b: Vec<u8> = vec![b'I', b'I', 42, 0, 8, 0, 0, 0];
        let entries: [(u16, u16, u32, u32); 3] = [(256, 3, 1, 4), (257, 3, 1, 4), (273, 4, 1, 0)];
        b.extend((entries.len() as u16).to_le_bytes());
        for (t, ty, n, v) in entries {
            b.extend(t.to_le_bytes());
            b.extend(ty.to_le_bytes());
            b.extend(n.to_le_bytes());
            b.extend(v.to_le_bytes());
        }
        b.extend(0u32.to_le_bytes());
        std::fs::write(&strips, &b).unwrap();
        let e = Cog::open(crate::rangeio::open(strips.to_str().unwrap()).unwrap()).err().unwrap();
        assert!(e.contains("georeferencing") || e.contains("Cloud-Optimized"), "{e}");
        let junk = std::env::temp_dir().join(format!("ocs_cog_junk_{}.bin", std::process::id()));
        std::fs::write(&junk, b"this is not a tiff file at all").unwrap();
        let e = Cog::open(crate::rangeio::open(junk.to_str().unwrap()).unwrap()).err().unwrap();
        assert!(e.contains("not a TIFF"), "{e}");
        let _ = std::fs::remove_file(strips);
        let _ = std::fs::remove_file(junk);
    }

    #[test]
    fn works_over_http_with_range_requests() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("data");
        let srv = crate::rangeio::testutil::serve(dir, true);
        let c = Cog::open(crate::rangeio::open(&format!("{}/cog_webp_lossless.tif", srv.base)).unwrap()).unwrap();
        let before = srv.requests.load(Ordering::SeqCst);
        let t = c.read_tile(0, 2, 2).unwrap();
        let after = srv.requests.load(Ordering::SeqCst);
        assert!(after - before <= 1, "one tile = at most one request ({} -> {})", before, after);
        let o = (5 * 128 + 5) * 4;
        assert!(near(&t[o..o + 3], expected(256 + 5, 256 + 5), 2));
    }
}
