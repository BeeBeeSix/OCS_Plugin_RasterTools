//! Random access to a byte source: a local file or an HTTP(S) URL read with
//! `Range` requests. Cloud-Optimized GeoTIFFs and PMTiles are both read this
//! way — only the few bytes needed, never the whole file.
//!
//! For HTTP the first [`HEAD`] bytes (TIFF headers / IFDs, the PMTiles header
//! and root directory) are fetched once and kept; anything beyond that is
//! requested exactly, so a tile costs one request. A server that ignores
//! `Range` (answers 200 with the whole body) is tolerated up to [`MAX_FULL`].

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Bytes kept from the start of a remote file.
const HEAD: u64 = 512 * 1024;
/// Largest whole-file body accepted from a server without Range support.
const MAX_FULL: u64 = 512 * 1024 * 1024;

pub trait RangeSource: Send + Sync {
    /// Size of the source in bytes.
    fn len(&self) -> Result<u64, String>;
    /// Exactly `len` bytes at `offset`; an error when the source ends first.
    fn read_at(&self, offset: u64, len: usize) -> Result<Vec<u8>, String>;
    /// Where the bytes come from (messages, cache keys).
    fn name(&self) -> String;
}

pub fn is_url(spec: &str) -> bool {
    spec.starts_with("http://") || spec.starts_with("https://")
}

/// A source for a URL or a local path (`file://` accepted).
pub fn open(spec: &str) -> Result<Arc<dyn RangeSource>, String> {
    if is_url(spec) {
        Ok(Arc::new(HttpSource::new(spec)))
    } else {
        let p = spec.strip_prefix("file://").unwrap_or(spec);
        Ok(Arc::new(FileSource::open(p)?))
    }
}

// ── Local file ──────────────────────────────────────────────────────────────

pub struct FileSource {
    path: PathBuf,
    file: Mutex<File>,
    size: u64,
}

impl FileSource {
    pub fn open(path: &str) -> Result<FileSource, String> {
        let file = File::open(path).map_err(|e| format!("{path}: {e}"))?;
        let size = file.metadata().map_err(|e| format!("{path}: {e}"))?.len();
        Ok(FileSource { path: PathBuf::from(path), file: Mutex::new(file), size })
    }
}

impl RangeSource for FileSource {
    fn len(&self) -> Result<u64, String> {
        Ok(self.size)
    }

    fn read_at(&self, offset: u64, len: usize) -> Result<Vec<u8>, String> {
        if offset.checked_add(len as u64).is_none_or(|end| end > self.size) {
            return Err(format!("{}: read of {len} bytes at {offset} is past the end ({} bytes)", self.name(), self.size));
        }
        let mut f = self.file.lock().unwrap_or_else(|e| e.into_inner());
        f.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; len];
        f.read_exact(&mut buf).map_err(|e| format!("{}: {e}", self.name()))?;
        Ok(buf)
    }

    fn name(&self) -> String {
        self.path.display().to_string()
    }
}

// ── HTTP(S) with Range requests ─────────────────────────────────────────────

pub struct HttpSource {
    url: String,
    agent: ureq::Agent,
    size: OnceLock<u64>,
    head: OnceLock<Arc<Vec<u8>>>,
    /// The whole body, when the server ignored Range.
    full: OnceLock<Arc<Vec<u8>>>,
    gate: Mutex<()>,
}

impl HttpSource {
    pub fn new(url: &str) -> HttpSource {
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(60)))
            .user_agent(crate::osm::user_agent())
            .http_status_as_error(false)
            .build()
            .into();
        HttpSource { url: url.to_string(), agent, size: OnceLock::new(), head: OnceLock::new(), full: OnceLock::new(), gate: Mutex::new(()) }
    }

    /// `bytes a..=b` once (retrying twice); returns the body and the total size when the server states it.
    fn get_range(&self, a: u64, b: u64) -> Result<(Vec<u8>, Option<u64>), String> {
        let mut last = String::new();
        for _attempt in 0..3 {
            let resp = self.agent.get(&self.url).header("Range", &format!("bytes={a}-{b}")).call();
            let mut resp = match resp {
                Ok(r) => r,
                Err(e) => {
                    last = format!("{}: {e}", self.url);
                    continue;
                }
            };
            let status = resp.status().as_u16();
            let total = resp
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.rsplit('/').next())
                .and_then(|t| t.trim().parse::<u64>().ok());
            match status {
                206 => {
                    let body = resp.body_mut().with_config().limit(MAX_FULL).read_to_vec().map_err(|e| format!("{}: {e}", self.url))?;
                    return Ok((body, total));
                }
                200 => {
                    // Range ignored: keep the whole body (bounded) and serve slices from it.
                    let body = resp.body_mut().with_config().limit(MAX_FULL).read_to_vec().map_err(|e| format!("{}: {e}", self.url))?;
                    let n = body.len() as u64;
                    let _ = self.full.set(Arc::new(body));
                    let _ = self.size.set(n);
                    return Err("FULL".into());
                }
                404 | 403 => return Err(format!("{}: HTTP {status} (not found / no access)", self.url)),
                416 => return Err(format!("{}: HTTP 416 (range past the end of the file)", self.url)),
                s => last = format!("{}: HTTP {s}", self.url),
            }
        }
        Err(last)
    }

    fn ensure_size(&self) -> Result<u64, String> {
        if let Some(s) = self.size.get() {
            return Ok(*s);
        }
        self.read_at(0, 1).map(|_| ())?;
        self.size.get().copied().ok_or_else(|| format!("{}: the server does not report the file size", self.url))
    }

    fn slice_full(full: &Arc<Vec<u8>>, offset: u64, len: usize) -> Result<Vec<u8>, String> {
        let (a, b) = (offset as usize, offset as usize + len);
        full.get(a..b).map(<[u8]>::to_vec).ok_or_else(|| "read past the end of the file".to_string())
    }
}

impl RangeSource for HttpSource {
    fn len(&self) -> Result<u64, String> {
        self.ensure_size()
    }

    fn read_at(&self, offset: u64, len: usize) -> Result<Vec<u8>, String> {
        if let Some(full) = self.full.get() {
            return Self::slice_full(full, offset, len);
        }
        let end = offset + len as u64;
        let _g = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        if end <= HEAD {
            if self.head.get().is_none() {
                match self.get_range(0, HEAD - 1) {
                    Ok((body, total)) => {
                        if let Some(t) = total {
                            let _ = self.size.set(t);
                        } else if (body.len() as u64) < HEAD {
                            let _ = self.size.set(body.len() as u64);
                        }
                        let _ = self.head.set(Arc::new(body));
                    }
                    Err(e) if e == "FULL" => return Self::slice_full(self.full.get().expect("set"), offset, len),
                    Err(e) => return Err(e),
                }
            }
            let head = self.head.get().expect("set");
            return head
                .get(offset as usize..end as usize)
                .map(<[u8]>::to_vec)
                .ok_or_else(|| format!("{}: read of {len} bytes at {offset} is past the end of the file", self.url));
        }
        drop(_g);
        match self.get_range(offset, end - 1) {
            Ok((body, total)) => {
                if let Some(t) = total {
                    let _ = self.size.set(t);
                }
                if body.len() < len {
                    return Err(format!("{}: asked {len} bytes at {offset}, got {}", self.url, body.len()));
                }
                Ok(body[..len].to_vec())
            }
            Err(e) if e == "FULL" => Self::slice_full(self.full.get().expect("set"), offset, len),
            Err(e) => Err(e),
        }
    }

    fn name(&self) -> String {
        self.url.clone()
    }
}

#[cfg(test)]
pub mod testutil {
    //! A tiny HTTP server for the tests: serves files from a folder, with or
    //! without Range support, and counts the requests.
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    pub struct Server {
        pub base: String,
        pub requests: Arc<AtomicUsize>,
    }

    pub fn serve(dir: PathBuf, support_range: bool) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        let requests = Arc::new(AtomicUsize::new(0));
        let counter = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let dir = dir.clone();
                let counter = counter.clone();
                std::thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    let n = s.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]).to_string();
                    counter.fetch_add(1, Ordering::SeqCst);
                    let path = req.split_whitespace().nth(1).unwrap_or("/").trim_start_matches('/').to_string();
                    let Ok(data) = std::fs::read(dir.join(&path)) else {
                        let _ = s.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        return;
                    };
                    let range = req.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("range: bytes=").map(str::to_string));
                    match (range, support_range) {
                        (Some(r), true) => {
                            let (a, b) = r.trim().split_once('-').unwrap_or(("0", ""));
                            let a: usize = a.parse().unwrap_or(0);
                            let b: usize = b.parse().unwrap_or(data.len() - 1).min(data.len() - 1);
                            if a >= data.len() {
                                let _ = s.write_all(b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                                return;
                            }
                            let body = &data[a..=b];
                            let head = format!(
                                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {a}-{b}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                data.len(),
                                body.len()
                            );
                            let _ = s.write_all(head.as_bytes());
                            let _ = s.write_all(body);
                        }
                        _ => {
                            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", data.len());
                            let _ = s.write_all(head.as_bytes());
                            let _ = s.write_all(&data);
                        }
                    }
                });
            }
        });
        Server { base, requests }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    fn data_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("data")
    }

    #[test]
    fn file_source_reads_ranges_and_refuses_past_the_end() {
        let s = open(data_dir().join("cog_lzw.tif").to_str().unwrap()).unwrap();
        let n = s.len().unwrap();
        let head = s.read_at(0, 4).unwrap();
        assert!(head == b"II*\0" || head == b"MM\0*", "{head:?}");
        assert_eq!(s.read_at(n - 2, 2).unwrap().len(), 2);
        assert!(s.read_at(n - 1, 2).is_err());
        assert!(open("/nonexistent/file.tif").is_err());
    }

    #[test]
    fn http_source_uses_range_requests_and_keeps_the_head() {
        let srv = testutil::serve(data_dir(), true);
        let s = open(&format!("{}/sample_raster.pmtiles", srv.base)).unwrap();
        let file = std::fs::read(data_dir().join("sample_raster.pmtiles")).unwrap();
        assert_eq!(s.read_at(0, 7).unwrap(), b"PMTiles");
        let after_first = srv.requests.load(Ordering::SeqCst);
        // everything inside the first 512 KB comes from the kept head: no more requests
        assert_eq!(s.read_at(100, 50).unwrap(), file[100..150]);
        assert_eq!(s.read_at(0, 127).unwrap(), file[..127]);
        assert_eq!(srv.requests.load(Ordering::SeqCst), after_first);
        assert_eq!(s.len().unwrap(), file.len() as u64);
        assert!(s.read_at(file.len() as u64 - 1, 5).is_err());
    }

    #[test]
    fn http_source_beyond_the_head_is_one_exact_request() {
        // a >512 KB file: the BigTIFF/other fixtures are small, so build one
        let dir = std::env::temp_dir().join(format!("ocs_rangeio_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let big: Vec<u8> = (0..1_200_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(dir.join("big.bin"), &big).unwrap();
        let srv = testutil::serve(dir.clone(), true);
        let s = open(&format!("{}/big.bin", srv.base)).unwrap();
        assert_eq!(s.read_at(900_000, 1000).unwrap(), big[900_000..901_000]);
        assert_eq!(srv.requests.load(Ordering::SeqCst), 1);
        assert_eq!(s.len().unwrap(), 1_200_000);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn http_source_tolerates_a_server_without_range() {
        let srv = testutil::serve(data_dir(), false);
        let s = open(&format!("{}/cog_deflate.tif", srv.base)).unwrap();
        let file = std::fs::read(data_dir().join("cog_deflate.tif")).unwrap();
        assert_eq!(s.read_at(8, 16).unwrap(), file[8..24]);
        assert_eq!(s.read_at(file.len() as u64 - 10, 10).unwrap(), file[file.len() - 10..]);
        assert_eq!(s.len().unwrap(), file.len() as u64);
    }

    #[test]
    fn http_errors_are_reported() {
        let srv = testutil::serve(data_dir(), true);
        let s = open(&format!("{}/no_such_file.tif", srv.base)).unwrap();
        let e = s.read_at(0, 8).unwrap_err();
        assert!(e.contains("404"), "{e}");
    }
}
