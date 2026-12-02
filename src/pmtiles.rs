//! PMTiles v3 reader (<https://github.com/protomaps/PMTiles>).
//!
//! A single-file tile archive that can be read from a URL with `Range`
//! requests (nothing is downloaded but the tiles that are needed) or from a
//! local file. Protomaps publishes planet basemaps in this format.
//!
//! Layout: a 127-byte header; a root directory; optional leaf directories;
//! the tile data. Tiles are addressed by a Hilbert-curve id, directories are
//! delta-encoded varints. Directories and tiles may be compressed: none and
//! gzip are supported (what Protomaps uses); brotli and zstd return a clear
//! error.

use crate::rangeio::RangeSource;
use std::collections::HashMap;
use std::io::Read;
use std::sync::{Arc, Mutex};

pub const HEADER_LEN: usize = 127;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Compression {
    Unknown,
    None,
    Gzip,
    Brotli,
    Zstd,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TileType {
    Unknown,
    Mvt,
    Png,
    Jpeg,
    Webp,
    Avif,
}

#[derive(Debug, Clone)]
pub struct Header {
    pub version: u8,
    pub root_offset: u64,
    pub root_length: u64,
    pub metadata_offset: u64,
    pub metadata_length: u64,
    pub leaf_offset: u64,
    pub leaf_length: u64,
    pub data_offset: u64,
    pub data_length: u64,
    pub internal_compression: Compression,
    pub tile_compression: Compression,
    pub tile_type: TileType,
    pub min_zoom: u8,
    pub max_zoom: u8,
    /// `[min lon, min lat, max lon, max lat]` in degrees.
    pub bounds: [f64; 4],
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    tile_id: u64,
    offset: u64,
    length: u32,
    run_length: u32,
}

fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().expect("8 bytes"))
}

fn lei32(b: &[u8], o: usize) -> i32 {
    i32::from_le_bytes(b[o..o + 4].try_into().expect("4 bytes"))
}

pub fn parse_header(b: &[u8]) -> Result<Header, String> {
    if b.len() < HEADER_LEN || &b[0..7] != b"PMTiles" {
        return Err("not a PMTiles archive (missing the PMTiles signature)".into());
    }
    if b[7] != 3 {
        return Err(format!("PMTiles version {} is not supported (version 3 only)", b[7]));
    }
    let comp = |v: u8| match v {
        1 => Compression::None,
        2 => Compression::Gzip,
        3 => Compression::Brotli,
        4 => Compression::Zstd,
        _ => Compression::Unknown,
    };
    let e7 = |o: usize| f64::from(lei32(b, o)) / 1e7;
    Ok(Header {
        version: b[7],
        root_offset: le64(b, 8),
        root_length: le64(b, 16),
        metadata_offset: le64(b, 24),
        metadata_length: le64(b, 32),
        leaf_offset: le64(b, 40),
        leaf_length: le64(b, 48),
        data_offset: le64(b, 56),
        data_length: le64(b, 64),
        internal_compression: comp(b[97]),
        tile_compression: comp(b[98]),
        tile_type: match b[99] {
            1 => TileType::Mvt,
            2 => TileType::Png,
            3 => TileType::Jpeg,
            4 => TileType::Webp,
            5 => TileType::Avif,
            _ => TileType::Unknown,
        },
        min_zoom: b[100],
        max_zoom: b[101],
        bounds: [e7(102), e7(106), e7(110), e7(114)],
    })
}

/// Hilbert-curve tile id of `z/x/y`.
pub fn zxy_to_id(z: u8, x: u32, y: u32) -> Result<u64, String> {
    if z > 26 {
        return Err("zoom above 26".into());
    }
    let n = 1u64 << z;
    if u64::from(x) >= n || u64::from(y) >= n {
        return Err(format!("tile {z}/{x}/{y} is outside the zoom level"));
    }
    let acc = ((1u64 << (2 * u32::from(z))) - 1) / 3;
    let (mut tx, mut ty) = (u64::from(x), u64::from(y));
    let mut d = 0u64;
    let mut s = n / 2;
    while s > 0 {
        let rx = u64::from(tx & s > 0);
        let ry = u64::from(ty & s > 0);
        d += s * s * ((3 * rx) ^ ry);
        if ry == 0 {
            if rx == 1 {
                tx = n - 1 - tx;
                ty = n - 1 - ty;
            }
            std::mem::swap(&mut tx, &mut ty);
        }
        s /= 2;
    }
    Ok(acc + d)
}

fn decompress(data: Vec<u8>, c: Compression) -> Result<Vec<u8>, String> {
    match c {
        Compression::None | Compression::Unknown => Ok(data),
        Compression::Gzip => {
            let mut out = Vec::with_capacity(data.len() * 4);
            flate2::read::GzDecoder::new(&data[..]).read_to_end(&mut out).map_err(|e| format!("gzip: {e}"))?;
            Ok(out)
        }
        Compression::Brotli => Err("brotli-compressed PMTiles are not supported (use a gzip archive)".into()),
        Compression::Zstd => Err("zstd-compressed PMTiles are not supported (use a gzip archive)".into()),
    }
}

struct Varint<'a> {
    b: &'a [u8],
    i: usize,
}

impl Varint<'_> {
    fn next(&mut self) -> Result<u64, String> {
        let (mut v, mut shift) = (0u64, 0u32);
        loop {
            let byte = *self.b.get(self.i).ok_or("truncated PMTiles directory")?;
            self.i += 1;
            v |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(v);
            }
            shift += 7;
            if shift > 63 {
                return Err("bad varint in a PMTiles directory".into());
            }
        }
    }
}

fn parse_directory(raw: &[u8]) -> Result<Vec<Entry>, String> {
    let mut p = Varint { b: raw, i: 0 };
    let n = p.next()? as usize;
    if n > 50_000_000 {
        return Err("implausible PMTiles directory size".into());
    }
    let mut e = vec![Entry { tile_id: 0, offset: 0, length: 0, run_length: 0 }; n];
    let mut last = 0u64;
    for x in e.iter_mut() {
        last += p.next()?;
        x.tile_id = last;
    }
    for x in e.iter_mut() {
        x.run_length = p.next()? as u32;
    }
    for x in e.iter_mut() {
        x.length = p.next()? as u32;
    }
    for i in 0..n {
        let v = p.next()?;
        e[i].offset = if v == 0 && i > 0 { e[i - 1].offset + u64::from(e[i - 1].length) } else { v.saturating_sub(1) };
    }
    Ok(e)
}

/// The entry covering `id` in a sorted directory, if any.
fn find(dir: &[Entry], id: u64) -> Option<Entry> {
    let i = dir.partition_point(|e| e.tile_id <= id);
    let e = *dir.get(i.checked_sub(1)?)?;
    if e.run_length == 0 {
        return Some(e); // leaf directory pointer
    }
    (id < e.tile_id + u64::from(e.run_length)).then_some(e)
}

pub struct PmTiles {
    src: Arc<dyn RangeSource>,
    pub header: Header,
    root: Vec<Entry>,
    leaves: Mutex<HashMap<(u64, u32), Arc<Vec<Entry>>>>,
}

impl PmTiles {
    pub fn open(src: Arc<dyn RangeSource>) -> Result<PmTiles, String> {
        let total = src.len()?;
        let head = src.read_at(0, HEADER_LEN.min(total as usize)).map_err(|e| format!("{}: {e}", src.name()))?;
        let header = parse_header(&head).map_err(|e| format!("{}: {e}", src.name()))?;
        let root_raw = src.read_at(header.root_offset, header.root_length as usize)?;
        let root = parse_directory(&decompress(root_raw, header.internal_compression)?)?;
        Ok(PmTiles { src, header, root, leaves: Mutex::new(HashMap::new()) })
    }

    pub fn name(&self) -> String {
        self.src.name()
    }

    /// The archive's metadata JSON (name, attribution, layers…), if present and readable.
    pub fn metadata(&self) -> Option<serde_json::Value> {
        let h = &self.header;
        if h.metadata_length == 0 || h.metadata_length > 16 * 1024 * 1024 {
            return None;
        }
        let raw = self.src.read_at(h.metadata_offset, h.metadata_length as usize).ok()?;
        serde_json::from_slice(&decompress(raw, h.internal_compression).ok()?).ok()
    }

    /// Attribution text without HTML.
    pub fn attribution(&self) -> Option<String> {
        let a = self.metadata()?.get("attribution")?.as_str()?.to_string();
        let mut out = String::new();
        let mut in_tag = false;
        for c in a.chars() {
            match c {
                '<' => in_tag = true,
                '>' => in_tag = false,
                _ if !in_tag => out.push(c),
                _ => {}
            }
        }
        let t = out.replace("&copy;", "©").replace("&amp;", "&");
        let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
        (!t.is_empty()).then_some(t)
    }

    fn leaf(&self, offset: u64, length: u32) -> Result<Arc<Vec<Entry>>, String> {
        let key = (offset, length);
        if let Some(l) = self.leaves.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
            return Ok(l.clone());
        }
        let raw = self.src.read_at(self.header.leaf_offset + offset, length as usize)?;
        let dir = Arc::new(parse_directory(&decompress(raw, self.header.internal_compression)?)?);
        self.leaves.lock().unwrap_or_else(|e| e.into_inner()).insert(key, dir.clone());
        Ok(dir)
    }

    /// The (decompressed) tile, or `None` when the archive has no such tile.
    pub fn tile(&self, z: u8, x: u32, y: u32) -> Result<Option<Vec<u8>>, String> {
        if z < self.header.min_zoom || z > self.header.max_zoom {
            return Ok(None);
        }
        let id = zxy_to_id(z, x, y)?;
        let mut dir: Arc<Vec<Entry>> = Arc::new(self.root.clone());
        for _depth in 0..4 {
            let Some(e) = find(&dir, id) else { return Ok(None) };
            if e.run_length > 0 {
                let raw = self.src.read_at(self.header.data_offset + e.offset, e.length as usize)?;
                return decompress(raw, self.header.tile_compression).map(Some);
            }
            dir = self.leaf(e.offset, e.length)?;
        }
        Err("PMTiles directories are nested too deeply".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn data(name: &str) -> String {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join(name).to_string_lossy().to_string()
    }

    fn open(name: &str) -> PmTiles {
        PmTiles::open(crate::rangeio::open(&data(name)).unwrap()).unwrap()
    }

    #[test]
    fn hilbert_ids_match_the_reference_implementation() {
        // reference ids from the official Python `pmtiles.tile.zxy_to_tileid` (tests/data/hilbert_cases.txt)
        let expected = include_str!("../tests/data/hilbert_cases.txt");
        let lines: Vec<(u8, u32, u32, u64)> = expected
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| {
                let p: Vec<u64> = l.split_whitespace().map(|x| x.parse().unwrap()).collect();
                (p[0] as u8, p[1] as u32, p[2] as u32, p[3])
            })
            .collect();
        assert!(lines.len() >= 20);
        for (z, x, y, id) in lines {
            assert_eq!(zxy_to_id(z, x, y).unwrap(), id, "{z}/{x}/{y}");
        }
        assert!(zxy_to_id(2, 4, 0).is_err());
        assert!(zxy_to_id(27, 0, 0).is_err());
    }

    #[test]
    fn reads_header_and_metadata() {
        let r = open("sample_raster.pmtiles");
        assert_eq!((r.header.min_zoom, r.header.max_zoom), (0, 2));
        assert_eq!(r.header.tile_type, TileType::Png);
        assert_eq!(r.header.tile_compression, Compression::None);
        assert_eq!(r.header.bounds, [-180.0, -85.0, 180.0, 85.0]);
        assert_eq!(r.attribution().as_deref(), Some("Test data"));
        let v = open("sample_vector.pmtiles");
        assert_eq!(v.header.tile_type, TileType::Mvt);
        assert_eq!(v.header.tile_compression, Compression::Gzip);
    }

    #[test]
    fn raster_tiles_are_found_by_zxy() {
        let r = open("sample_raster.pmtiles");
        for (z, x, y) in [(0u8, 0u32, 0u32), (1, 1, 0), (2, 0, 3), (2, 3, 2), (2, 1, 1)] {
            let t = r.tile(z, x, y).unwrap().unwrap_or_else(|| panic!("{z}/{x}/{y} missing"));
            let img = image::load_from_memory(&t).unwrap().to_rgb8();
            let want = [((x * 60) % 256) as u8, ((y * 60) % 256) as u8, ((u32::from(z) * 50) % 256) as u8];
            assert_eq!(img.get_pixel(100, 100).0, want, "{z}/{x}/{y}");
        }
        // outside the archive's zoom range, or not present
        assert!(r.tile(3, 0, 0).unwrap().is_none());
        assert!(r.tile(2, 4, 0).is_err());
    }

    #[test]
    fn vector_tile_is_decompressed() {
        let v = open("sample_vector.pmtiles");
        let t = v.tile(2, 1, 1).unwrap().unwrap();
        assert_eq!(t, std::fs::read(data("tile_vector.mvt")).unwrap());
        assert!(v.tile(2, 0, 0).unwrap().is_none(), "tile that is not in the archive");
        assert!(crate::mvt::decode(&t).is_ok());
    }

    #[test]
    fn leaf_directories_and_run_lengths() {
        // a synthetic directory: three entries, the middle one a run of 4 tiles, the last a leaf pointer
        let es = vec![
            Entry { tile_id: 0, offset: 0, length: 10, run_length: 1 },
            Entry { tile_id: 5, offset: 10, length: 20, run_length: 4 },
            Entry { tile_id: 20, offset: 0, length: 99, run_length: 0 },
        ];
        assert_eq!(find(&es, 0).unwrap().offset, 0);
        assert!(find(&es, 3).is_none(), "gap between entries");
        for id in 5..9 {
            assert_eq!(find(&es, id).unwrap().offset, 10, "run covers {id}");
        }
        assert!(find(&es, 9).is_none());
        assert_eq!(find(&es, 1234).unwrap().run_length, 0, "ids after a leaf pointer go to the leaf");
    }

    #[test]
    fn directory_parsing_handles_offset_continuation() {
        // 2 entries: ids 3, 4 (deltas 3, 1); runs 1,1; lengths 7,9; offsets: 1 (=0), then 0 (= continues after the first)
        let raw = [2u8, 3, 1, 1, 1, 7, 9, 1, 0];
        let d = parse_directory(&raw).unwrap();
        assert_eq!((d[0].tile_id, d[0].offset, d[0].length), (3, 0, 7));
        assert_eq!((d[1].tile_id, d[1].offset, d[1].length), (4, 7, 9));
        assert!(parse_directory(&[5u8, 1]).is_err(), "truncated");
    }

    #[test]
    fn leaf_directories_in_a_real_archive() {
        let a = open("sample_leafy.pmtiles");
        assert!(a.header.leaf_length > 0 && a.header.root_length < 200, "archive must use leaf directories");
        let cases = include_str!("../tests/data/leafy_cases.txt");
        let mut n = 0;
        for l in cases.lines().filter(|l| !l.trim().is_empty()) {
            let p: Vec<&str> = l.split_whitespace().collect();
            let (z, x, y): (u8, u32, u32) = (p[1].parse().unwrap(), p[2].parse().unwrap(), p[3].parse().unwrap());
            let got = a.tile(z, x, y).unwrap();
            if p[0] == "present" {
                let t = got.unwrap_or_else(|| panic!("{z}/{x}/{y} missing"));
                assert_eq!(&t[..4], &p[4].parse::<u32>().unwrap().to_be_bytes(), "{z}/{x}/{y}");
            } else {
                assert!(got.is_none(), "{z}/{x}/{y} should be absent");
            }
            n += 1;
        }
        assert_eq!(n, 11);
        // the second lookup in the same leaf is served from the cache
        assert!(a.leaves.lock().unwrap().len() >= 1);
    }

    #[test]
    fn bad_archives_are_reported() {
        let junk = std::env::temp_dir().join(format!("ocs_pm_{}.pmtiles", std::process::id()));
        std::fs::write(&junk, vec![0u8; 200]).unwrap();
        let e = PmTiles::open(crate::rangeio::open(junk.to_str().unwrap()).unwrap()).err().unwrap();
        assert!(e.contains("PMTiles"), "{e}");
        let mut v2 = std::fs::read(data("sample_raster.pmtiles")).unwrap();
        v2[7] = 2;
        std::fs::write(&junk, v2).unwrap();
        let e = PmTiles::open(crate::rangeio::open(junk.to_str().unwrap()).unwrap()).err().unwrap();
        assert!(e.contains("version 2"), "{e}");
        let _ = std::fs::remove_file(junk);
    }

    #[test]
    fn works_over_http_range_requests() {
        let srv = crate::rangeio::testutil::serve(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("data"), true);
        let p = PmTiles::open(crate::rangeio::open(&format!("{}/sample_vector.pmtiles", srv.base)).unwrap()).unwrap();
        let t = p.tile(2, 1, 1).unwrap().unwrap();
        assert_eq!(t, std::fs::read(data("tile_vector.mvt")).unwrap());
    }
}
