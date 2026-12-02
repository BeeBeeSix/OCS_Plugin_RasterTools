//! Reading the drawing's geographic location (GEODATA, model space) to pull
//! its EPSG code. Open CAD Studio v2026.46 writes it with `GEOGRAPHICLOCATION`
//! (or `HostApi::set_geo_location`) as MapGuide XML with an EPSG alias, WKT,
//! or `EPSG:<code>`.

use crate::geoframe::GeoFrame;
use ocs_plugin_api::host::codec::objects::ObjectType;
use ocs_plugin_api::host::{Document, GeoLocation};
use std::sync::atomic::{AtomicBool, Ordering};

/// `RT_GEO OFF` switches the geographic-location adjustment off for the session
/// (images and base maps then use raw CRS coordinates, as before).
static ADJUST: AtomicBool = AtomicBool::new(true);

pub fn adjust_enabled() -> bool {
    ADJUST.load(Ordering::Relaxed)
}

pub fn set_adjust(on: bool) {
    ADJUST.store(on, Ordering::Relaxed);
}

/// EPSG code found in one coordinate-system definition text, if any.
pub fn epsg_from_definition(text: &str) -> Option<u16> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    if t.starts_with('<') {
        return xml_alias_code(t);
    }
    if t.contains('[') {
        return wkt_root_code(t);
    }
    let up = t.to_ascii_uppercase();
    up.strip_prefix("EPSG:").unwrap_or(&up).trim().parse().ok()
}

/// `<Alias id="32610" type="CoordinateSystem">` of a MapGuide definition.
fn xml_alias_code(xml: &str) -> Option<u16> {
    let mut rest = xml;
    while let Some(i) = rest.find("<Alias") {
        let tag_end = rest[i..].find('>').map(|e| i + e)?;
        let tag = &rest[i..tag_end];
        if tag.contains("CoordinateSystem") {
            let id = tag.split("id=\"").nth(1)?.split('"').next()?;
            if let Ok(c) = id.trim().parse() {
                return Some(c);
            }
        }
        rest = &rest[tag_end..];
    }
    None
}

/// EPSG AUTHORITY / ID sitting directly on the root WKT node (a nested GEOGCS
/// authority such as 4326 is not the CRS of the drawing).
fn wkt_root_code(wkt: &str) -> Option<u16> {
    let s: String = wkt.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_ascii_uppercase();
    let b = s.as_bytes();
    let (mut depth, mut quoted, mut found) = (0usize, false, None);
    let mut i = s.find('[')?;
    while i < b.len() {
        match b[i] {
            b'"' => quoted = !quoted,
            b'[' if !quoted => depth += 1,
            b']' if !quoted => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return found;
                }
            }
            _ if quoted || depth != 1 => {}
            _ => {
                for p in ["AUTHORITY[\"EPSG\",\"", "ID[\"EPSG\","] {
                    if s[i..].starts_with(p) {
                        let d: String = s[i + p.len()..].chars().take_while(|c| c.is_ascii_digit()).collect();
                        found = d.parse().ok().or(found);
                        break;
                    }
                }
            }
        }
        i += 1;
    }
    found
}

/// EPSG code of the drawing's model-space geographic location, if one is set.
pub fn drawing_epsg(doc: &Document) -> Option<u16> {
    let ms = doc.block_records.get("*Model_Space")?.handle;
    let dict = doc.extension_dictionary_handle(ms)?;
    let ObjectType::Dictionary(d) = doc.objects.get(&dict)? else { return None };
    for (key, h) in d.entries.iter() {
        if !key.eq_ignore_ascii_case("ACAD_GEOGRAPHICDATA") {
            continue;
        }
        if let Some(ObjectType::GeoData(g)) = doc.objects.get(h) {
            return epsg_from_definition(&g.coordinate_system_definition)
                .or_else(|| epsg_from_definition(&g.coordinate_system_wkt));
        }
    }
    None
}

/// The model-space GEODATA as a drawing ↔ CRS frame, with the EPSG code it is
/// in. `None` when the drawing has no projected geographic location (no
/// GEODATA, no EPSG code, or a geographic CRS in degrees).
///
/// The design point (drawing coordinates) is the reference point (CRS
/// coordinates); north and the unit scale complete the mapping. The unit scale
/// stored in GEODATA is metres per drawing unit, so CRS units per drawing unit
/// is that divided by the CRS's metres per unit.
pub fn drawing_geodata(doc: &Document) -> Option<(u16, GeoFrame)> {
    let ms = doc.block_records.get("*Model_Space")?.handle;
    let dict = doc.extension_dictionary_handle(ms)?;
    let ObjectType::Dictionary(d) = doc.objects.get(&dict)? else { return None };
    for (key, h) in d.entries.iter() {
        if !key.eq_ignore_ascii_case("ACAD_GEOGRAPHICDATA") {
            continue;
        }
        if let Some(ObjectType::GeoData(g)) = doc.objects.get(h) {
            return frame_from_values(
                &g.coordinate_system_definition,
                &g.coordinate_system_wkt,
                [g.design_point.x, g.design_point.y],
                [g.reference_point.x, g.reference_point.y],
                [g.north_direction.x, g.north_direction.y],
                g.horizontal_unit_scale,
            );
        }
    }
    None
}

/// The GEODATA values as a frame (split from [`drawing_geodata`] so it can be
/// tested without a document). `unit_scale` is GEODATA's metres per drawing unit.
fn frame_from_values(
    definition: &str,
    wkt: &str,
    design: [f64; 2],
    reference: [f64; 2],
    north: [f64; 2],
    unit_scale: f64,
) -> Option<(u16, GeoFrame)> {
    let epsg = epsg_from_definition(definition).or_else(|| epsg_from_definition(wkt))?;
    let proj = proj4rs::Proj::from_epsg_code(epsg).ok()?;
    if proj.is_latlong() {
        return None;
    }
    let to_metre = proj.to_meter();
    let to_metre = if to_metre.is_finite() && to_metre > 0.0 { to_metre } else { 1.0 };
    let unit = if unit_scale.is_finite() && unit_scale > 0.0 { unit_scale } else { 1.0 };
    Some((epsg, GeoFrame::new(design, reference, north, unit / to_metre)?))
}

/// Like [`drawing_geodata`], but only when there is something to adjust and
/// `RT_GEO OFF` has not been given.
pub fn active_frame(doc: &Document) -> Option<(u16, GeoFrame)> {
    if !adjust_enabled() {
        return None;
    }
    drawing_geodata(doc).filter(|(_, f)| !f.is_identity())
}

/// A typed coordinate. Tolerates spaces, thousands commas (`1,684,395.5`) and a
/// lone decimal comma (`1684395,5`); `None` for anything that is not a finite number.
pub fn parse_number(s: &str) -> Option<f64> {
    let t: String = s.chars().filter(|c| !c.is_whitespace() && *c != '\'').collect();
    if t.is_empty() {
        return None;
    }
    let t = if t.contains('.') {
        t.replace(',', "")
    } else if t.matches(',').count() == 1 {
        t.replace(',', ".")
    } else {
        t.replace(',', "")
    };
    t.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// North as a drawing vector from an angle in degrees: 0 = along drawing +Y,
/// positive turns north counter-clockwise (so 90 points to drawing -X).
pub fn north_vector(degrees: f64) -> [f64; 2] {
    let r = degrees.to_radians();
    [-r.sin() + 0.0, r.cos() + 0.0]
}

/// True when the EPSG code is a geographic (degrees) system.
pub fn is_geographic(epsg: u16) -> bool {
    proj4rs::Proj::from_epsg_code(epsg).map(|p| p.is_latlong()).unwrap_or(false)
}

/// What `RT_GLRP` hands to the host's `set_geo_location`: the design point
/// (drawing XY) pinned to the reference point (CRS coordinates). Refuses an
/// unknown EPSG code or a non-finite number.
pub fn build_location(epsg: u16, design: [f64; 2], reference: [f64; 2], north_deg: f64) -> Result<GeoLocation, String> {
    if epsg == 0 || proj4rs::Proj::from_epsg_code(epsg).is_err() {
        return Err(tr!(format!("il codice EPSG {epsg} non è noto"), format!("EPSG code {epsg} is not known")));
    }
    if !design.iter().chain(&reference).all(|v| v.is_finite()) || !north_deg.is_finite() {
        return Err(tr!("coordinate non valide".to_string(), "invalid coordinates".to_string()));
    }
    Ok(GeoLocation {
        coordinate_system: format!("EPSG:{epsg}"),
        design_point: [design[0], design[1], 0.0],
        reference_point: [reference[0], reference[1], 0.0],
        north_direction: north_vector(north_deg),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_and_prefixed() {
        assert_eq!(epsg_from_definition("EPSG:32610"), Some(32610));
        assert_eq!(epsg_from_definition(" epsg:2193 "), Some(2193));
        assert_eq!(epsg_from_definition("2193"), Some(2193));
        assert_eq!(epsg_from_definition(""), None);
        assert_eq!(epsg_from_definition("+proj=utm +zone=10"), None);
    }

    #[test]
    fn mapguide_xml() {
        let x = "<?xml version=\"1.0\"?>\n<Dictionary>\n<Alias id=\"32610\" type=\"CoordinateSystem\">\n<ObjectId>UTM84-10N</ObjectId>\n</Alias>\n</Dictionary>";
        assert_eq!(epsg_from_definition(x), Some(32610));
        assert_eq!(epsg_from_definition("<a><Alias id=\"x\" type=\"Other\"></Alias></a>"), None);
    }

    #[test]
    fn wkt_root_only() {
        let w = "PROJCS[\"WGS 84 / UTM zone 10N\",GEOGCS[\"WGS 84\",AUTHORITY[\"EPSG\",\"4326\"]],PROJECTION[\"Transverse_Mercator\"],AUTHORITY[\"EPSG\",\"32610\"]]";
        assert_eq!(epsg_from_definition(w), Some(32610));
        let custom = "PROJCS[\"Custom TM\",GEOGCS[\"WGS 84\",AUTHORITY[\"EPSG\",\"4326\"]],PROJECTION[\"Transverse_Mercator\"]]";
        assert_eq!(epsg_from_definition(custom), None);
        let v2 = "PROJCRS[\"NZGD2000 / NZTM\",BASEGEOGCRS[\"NZGD2000\",ID[\"EPSG\",4167]],ID[\"EPSG\",2193]]";
        assert_eq!(epsg_from_definition(v2), Some(2193));
    }
    #[test]
    fn frame_for_the_reported_nztm_drawing() {
        // EPSG:2193, design point 0,0, reference point 1684395, 6100095 (metre drawing)
        let (code, f) = frame_from_values("EPSG:2193", "", [0.0, 0.0], [1_684_395.0, 6_100_095.0], [0.0, 1.0], 1.0).unwrap();
        assert_eq!(code, 2193);
        assert_eq!(f.scale, 1.0);
        assert!(!f.is_identity());
        let (x, y) = f.to_drawing(1_684_495.0, 6_100_195.0);
        assert!((x - 100.0).abs() < 1e-6 && (y - 100.0).abs() < 1e-6, "{x} {y}");
    }

    #[test]
    fn frame_unit_scale_millimetre_drawing() {
        // GEODATA stores metres per drawing unit: 0.001 for a millimetre drawing
        let (_, f) = frame_from_values("2193", "", [0.0, 0.0], [1000.0, 2000.0], [0.0, 1.0], 0.001).unwrap();
        assert!((f.scale - 0.001).abs() < 1e-12);
        let (x, y) = f.to_drawing(1001.0, 2000.0);
        assert!((x - 1000.0).abs() < 1e-6 && y.abs() < 1e-6, "{x} {y}");
        // an unusable unit scale falls back to 1
        let (_, g) = frame_from_values("2193", "", [0.0; 2], [0.0; 2], [0.0, 1.0], 0.0).unwrap();
        assert_eq!(g.scale, 1.0);
    }

    #[test]
    fn frame_needs_a_projected_epsg() {
        assert!(frame_from_values("EPSG:4326", "", [0.0; 2], [0.0; 2], [0.0, 1.0], 1.0).is_none()); // degrees
        assert!(frame_from_values("", "", [0.0; 2], [0.0; 2], [0.0, 1.0], 1.0).is_none()); // no CRS
        // WKT is used when the definition is empty
        let w = "PROJCRS[\"NZGD2000 / NZTM\",ID[\"EPSG\",2193]]";
        assert_eq!(frame_from_values("", w, [0.0; 2], [5.0, 5.0], [0.0, 1.0], 1.0).unwrap().0, 2193);
    }

    #[test]
    fn identity_location_changes_nothing() {
        let (_, f) = frame_from_values("2193", "", [0.0; 2], [0.0; 2], [0.0, 1.0], 1.0).unwrap();
        assert!(f.is_identity());
    }

    #[test]
    fn typed_numbers() {
        assert_eq!(parse_number("1684395"), Some(1_684_395.0));
        assert_eq!(parse_number(" 6100095.25 "), Some(6_100_095.25));
        assert_eq!(parse_number("1,684,395.5"), Some(1_684_395.5)); // thousands commas
        assert_eq!(parse_number("1 684 395"), Some(1_684_395.0)); // spaces
        assert_eq!(parse_number("1684395,5"), Some(1_684_395.5)); // decimal comma
        assert_eq!(parse_number("-12.5"), Some(-12.5));
        assert_eq!(parse_number(""), None);
        assert_eq!(parse_number("abc"), None);
        assert_eq!(parse_number("NaN"), None);
        assert_eq!(parse_number("inf"), None);
    }

    #[test]
    fn north_from_degrees() {
        let n0 = north_vector(0.0);
        assert!(n0[0] == 0.0 && n0[0].is_sign_positive() && (n0[1] - 1.0).abs() < 1e-12, "{n0:?}");
        let n90 = north_vector(90.0);
        assert!((n90[0] + 1.0).abs() < 1e-12 && n90[1].abs() < 1e-12, "{n90:?}");
        let n = north_vector(37.0);
        assert!((n[0].hypot(n[1]) - 1.0).abs() < 1e-12);
    }

    #[test]
    fn location_for_the_reported_drawing() {
        let l = build_location(2193, [0.0, 0.0], [1_684_395.0, 6_100_095.0], 0.0).unwrap();
        assert_eq!(l.coordinate_system, "EPSG:2193");
        assert_eq!(l.design_point, [0.0, 0.0, 0.0]);
        assert_eq!(l.reference_point, [1_684_395.0, 6_100_095.0, 0.0]);
        assert_eq!(l.north_direction, [0.0, 1.0]);
        // and the frame the other commands derive from it agrees
        let (_, f) = frame_from_values("EPSG:2193", "", [0.0, 0.0], [1_684_395.0, 6_100_095.0], l.north_direction, 1.0).unwrap();
        let (x, y) = f.to_drawing(1_684_495.0, 6_100_195.0);
        assert!((x - 100.0).abs() < 1e-6 && (y - 100.0).abs() < 1e-6);
    }

    #[test]
    fn location_refuses_bad_input() {
        assert!(build_location(0, [0.0; 2], [0.0; 2], 0.0).is_err());
        assert!(build_location(65535, [0.0; 2], [0.0; 2], 0.0).is_err()); // not an EPSG code
        assert!(build_location(2193, [f64::NAN, 0.0], [0.0; 2], 0.0).is_err());
        assert!(build_location(2193, [0.0; 2], [f64::INFINITY, 0.0], 0.0).is_err());
        assert!(build_location(2193, [0.0; 2], [0.0; 2], f64::NAN).is_err());
        assert!(is_geographic(4326) && !is_geographic(2193));
    }
}
