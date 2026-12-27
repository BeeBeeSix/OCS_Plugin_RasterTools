//! ECW (Enhanced Compression Wavelet): pixel size and placement from the
//! file header. Open CAD Studio draws the image itself; this module uses the
//! same decoder as the host, so both agree on size and position.

use crate::world::World;
use ecw2tiff::codec::{EcwImage, ImageInfo};
use std::io;
use std::path::Path;

/// True for a `.ecw` file name (any case).
pub fn is_ecw(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("ecw"))
}

fn open(path: &Path) -> Result<EcwImage, String> {
    EcwImage::open(path).map_err(|e| e.to_string())
}

/// `(width, height)` in pixels.
pub fn dims(path: &Path) -> io::Result<(u32, u32)> {
    let file = open(path).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok((file.info().width, file.info().height))
}

/// The placement stored in the header, if there is a real one.
pub fn read(path: &Path) -> Result<Option<World>, String> {
    Ok(placement(open(path)?.info()))
}

/// Same rules as Open CAD Studio: version 1 has no placement, and a default
/// pixel grid (origin 0,0, cell size 1, no EPSG code) does not count, so that
/// a world file can be used instead.
fn placement(i: &ImageInfo) -> Option<World> {
    let (x, y, dx, dy) = (i.origin_x, i.origin_y, i.cell_size_x, i.cell_size_y);
    let grid = x == 0.0 && y == 0.0 && dx == 1.0 && dy.abs() == 1.0 && i.epsg.is_none();
    let finite = [x, y, dx, dy].iter().all(|v| v.is_finite());
    if i.format_version <= 1 || grid || !finite || dx == 0.0 || dy == 0.0 {
        return None;
    }
    // The header gives the outer corner of the top-left pixel; a world file
    // gives its centre.
    Some(World { a: dx, d: 0.0, b: 0.0, e: dy, c: x + dx / 2.0, f: y + dy / 2.0 })
}

/// A tiny 16 x 16 grey ECW v2 (the layout of Open CAD Studio's own test).
#[cfg(test)]
pub(crate) fn sample(cell: [f64; 2], origin: [f64; 2]) -> Vec<u8> {
    let mut b = vec![0x65, 2, 0, 1, 1, 4];
    for side in [16_u32, 16] {
        b.extend(side.to_be_bytes());
    }
    for field in [1_u16, 2, 8, 8, 1] {
        b.extend(field.to_be_bytes());
    }
    b.push(1); // metres
    for field in [cell[0], cell[1], origin[0], origin[1]] {
        b.extend(field.to_le_bytes());
    }
    b.resize(89, 0);
    b.push(0);
    for field in [8_u32, 8, 1] {
        b.extend(field.to_be_bytes());
    }
    let mut tile = Vec::new();
    let raw_len = 1_u32 + 8 * 8 * 2;
    for offset in [raw_len, raw_len + 1, raw_len + 2] {
        tile.extend(offset.to_be_bytes());
    }
    tile.push(1);
    tile.extend(255_i16.to_le_bytes().repeat(64));
    tile.extend([5, 5, 1]);
    tile.extend(215_i16.to_le_bytes().repeat(64));
    b.extend(17_u32.to_be_bytes());
    b.push(1);
    b.extend(0_u64.to_le_bytes());
    b.extend((tile.len() as u64).to_le_bytes());
    b.extend(tile);
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rt_ecw_{}_{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{name}.ECW"));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn header_gives_size_and_placement() {
        let p = temp("geo", &sample([0.25, -0.5], [1000.0, 2000.0]));
        assert_eq!(crate::imgsize::read_dims(&p).unwrap(), (16, 16));
        // a world file beside it does not override a real header placement
        std::fs::write(p.with_extension("eww"), "1\n0\n0\n-1\n5\n5\n").unwrap();
        let (from, w) = crate::world::load(&p).unwrap();
        assert_eq!(from, p);
        let at = w.placement(16, 16);
        assert_eq!(at.ins, [1000.0, 1992.0, 0.0]);
        assert_eq!(at.u, [0.25, 0.0, 0.0]);
        assert_eq!(at.v, [-0.0, 0.5, 0.0]);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn default_grid_falls_back_to_the_world_file() {
        let p = temp("grid", &sample([1.0, -1.0], [0.0, 0.0]));
        let e = crate::world::load(&p).unwrap_err();
        assert!(e.starts_with("no world file (.eww / .ecww / .wld)"), "{e}");
        std::fs::write(p.with_extension("eww"), "2\n0\n0\n-2\n501\n999\n").unwrap();
        let (from, w) = crate::world::load(&p).unwrap();
        assert!(from.extension().unwrap().eq_ignore_ascii_case("eww"));
        assert_eq!(w.placement(16, 16).ins, [500.0, 968.0, 0.0]);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn a_broken_file_is_an_error() {
        let p = temp("bad", b"not an ecw");
        assert!(crate::imgsize::read_dims(&p).is_err());
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }
}
