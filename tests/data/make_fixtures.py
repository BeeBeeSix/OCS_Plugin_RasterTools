#!/usr/bin/env python3
"""Regenerates the small test files used by the Rust tests (src/cog.rs,
src/pmtiles.rs, src/mbtiles.rs, src/mvt.rs). They are written by real-world
encoders (GDAL, the official `pmtiles` writer, sqlite3, mapbox-vector-tile),
not by this plugin, so the readers are tested against genuine files.

    pip install rasterio pmtiles mapbox-vector-tile pillow numpy shapely
    python make_fixtures.py

COG pattern (all files): 512 x 512 px, 0.5 m pixels, EPSG:2193, upper-left
corner E 1757000 / N 5920000, R = x*255/511, G = y*255/511, B = 128.
"""
import gzip
import io
import os
import sqlite3

import numpy as np
import rasterio
from PIL import Image
from rasterio.shutil import copy as rcopy
from rasterio.transform import from_origin

HERE = os.path.dirname(os.path.abspath(__file__))


def out(name):
    return os.path.join(HERE, name)


# ── COGs ────────────────────────────────────────────────────────────────────
W = H = 512
x = np.arange(W)[None, :].repeat(H, 0)
y = np.arange(H)[:, None].repeat(W, 1)
rgb = np.stack([x * 255 // (W - 1), y * 255 // (H - 1), np.full((H, W), 128)]).astype("uint8")
alpha = np.where(x < W // 2, 0, 255).astype("uint8")
profile = dict(driver="GTiff", width=W, height=H, dtype="uint8", crs="EPSG:2193", transform=from_origin(1757000, 5920000, 0.5, 0.5))


def make_cog(name, data, count, **opts):
    with rasterio.MemoryFile() as mf:
        with mf.open(**profile, count=count) as d:
            d.write(data)
            if count == 4:
                from rasterio.enums import ColorInterp

                d.colorinterp = [ColorInterp.red, ColorInterp.green, ColorInterp.blue, ColorInterp.alpha]
        with mf.open() as src:
            rcopy(src, out(name), driver="COG", blocksize=128, **opts)


make_cog("cog_webp_lossless.tif", rgb, 3, compress="WEBP", quality=100)
make_cog("cog_webp_lossy.tif", rgb, 3, compress="WEBP", quality=75)
make_cog("cog_jpeg.tif", rgb, 3, compress="JPEG", quality=95)
make_cog("cog_deflate.tif", rgb, 3, compress="DEFLATE", predictor=2)
make_cog("cog_lzw.tif", rgb, 3, compress="LZW", predictor=2)
make_cog("cog_bigtiff.tif", rgb, 3, compress="DEFLATE", predictor=2, bigtiff="YES")
make_cog("cog_rgba.tif", np.concatenate([rgb, alpha[None]]), 4, compress="DEFLATE", predictor=2)


# ── raster tiles ────────────────────────────────────────────────────────────
def solid_png(z, xx, yy):
    img = Image.new("RGB", (256, 256), ((xx * 60) % 256, (yy * 60) % 256, (z * 50) % 256))
    b = io.BytesIO()
    img.save(b, "PNG")
    return b.getvalue()


# ── vector tile (Mapbox Vector Tile, extent 4096, y down) ───────────────────
import mapbox_vector_tile


def rect(x0, y0, x1, y1):
    return f"POLYGON(({x0} {y0},{x1} {y0},{x1} {y1},{x0} {y1},{x0} {y0}))"


def mvt_tile():
    layers = [
        {"name": "earth", "features": [{"geometry": rect(0, 0, 4096, 4096), "properties": {"kind": "earth"}}]},
        {"name": "water", "features": [{"geometry": rect(0, 0, 2048, 4096), "properties": {"kind": "ocean"}}]},
        {"name": "landuse", "features": [{"geometry": rect(2560, 512, 3584, 1536), "properties": {"kind": "park"}}]},
        {"name": "roads", "features": [
            {"geometry": "LINESTRING(0 3000,4096 3000)", "properties": {"kind": "major_road", "kind_detail": "primary"}},
        ]},
        {"name": "buildings", "features": [{"geometry": rect(2560, 2560, 3072, 3072), "properties": {"kind": "building"}}]},
    ]
    return mapbox_vector_tile.encode(layers, default_options={"extents": 4096, "y_coord_down": True})


MVT = mvt_tile()
with open(out("tile_vector.mvt"), "wb") as f:
    f.write(MVT)

# ── MBTiles ─────────────────────────────────────────────────────────────────
def make_mbtiles(name, fmt, tiles, minzoom, maxzoom, extra=()):
    if os.path.exists(out(name)):
        os.remove(out(name))
    db = sqlite3.connect(out(name))
    db.execute("CREATE TABLE metadata (name text, value text)")
    db.execute("CREATE TABLE tiles (zoom_level integer, tile_column integer, tile_row integer, tile_data blob)")
    db.execute("CREATE UNIQUE INDEX tile_index ON tiles (zoom_level, tile_column, tile_row)")
    for k, v in [("name", name), ("format", fmt), ("minzoom", str(minzoom)), ("maxzoom", str(maxzoom)),
                 ("bounds", "-180,-85.05,180,85.05"), ("attribution", "Test data")] + list(extra):
        db.execute("INSERT INTO metadata VALUES (?,?)", (k, v))
    for (z, xx, yy), data in tiles.items():
        db.execute("INSERT INTO tiles VALUES (?,?,?,?)", (z, xx, (1 << z) - 1 - yy, data))  # TMS row
    db.commit()
    db.close()


raster = {(z, xx, yy): solid_png(z, xx, yy) for z in range(0, 3) for xx in range(1 << z) for yy in range(1 << z)}
make_mbtiles("sample_raster.mbtiles", "png", raster, 0, 2)
# vector MBTiles stores gzip-compressed pbf
vector = {(2, 1, 1): gzip.compress(MVT)}
make_mbtiles("sample_vector.mbtiles", "pbf", vector, 2, 2, [("json", '{"vector_layers":[{"id":"earth"}]}')])

# ── PMTiles ─────────────────────────────────────────────────────────────────
from pmtiles.tile import Compression, TileType, zxy_to_tileid
from pmtiles.writer import write


def make_pmtiles(name, tile_type, tile_comp, tiles, minz, maxz):
    path = out(name)
    if os.path.exists(path):
        os.remove(path)
    with write(path) as w:
        for (z, xx, yy), data in sorted(tiles.items(), key=lambda kv: zxy_to_tileid(*kv[0])):
            w.write_tile(zxy_to_tileid(z, xx, yy), data)
        w.finalize(
            {
                "tile_type": tile_type,
                "tile_compression": tile_comp,
                "min_zoom": minz,
                "max_zoom": maxz,
                "min_lon_e7": -1800000000,
                "min_lat_e7": -850000000,
                "max_lon_e7": 1800000000,
                "max_lat_e7": 850000000,
                "center_zoom": 0,
                "center_lon_e7": 0,
                "center_lat_e7": 0,
            },
            {"attribution": "Test data"},
        )


make_pmtiles("sample_raster.pmtiles", TileType.PNG, Compression.NONE, raster, 0, 2)
make_pmtiles("sample_vector.pmtiles", TileType.MVT, Compression.GZIP, {(2, 1, 1): gzip.compress(MVT)}, 0, 2)

for f in sorted(os.listdir(HERE)):
    if f != "make_fixtures.py":
        print(f"{f:28s} {os.path.getsize(out(f)):>8d} bytes")
