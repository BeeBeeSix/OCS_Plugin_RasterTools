//! STAC (SpatioTemporal Asset Catalog) resolution for COG sources.
//!
//! LINZ publishes New Zealand aerial imagery as one COG per map-sheet tile,
//! described by STAC:
//!
//! ```text
//! catalog.json                                   all surveys (rel=child, with a title)
//!   └ <region>/<survey>/rgb/2193/collection.json one survey: extent + rel=item links
//!        └ <tile>.json                           one tile: bbox + assets.visual -> <tile>.tiff
//! ```
//!
//! [`resolve`] turns what the user typed — a COG file, an item, a survey
//! (collection) or the whole catalog plus keywords — into the list of COG
//! files that intersect the wanted area. All network access goes through a
//! `get` closure, so the logic is tested with an in-memory catalog.

use serde_json::Value;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;

/// Most surveys fetched when a catalog is searched by keyword.
const MAX_SURVEYS: usize = 150;

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    /// A `.tif` / `.tiff` file (URL or path): read directly.
    Cog,
    /// A STAC `.json` document.
    Stac,
}

pub fn classify(spec: &str) -> Kind {
    let path = spec.split(['?', '#']).next().unwrap_or(spec).to_ascii_lowercase();
    if path.ends_with(".json") { Kind::Stac } else { Kind::Cog }
}

/// `rel` resolved against `base` (a URL or a path), `.` and `..` handled.
pub fn url_join(base: &str, rel: &str) -> String {
    let rel = rel.trim();
    if rel.contains("://") || (rel.len() > 2 && rel.as_bytes()[1] == b':') {
        return rel.to_string();
    }
    let base = base.replace('\\', "/");
    let base = base.split(['?', '#']).next().unwrap_or(&base);
    let (prefix, path) = match base.find("://") {
        Some(i) => {
            let rest = &base[i + 3..];
            match rest.find('/') {
                Some(j) => (base[..i + 3 + j].to_string(), rest[j..].to_string()),
                None => (base.to_string(), "/".to_string()),
            }
        }
        None => (String::new(), base.to_string()),
    };
    if rel.starts_with('/') {
        return format!("{prefix}{rel}");
    }
    let dir = path.rsplit_once('/').map_or("", |(d, _)| d);
    let mut parts: Vec<&str> = dir.split('/').collect();
    for seg in rel.split('/') {
        match seg {
            "." | "" => {}
            ".." => {
                if parts.len() > 1 {
                    parts.pop();
                }
            }
            s => parts.push(s),
        }
    }
    format!("{prefix}{}", parts.join("/"))
}

pub type Bbox = [f64; 4];

fn intersects(a: Bbox, b: Bbox) -> bool {
    a[0] <= b[2] && a[2] >= b[0] && a[1] <= b[3] && a[3] >= b[1]
}

fn bbox_of(v: &Value) -> Option<Bbox> {
    let a = v.as_array()?;
    let n: Vec<f64> = a.iter().filter_map(Value::as_f64).collect();
    match n.len() {
        4 => Some([n[0], n[1], n[2], n[3]]),
        6 => Some([n[0], n[1], n[3], n[4]]), // 3-D bbox
        _ => None,
    }
}

/// `extent.spatial.bbox[0]` of a collection.
fn collection_bbox(c: &Value) -> Option<Bbox> {
    c.pointer("/extent/spatial/bbox/0").and_then(bbox_of)
}

/// bbox of an item: `bbox`, else the extent of `geometry`.
fn item_bbox(i: &Value) -> Option<Bbox> {
    if let Some(b) = i.get("bbox").and_then(bbox_of) {
        return Some(b);
    }
    let mut pts = Vec::new();
    fn walk(v: &Value, out: &mut Vec<(f64, f64)>) {
        if let Some(a) = v.as_array() {
            if a.len() >= 2 && a[0].is_number() && a[1].is_number() {
                out.push((a[0].as_f64().unwrap_or(0.0), a[1].as_f64().unwrap_or(0.0)));
            } else {
                a.iter().for_each(|x| walk(x, out));
            }
        }
    }
    walk(i.pointer("/geometry/coordinates")?, &mut pts);
    let (x0, x1) = pts.iter().fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p.0), b.max(p.0)));
    let (y0, y1) = pts.iter().fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p.1), b.max(p.1)));
    (x0 <= x1).then_some([x0, y0, x1, y1])
}

/// The imagery asset of an item: `visual`, else the first GeoTIFF-looking asset.
fn item_asset(i: &Value) -> Option<String> {
    let assets = i.get("assets")?.as_object()?;
    let href = |a: &Value| a.get("href").and_then(Value::as_str).map(str::to_string);
    if let Some(h) = assets.get("visual").and_then(href) {
        return Some(h);
    }
    assets
        .values()
        .find(|a| {
            let ty = a.get("type").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
            let h = a.get("href").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
            ty.contains("tiff") || h.ends_with(".tif") || h.ends_with(".tiff")
        })
        .and_then(href)
}

fn links<'a>(doc: &'a Value, rel: &'a str) -> impl Iterator<Item = (&'a str, &'a str)> + 'a {
    doc.get("links").and_then(Value::as_array).into_iter().flatten().filter_map(move |l| {
        (l.get("rel").and_then(Value::as_str) == Some(rel)).then(|| (l.get("href").and_then(Value::as_str).unwrap_or(""), l.get("title").and_then(Value::as_str).unwrap_or("")))
    })
}

/// Ground resolution in metres from a LINZ-style name (`…_0.125m…`).
fn gsd_of(s: &str) -> Option<f64> {
    let parts: Vec<&str> = s.split(['_', '/']).collect();
    parts.iter().find_map(|p| p.strip_suffix('m').and_then(|n| n.parse::<f64>().ok())).filter(|g| *g > 0.0)
}

/// The survey's folder name in a collection URL (`…/auckland_2023_0.075m/rgb/2193/collection.json`).
fn survey_folder(url: &str) -> String {
    let parts: Vec<&str> = url.split('/').collect();
    parts.iter().rposition(|p| *p == "rgb" || *p == "rgbi").and_then(|i| i.checked_sub(1)).map_or_else(|| url.to_string(), |i| parts[i].to_string())
}

/// Last year in a LINZ-style name (`…_2010-2011_…` -> 2011).
fn year_of(s: &str) -> Option<u32> {
    s.split(['_', '/']).filter_map(|p| p.split('-').filter_map(|y| y.parse::<u32>().ok()).filter(|y| (1900..2100).contains(y)).max()).max()
}

/// Run `f` over `items` on up to `threads` threads, results in order.
pub fn par_map<T: Sync, R: Send>(items: &[T], threads: usize, f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let out: Mutex<Vec<(usize, R)>> = Mutex::new(Vec::with_capacity(items.len()));
    std::thread::scope(|s| {
        for _ in 0..threads.clamp(1, items.len().max(1)) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                let Some(it) = items.get(i) else { break };
                let r = f(it);
                out.lock().unwrap_or_else(|e| e.into_inner()).push((i, r));
            });
        }
    });
    let mut v = out.into_inner().unwrap_or_else(|e| e.into_inner());
    v.sort_by_key(|(i, _)| *i);
    v.into_iter().map(|(_, r)| r).collect()
}

#[derive(Debug, Default)]
pub struct Found {
    pub cogs: Vec<String>,
    pub notes: Vec<String>,
}

fn parse(text: &str, url: &str) -> Result<Value, String> {
    serde_json::from_str(text).map_err(|e| format!("{url}: not valid STAC JSON ({e})"))
}

/// Survey (collection) URLs under a catalog whose title/path contains every keyword. Descends into
/// sub-catalogs (at most 3 levels).
fn find_collections(get: &(dyn Fn(&str) -> Result<String, String> + Sync), url: &str, words: &[String], depth: u8, out: &mut Vec<(String, String)>) -> Result<(), String> {
    let doc = parse(&get(url)?, url)?;
    for (href, title) in links(&doc, "child") {
        let child = url_join(url, href);
        let hay = format!("{} {}", title.to_lowercase(), href.to_lowercase());
        let is_catalog = href.to_ascii_lowercase().ends_with("catalog.json");
        if is_catalog && depth < 3 {
            // a sub-catalog: descend (regions are usually named in the path)
            if words.iter().all(|w| hay.contains(w.as_str())) || words.is_empty() {
                find_collections(get, &child, words, depth + 1, out)?;
            }
        } else if words.iter().all(|w| hay.contains(w.as_str())) {
            out.push((child, title.to_string()));
        }
    }
    Ok(())
}

/// COG files (URLs) intersecting `bbox_ll` (`[lon0, lat0, lon1, lat1]`).
///
/// `spec`: a COG, a STAC item, a STAC collection (one survey) or a STAC catalog (then `filter` keywords pick the survey).
pub fn resolve(spec: &str, filter: &str, bbox_ll: Bbox, get: &(dyn Fn(&str) -> Result<String, String> + Sync), max_files: usize) -> Result<Found, String> {
    let mut found = Found::default();
    if classify(spec) == Kind::Cog {
        found.cogs.push(spec.to_string());
        return Ok(found);
    }
    let doc = parse(&get(spec)?, spec)?;
    let ty = doc.get("type").and_then(Value::as_str).unwrap_or("");
    let is_item = ty == "Feature" || doc.get("assets").is_some() && doc.get("links").and_then(|_| doc.get("geometry")).is_some();
    if is_item {
        let href = item_asset(&doc).ok_or_else(|| format!("{spec}: the item has no GeoTIFF asset"))?;
        found.cogs.push(url_join(spec, &href));
        return Ok(found);
    }
    let has_items = links(&doc, "item").next().is_some();
    if ty == "Collection" || has_items {
        collect_items(&doc, spec, bbox_ll, get, max_files, &mut found)?;
        return Ok(found);
    }
    // a catalog: pick the survey
    let words: Vec<String> = filter.split_whitespace().map(str::to_lowercase).collect();
    if words.is_empty() {
        return Err("this is a catalog of many surveys: type part of a survey name in the filter box (e.g. \"auckland 0.075m\", \"wellington 2021\"), or use a survey's collection.json URL".into());
    }
    let mut cands = Vec::new();
    find_collections(get, spec, &words, 0, &mut cands)?;
    if cands.is_empty() {
        return Err(format!("no survey in the catalog matches \"{filter}\""));
    }
    if cands.len() > MAX_SURVEYS {
        return Err(format!("\"{filter}\" matches {} surveys - add more keywords (a region, a year or a resolution such as 0.1m)", cands.len()));
    }
    // which of them cover the area?
    let metas = par_map(&cands, 12, |(url, title)| {
        let d = get(url).and_then(|t| parse(&t, url))?;
        let bb = collection_bbox(&d);
        let t = d.get("title").and_then(Value::as_str).unwrap_or(title).to_string();
        Ok::<_, String>((url.clone(), t, bb))
    });
    let mut covering: Vec<(String, String)> = Vec::new();
    let mut checked = 0;
    for m in metas.into_iter().flatten() {
        checked += 1;
        if m.2.is_none_or(|b| intersects(b, bbox_ll)) {
            covering.push((m.0, m.1));
        }
    }
    if covering.is_empty() {
        return Err(format!("none of the {checked} surveys matching \"{filter}\" covers this area"));
    }
    // finest resolution first, then the newest
    covering.sort_by(|a, b| {
        let (ga, gb) = (gsd_of(&a.0).unwrap_or(f64::MAX), gsd_of(&b.0).unwrap_or(f64::MAX));
        ga.partial_cmp(&gb).unwrap_or(std::cmp::Ordering::Equal).then(year_of(&b.0).cmp(&year_of(&a.0)))
    });
    let (url, title) = covering[0].clone();
    found.notes.push(format!("survey: {} ({})", if title.is_empty() { "untitled" } else { &title }, survey_folder(&url)));
    if covering.len() > 1 {
        let others: Vec<&str> = covering[1..].iter().take(4).map(|c| if c.1.is_empty() { c.0.as_str() } else { c.1.as_str() }).collect();
        found.notes.push(format!("{} other matching survey(s) also cover the area (add keywords to choose): {}", covering.len() - 1, others.join("; ")));
    }
    let coll = parse(&get(&url)?, &url)?;
    collect_items(&coll, &url, bbox_ll, get, max_files, &mut found)?;
    Ok(found)
}

fn collect_items(coll: &Value, url: &str, bbox_ll: Bbox, get: &(dyn Fn(&str) -> Result<String, String> + Sync), max_files: usize, found: &mut Found) -> Result<(), String> {
    let item_urls: Vec<String> = links(coll, "item").map(|(h, _)| url_join(url, h)).collect();
    if item_urls.is_empty() {
        return Err(format!("{url}: the collection lists no items"));
    }
    if item_urls.len() > 200 {
        found.notes.push(format!("reading the index of {} tiles (first time only; cached afterwards)...", item_urls.len()));
    }
    let results = par_map(&item_urls, 16, |u| {
        let d = get(u).and_then(|t| parse(&t, u))?;
        let bb = item_bbox(&d);
        let asset = item_asset(&d).map(|h| url_join(u, &h));
        Ok::<_, String>((bb, asset))
    });
    let (mut failed, mut first) = (0usize, None);
    for r in results {
        match r {
            Ok((Some(bb), Some(asset))) if intersects(bb, bbox_ll) => found.cogs.push(asset),
            Ok(_) => {}
            Err(e) => {
                failed += 1;
                first.get_or_insert(e);
            }
        }
    }
    if failed > 0 {
        found.notes.push(format!("{failed} of {} tile record(s) could not be read ({})", item_urls.len(), first.unwrap_or_default()));
    }
    if found.cogs.is_empty() {
        return Err("no imagery tile in this survey covers the area".into());
    }
    if found.cogs.len() > max_files {
        return Err(format!("the area covers {} imagery tiles (limit {max_files}) - pick a smaller area", found.cogs.len()));
    }
    found.cogs.sort();
    found.cogs.dedup();
    Ok(())
}

// ── Network: JSON with an on-disk cache ─────────────────────────────────────

fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

pub fn cache_dir() -> PathBuf {
    std::env::temp_dir().join("ocs_osm_tiles").join("stac")
}

/// A `get` closure: local files are read directly; URLs are fetched (20 s timeout) and cached for a week.
pub fn json_getter() -> impl Fn(&str) -> Result<String, String> + Sync {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .user_agent(crate::osm::user_agent())
        .build()
        .into();
    let dir = cache_dir();
    move |url: &str| {
        if !crate::rangeio::is_url(url) {
            return std::fs::read_to_string(url.strip_prefix("file://").unwrap_or(url)).map_err(|e| format!("{url}: {e}"));
        }
        let file = dir.join(format!("{:016x}.json", fnv(url)));
        let fresh = std::fs::metadata(&file).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|a| a < Duration::from_secs(7 * 24 * 3600));
        if fresh {
            if let Ok(t) = std::fs::read_to_string(&file) {
                return Ok(t);
            }
        }
        let mut resp = agent.get(url).call().map_err(|e| format!("{url}: {e}"))?;
        let text = resp.body_mut().with_config().limit(64 * 1024 * 1024).read_to_string().map_err(|e| format!("{url}: {e}"))?;
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(&file, &text);
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    const AKL_BASE: &str = "https://nz-imagery.s3.ap-southeast-2.amazonaws.com";

    /// A miniature LINZ catalog: two Auckland surveys (different resolutions), one Wellington survey.
    fn mock() -> HashMap<String, String> {
        let mut m = HashMap::new();
        let mut put = |u: &str, j: serde_json::Value| {
            m.insert(u.to_string(), j.to_string());
        };
        let s = |p: &str| format!("{AKL_BASE}/{p}");
        put(
            &s("catalog.json"),
            serde_json::json!({"type":"Catalog","id":"nz-imagery","links":[
                {"rel":"self","href":s("catalog.json")},
                {"rel":"child","href":"./auckland/auckland_2010-2011_0.125m/rgb/2193/collection.json","title":"Auckland 0.125m Urban Aerial Photos (2010-2011)"},
                {"rel":"child","href":"./auckland/auckland_2010-2012_0.5m/rgb/2193/collection.json","title":"Auckland 0.5m Rural Aerial Photos (2010-2012)"},
                {"rel":"child","href":"./auckland/auckland_2023_0.075m/rgb/2193/collection.json","title":"Auckland 0.075m Urban Aerial Photos (2023)"},
                {"rel":"child","href":"./wellington/wellington_2021_0.1m/rgb/2193/collection.json","title":"Wellington 0.1m Urban Aerial Photos (2021)"},
            ]}),
        );
        // collections: bbox [w, s, e, n] in WGS84
        let coll = |name: &str, bbox: [f64; 4], items: &[&str]| {
            serde_json::json!({"type":"Collection","id":name,"title":name,"extent":{"spatial":{"bbox":[bbox]}},
                "links": items.iter().map(|i| serde_json::json!({"rel":"item","href":format!("./{i}.json")})).collect::<Vec<_>>()})
        };
        put(&s("auckland/auckland_2010-2011_0.125m/rgb/2193/collection.json"), coll("akl2010", [174.6, -37.0, 175.0, -36.7], &["AY30_1000_0101"]));
        put(&s("auckland/auckland_2010-2012_0.5m/rgb/2193/collection.json"), coll("akl2010r", [174.0, -37.5, 175.5, -36.0], &["AY30_1000_0101"]));
        put(&s("auckland/auckland_2023_0.075m/rgb/2193/collection.json"), coll("akl2023", [174.70, -36.90, 174.80, -36.80], &["AY30_1000_0101", "AY30_1000_0102", "AZ30_1000_0101"]));
        put(&s("wellington/wellington_2021_0.1m/rgb/2193/collection.json"), coll("wlg", [174.7, -41.4, 174.9, -41.2], &["BP32_1000_0101"]));
        let item = |bbox: [f64; 4], id: &str| serde_json::json!({"type":"Feature","id":id,"bbox":bbox,"geometry":{"type":"Polygon","coordinates":[[[bbox[0],bbox[1]],[bbox[2],bbox[1]],[bbox[2],bbox[3]],[bbox[0],bbox[3]],[bbox[0],bbox[1]]]]},
            "links":[],"assets":{"visual":{"href":format!("./{id}.tiff"),"type":"image/tiff; application=geotiff; profile=cloud-optimized"}}});
        for p in ["auckland/auckland_2010-2011_0.125m", "auckland/auckland_2010-2012_0.5m"] {
            put(&s(&format!("{p}/rgb/2193/AY30_1000_0101.json")), item([174.7, -36.9, 174.8, -36.8], "AY30_1000_0101"));
        }
        let p = "auckland/auckland_2023_0.075m/rgb/2193";
        put(&s(&format!("{p}/AY30_1000_0101.json")), item([174.70, -36.85, 174.75, -36.80], "AY30_1000_0101"));
        put(&s(&format!("{p}/AY30_1000_0102.json")), item([174.75, -36.85, 174.80, -36.80], "AY30_1000_0102"));
        put(&s(&format!("{p}/AZ30_1000_0101.json")), item([174.70, -36.90, 174.75, -36.85], "AZ30_1000_0101"));
        put(&s("wellington/wellington_2021_0.1m/rgb/2193/BP32_1000_0101.json"), item([174.7, -41.4, 174.9, -41.2], "BP32_1000_0101"));
        m
    }

    fn getter(m: HashMap<String, String>) -> impl Fn(&str) -> Result<String, String> + Sync {
        move |u: &str| m.get(u).cloned().ok_or_else(|| format!("{u}: 404"))
    }

    #[test]
    fn joins_urls() {
        let b = "https://h.example/a/b/catalog.json";
        assert_eq!(url_join(b, "./c/d.json"), "https://h.example/a/b/c/d.json");
        assert_eq!(url_join(b, "../x.json"), "https://h.example/a/x.json");
        assert_eq!(url_join(b, "/root.json"), "https://h.example/root.json");
        assert_eq!(url_join(b, "https://other/z.tiff"), "https://other/z.tiff");
        assert_eq!(url_join("https://h.example/c.json?x=1", "i.json"), "https://h.example/i.json");
        assert_eq!(url_join("C:\\data\\stac\\collection.json", "./t.json"), "C:/data/stac/t.json");
        assert_eq!(url_join("/data/stac/collection.json", "../t.json"), "/data/t.json");
    }

    #[test]
    fn classifies_specs() {
        assert_eq!(classify("https://x/y.tiff"), Kind::Cog);
        assert_eq!(classify("D:/a/b.TIF"), Kind::Cog);
        assert_eq!(classify("https://x/y/collection.json"), Kind::Stac);
        assert_eq!(classify("https://x/catalog.json?v=2"), Kind::Stac);
    }

    #[test]
    fn name_parsing() {
        assert_eq!(gsd_of("./auckland/auckland_2010-2011_0.125m/rgb/2193/collection.json"), Some(0.125));
        assert_eq!(year_of("./auckland/auckland_2010-2011_0.125m/rgb"), Some(2011));
        assert_eq!(year_of("wellington_2021_0.1m"), Some(2021));
        assert_eq!(gsd_of("nothing/here"), None);
        assert_eq!(survey_folder("https://h/auckland/auckland_2023_0.075m/rgb/2193/collection.json"), "auckland_2023_0.075m");
        assert_eq!(survey_folder("https://h/c.json"), "https://h/c.json");
    }

    #[test]
    fn direct_cog_is_passed_through() {
        let f = resolve("https://x/y.tiff", "", [0.0; 4], &getter(HashMap::new()), 10).unwrap();
        assert_eq!(f.cogs, ["https://x/y.tiff"]);
    }

    #[test]
    fn catalog_picks_the_finest_newest_survey_covering_the_area() {
        let g = getter(mock());
        // central Auckland: three Auckland surveys cover it; the 2023 0.075 m one is the finest
        let area = [174.71, -36.84, 174.73, -36.82];
        let f = resolve(&format!("{AKL_BASE}/catalog.json"), "auckland", area, &g, 25).unwrap();
        assert_eq!(f.cogs, [format!("{AKL_BASE}/auckland/auckland_2023_0.075m/rgb/2193/AY30_1000_0101.tiff")]);
        assert!(f.notes.iter().any(|n| n.contains("0.075m")), "{:?}", f.notes);
        assert!(f.notes.iter().any(|n| n.contains("2 other matching survey")), "{:?}", f.notes);
    }

    #[test]
    fn keywords_choose_the_survey_and_all_must_match() {
        let g = getter(mock());
        let area = [174.71, -36.84, 174.73, -36.82];
        let f = resolve(&format!("{AKL_BASE}/catalog.json"), "auckland 0.5m", area, &g, 25).unwrap();
        assert!(f.cogs[0].contains("0.5m"), "{:?}", f.cogs);
        let e = resolve(&format!("{AKL_BASE}/catalog.json"), "queenstown", area, &g, 25).unwrap_err();
        assert!(e.contains("no survey"), "{e}");
        let e = resolve(&format!("{AKL_BASE}/catalog.json"), "", area, &g, 25).unwrap_err();
        assert!(e.contains("filter"), "{e}");
    }

    #[test]
    fn area_outside_every_matching_survey() {
        let g = getter(mock());
        let e = resolve(&format!("{AKL_BASE}/catalog.json"), "wellington", [172.0, -43.6, 172.1, -43.5], &g, 25).unwrap_err();
        assert!(e.contains("covers this area"), "{e}");
    }

    #[test]
    fn collection_returns_only_tiles_that_intersect() {
        let g = getter(mock());
        let c = format!("{AKL_BASE}/auckland/auckland_2023_0.075m/rgb/2193/collection.json");
        // the whole survey bbox: three tiles
        let all = resolve(&c, "", [174.70, -36.90, 174.80, -36.80], &g, 25).unwrap();
        assert_eq!(all.cogs.len(), 3);
        // a small area in the south-west tile only
        let one = resolve(&c, "", [174.72, -36.88, 174.73, -36.87], &g, 25).unwrap();
        assert_eq!(one.cogs, [format!("{AKL_BASE}/auckland/auckland_2023_0.075m/rgb/2193/AZ30_1000_0101.tiff")]);
        // too many files
        let e = resolve(&c, "", [174.70, -36.90, 174.80, -36.80], &g, 2).unwrap_err();
        assert!(e.contains("3 imagery tiles"), "{e}");
        // nothing there
        let e = resolve(&c, "", [10.0, 10.0, 10.1, 10.1], &g, 25).unwrap_err();
        assert!(e.contains("covers the area"), "{e}");
    }

    #[test]
    fn single_item_and_geometry_only_bbox() {
        let mut m = mock();
        let item = serde_json::json!({"type":"Feature","id":"x","geometry":{"type":"Polygon","coordinates":[[[1.0,2.0],[3.0,2.0],[3.0,4.0],[1.0,4.0],[1.0,2.0]]]},
            "links":[],"assets":{"thumb":{"href":"t.jpg","type":"image/jpeg"},"cog":{"href":"../data/x.tif","type":"image/tiff"}}});
        m.insert("https://h/a/b/x.json".into(), item.to_string());
        let g = getter(m);
        let f = resolve("https://h/a/b/x.json", "", [0.0; 4], &g, 5).unwrap();
        assert_eq!(f.cogs, ["https://h/a/data/x.tif"]);
        assert_eq!(item_bbox(&serde_json::from_str(&g("https://h/a/b/x.json").unwrap()).unwrap()), Some([1.0, 2.0, 3.0, 4.0]));
    }

    #[test]
    fn broken_documents_give_clear_errors() {
        let mut m = HashMap::new();
        m.insert("https://h/bad.json".to_string(), "this is not json".to_string());
        let g = getter(m);
        assert!(resolve("https://h/bad.json", "", [0.0; 4], &g, 5).unwrap_err().contains("not valid STAC JSON"));
        assert!(resolve("https://h/missing.json", "", [0.0; 4], &g, 5).unwrap_err().contains("404"));
    }

    #[test]
    fn local_files_work_as_stac_sources() {
        let dir = std::env::temp_dir().join(format!("ocs_stac_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let coll = serde_json::json!({"type":"Collection","id":"c","links":[{"rel":"item","href":"./t.json"}]});
        let item = serde_json::json!({"type":"Feature","id":"t","bbox":[0.0,0.0,1.0,1.0],"links":[],"assets":{"visual":{"href":"./t.tif"}}});
        std::fs::write(dir.join("collection.json"), coll.to_string()).unwrap();
        std::fs::write(dir.join("t.json"), item.to_string()).unwrap();
        let g = json_getter();
        let spec = dir.join("collection.json").to_string_lossy().to_string();
        let f = resolve(&spec, "", [0.2, 0.2, 0.4, 0.4], &g, 5).unwrap();
        assert_eq!(f.cogs.len(), 1);
        assert!(f.cogs[0].ends_with("t.tif"), "{:?}", f.cogs);
        let _ = std::fs::remove_dir_all(dir);
    }
}
