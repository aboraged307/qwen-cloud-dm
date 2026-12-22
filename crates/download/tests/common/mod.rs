//! A local HTTP server supporting Range requests and ETag, for resume and
//! checksum integration tests. Tracks received requests so tests can assert
//! resume offsets and ETag-driven restarts. Optionally throttles the response
//! body so a partial download can be interrupted deterministically.

use std::io::Read;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct ReqLog {
    pub method: String,
    pub range_start: Option<u64>,
}

pub struct TestServer {
    pub addr: SocketAddr,
    pub requests: Arc<Mutex<Vec<ReqLog>>>,
    etag: Arc<Mutex<String>>,
    shutdown: Arc<AtomicBool>,
}

struct ThrottledReader {
    data: Vec<u8>,
    pos: usize,
    chunk: usize,
    delay: Duration,
}

impl Read for ThrottledReader {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.pos >= self.data.len() {
            return Ok(0);
        }
        let n = buf.len().min(self.chunk).min(self.data.len() - self.pos);
        buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
        self.pos += n;
        std::thread::sleep(self.delay);
        Ok(n)
    }
}

impl TestServer {
    pub fn start(data: Vec<u8>, etag: &str) -> Self {
        Self::start_inner(data, etag, None)
    }

    /// Throttle the body: send `chunk` bytes then sleep `delay`, so a 4 MiB
    /// file takes seconds and a 50% interruption is deterministic.
    pub fn start_throttled(data: Vec<u8>, etag: &str, chunk: usize, delay: Duration) -> Self {
        Self::start_inner(data, etag, Some((chunk, delay)))
    }

    fn start_inner(data: Vec<u8>, etag: &str, throttle: Option<(usize, Duration)>) -> Self {
        let server = tiny_http::Server::http("127.0.0.1:0").expect("bind");
        let addr = match server.server_addr() {
            tiny_http::ListenAddr::IP(a) => a,
            _ => panic!("addr"),
        };
        let requests = Arc::new(Mutex::new(Vec::new()));
        let etag = Arc::new(Mutex::new(etag.to_string()));
        let shutdown = Arc::new(AtomicBool::new(false));

        let reqs = requests.clone();
        let et = etag.clone();
        let sd = shutdown.clone();
        std::thread::spawn(move || {
            while !sd.load(Ordering::SeqCst) {
                let request = match server.recv_timeout(Duration::from_millis(50)) {
                    Ok(Some(r)) => r,
                    Ok(None) => continue,
                    Err(_) => break,
                };
                let method = request.method().as_str().to_string();
                let range = request
                    .headers()
                    .iter()
                    .find(|h| h.field.equiv("Range"))
                    .map(|h| h.value.as_str().to_string());
                let range_start = range.as_deref().and_then(parse_range_start);
                reqs.lock().unwrap().push(ReqLog { method: method.clone(), range_start });

                let etag_value = et.lock().unwrap().clone();
                let total = data.len() as u64;
                let etag_header = format!("\"{etag_value}\"");

                if method == "HEAD" {
                    let resp = tiny_http::Response::from_data(Vec::new())
                        .with_status_code(200)
                        .with_header(header("Accept-Ranges", "bytes"))
                        .with_header(header("ETag", &etag_header))
                        .with_header(header("Content-Length", &total.to_string()));
                    let _ = request.respond(resp);
                    continue;
                }

                let (status, slice, content_range) = match range_start {
                    Some(start) if start < total => {
                        let end = parse_range_end(range.as_deref(), total).min(total - 1);
                        (206, data[start as usize..=end as usize].to_vec(), Some(format!("bytes {start}-{end}/{total}")))
                    }
                    _ => (200, data.clone(), None),
                };

                let mut headers = vec![
                    header("Accept-Ranges", "bytes"),
                    header("ETag", &etag_header),
                    header("Content-Length", &slice.len().to_string()),
                ];
                if let Some(cr) = content_range {
                    headers.push(header("Content-Range", &cr));
                }

                match throttle {
                    Some((chunk, delay)) => {
                        let resp = tiny_http::Response::new(
                            tiny_http::StatusCode(status),
                            headers,
                            ThrottledReader { data: slice, pos: 0, chunk, delay },
                            None,
                            None,
                        );
                        let _ = request.respond(resp);
                    }
                    None => {
                        let resp = tiny_http::Response::from_data(slice)
                            .with_status_code(status)
                            .with_header(header("Accept-Ranges", "bytes"))
                            .with_header(header("ETag", &etag_header));
                        let _ = request.respond(resp);
                    }
                }
            }
        });

        Self { addr, requests, etag, shutdown }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    pub fn set_etag(&self, etag: &str) {
        *self.etag.lock().unwrap() = etag.to_string();
    }

    pub fn clear_requests(&self) {
        self.requests.lock().unwrap().clear();
    }

    pub fn max_range_start(&self) -> Option<u64> {
        self.requests.lock().unwrap().iter().filter_map(|r| r.range_start).max()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
    }
}

fn header(name: &str, value: &str) -> tiny_http::Header {
    format!("{name}: {value}").parse().unwrap()
}

fn parse_range_start(range: &str) -> Option<u64> {
    let bytes = range.strip_prefix("bytes=")?;
    let start = bytes.split('-').next()?;
    start.parse().ok()
}

fn parse_range_end(range: Option<&str>, total: u64) -> u64 {
    if let Some(range) = range {
        if let Some(bytes) = range.strip_prefix("bytes=") {
            if let Some(end) = bytes.split('-').nth(1) {
                if !end.is_empty() {
                    if let Ok(e) = end.parse::<u64>() {
                        return e;
                    }
                }
            }
        }
    }
    total - 1
}
