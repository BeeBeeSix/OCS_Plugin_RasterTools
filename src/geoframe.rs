//! Drawing ↔ CRS mapping of a drawing's geographic location (GEODATA).
//!
//! `GEOGRAPHICLOCATION` pins one point of the drawing — the *design point*,
//! in drawing coordinates — to a real position in the coordinate system —
//! the *reference point*, in easting/northing. Everything else follows from
//! that pair, the *north direction* (where CRS north points in the drawing)
//! and the unit scale (CRS units per drawing unit):
//!
//! ```text
//! east  = (north.y, -north.x)                    north rotated 90° clockwise
//! drawing = design + (dE·east + dN·north) / scale        dE = E − ref.E, dN = N − ref.N
//! CRS     = ref + scale · ( (d·east),  (d·north) )       d  = drawing − design
//! ```
//!
//! With the default north `(0, 1)` and scale 1 this is a pure translation, so
//! a design point of `0,0` and a reference point of `1684395, 6100095` moves a
//! real position `1684495, 6100195` to drawing `100, 100`.
//!
//! The host deliberately does not infer this affine itself, and its own image
//! tool places world files at their raw CRS coordinates. This module is
//! host-free and unit-tested; `geo.rs` reads the GEODATA values into it.
//!
//! Not modelled: the projection's grid scale factor, sea-level correction and
//! convergence (the mapping is a plain similarity, like the host's design /
//! reference pair).

use crate::world::Placement;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GeoFrame {
    /// Design point, drawing XY.
    pub design: [f64; 2],
    /// Reference point, CRS easting/northing.
    pub reference: [f64; 2],
    /// Unit vector: where CRS north points in the drawing.
    pub north: [f64; 2],
    /// CRS units per drawing unit (1 when drawing and CRS use the same unit).
    pub scale: f64,
}

impl GeoFrame {
    /// `None` when a value is not finite or the scale is not positive. A zero
    /// north vector falls back to drawing +Y, like an untouched GEODATA.
    pub fn new(design: [f64; 2], reference: [f64; 2], north: [f64; 2], scale: f64) -> Option<GeoFrame> {
        let all = design.iter().chain(&reference).chain(&north).chain(std::iter::once(&scale));
        if !all.into_iter().all(|v| v.is_finite()) || scale <= 0.0 {
            return None;
        }
        let len = north[0].hypot(north[1]);
        let north = if len < 1e-12 { [0.0, 1.0] } else { [north[0] / len, north[1] / len] };
        Some(GeoFrame { design, reference, north, scale })
    }

    /// True when drawing coordinates already equal CRS coordinates (nothing to adjust).
    pub fn is_identity(&self) -> bool {
        let t = 1e-9;
        (self.design[0] - self.reference[0]).abs() < t
            && (self.design[1] - self.reference[1]).abs() < t
            && self.north[0].abs() < t
            && (self.north[1] - 1.0).abs() < t
            && (self.scale - 1.0).abs() < t
    }

    fn east(&self) -> [f64; 2] {
        [self.north[1], -self.north[0]]
    }

    /// Drawing XY → CRS easting/northing.
    pub fn to_crs(&self, x: f64, y: f64) -> (f64, f64) {
        let (dx, dy) = (x - self.design[0], y - self.design[1]);
        let e = self.east();
        (
            self.reference[0] + self.scale * (dx * e[0] + dy * e[1]),
            self.reference[1] + self.scale * (dx * self.north[0] + dy * self.north[1]),
        )
    }

    /// CRS easting/northing → drawing XY.
    pub fn to_drawing(&self, easting: f64, northing: f64) -> (f64, f64) {
        let (de, dn) = (easting - self.reference[0], northing - self.reference[1]);
        self.vec_to_drawing(de, dn).into_pair(self.design)
    }

    /// A CRS displacement (no offset) → the same displacement in the drawing.
    pub fn vec_to_drawing(&self, de: f64, dn: f64) -> Vec2 {
        let e = self.east();
        Vec2((de * e[0] + dn * self.north[0]) / self.scale, (de * e[1] + dn * self.north[1]) / self.scale)
    }

    /// Bounding box `[min E, min N, max E, max N]` of a drawing rectangle
    /// `[min X, min Y, max X, max Y]` (all four corners, so it still covers
    /// the rectangle when north is rotated).
    pub fn bbox_to_crs(&self, b: [f64; 4]) -> [f64; 4] {
        let mut out = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
        for (x, y) in [(b[0], b[1]), (b[2], b[1]), (b[0], b[3]), (b[2], b[3])] {
            let (e, n) = self.to_crs(x, y);
            out = [out[0].min(e), out[1].min(n), out[2].max(e), out[3].max(n)];
        }
        out
    }

    /// A raster placement given in CRS coordinates → the same placement in
    /// the drawing: the corner is moved, and the pixel vectors are turned and
    /// scaled with the frame. (Elevation is left as it is.)
    pub fn placement(&self, p: &Placement) -> Placement {
        let (x, y) = self.to_drawing(p.ins[0], p.ins[1]);
        let u = self.vec_to_drawing(p.u[0], p.u[1]);
        let v = self.vec_to_drawing(p.v[0], p.v[1]);
        Placement { ins: [x, y, p.ins[2]], u: [u.0, u.1, p.u[2]], v: [v.0, v.1, p.v[2]] }
    }

    /// Short description for the command line.
    pub fn describe(&self) -> String {
        let angle = self.north[0].atan2(self.north[1]).to_degrees(); // angle of north, clockwise from drawing +Y
        let north = if self.north[0].abs() < 1e-9 && (self.north[1] - 1.0).abs() < 1e-9 {
            "north = drawing +Y".to_string()
        } else {
            format!("north turned {:.4}° from drawing +Y", -angle)
        };
        format!(
            "design ({}, {}) = reference ({}, {}), {north}, 1 drawing unit = {} CRS unit(s)",
            fmt_num(self.design[0]),
            fmt_num(self.design[1]),
            fmt_num(self.reference[0]),
            fmt_num(self.reference[1]),
            fmt_num(self.scale)
        )
    }
}

/// A number for messages and dialog defaults: up to 6 decimals, no trailing zeros.
pub fn fmt_num(v: f64) -> String {
    let s = format!("{v:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-" { "0".into() } else { s.to_string() }
}

/// A 2-D vector result (kept as a tuple struct so call sites read `.0 / .1`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vec2(pub f64, pub f64);

impl Vec2 {
    fn into_pair(self, offset: [f64; 2]) -> (f64, f64) {
        (offset[0] + self.0, offset[1] + self.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    fn pair(a: (f64, f64), b: (f64, f64)) -> bool {
        close(a.0, b.0) && close(a.1, b.1)
    }

    fn nz() -> GeoFrame {
        // the drawing from the bug report: EPSG:2193, design 0,0 at 1684395, 6100095
        GeoFrame::new([0.0, 0.0], [1_684_395.0, 6_100_095.0], [0.0, 1.0], 1.0).unwrap()
    }

    #[test]
    fn design_point_maps_to_reference_point() {
        let f = nz();
        assert!(pair(f.to_crs(0.0, 0.0), (1_684_395.0, 6_100_095.0)));
        assert!(pair(f.to_drawing(1_684_395.0, 6_100_095.0), (0.0, 0.0)));
        assert!(pair(f.to_drawing(1_684_495.0, 6_100_195.0), (100.0, 100.0)));
        assert!(!f.is_identity());
    }

    #[test]
    fn non_zero_design_point() {
        let f = GeoFrame::new([500.0, 250.0], [1000.0, 2000.0], [0.0, 1.0], 1.0).unwrap();
        assert!(pair(f.to_drawing(1000.0, 2000.0), (500.0, 250.0)));
        assert!(pair(f.to_drawing(1010.0, 1990.0), (510.0, 240.0)));
        assert!(pair(f.to_crs(510.0, 240.0), (1010.0, 1990.0)));
    }

    #[test]
    fn identity_when_nothing_to_adjust() {
        let f = GeoFrame::new([10.0, 20.0], [10.0, 20.0], [0.0, 1.0], 1.0).unwrap();
        assert!(f.is_identity());
        assert!(pair(f.to_drawing(33.0, 44.0), (33.0, 44.0)));
        // a zero north vector is treated as drawing +Y
        assert!(GeoFrame::new([0.0; 2], [0.0; 2], [0.0, 0.0], 1.0).unwrap().is_identity());
    }

    #[test]
    fn rotated_north() {
        // north points to drawing -X (turned 90° counter-clockwise): CRS east then points to +Y
        let f = GeoFrame::new([0.0, 0.0], [1000.0, 2000.0], [-1.0, 0.0], 1.0).unwrap();
        assert!(pair(f.to_drawing(1010.0, 2000.0), (0.0, 10.0))); // 10 m east  -> +Y
        assert!(pair(f.to_drawing(1000.0, 2010.0), (-10.0, 0.0))); // 10 m north -> -X
        assert!(pair(f.to_crs(0.0, 10.0), (1010.0, 2000.0)));
    }

    #[test]
    fn unit_scale_millimetre_drawing_in_metre_crs() {
        // 1 drawing unit = 0.001 CRS unit
        let f = GeoFrame::new([0.0, 0.0], [1000.0, 2000.0], [0.0, 1.0], 0.001).unwrap();
        assert!(pair(f.to_drawing(1001.0, 2002.0), (1000.0, 2000.0)));
        assert!(pair(f.to_crs(1000.0, 2000.0), (1001.0, 2002.0)));
    }

    #[test]
    fn round_trip_everything_at_once() {
        let f = GeoFrame::new([12.5, -7.25], [1_684_395.0, 6_100_095.0], [0.3, 0.9], 0.001).unwrap();
        for (x, y) in [(0.0, 0.0), (12.5, -7.25), (1.0e6, -3.0e5), (-250.0, 42.0)] {
            let (e, n) = f.to_crs(x, y);
            assert!(pair(f.to_drawing(e, n), (x, y)), "{x} {y}");
        }
    }

    #[test]
    fn invalid_input_is_refused() {
        assert!(GeoFrame::new([f64::NAN, 0.0], [0.0; 2], [0.0, 1.0], 1.0).is_none());
        assert!(GeoFrame::new([0.0; 2], [0.0; 2], [0.0, 1.0], 0.0).is_none());
        assert!(GeoFrame::new([0.0; 2], [0.0; 2], [0.0, 1.0], -1.0).is_none());
    }

    #[test]
    fn bbox_covers_a_rotated_rectangle() {
        let f = GeoFrame::new([0.0, 0.0], [1000.0, 2000.0], [-1.0, 0.0], 1.0).unwrap();
        let b = f.bbox_to_crs([0.0, 0.0, 10.0, 20.0]);
        // drawing +X is CRS south, drawing +Y is CRS east
        assert!(close(b[0], 1000.0) && close(b[2], 1020.0), "{b:?}");
        assert!(close(b[1], 1990.0) && close(b[3], 2000.0), "{b:?}");
    }

    #[test]
    fn world_file_placement_lands_in_the_local_system() {
        // a 100x50 px tile, 2 m pixels, top-left pixel centre at (1684395+1, 6100095+99)
        let w = world::parse("2\n0\n0\n-2\n1684396\n6100194\n").unwrap();
        let raw = w.placement(100, 50);
        let p = nz().placement(&raw);
        // corner = half a pixel left of C, (h-0.5) pixels below F, shifted by the reference point
        assert!(close(p.ins[0], 1684396.0 - 1.0 - 1_684_395.0), "{:?}", p.ins);
        assert!(close(p.ins[1], (6_100_194.0 + 1.0 - 100.0) - 6_100_095.0), "{:?}", p.ins);
        // pixel vectors are unchanged by a pure translation
        assert_eq!(p.u, raw.u);
        assert_eq!(p.v, raw.v);
        // the image's top-left must sit at the drawing position of its true top-left
        let top = (p.ins[0] + 50.0 * p.v[0], p.ins[1] + 50.0 * p.v[1]);
        assert!(pair(top, nz().to_drawing(1684396.0 - 1.0, 6_100_194.0 + 1.0)), "{top:?}");
    }

    #[test]
    fn placement_follows_scale_and_rotation() {
        let w = world::parse("2\n0\n0\n-2\n1000\n2000\n").unwrap();
        let raw = w.placement(10, 10);
        // millimetre drawing: a 2 m pixel is 2000 drawing units
        let f = GeoFrame::new([0.0, 0.0], [1000.0, 2000.0], [0.0, 1.0], 0.001).unwrap();
        let p = f.placement(&raw);
        assert!(close(p.u[0], 2000.0) && close(p.v[1], 2000.0), "{:?} {:?}", p.u, p.v);
        // rotated frame: pixel-right (CRS east) must follow the frame's east axis
        let r = GeoFrame::new([0.0, 0.0], [1000.0, 2000.0], [-1.0, 0.0], 1.0).unwrap();
        let q = r.placement(&raw);
        assert!(close(q.u[0], 0.0) && close(q.u[1], 2.0), "{:?}", q.u); // east -> +Y
        assert!(close(q.v[0], -2.0) && close(q.v[1], 0.0), "{:?}", q.v); // north -> -X
    }

    #[test]
    fn describe_mentions_the_pair() {
        let d = nz().describe();
        assert!(d.contains("design (0, 0)") && d.contains("1684395, 6100095"), "{d}");
    }
}
