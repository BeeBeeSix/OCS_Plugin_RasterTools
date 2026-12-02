//! Mapbox Vector Tile (MVT, protobuf) decoder and a small renderer.
//!
//! Protomaps basemaps (PMTiles) and OpenMapTiles MBTiles are *vector* tiles,
//! so they have to be drawn before they can become an image. This draws
//! areas and lines only, in a fixed light style — no labels, icons or
//! fonts — which is what a drawing underlay needs. Two layer schemas are
//! understood:
//!
//! * **Protomaps** (`earth`, `water`, `landuse`, `natural`, `roads`, `buildings`, `boundaries`, `transit`, `physical_line`)
//! * **OpenMapTiles** (`water`, `waterway`, `landcover`, `landuse`, `park`, `transportation`, `building`, `boundary`, `aeroway`)
//!
//! Vector tiles have no resolution, so a tile can be drawn larger than its
//! zoom ("overzoom"): [`View`] picks a sub-square of a parent tile, which
//! keeps edges crisp far beyond the archive's maximum zoom.

use std::collections::HashMap;
use tiny_skia::{Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, StrokeDash, Transform};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Geom {
    Point,
    Line,
    Polygon,
}

#[derive(Debug, Clone)]
pub struct Feature {
    pub geom: Geom,
    pub props: HashMap<String, String>,
    /// Lines, or polygon rings, in tile units (`0..extent`, y down).
    pub parts: Vec<Vec<(f32, f32)>>,
}

#[derive(Debug, Clone)]
pub struct Layer {
    pub name: String,
    pub extent: u32,
    pub features: Vec<Feature>,
}

// ── Protobuf ────────────────────────────────────────────────────────────────

struct Pb<'a> {
    b: &'a [u8],
    i: usize,
}

enum Wire<'a> {
    Varint(u64),
    Len(&'a [u8]),
    Skip,
}

impl<'a> Pb<'a> {
    fn new(b: &'a [u8]) -> Self {
        Pb { b, i: 0 }
    }
    fn varint(&mut self) -> Option<u64> {
        let (mut v, mut shift) = (0u64, 0u32);
        loop {
            let byte = *self.b.get(self.i)?;
            self.i += 1;
            v |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(v);
            }
            shift += 7;
            if shift > 63 {
                return None;
            }
        }
    }
    fn next(&mut self) -> Option<(u32, Wire<'a>)> {
        if self.i >= self.b.len() {
            return None;
        }
        let key = self.varint()?;
        let (field, wt) = ((key >> 3) as u32, key & 7);
        let w = match wt {
            0 => Wire::Varint(self.varint()?),
            2 => {
                let n = self.varint()? as usize;
                let s = self.b.get(self.i..self.i.checked_add(n)?)?;
                self.i += n;
                Wire::Len(s)
            }
            1 => {
                self.i = self.i.checked_add(8).filter(|e| *e <= self.b.len())?;
                Wire::Skip
            }
            5 => {
                self.i = self.i.checked_add(4).filter(|e| *e <= self.b.len())?;
                Wire::Skip
            }
            _ => return None,
        };
        Some((field, w))
    }
}

fn zigzag(v: u32) -> i32 {
    ((v >> 1) as i32) ^ -((v & 1) as i32)
}

fn packed_u32(b: &[u8]) -> Vec<u32> {
    let mut p = Pb::new(b);
    let mut v = Vec::new();
    while p.i < b.len() {
        match p.varint() {
            Some(x) => v.push(x as u32),
            None => break,
        }
    }
    v
}

/// A feature value as text (strings, numbers and booleans alike).
fn value_text(b: &[u8]) -> String {
    let mut p = Pb::new(b);
    let mut out = String::new();
    while let Some((f, w)) = p.next() {
        match (f, w) {
            (1, Wire::Len(s)) => out = String::from_utf8_lossy(s).to_string(),
            (4 | 5, Wire::Varint(v)) => out = v.to_string(),
            (6, Wire::Varint(v)) => out = zigzag(v as u32).to_string(),
            (7, Wire::Varint(v)) => out = (v != 0).to_string(),
            _ => {}
        }
    }
    out
}

fn decode_geometry(cmds: &[u32], geom: Geom) -> Vec<Vec<(f32, f32)>> {
    let mut parts: Vec<Vec<(f32, f32)>> = Vec::new();
    let (mut x, mut y) = (0i32, 0i32);
    let mut cur: Vec<(f32, f32)> = Vec::new();
    let mut i = 0;
    while i < cmds.len() {
        let (id, count) = (cmds[i] & 7, (cmds[i] >> 3) as usize);
        i += 1;
        match id {
            1 | 2 => {
                for _ in 0..count {
                    let (Some(dx), Some(dy)) = (cmds.get(i), cmds.get(i + 1)) else { return parts };
                    i += 2;
                    x += zigzag(*dx);
                    y += zigzag(*dy);
                    if id == 1 {
                        if !cur.is_empty() {
                            parts.push(std::mem::take(&mut cur));
                        }
                        if geom == Geom::Point {
                            parts.push(vec![(x as f32, y as f32)]);
                            continue;
                        }
                    }
                    cur.push((x as f32, y as f32));
                }
            }
            7 => {
                if let Some(first) = cur.first().copied() {
                    cur.push(first); // close the ring
                }
                if !cur.is_empty() {
                    parts.push(std::mem::take(&mut cur));
                }
            }
            _ => return parts,
        }
    }
    if !cur.is_empty() {
        parts.push(cur);
    }
    parts
}

/// Decode an (uncompressed) MVT.
pub fn decode(bytes: &[u8]) -> Result<Vec<Layer>, String> {
    let mut layers = Vec::new();
    let mut p = Pb::new(bytes);
    while let Some((f, w)) = p.next() {
        let (3, Wire::Len(lb)) = (f, w) else { continue };
        let (mut name, mut extent) = (String::new(), 4096u32);
        let (mut keys, mut values): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
        let mut raw_features: Vec<&[u8]> = Vec::new();
        let mut lp = Pb::new(lb);
        while let Some((lf, lw)) = lp.next() {
            match (lf, lw) {
                (1, Wire::Len(s)) => name = String::from_utf8_lossy(s).to_string(),
                (2, Wire::Len(s)) => raw_features.push(s),
                (3, Wire::Len(s)) => keys.push(String::from_utf8_lossy(s).to_string()),
                (4, Wire::Len(s)) => values.push(value_text(s)),
                (5, Wire::Varint(v)) => extent = v as u32,
                _ => {}
            }
        }
        let mut features = Vec::new();
        for fb in raw_features {
            let (mut geom, mut tags, mut cmds) = (None, Vec::new(), Vec::new());
            let mut fp = Pb::new(fb);
            while let Some((ff, fw)) = fp.next() {
                match (ff, fw) {
                    (2, Wire::Len(s)) => tags = packed_u32(s),
                    (3, Wire::Varint(v)) => {
                        geom = match v {
                            1 => Some(Geom::Point),
                            2 => Some(Geom::Line),
                            3 => Some(Geom::Polygon),
                            _ => None,
                        }
                    }
                    (4, Wire::Len(s)) => cmds = packed_u32(s),
                    _ => {}
                }
            }
            let Some(geom) = geom else { continue };
            let props = tags
                .chunks_exact(2)
                .filter_map(|t| Some((keys.get(t[0] as usize)?.clone(), values.get(t[1] as usize)?.clone())))
                .collect();
            features.push(Feature { geom, props, parts: decode_geometry(&cmds, geom) });
        }
        layers.push(Layer { name: name.to_lowercase(), extent: extent.max(1), features });
    }
    if layers.is_empty() && !bytes.is_empty() {
        return Err("no layers found in the vector tile (is it still compressed?)".into());
    }
    Ok(layers)
}

// ── Style ───────────────────────────────────────────────────────────────────

const EARTH: [u8; 3] = [0xe9, 0xe5, 0xdc];
const WATER: [u8; 3] = [0x9d, 0xc8, 0xe6];
const PARK: [u8; 3] = [0xc9, 0xe3, 0xbd];
const WOOD: [u8; 3] = [0xb4, 0xd6, 0xa4];
const FARM: [u8; 3] = [0xe3, 0xe8, 0xc9];
const SAND: [u8; 3] = [0xf1, 0xe7, 0xc3];
const ICE: [u8; 3] = [0xf3, 0xf8, 0xfb];
const URBAN: [u8; 3] = [0xdc, 0xd8, 0xd0];
const CAMPUS: [u8; 3] = [0xe9, 0xd9, 0xc6];
const BUILDING: [u8; 3] = [0xd3, 0xcc, 0xc2];
const BUILDING_EDGE: [u8; 3] = [0xb9, 0xb1, 0xa5];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Road {
    Highway,
    Major,
    Medium,
    Minor,
    Path,
    Rail,
}

fn prop<'a>(f: &'a Feature, keys: &[&str]) -> &'a str {
    keys.iter().find_map(|k| f.props.get(*k)).map_or("", String::as_str)
}

fn road_class(f: &Feature) -> Road {
    match prop(f, &["kind", "class"]) {
        "highway" | "motorway" | "trunk" | "motorway_link" | "trunk_link" => Road::Highway,
        "major_road" | "primary" | "primary_link" => Road::Major,
        "medium_road" | "secondary" | "tertiary" | "secondary_link" | "tertiary_link" => Road::Medium,
        "rail" | "railway" | "transit" | "light_rail" | "subway" | "tram" => Road::Rail,
        "path" | "track" | "pedestrian" | "footway" | "cycleway" | "bridleway" | "steps" => Road::Path,
        _ => Road::Minor,
    }
}

/// Fill colour for an area of the land-cover / land-use style layers.
fn area_color(layer: &str, f: &Feature) -> Option<[u8; 3]> {
    let k = prop(f, &["kind", "class", "subclass"]).to_ascii_lowercase();
    let sub = prop(f, &["kind_detail", "subclass"]).to_ascii_lowercase();
    let any = |words: &[&str]| words.iter().any(|w| k.contains(w) || sub.contains(w));
    if layer == "park" {
        return Some(PARK);
    }
    if any(&["forest", "wood"]) {
        Some(WOOD)
    } else if any(&["park", "garden", "grass", "meadow", "golf", "pitch", "recreation", "playground", "cemetery", "village_green", "nature_reserve", "protected", "scrub", "heath", "wetland"]) {
        Some(PARK)
    } else if any(&["farm", "orchard", "vineyard", "allotment", "agricultur", "crop"]) {
        Some(FARM)
    } else if any(&["beach", "sand", "desert", "bare_rock", "rock"]) {
        Some(SAND)
    } else if any(&["glacier", "ice", "snow"]) {
        Some(ICE)
    } else if any(&["industrial", "commercial", "retail", "railway", "quarry", "military", "construction"]) {
        Some(URBAN)
    } else if any(&["school", "university", "college", "hospital", "kindergarten", "aerodrome", "airfield"]) {
        Some(CAMPUS)
    } else {
        None
    }
}

/// Where a tile (or a part of one) is drawn.
#[derive(Debug, Clone, Copy)]
pub struct View {
    /// Output size in pixels (a square).
    pub size: u32,
    /// The source tile is drawn `2^overzoom` times larger; `sub_x, sub_y` pick the output's square within it.
    pub overzoom: u8,
    pub sub_x: u32,
    pub sub_y: u32,
    /// Effective zoom of the drawn area (line widths grow with it).
    pub zoom: u8,
}

fn paint(c: [u8; 3]) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8(c[0], c[1], c[2], 255);
    p.anti_alias = true;
    p
}

fn path_of(parts: &[Vec<(f32, f32)>], close: bool) -> Option<tiny_skia::Path> {
    let mut pb = PathBuilder::new();
    for part in parts {
        if part.len() < 2 {
            continue;
        }
        pb.move_to(part[0].0, part[0].1);
        for p in &part[1..] {
            pb.line_to(p.0, p.1);
        }
        if close {
            pb.close();
        }
    }
    pb.finish()
}

/// Draw the tile; returns straight RGBA, `size × size`, fully opaque.
pub fn render(layers: &[Layer], v: &View) -> Result<Vec<u8>, String> {
    let mut pm = Pixmap::new(v.size, v.size).ok_or("cannot allocate the tile image")?;
    pm.fill(Color::from_rgba8(EARTH[0], EARTH[1], EARTH[2], 255));
    let by_name = |names: &[&str]| -> Vec<&Layer> { names.iter().flat_map(|n| layers.iter().filter(move |l| l.name == *n)).collect() };
    // tile units -> pixels of the output square
    let draw = |extent: u32| -> (Transform, f32) {
        let s = v.size as f32 / extent as f32 * (1u32 << v.overzoom) as f32;
        (Transform::from_scale(s, s).post_translate(-(v.sub_x as f32 * v.size as f32), -(v.sub_y as f32 * v.size as f32)), s)
    };
    // line widths in pixels grow gently with zoom
    let zscale = (0.55 + (f32::from(v.zoom) - 6.0) * 0.1).clamp(0.55, 2.4);

    let fill_areas = |pm: &mut Pixmap, names: &[&str], colour: &dyn Fn(&str, &Feature) -> Option<[u8; 3]>, edge: Option<[u8; 3]>| {
        for l in by_name(names) {
            let (t, s) = draw(l.extent);
            for f in l.features.iter().filter(|f| f.geom == Geom::Polygon) {
                let Some(c) = colour(&l.name, f) else { continue };
                if let Some(path) = path_of(&f.parts, true) {
                    pm.fill_path(&path, &paint(c), FillRule::EvenOdd, t, None);
                    if let Some(e) = edge {
                        let stroke = Stroke { width: 0.6 / s, ..Stroke::default() };
                        pm.stroke_path(&path, &paint(e), &stroke, t, None);
                    }
                }
            }
        }
    };
    let stroke_lines = |pm: &mut Pixmap, l: &Layer, f: &Feature, colour: [u8; 3], width_px: f32, dash: Option<(f32, f32)>| {
        let (t, s) = draw(l.extent);
        let Some(path) = path_of(&f.parts, false) else { return };
        let mut st = Stroke { width: width_px / s, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Stroke::default() };
        if let Some((a, b)) = dash {
            st.dash = StrokeDash::new(vec![a / s, b / s], 0.0);
        }
        pm.stroke_path(&path, &paint(colour), &st, t, None);
    };

    // 1. land cover / use, then water
    fill_areas(&mut pm, &["earth"], &|_, _| Some(EARTH), None);
    fill_areas(&mut pm, &["landcover", "natural", "landuse", "park", "aeroway"], &area_color, None);
    fill_areas(&mut pm, &["water"], &|_, _| Some(WATER), None);
    // river / stream lines
    for l in by_name(&["waterway", "physical_line", "water"]) {
        for f in l.features.iter().filter(|f| f.geom == Geom::Line) {
            let k = prop(f, &["kind", "class"]);
            let w = match k {
                "river" | "canal" => 2.0,
                "stream" | "drain" | "ditch" => 0.9,
                _ => continue,
            };
            stroke_lines(&mut pm, l, f, WATER, w * zscale.max(0.8), None);
        }
    }
    // 2. buildings
    fill_areas(&mut pm, &["buildings", "building"], &|_, _| Some(BUILDING), Some(BUILDING_EDGE));
    // 3. roads: casings first (all classes), then fills, minor classes under major ones
    let roads: Vec<(&Layer, &Feature, Road)> = by_name(&["roads", "transportation", "transit"])
        .into_iter()
        .flat_map(|l| l.features.iter().filter(|f| f.geom == Geom::Line).map(move |f| (l, f, road_class(f))))
        .collect();
    let spec = |r: Road| -> ([u8; 3], [u8; 3], f32) {
        match r {
            Road::Highway => ([0xf7, 0xc2, 0x6a], [0xc9, 0x93, 0x39], 3.4),
            Road::Major => ([0xfb, 0xe0, 0x9b], [0xc9, 0xad, 0x6b], 2.8),
            Road::Medium => ([0xff, 0xf4, 0xcf], [0xc8, 0xc0, 0xa8], 2.2),
            Road::Minor => ([0xff, 0xff, 0xff], [0xc4, 0xbd, 0xb0], 1.5),
            Road::Path => ([0xc8, 0xb8, 0xa4], [0xc8, 0xb8, 0xa4], 0.8),
            Road::Rail => ([0x8d, 0x8d, 0x8d], [0x8d, 0x8d, 0x8d], 1.0),
        }
    };
    let order = [Road::Path, Road::Rail, Road::Minor, Road::Medium, Road::Major, Road::Highway];
    for casing in [true, false] {
        for class in order {
            for (l, f, r) in roads.iter().filter(|r| r.2 == class) {
                let (fillc, casec, w) = spec(*r);
                let w = w * zscale;
                match (casing, r) {
                    (true, Road::Path | Road::Rail) => {}
                    (true, _) => stroke_lines(&mut pm, l, f, casec, w + 1.4 * zscale.max(0.7), None),
                    (false, Road::Path) => stroke_lines(&mut pm, l, f, fillc, w, Some((3.0, 2.0))),
                    (false, Road::Rail) => stroke_lines(&mut pm, l, f, fillc, w, Some((5.0, 3.0))),
                    (false, _) => stroke_lines(&mut pm, l, f, fillc, w, None),
                }
            }
        }
    }
    // 4. boundaries
    for l in by_name(&["boundaries", "boundary"]) {
        for f in l.features.iter().filter(|f| f.geom == Geom::Line) {
            stroke_lines(&mut pm, l, f, [0xa8, 0x98, 0xb4], 1.0, Some((4.0, 2.5)));
        }
    }
    Ok(pm.data().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Vec<u8> {
        std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join("tile_vector.mvt")).unwrap()
    }

    fn px(img: &[u8], size: u32, x: u32, y: u32) -> [u8; 3] {
        let o = ((y * size + x) * 4) as usize;
        [img[o], img[o + 1], img[o + 2]]
    }

    fn near(a: [u8; 3], b: [u8; 3], tol: i32) -> bool {
        (0..3).all(|k| (i32::from(a[k]) - i32::from(b[k])).abs() <= tol)
    }

    const V0: View = View { size: 256, overzoom: 0, sub_x: 0, sub_y: 0, zoom: 12 };

    #[test]
    fn decodes_the_real_encoder_output() {
        let layers = decode(&fixture()).unwrap();
        let names: Vec<&str> = layers.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["earth", "water", "landuse", "roads", "buildings"]);
        let roads = layers.iter().find(|l| l.name == "roads").unwrap();
        assert_eq!(roads.extent, 4096);
        let f = &roads.features[0];
        assert_eq!(f.geom, Geom::Line);
        assert_eq!(f.props.get("kind").map(String::as_str), Some("major_road"));
        assert_eq!(f.props.get("kind_detail").map(String::as_str), Some("primary"));
        assert_eq!(f.parts, vec![vec![(0.0, 3000.0), (4096.0, 3000.0)]]);
        let water = layers.iter().find(|l| l.name == "water").unwrap();
        assert_eq!(water.features[0].geom, Geom::Polygon);
        assert!(water.features[0].parts[0].len() >= 4);
        assert_eq!(water.features[0].parts[0].first(), water.features[0].parts[0].last(), "ring is closed");
    }

    #[test]
    fn renders_areas_and_lines_in_the_right_places() {
        let img = render(&decode(&fixture()).unwrap(), &V0).unwrap();
        assert_eq!(img.len(), 256 * 256 * 4);
        assert!(near(px(&img, 256, 40, 40), WATER, 3), "water {:?}", px(&img, 256, 40, 40));
        assert!(near(px(&img, 256, 230, 60), EARTH, 3), "earth {:?}", px(&img, 256, 230, 60));
        assert!(near(px(&img, 256, 190, 60), PARK, 3), "park {:?}", px(&img, 256, 190, 60));
        assert!(near(px(&img, 256, 176, 176), BUILDING, 3), "building {:?}", px(&img, 256, 176, 176));
        // the road (y = 3000/16 = 187.5) is drawn over both water and earth
        for x in [60u32, 200] {
            let c = px(&img, 256, x, 187);
            assert!(near(c, [0xfb, 0xe0, 0x9b], 12) || near(c, [0xc9, 0xad, 0x6b], 40), "road at x={x}: {c:?}");
            assert!(!near(c, WATER, 10) && !near(c, EARTH, 10));
        }
        assert!(img.chunks_exact(4).all(|p| p[3] == 255), "opaque");
    }

    #[test]
    fn overzoom_draws_a_sub_square_larger() {
        let layers = decode(&fixture()).unwrap();
        // 4x overzoom, the square (1, 1) of 4x4 covers tile units 1024..2048: all water
        let v = View { size: 256, overzoom: 2, sub_x: 1, sub_y: 1, zoom: 14 };
        let img = render(&layers, &v).unwrap();
        for (x, y) in [(10, 10), (128, 128), (245, 245)] {
            assert!(near(px(&img, 256, x, y), WATER, 3), "({x},{y}) {:?}", px(&img, 256, x, y));
        }
        // square (3, 0): tile units x 3072..4096, y 0..1024; the park (2560..3584 x 512..1536) fills its left-bottom part
        let v = View { size: 256, overzoom: 2, sub_x: 3, sub_y: 0, zoom: 14 };
        let img = render(&layers, &v).unwrap();
        assert!(near(px(&img, 256, 64, 200), PARK, 3), "{:?}", px(&img, 256, 64, 200));
        assert!(near(px(&img, 256, 200, 100), EARTH, 3), "{:?}", px(&img, 256, 200, 100));
        // the building (2560..3072) is left of this square
        // square (2, 2) at 4x: units 2048..3072 x 2048..3072 holds the building (2560..3072) and the road at y 3000
        let v = View { size: 256, overzoom: 2, sub_x: 2, sub_y: 2, zoom: 14 };
        let img = render(&layers, &v).unwrap();
        assert!(near(px(&img, 256, 192, 192), BUILDING, 3), "{:?}", px(&img, 256, 192, 192));
        let road_y = ((3000.0 - 2048.0) / 1024.0 * 256.0) as u32; // 238
        let c = px(&img, 256, 100, road_y);
        assert!(!near(c, EARTH, 8) && !near(c, WATER, 8), "road {c:?}");
    }

    #[test]
    fn openmaptiles_layer_names_and_classes() {
        let poly = |x0: f32, y0: f32, x1: f32, y1: f32, props: &[(&str, &str)]| Feature {
            geom: Geom::Polygon,
            props: props.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            parts: vec![vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0)]],
        };
        let line = |y: f32, props: &[(&str, &str)]| Feature {
            geom: Geom::Line,
            props: props.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            parts: vec![vec![(0.0, y), (4096.0, y)]],
        };
        let layers = vec![
            Layer { name: "landcover".into(), extent: 4096, features: vec![poly(0.0, 0.0, 2048.0, 2048.0, &[("class", "wood")])] },
            Layer { name: "water".into(), extent: 4096, features: vec![poly(2048.0, 0.0, 4096.0, 2048.0, &[("class", "lake")])] },
            Layer { name: "building".into(), extent: 4096, features: vec![poly(512.0, 2560.0, 1024.0, 3072.0, &[])] },
            Layer { name: "transportation".into(), extent: 4096, features: vec![line(3500.0, &[("class", "motorway")]), line(1.0, &[("class", "rail")])] },
        ];
        let img = render(&layers, &V0).unwrap();
        assert!(near(px(&img, 256, 40, 40), WOOD, 3));
        assert!(near(px(&img, 256, 200, 40), WATER, 3));
        assert!(near(px(&img, 256, 48, 176), BUILDING, 3));
        let m = px(&img, 256, 128, 218); // y = 3500/16 = 218.75
        assert!(near(m, [0xf7, 0xc2, 0x6a], 14) || near(m, [0xc9, 0x93, 0x39], 40), "motorway {m:?}");
        assert!(near(px(&img, 256, 128, 170), EARTH, 3), "plain earth");
    }

    #[test]
    fn rejects_garbage_and_survives_truncation() {
        assert!(decode(b"definitely not a vector tile").is_err() || decode(b"definitely not a vector tile").unwrap().is_empty());
        let f = fixture();
        for cut in [1usize, 7, 40, 150, f.len() - 1] {
            let _ = decode(&f[..cut]); // must not panic
        }
        assert!(decode(&[]).unwrap().is_empty());
        // a gzip stream is not an MVT
        assert!(decode(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3]).is_err());
    }

    #[test]
    fn zigzag_and_geometry_commands() {
        assert_eq!([zigzag(0), zigzag(1), zigzag(2), zigzag(3), zigzag(4)], [0, -1, 1, -2, 2]);
        // MoveTo(1) (25,17); LineTo(2) (+5,+0) (+0,+5); ClosePath
        let cmds = [9, 50, 34, 18, 10, 0, 0, 10, 15];
        let g = decode_geometry(&cmds, Geom::Polygon);
        assert_eq!(g, vec![vec![(25.0, 17.0), (30.0, 17.0), (30.0, 22.0), (25.0, 17.0)]]);
        // points: one MoveTo with two coordinates pairs
        let pts = decode_geometry(&[(2 << 3) | 1, 10, 10, 4, 4], Geom::Point);
        assert_eq!(pts, vec![vec![(5.0, 5.0)], vec![(7.0, 7.0)]]);
    }
}
