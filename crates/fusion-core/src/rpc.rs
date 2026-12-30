//! Local HTTP RPC on 127.0.0.1:60828 — Pot-compatible routes plus
//! FusionDesk extensions, so Wayland hotkey daemons, Alfred/Raycast,
//! PopClip and SnipDo can drive FusionDesk without linking against it.
//!
//! Implemented on std::net with one thread per connection: the resident
//! core must stay tiny, and RPC traffic is a handful of tiny requests.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};

pub const RPC_ADDR: &str = "127.0.0.1:60828";

/// Route table: (method, path, description). Kept as data so the settings
/// UI and docs can render exactly what the server implements.
pub const ROUTES: &[(&str, &str, &str)] = &[
    (
        "GET",
        "/selection_translate",
        "Pot compat: translate current selection",
    ),
    (
        "GET",
        "/input_translate",
        "Pot compat: open input-translate window",
    ),
    (
        "GET",
        "/ocr_recognize",
        "Pot compat: screenshot OCR (?screenshot=false for clipboard)",
    ),
    (
        "GET",
        "/ocr_translate",
        "Pot compat: screenshot OCR + translate",
    ),
    ("POST", "/translate", "Translate posted text"),
    ("GET", "/capture", "FusionDesk: start region capture"),
    (
        "GET",
        "/pin_clipboard",
        "FusionDesk: pin clipboard image/text",
    ),
    (
        "GET",
        "/pin_window",
        "FusionDesk: pin a window (live thumbnail)",
    ),
    (
        "GET",
        "/record_toggle",
        "FusionDesk: toggle screen recording",
    ),
    (
        "GET",
        "/feature/enable",
        "FusionDesk: enable feature (?id=capture.basic)",
    ),
    (
        "GET",
        "/feature/disable",
        "FusionDesk: disable feature (?id=ocr.local)",
    ),
    (
        "GET",
        "/feature/list",
        "FusionDesk: list features and states",
    ),
    (
        "GET",
        "/theme/set",
        "FusionDesk: switch skin (?id=default-dark)",
    ),
    ("GET", "/health", "Liveness + version"),
    ("POST", "/ui/mode", "Persist UI memory mode"),
    ("POST", "/ui/command", "WebView copy/tts commands"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    pub body: String,
    pub token: Option<String>,
    pub host_ok: bool,
    pub origin_ok: bool,
}

pub const MAX_BODY: usize = 1 << 20;
pub const MAX_HEADER_BYTES: usize = 16 << 10;
pub const MAX_CONNECTIONS: usize = 16;

/// Expected RPC token, set once by core at startup. Empty = auth not
/// configured (tests); production core always sets it.
pub static EXPECTED_TOKEN: std::sync::OnceLock<String> = std::sync::OnceLock::new();

pub fn authorized(req: &Request) -> bool {
    if !req.host_ok || !req.origin_ok {
        return false;
    }
    if req.path == "/health" {
        return true;
    }
    match EXPECTED_TOKEN.get() {
        None => true,
        Some(expected) => req
            .token
            .as_deref()
            .map(|t| constant_time_eq(t.as_bytes(), expected.as_bytes()))
            .unwrap_or(false),
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn parse_request(stream: &TcpStream) -> std::io::Result<Option<Request>> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (target, String::new()),
    };
    if line.len() > MAX_HEADER_BYTES {
        return Ok(None);
    }
    let mut content_length = 0usize;
    let mut token = None;
    let mut host_ok = false;
    let mut origin_ok = true;
    let mut header_bytes = line.len();
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h)? == 0 || h == "\r\n" || h == "\n" {
            break;
        }
        header_bytes += h.len();
        if header_bytes > MAX_HEADER_BYTES {
            return Ok(None);
        }
        let lower = h.to_ascii_lowercase();
        if let Some(v) = lower.strip_prefix("content-length:") {
            content_length = v.trim().parse().unwrap_or(0);
            if content_length > MAX_BODY {
                // Signal oversize via a sentinel path; handle() -> 413.
                return Ok(Some(Request {
                    method,
                    path: "/__too_large".into(),
                    query: String::new(),
                    body: String::new(),
                    token: None,
                    host_ok: true,
                    origin_ok: true,
                }));
            }
        } else if let Some(v) = lower.strip_prefix("x-fusiondesk-token:") {
            token = Some(v.trim().to_string());
        } else if let Some(v) = lower.strip_prefix("host:") {
            let host = v.trim();
            host_ok = host.starts_with("127.0.0.1") || host.starts_with("localhost");
        } else if let Some(v) = lower.strip_prefix("origin:") {
            let origin = v.trim();
            origin_ok = origin.starts_with("http://127.0.0.1")
                || origin.starts_with("http://localhost");
        }
    }
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body)?;
    }
    Ok(Some(Request {
        method,
        path,
        query,
        body: String::from_utf8_lossy(&body).into_owned(),
        token,
        host_ok,
        origin_ok,
    }))
}

pub fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        if k == key {
            Some(percent_decode(v))
        } else {
            None
        }
    })
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Handler returns (status, JSON body). M1 wires health/feature routes;
/// capture/translate routes answer 501 until their workers land (M2/M3).
pub type Handler = Box<dyn Fn(&Request) -> (u16, String) + Send + Sync>;

pub fn serve(listener: TcpListener, handler: std::sync::Arc<Handler>) {
    static ACTIVE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        if ACTIVE.load(std::sync::atomic::Ordering::SeqCst) >= MAX_CONNECTIONS {
            drop(stream);
            continue;
        }
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
        let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(5)));
        let handler = handler.clone();
        ACTIVE.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        std::thread::spawn(move || {
            let _ = handle(stream, &handler);
            ACTIVE.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        });
    }
}

fn handle(mut stream: TcpStream, handler: &Handler) -> std::io::Result<()> {
    let Some(req) = parse_request(&stream)? else {
        return Ok(());
    };
    let known = ROUTES
        .iter()
        .any(|(m, p, _)| *m == req.method && *p == req.path);
    let (status, body) = if req.path == "/__too_large" {
        (413, "{\"error\":\"payload too large\"}".into())
    } else if !authorized(&req) {
        (401, "{\"error\":\"unauthorized: X-FusionDesk-Token required\"}".into())
    } else if known {
        handler(&req)
    } else {
        (
            404,
            format!(
                "{{\"error\":\"unknown route {} {}\"}}",
                req.method, req.path
            ),
        )
    };
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        401 => "Unauthorized",
        413 => "Payload Too Large",
        501 => "Not Implemented",
        _ => "Error",
    };
    write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_cover_pot_compat() {
        for p in ["/selection_translate", "/ocr_recognize", "/translate"] {
            assert!(ROUTES.iter().any(|(_, path, _)| *path == p), "{p}");
        }
    }

    #[test]
    fn query_params_parsed() {
        assert_eq!(query_param("id=ocr.local&x=1", "id").as_deref(), Some("ocr.local"));
        assert_eq!(query_param("x=1", "id"), None);
    }

    #[test]
    fn http_round_trip() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handler: std::sync::Arc<Handler> = std::sync::Arc::new(Box::new(|req: &Request| {
            (200, format!("{{\"path\":\"{}\"}}", req.path))
        }));
        std::thread::spawn(move || serve(listener, handler));
        let mut s = TcpStream::connect(addr).unwrap();
        s.write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        assert!(resp.contains("200 OK"), "{resp}");
        assert!(resp.contains("\"/health\""), "{resp}");
    }
}
