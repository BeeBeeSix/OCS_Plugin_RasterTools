//! MBTiles reader (<https://github.com/mapbox/mbtiles-spec>): a SQLite file
//! holding a `tiles` table (`zoom_level`, `tile_column`, `tile_row`,
//! `tile_data`) and a `metadata` table. Rows are numbered from the bottom
//! (TMS), so the XYZ `y` is flipped — unless the metadata says `scheme=xyz`.
//!
//! The file must be local (they are large; download it first). Raster
//! archives hold PNG / JPEG / WebP tiles; vector archives (`format=pbf`,
//! e.g. OpenMapTiles from KlokanTech / MapTiler) hold gzip-compressed MVT.

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::collections::HashMap;

pub struct MbTiles {
    conn: Connection,
    pub path: String,
    pub meta: HashMap<String, String>,
    pub min_zoom: u8,
    pub max_zoom: u8,
    tms: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Format {
    Png,
    Jpeg,
    Webp,
    /// Mapbox vector tiles.
    Pbf,
    Unknown,
}

impl MbTiles {
    pub fn open(path: &str) -> Result<MbTiles, String> {
        if crate::rangeio::is_url(path) {
            return Err("an .mbtiles file must be on this computer: download it first, then give its path".into());
        }
        let p = path.strip_prefix("file://").unwrap_or(path);
        if !std::path::Path::new(p).is_file() {
            return Err(format!("{p}: file not found"));
        }
        let conn = Connection::open_with_flags(p, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).map_err(|e| format!("{p}: {e}"))?;
        let mut meta = HashMap::new();
        {
            let mut st = conn.prepare("SELECT name, value FROM metadata").map_err(|e| format!("{p}: not an MBTiles file ({e})"))?;
            let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default()))).map_err(|e| e.to_string())?;
            for r in rows.flatten() {
                meta.insert(r.0, r.1);
            }
        }
        let zooms = |agg: &str| -> Option<u8> { conn.query_row(&format!("SELECT {agg}(zoom_level) FROM tiles"), [], |r| r.get::<_, Option<i64>>(0)).ok().flatten().map(|z| z.clamp(0, 30) as u8) };
        let num = |k: &str| meta.get(k).and_then(|v| v.trim().parse::<u8>().ok());
        let min_zoom = num("minzoom").or_else(|| zooms("MIN")).ok_or_else(|| format!("{p}: the archive has no tiles"))?;
        let max_zoom = num("maxzoom").or_else(|| zooms("MAX")).unwrap_or(min_zoom);
        let tms = !meta.get("scheme").is_some_and(|s| s.eq_ignore_ascii_case("xyz"));
        Ok(MbTiles { conn, path: p.to_string(), meta, min_zoom, max_zoom, tms })
    }

    pub fn format(&self) -> Format {
        match self.meta.get("format").map(|f| f.to_ascii_lowercase()).as_deref() {
            Some("png") => Format::Png,
            Some("jpg" | "jpeg") => Format::Jpeg,
            Some("webp") => Format::Webp,
            Some("pbf" | "mvt") => Format::Pbf,
            _ => Format::Unknown,
        }
    }

    pub fn attribution(&self) -> Option<String> {
        let a = self.meta.get("attribution")?;
        let (mut out, mut in_tag) = (String::new(), false);
        for c in a.chars() {
            match c {
                '<' => in_tag = true,
                '>' => in_tag = false,
                _ if !in_tag => out.push(c),
                _ => {}
            }
        }
        let t = out.replace("&copy;", "©").replace("&amp;", "&").split_whitespace().collect::<Vec<_>>().join(" ");
        (!t.is_empty()).then_some(t)
    }

    /// Raw `tile_data` (still gzip-compressed for vector tiles), or `None` when the archive has no such tile.
    pub fn tile(&self, z: u8, x: u32, y: u32) -> Result<Option<Vec<u8>>, String> {
        if z < self.min_zoom || z > self.max_zoom {
            return Ok(None);
        }
        let row = if self.tms { (1u64 << z) - 1 - u64::from(y) } else { u64::from(y) };
        let mut st = self.conn.prepare_cached("SELECT tile_data FROM tiles WHERE zoom_level = ?1 AND tile_column = ?2 AND tile_row = ?3").map_err(|e| e.to_string())?;
        st.query_row((i64::from(z), i64::from(x), row as i64), |r| r.get::<_, Option<Vec<u8>>>(0)).optional().map(Option::flatten).map_err(|e| format!("{}: {e}", self.path))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(name: &str) -> String {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("data").join(name).to_string_lossy().to_string()
    }

    #[test]
    fn raster_archive_metadata_and_tms_flip() {
        let m = MbTiles::open(&data("sample_raster.mbtiles")).unwrap();
        assert_eq!((m.min_zoom, m.max_zoom), (0, 2));
        assert_eq!(m.format(), Format::Png);
        assert_eq!(m.attribution().as_deref(), Some("Test data"));
        // XYZ requests; the file stores TMS rows (fixture colours are keyed by the XYZ y)
        for (z, x, y) in [(0u8, 0u32, 0u32), (1, 1, 0), (2, 0, 3), (2, 3, 2), (2, 1, 1)] {
            let t = m.tile(z, x, y).unwrap().unwrap_or_else(|| panic!("{z}/{x}/{y} missing"));
            let px = image::load_from_memory(&t).unwrap().to_rgb8().get_pixel(50, 50).0;
            assert_eq!(px, [((x * 60) % 256) as u8, ((y * 60) % 256) as u8, ((u32::from(z) * 50) % 256) as u8], "{z}/{x}/{y}");
        }
        assert!(m.tile(3, 0, 0).unwrap().is_none(), "beyond maxzoom");
    }

    #[test]
    fn vector_archive_holds_gzip_pbf() {
        let m = MbTiles::open(&data("sample_vector.mbtiles")).unwrap();
        assert_eq!(m.format(), Format::Pbf);
        assert_eq!((m.min_zoom, m.max_zoom), (2, 2));
        let raw = m.tile(2, 1, 1).unwrap().unwrap();
        assert_eq!(&raw[..2], &[0x1f, 0x8b], "stored gzip-compressed");
        assert!(m.tile(2, 0, 0).unwrap().is_none());
        assert!(m.meta.get("json").unwrap().contains("vector_layers"));
    }

    #[test]
    fn errors_are_clear() {
        assert!(MbTiles::open("https://example.com/a.mbtiles").err().unwrap().contains("download it first"));
        assert!(MbTiles::open("/no/such/file.mbtiles").err().unwrap().contains("not found"));
        let junk = std::env::temp_dir().join(format!("ocs_mb_{}.mbtiles", std::process::id()));
        std::fs::write(&junk, b"SQLite format 3\0 but not really").unwrap();
        let e = MbTiles::open(junk.to_str().unwrap()).err().unwrap();
        assert!(!e.is_empty());
        let _ = std::fs::remove_file(junk);
    }

    #[test]
    fn xyz_scheme_is_not_flipped() {
        // copy the raster archive and mark it scheme=xyz: the stored row is then used as-is
        let dst = std::env::temp_dir().join(format!("ocs_mb_xyz_{}.mbtiles", std::process::id()));
        std::fs::copy(data("sample_raster.mbtiles"), &dst).unwrap();
        {
            let c = Connection::open(&dst).unwrap();
            c.execute("INSERT INTO metadata VALUES ('scheme','xyz')", []).unwrap();
        }
        let m = MbTiles::open(dst.to_str().unwrap()).unwrap();
        let flipped = MbTiles::open(&data("sample_raster.mbtiles")).unwrap();
        // XYZ (2,1,0) in the xyz-scheme file reads stored row 0, which the TMS reading calls y = 3
        assert_eq!(m.tile(2, 1, 0).unwrap(), flipped.tile(2, 1, 3).unwrap());
        drop(m);
        let _ = std::fs::remove_file(dst);
    }
}
