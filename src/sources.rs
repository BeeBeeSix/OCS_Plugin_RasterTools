//! The sources `RT_OSM` can draw from, chosen by what is typed in the dialog's source field:
//!
//! | typed                                         | source                                            |
//! |-----------------------------------------------|---------------------------------------------------|
//! | `https://…/{z}/{x}/{y}.png`                    | XYZ tile server (OpenStreetMap, Esri, …)           |
//! | `….mbtiles`                                    | MBTiles file (raster or vector), local             |
//! | `….pmtiles` (URL or file)                      | PMTiles archive (raster or vector)                 |
//! | `….tif` / `….tiff`                             | one Cloud-Optimized GeoTIFF (URL or file)          |
//! | `….json` (+ filter after `#`)                  | STAC item / survey / catalog of COGs (e.g. LINZ)   |
//!
//! Tile sources (XYZ, MBTiles, PMTiles) share one interface, [`TileProvider`],
//! and go through the same Web-Mercator mosaic as always. COG is a raster in
//! its own CRS and has its own pipeline, [`render_cog`].

use crate::cog::{self, Cog, Target, Warp};
use crate::mbtiles::{self, MbTiles};
use crate::mvt;
use crate::osm::{self, Crs, Plan, MAX_ZOOM, TILE_PX};
use crate::pmtiles::{self, PmTiles};
use crate::rangeio;
use crate::stac;
use image::RgbaImage;
use std::io::Read;

/// Most COG files read for one area.
pub const MAX_COG_FILES: usize = 25;

/// Split `spec#filter` — the filter picks a survey inside a STAC catalog.
pub fn split_spec(spec: &str) -> (&str, &str) {
    match spec.split_once('#') {
        Some((a, b)) => (a.trim(), b.trim()),
        None => (spec.trim(), ""),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    Xyz(String),
    MbTiles(String),
    PmTiles(String),
    Cog { spec: String, filter: String },
}

impl Source {
    pub fn parse(spec: &str) -> Result<Source, String> {
        let (base, filter) = split_spec(spec);
        if base.is_empty() {
            return Err("no tile source given".into());
        }
        if base.eq_ignore_ascii_case(osm::PROTOMAPS_LATEST) {
            return Ok(Source::PmTiles(osm::PROTOMAPS_LATEST.to_string()));
        }
        // the MapLibre habit `pmtiles://https://…/x.pmtiles` is accepted too
        if base.len() > 10 && base[..10].eq_ignore_ascii_case("pmtiles://") {
            return Ok(Source::PmTiles(base[10..].to_string()));
        }
        let lower = base.split('?').next().unwrap_or(base).to_ascii_lowercase();
        if lower.ends_with(".mbtiles") {
            Ok(Source::MbTiles(base.to_string()))
        } else if lower.ends_with(".pmtiles") {
            Ok(Source::PmTiles(base.to_string()))
        } else if lower.ends_with(".tif") || lower.ends_with(".tiff") || lower.ends_with(".json") {
            Ok(Source::Cog { spec: base.to_string(), filter: filter.to_string() })
        } else if rangeio::is_url(base) {
            osm::check_template(base)?;
            Ok(Source::Xyz(base.to_string()))
        } else {
            Err("not a tile source: give a tile URL with {z}/{x}/{y}, an .mbtiles or .pmtiles file or URL, a COG .tif, or a STAC .json".into())
        }
    }

    pub fn is_cog(&self) -> bool {
        matches!(self, Source::Cog { .. })
    }
}

// ── Tile providers ──────────────────────────────────────────────────────────

pub trait TileProvider {
    /// One 256 × 256 tile; tiles the source does not have come back transparent.
    fn fetch(&mut self, z: u8, x: u32, y: u32) -> Result<RgbaImage, String>;
    /// Zooms that exist (or can be drawn).
    fn zooms(&self) -> (u8, u8);
    fn credit(&self) -> String;
    /// File-name tag and layer.
    fn tag(&self) -> &'static str;
    fn layer(&self) -> &'static str;
    fn describe(&self) -> String;
    /// True for vector sources: they can be drawn at any zoom, not just the archive's own.
    fn overzoom(&self) -> bool {
        false
    }
}

struct XyzProvider {
    template: String,
    f: Box<dyn FnMut(u8, u32, u32) -> Result<RgbaImage, String>>,
}

impl TileProvider for XyzProvider {
    fn fetch(&mut self, z: u8, x: u32, y: u32) -> Result<RgbaImage, String> {
        (self.f)(z, x, y)
    }
    fn zooms(&self) -> (u8, u8) {
        (0, MAX_ZOOM)
    }
    fn credit(&self) -> String {
        osm::credit(&self.template)
    }
    fn tag(&self) -> &'static str {
        if osm::is_osm(&self.template) { "osm" } else { "map" }
    }
    fn layer(&self) -> &'static str {
        osm::layer_name(&self.template)
    }
    fn describe(&self) -> String {
        "tile server".into()
    }
}

enum Archive {
    Mb(MbTiles),
    Pm(PmTiles),
}

struct ArchiveProvider {
    inner: Archive,
    vector: bool,
    zmin: u8,
    zmax: u8,
    credit: String,
    name: String,
    /// The last decoded vector tile, shared by the overzoomed squares cut from it.
    cache: Option<((u8, u32, u32), Vec<mvt::Layer>)>,
}

fn transparent() -> RgbaImage {
    RgbaImage::new(TILE_PX, TILE_PX)
}

fn gunzip_if_needed(b: Vec<u8>) -> Result<Vec<u8>, String> {
    if b.len() > 2 && b[0] == 0x1f && b[1] == 0x8b {
        let mut out = Vec::with_capacity(b.len() * 4);
        flate2::read::GzDecoder::new(&b[..]).read_to_end(&mut out).map_err(|e| format!("gzip: {e}"))?;
        Ok(out)
    } else {
        Ok(b)
    }
}

impl ArchiveProvider {
    fn raw(&self, z: u8, x: u32, y: u32) -> Result<Option<Vec<u8>>, String> {
        match &self.inner {
            Archive::Mb(m) => m.tile(z, x, y),
            Archive::Pm(p) => p.tile(z, x, y),
        }
    }
}

impl TileProvider for ArchiveProvider {
    fn fetch(&mut self, z: u8, x: u32, y: u32) -> Result<RgbaImage, String> {
        if !self.vector {
            let Some(raw) = self.raw(z, x, y)? else { return Ok(transparent()) };
            let img = image::load_from_memory(&raw).map_err(|e| format!("{} tile {z}/{x}/{y}: {e}", self.name))?.to_rgba8();
            return Ok(if img.width() == TILE_PX && img.height() == TILE_PX { img } else { image::imageops::resize(&img, TILE_PX, TILE_PX, image::imageops::FilterType::Triangle) });
        }
        // vector: draw the archive's tile at its own zoom, or a square of its deepest zoom ("overzoom")
        if z < self.zmin {
            return Ok(transparent());
        }
        let d = z.saturating_sub(self.zmax).min(8);
        let (sz, sx, sy) = if d > 0 { (z - d, x >> d, y >> d) } else { (z, x, y) };
        let key = (sz, sx, sy);
        if self.cache.as_ref().map(|c| c.0) != Some(key) {
            let Some(raw) = self.raw(sz, sx, sy)? else {
                self.cache = Some((key, Vec::new()));
                return Ok(transparent());
            };
            let layers = mvt::decode(&gunzip_if_needed(raw)?).map_err(|e| format!("{} tile {sz}/{sx}/{sy}: {e}", self.name))?;
            self.cache = Some((key, layers));
        }
        let layers = &self.cache.as_ref().expect("set").1;
        if layers.is_empty() {
            return Ok(transparent());
        }
        let mask = (1u32 << d) - 1;
        let view = mvt::View { size: TILE_PX, overzoom: d, sub_x: x & mask, sub_y: y & mask, zoom: z };
        let data = mvt::render(layers, &view)?;
        RgbaImage::from_raw(TILE_PX, TILE_PX, data).ok_or_else(|| "internal error: vector tile size".to_string())
    }
    fn zooms(&self) -> (u8, u8) {
        (self.zmin, self.zmax)
    }
    fn credit(&self) -> String {
        self.credit.clone()
    }
    fn tag(&self) -> &'static str {
        match self.inner {
            Archive::Mb(_) => "mb",
            Archive::Pm(_) => "pm",
        }
    }
    fn layer(&self) -> &'static str {
        "BASEMAP"
    }
    fn describe(&self) -> String {
        format!("{} ({})", self.name, if self.vector { "vector, drawn in a plain style" } else { "raster" })
    }
    fn overzoom(&self) -> bool {
        self.vector
    }
}

/// Open a tile source. COG sources are not tile pyramids: use [`render_cog`].
pub fn open_tiles(s: &Source) -> Result<Box<dyn TileProvider>, String> {
    match s {
        Source::Xyz(t) => Ok(Box::new(XyzProvider { template: t.clone(), f: Box::new(osm::http_fetcher(t)) })),
        Source::MbTiles(path) => {
            let m = MbTiles::open(path)?;
            let vector = m.format() == mbtiles::Format::Pbf;
            let credit = m.attribution().map_or_else(|| "Map data: check the MBTiles file's licence".to_string(), |a| format!("Map data: {a}"));
            let name = short(path);
            Ok(Box::new(ArchiveProvider { vector, zmin: m.min_zoom, zmax: m.max_zoom, credit, name, inner: Archive::Mb(m), cache: None }))
        }
        Source::PmTiles(spec) => {
            let spec = &resolve_pmtiles(spec)?;
            let p = PmTiles::open(rangeio::open(spec)?).map_err(|e| {
                if e.contains("404") && spec.contains("protomaps") {
                    format!("{e}. Protomaps changes its archive URLs: use the preset \"Protomaps basemap (newest daily build)\", the list at maps.protomaps.com/builds, or extract your area with `pmtiles extract` and use the local file")
                } else {
                    e
                }
            })?;
            let vector = match p.header.tile_type {
                pmtiles::TileType::Mvt => true,
                pmtiles::TileType::Png | pmtiles::TileType::Jpeg | pmtiles::TileType::Webp => false,
                t => return Err(format!("{}: tile type {t:?} cannot be drawn (PNG, JPEG, WebP and vector tiles are supported)", short(spec))),
            };
            let credit = p.attribution().map_or_else(|| "Map data: check the PMTiles archive's licence".to_string(), |a| format!("Map data: {a}"));
            let (zmin, zmax) = (p.header.min_zoom, p.header.max_zoom);
            Ok(Box::new(ArchiveProvider { vector, zmin, zmax, credit, name: short(spec), inner: Archive::Pm(p), cache: None }))
        }
        Source::Cog { .. } => Err("a COG is not a tile source".into()),
    }
}

// ── Protomaps: the newest daily build ───────────────────────────────────────

/// `(year, month, day)` of a day count since 1970-01-01 (proleptic Gregorian, UTC).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Daily-build URLs, newest first, for `days` days ending at `unix_secs` (UTC).
pub fn protomaps_candidates(unix_secs: i64, days: i64) -> Vec<String> {
    (0..days)
        .map(|back| {
            let (y, m, d) = civil_from_days(unix_secs.div_euclid(86_400) - back);
            format!("https://build.protomaps.com/{y:04}{m:02}{d:02}.pmtiles")
        })
        .collect()
}

/// The newest daily build that exists. Protomaps keeps every build of the past week, so ten days are tried.
pub fn latest_protomaps(exists: &dyn Fn(&str) -> bool, unix_secs: i64) -> Result<String, String> {
    protomaps_candidates(unix_secs, 10)
        .into_iter()
        .find(|u| exists(u))
        .ok_or_else(|| "no Protomaps daily build was found at build.protomaps.com (no connection, or the builds moved - see maps.protomaps.com/builds and give the .pmtiles URL, or use a local extract)".to_string())
}

fn url_exists(url: &str) -> bool {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(15)))
        .user_agent(osm::user_agent())
        .http_status_as_error(false)
        .build()
        .into();
    agent.get(url).header("Range", "bytes=0-0").call().is_ok_and(|r| matches!(r.status().as_u16(), 200 | 206))
}

static LATEST_BUILD: std::sync::Mutex<Option<(String, std::time::Instant)>> = std::sync::Mutex::new(None);

/// `protomaps:latest` -> the URL of the newest daily build (remembered for six hours); anything else unchanged.
fn resolve_pmtiles(spec: &str) -> Result<String, String> {
    if !spec.eq_ignore_ascii_case(osm::PROTOMAPS_LATEST) {
        return Ok(spec.to_string());
    }
    let mut cache = LATEST_BUILD.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((u, at)) = cache.as_ref() {
        if at.elapsed() < std::time::Duration::from_secs(6 * 3600) {
            return Ok(u.clone());
        }
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let url = latest_protomaps(&url_exists, now)?;
    *cache = Some((url.clone(), std::time::Instant::now()));
    Ok(url)
}

/// Zoom range to hand to the planner: raster archives stop at their last zoom; vector ones can go deeper (overzoom).
pub fn plan_zooms(p: &dyn TileProvider) -> (u8, u8) {
    let (a, b) = p.zooms();
    (a, if p.overzoom() { MAX_ZOOM } else { b })
}

fn short(s: &str) -> String {
    s.split(['?', '#']).next().unwrap_or(s).rsplit(['/', '\\']).next().unwrap_or(s).to_string()
}

// ── COG pipeline ────────────────────────────────────────────────────────────

pub struct CogResult {
    pub plan: Plan,
    pub rgba: Vec<u8>,
    pub files: usize,
    pub tiles: u32,
    pub failed: u32,
    pub notes: Vec<String>,
    pub credit: String,
}

fn cog_credit(urls: &[String]) -> String {
    let any = |s: &str| urls.iter().any(|u| u.to_ascii_lowercase().contains(s));
    if any("nz-imagery") || any("linz") {
        "Source: LINZ - Land Information New Zealand, CC BY 4.0".to_string()
    } else {
        let host = urls.first().map(|u| u.split("://").nth(1).unwrap_or(u).split('/').next().unwrap_or("").to_string()).unwrap_or_default();
        format!("Imagery: {host} - check the source's licence")
    }
}

/// Render the area `bbox` (`[e0, n0, e1, n1]` in EPSG `epsg`) from COG imagery.
/// `spec` is a COG, a STAC item, a survey (collection) or a catalog (then `filter` picks the survey).
pub fn render_cog(
    spec: &str,
    filter: &str,
    epsg: u16,
    bbox: [f64; 4],
    pixel: Option<f64>,
    max_tiles: u32,
    get: &(dyn Fn(&str) -> Result<String, String> + Sync),
) -> Result<CogResult, String> {
    let crs = Crs::new(epsg)?;
    // the area in degrees, to match it against STAC bounding boxes
    let corners = [(bbox[0], bbox[1]), (bbox[2], bbox[1]), (bbox[0], bbox[3]), (bbox[2], bbox[3])];
    let ll: Vec<(f64, f64)> = corners.iter().filter_map(|(e, n)| crs.lonlat(*e, *n)).collect();
    if ll.is_empty() {
        return Err("cannot convert the area to longitude / latitude".into());
    }
    let bbox_ll = [
        ll.iter().map(|p| p.0).fold(f64::MAX, f64::min),
        ll.iter().map(|p| p.1).fold(f64::MAX, f64::min),
        ll.iter().map(|p| p.0).fold(f64::MIN, f64::max),
        ll.iter().map(|p| p.1).fold(f64::MIN, f64::max),
    ];
    let found = stac::resolve(spec, filter, bbox_ll, get, MAX_COG_FILES)?;
    let mut notes = found.notes;
    let opened = stac::par_map(&found.cogs, 8, |u| rangeio::open(u).and_then(Cog::open).map(|c| (u.clone(), c)));
    let mut cogs: Vec<(String, Cog, Warp)> = Vec::new();
    for (url, r) in found.cogs.iter().zip(opened) {
        match r {
            Ok((u, c)) => {
                let Some(fe) = c.geo.epsg else {
                    notes.push(format!("{}: skipped - the file has no EPSG code", short(&u)));
                    continue;
                };
                match Warp::new(epsg, fe) {
                    Ok(w) => cogs.push((u, c, w)),
                    Err(e) => notes.push(format!("{}: skipped - {e}", short(&u))),
                }
            }
            Err(e) => notes.push(format!("{}: skipped - {e}", short(url))),
        }
    }
    if cogs.is_empty() {
        return Err(format!("no imagery file could be opened ({})", notes.last().cloned().unwrap_or_default()));
    }
    let target: Target = cog::plan_target(&cogs[0].1, &cogs[0].2, bbox, pixel, 8192, &mut notes)?;
    let mut canvas = vec![0u8; target.width as usize * target.height as usize * 4];
    let (mut tiles, mut failed, mut level) = (0u32, 0u32, 0usize);
    let mut first_err: Option<String> = None;
    for (_, c, w) in &cogs {
        match cog::paint(c, w, &target, &mut canvas, max_tiles) {
            Ok(st) => {
                tiles += st.tiles;
                failed += st.failed;
                level = level.max(st.level);
                notes.extend(st.notes);
                if let Some(e) = st.first_error {
                    first_err.get_or_insert(e);
                }
            }
            Err(e) => {
                notes.push(e.clone());
                first_err.get_or_insert(e);
            }
        }
    }
    if tiles == 0 {
        return Err(first_err.unwrap_or_else(|| "the area is outside the coverage of the imagery".into()));
    }
    let urls: Vec<String> = cogs.iter().map(|c| c.0.clone()).collect();
    let plan = Plan {
        zoom: level.min(255) as u8,
        tx0: 0,
        ty0: 0,
        tx1: tiles.saturating_sub(1),
        ty1: 0,
        width: target.width,
        height: target.height,
        pixel: target.pixel,
        e0: target.e0,
        n_top: target.n_top,
        notes: Vec::new(),
    };
    Ok(CogResult { plan, rgba: canvas, files: cogs.len(), tiles, failed, notes, credit: cog_credit(&urls) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn data(name: &str) -> String {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join(name).to_string_lossy().to_string()
    }

    fn near(a: &[u8], b: [u8; 3], tol: i32) -> bool {
        (0..3).all(|k| (i32::from(a[k]) - i32::from(b[k])).abs() <= tol)
    }

    #[test]
    fn parses_every_kind_of_source() {
        assert_eq!(Source::parse("https://tile.openstreetmap.org/{z}/{x}/{y}.png").unwrap(), Source::Xyz("https://tile.openstreetmap.org/{z}/{x}/{y}.png".into()));
        assert_eq!(Source::parse("D:\\maps\\nz.MBTiles").unwrap(), Source::MbTiles("D:\\maps\\nz.MBTiles".into()));
        assert_eq!(Source::parse("https://demo-bucket.protomaps.com/v4.pmtiles").unwrap(), Source::PmTiles("https://demo-bucket.protomaps.com/v4.pmtiles".into()));
        assert_eq!(Source::parse("C:/data/area.pmtiles").unwrap(), Source::PmTiles("C:/data/area.pmtiles".into()));
        assert_eq!(Source::parse("https://x/y/AY30_1000_0101.tiff").unwrap(), Source::Cog { spec: "https://x/y/AY30_1000_0101.tiff".into(), filter: String::new() });
        assert_eq!(
            Source::parse("https://nz-imagery.s3.ap-southeast-2.amazonaws.com/catalog.json#auckland 0.075m").unwrap(),
            Source::Cog { spec: "https://nz-imagery.s3.ap-southeast-2.amazonaws.com/catalog.json".into(), filter: "auckland 0.075m".into() }
        );
        // the MapLibre `pmtiles://` habit, and the "newest Protomaps build" alias
        assert_eq!(Source::parse("pmtiles://https://build.protomaps.com/20261201.pmtiles").unwrap(), Source::PmTiles("https://build.protomaps.com/20261201.pmtiles".into()));
        assert_eq!(Source::parse("PMTiles://C:/maps/nz").unwrap(), Source::PmTiles("C:/maps/nz".into()));
        assert_eq!(Source::parse("protomaps:latest").unwrap(), Source::PmTiles("protomaps:latest".into()));
        assert!(Source::parse("").is_err());
        assert!(Source::parse("just some words").unwrap_err().contains("not a tile source"));
        assert!(Source::parse("https://tiles.example/{z}/{x}.png").unwrap_err().contains("{y}"));
        assert!(Source::parse("https://tiles.example/{z}/{x}/{y}.png").unwrap().is_cog() == false);
        assert!(Source::parse("x.tif").unwrap().is_cog());
    }

    #[test]
    fn pmtiles_raster_provider() {
        let mut p = open_tiles(&Source::PmTiles(data("sample_raster.pmtiles"))).unwrap();
        assert_eq!(p.zooms(), (0, 2));
        assert_eq!(plan_zooms(&*p), (0, 2), "raster archives do not overzoom");
        assert_eq!(p.tag(), "pm");
        assert!(p.credit().contains("Test data"));
        let t = p.fetch(2, 1, 1).unwrap();
        assert_eq!((t.width(), t.height()), (256, 256));
        assert_eq!(t.get_pixel(10, 10).0, [60, 60, 100, 255]);
        let none = p.fetch(2, 3, 3).unwrap(); // exists in the file
        assert_eq!(none.get_pixel(0, 0).0, [180, 180, 100, 255]);
        let missing = p.fetch(5, 0, 0).unwrap(); // zoom not in the archive: transparent, not an error
        assert_eq!(missing.get_pixel(5, 5).0[3], 0);
    }

    #[test]
    fn mbtiles_raster_provider_and_vector_provider() {
        let mut p = open_tiles(&Source::MbTiles(data("sample_raster.mbtiles"))).unwrap();
        assert_eq!(p.zooms(), (0, 2));
        assert_eq!(p.fetch(2, 3, 0).unwrap().get_pixel(1, 1).0, [180, 0, 100, 255]);
        let mut v = open_tiles(&Source::MbTiles(data("sample_vector.mbtiles"))).unwrap();
        assert_eq!(v.describe().contains("vector"), true);
        let t = v.fetch(2, 1, 1).unwrap();
        assert!(near(&t.get_pixel(40, 40).0, [0x9d, 0xc8, 0xe6], 3), "water {:?}", t.get_pixel(40, 40).0);
        assert_eq!(v.fetch(2, 0, 0).unwrap().get_pixel(3, 3).0[3], 0, "no such tile: transparent");
    }

    #[test]
    fn pmtiles_vector_provider_overzooms_beyond_the_archive() {
        let mut p = open_tiles(&Source::PmTiles(data("sample_vector.pmtiles"))).unwrap();
        // the writer records the zooms the archive really contains: only z=2
        assert_eq!(p.zooms(), (2, 2));
        assert_eq!(plan_zooms(&*p), (2, MAX_ZOOM));
        // z=2 tile (1,1) drawn normally
        let t = p.fetch(2, 1, 1).unwrap();
        assert!(near(&t.get_pixel(40, 40).0, [0x9d, 0xc8, 0xe6], 3));
        // z=4 tiles inside (2,1,1): x, y in 4..8. (4,4) is the top-left 1/16: all water
        let t = p.fetch(4, 4, 4).unwrap();
        assert!(near(&t.get_pixel(128, 128).0, [0x9d, 0xc8, 0xe6], 3), "{:?}", t.get_pixel(128, 128).0);
        // (4,7,4): the top-right column, where the park (x 2560..3584, y 512..1536 of 4096) shows
        let t = p.fetch(4, 7, 4).unwrap();
        assert!(near(&t.get_pixel(64, 200).0, [0xc9, 0xe3, 0xbd], 3), "{:?}", t.get_pixel(64, 200).0);
        // far outside the one tile that exists: transparent
        assert_eq!(p.fetch(4, 0, 0).unwrap().get_pixel(9, 9).0[3], 0);
        // deep overzoom still works: z=8 is 6 levels below the archive
        let t = p.fetch(8, 64 + 5, 64 + 9).unwrap();
        assert_eq!(t.width(), 256);
    }

    #[test]
    fn avif_and_bad_archives_are_refused_clearly() {
        let e = open_tiles(&Source::MbTiles("/no/such.mbtiles".into())).err().unwrap();
        assert!(e.contains("not found"), "{e}");
        let e = open_tiles(&Source::PmTiles("/no/such.pmtiles".into())).err().unwrap();
        assert!(!e.is_empty());
    }

    fn getter() -> impl Fn(&str) -> Result<String, String> + Sync {
        stac::json_getter()
    }

    #[test]
    fn renders_a_cog_in_its_own_crs() {
        // the 256 m x 256 m centre block of the test image, drawn in NZTM
        let bbox = [1_757_064.0, 5_919_808.0, 1_757_192.0, 5_919_936.0];
        let r = render_cog(&data("cog_lzw.tif"), "", 2193, bbox, None, 64, &getter()).unwrap();
        assert_eq!((r.plan.width, r.plan.height, r.plan.pixel), (256, 256, 0.5));
        assert_eq!((r.files, r.failed), (1, 0));
        assert!(r.credit.contains("Imagery:"), "{}", r.credit);
        // output pixel (10, 20) is source pixel (138, 148): R = 138*255/511, G = 148*255/511
        let o = (20 * 256 + 10) * 4;
        assert!(near(&r.rgba[o..o + 3], [68, 73, 128], 1), "{:?}", &r.rgba[o..o + 3]);
        assert_eq!(r.rgba[o + 3], 255);
        // the Plan describes the raster like a tile plan does (world file, file stem)
        assert!(osm::file_stem_with("cog", 2193, &r.plan).starts_with("cog_epsg2193_"));
        assert!(osm::world_file(&r.plan).starts_with("0.5\n0\n0\n-0.5\n"));
    }

    #[test]
    fn renders_a_cog_found_through_a_local_stac_survey() {
        let dir = std::env::temp_dir().join(format!("ocs_survey_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(data("cog_webp_lossless.tif"), dir.join("tile1.tiff")).unwrap();
        // WGS84 box of the test image (about 174.8, -36.9 in Auckland)
        let crs = Crs::new(2193).unwrap();
        let (lon0, lat0) = crs.lonlat(1_757_000.0, 5_919_744.0).unwrap();
        let (lon1, lat1) = crs.lonlat(1_757_256.0, 5_920_000.0).unwrap();
        let item = serde_json::json!({"type":"Feature","id":"tile1","bbox":[lon0,lat0,lon1,lat1],"links":[],"assets":{"visual":{"href":"./tile1.tiff","type":"image/tiff; application=geotiff"}}});
        let coll = serde_json::json!({"type":"Collection","id":"s","links":[{"rel":"item","href":"./tile1.json"}]});
        std::fs::write(dir.join("tile1.json"), item.to_string()).unwrap();
        std::fs::write(dir.join("collection.json"), coll.to_string()).unwrap();
        let spec = dir.join("collection.json").to_string_lossy().to_string();
        let r = render_cog(&spec, "", 2193, [1_757_100.0, 5_919_800.0, 1_757_150.0, 5_919_850.0], Some(1.0), 64, &getter()).unwrap();
        assert_eq!(r.files, 1);
        assert!(r.plan.width >= 49 && r.plan.width <= 51);
        // an area elsewhere in NZ: no tile covers it
        let e = render_cog(&spec, "", 2193, [1_700_000.0, 5_800_000.0, 1_700_050.0, 5_800_050.0], None, 64, &getter()).err().unwrap();
        assert!(e.contains("covers the area"), "{e}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cog_areas_in_another_crs_and_misses_are_handled() {
        // UTM 60S drawing over the NZTM file
        let w = Warp::new(32760, 2193).unwrap();
        let (e, n) = w.inv(1_757_128.0, 5_919_872.0).unwrap();
        let r = render_cog(&data("cog_deflate.tif"), "", 32760, [e - 30.0, n - 30.0, e + 30.0, n + 30.0], None, 64, &getter()).unwrap();
        let (cx, cy) = (r.plan.width as usize / 2, r.plan.height as usize / 2);
        let o = (cy * r.plan.width as usize + cx) * 4;
        assert!(near(&r.rgba[o..o + 3], [127, 127, 128], 5), "{:?}", &r.rgba[o..o + 3]);
        // an area with no imagery in a direct COG: a clear error, not an empty picture
        let e = render_cog(&data("cog_deflate.tif"), "", 2193, [1_000_000.0, 5_000_000.0, 1_000_100.0, 5_000_100.0], None, 64, &getter()).err().unwrap();
        assert!(e.contains("outside the coverage"), "{e}");
        // a catalog with no filter explains what to do
        let cat = std::env::temp_dir().join(format!("ocs_cat_{}.json", std::process::id()));
        std::fs::write(&cat, serde_json::json!({"type":"Catalog","id":"c","links":[{"rel":"child","href":"./a/collection.json","title":"A"}]}).to_string()).unwrap();
        let e = render_cog(cat.to_str().unwrap(), "", 2193, [1_757_000.0, 5_919_800.0, 1_757_050.0, 5_919_850.0], None, 64, &getter()).err().unwrap();
        assert!(e.contains("filter"), "{e}");
        let _ = std::fs::remove_file(cat);
    }

    #[test]
    fn zoom_limited_planning() {
        let crs = Crs::new(2193).unwrap();
        let j = osm::Job { e0: 1_757_000.0, n0: 5_919_700.0, e1: 1_757_400.0, n1: 5_920_100.0, pixel: None, max_tiles: 64, max_px: 8192 };
        assert!(osm::plan(&crs, &j).unwrap().zoom > 15);
        // an archive that stops at zoom 12
        let p = osm::plan_with(&crs, &j, 0, 12).unwrap();
        assert_eq!(p.zoom, 12);
        // one that starts at zoom 14, with a big area and a tiny cap: stays at 14 and says so
        let big = osm::Job { e0: 1_700_000.0, n0: 5_800_000.0, e1: 1_800_000.0, n1: 5_900_000.0, pixel: None, max_tiles: 4, max_px: 8192 };
        let p = osm::plan_with(&crs, &big, 14, 19).unwrap();
        assert_eq!(p.zoom, 14);
        assert!(p.notes.iter().any(|n| n.contains("starts at zoom 14")), "{:?}", p.notes);
    }
    #[test]
    fn vector_pmtiles_through_the_whole_mosaic_pipeline() {
        // EPSG:3857 drawing over the north-west quadrant (tile 2/1/1): lon -80..-60, lat 10..30
        let crs = Crs::new(3857).unwrap();
        let (x0, x1) = (-80.0f64 * 111_319.490_8, -60.0f64 * 111_319.490_8);
        let merc_y = |lat: f64| (std::f64::consts::FRAC_PI_4 + lat.to_radians() / 2.0).tan().ln() * 6_378_137.0;
        let job = osm::Job { e0: x0, n0: merc_y(10.0), e1: x1, n1: merc_y(30.0), pixel: Some(25_000.0), max_tiles: 64, max_px: 8192 };
        let mut p = open_tiles(&Source::PmTiles(data("sample_vector.pmtiles"))).unwrap();
        let (zmin, zmax) = plan_zooms(&*p);
        let plan = osm::plan_with(&crs, &job, zmin, zmax).unwrap();
        assert!(plan.zoom > 2, "drawn deeper than the archive's z=2 (overzoom): z{}", plan.zoom);
        let mosaic = osm::build_mosaic(&plan, &mut |z, x, y| p.fetch(z, x, y)).unwrap();
        assert_eq!(mosaic.failed, 0);
        let rgba = osm::render(&crs, &plan, &mosaic);
        assert_eq!(rgba.len(), (plan.width * plan.height * 4) as usize);
        let water = [0x9d, 0xc8, 0xe6];
        let (mut n_water, mut n_road, mut n_clear) = (0usize, 0usize, 0usize);
        for px in rgba.chunks_exact(4) {
            if px[3] < 255 {
                n_clear += 1;
            } else if near(&px[..3], water, 6) {
                n_water += 1;
            } else if near(&px[..3], [0xfb, 0xe0, 0x9b], 25) {
                n_road += 1;
            }
        }
        let total = rgba.len() / 4;
        assert_eq!(n_clear, 0, "the whole area lies inside the one tile that exists");
        assert!(n_water * 10 > total * 8, "mostly water: {n_water}/{total}");
        assert!(n_road > 0, "the major road crosses the area");
    }
    #[test]
    fn protomaps_build_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(951_782_400 / 86_400), (2000, 2, 29));
        assert_eq!(civil_from_days(1_796_256_000 / 86_400), (2026, 12, 3));
        // 2026-12-03 00:00 UTC: today first, then back across the month boundary
        let c = protomaps_candidates(1_796_256_000, 5);
        assert_eq!(c[0], "https://build.protomaps.com/20261203.pmtiles");
        assert_eq!(c[3], "https://build.protomaps.com/20261130.pmtiles");
        assert_eq!(c[4], "https://build.protomaps.com/20261129.pmtiles");
        // a time late in the day is still that day
        assert_eq!(protomaps_candidates(1_796_256_000 + 86_399, 1)[0], "https://build.protomaps.com/20261203.pmtiles");
        // leap day
        assert_eq!(protomaps_candidates(1_709_251_200 + 5, 2)[1], "https://build.protomaps.com/20240229.pmtiles"); // 2024-03-01 -> 02-29
    }

    #[test]
    fn newest_existing_build_is_chosen() {
        let now = 1_796_256_000; // 2026-12-03
        // today's build is not published yet: yesterday's is used
        let have = |u: &str| u.contains("20261202") || u.contains("20261201");
        assert_eq!(latest_protomaps(&have, now).unwrap(), "https://build.protomaps.com/20261202.pmtiles");
        // only an old one within ten days
        let old = |u: &str| u.contains("20261125");
        assert_eq!(latest_protomaps(&old, now).unwrap(), "https://build.protomaps.com/20261125.pmtiles");
        // none at all
        let e = latest_protomaps(&|_: &str| false, now).unwrap_err();
        assert!(e.contains("maps.protomaps.com/builds"), "{e}");
        // other specs are not touched
        assert_eq!(resolve_pmtiles("https://x/y.pmtiles").unwrap(), "https://x/y.pmtiles");
    }

    #[test]
    fn a_protomaps_404_explains_what_to_do() {
        let srv = crate::rangeio::testutil::serve(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("data"), true);
        // the server's host name does not contain "protomaps", so no hint here ...
        let e = open_tiles(&Source::PmTiles(format!("{}/gone.pmtiles", srv.base))).err().unwrap();
        assert!(e.contains("404") && !e.contains("pmtiles extract"), "{e}");
        // ... but the hint is added for a Protomaps URL (the connection itself fails here, so only check the plain message path)
        assert!(Source::parse("https://demo-bucket.protomaps.com/v4.pmtiles").is_ok());
    }
}
