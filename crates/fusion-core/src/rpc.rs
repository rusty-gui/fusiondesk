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
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    pub body: String,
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
    let mut content_length = 0usize;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h)? == 0 || h == "\r\n" || h == "\n" {
            break;
        }
        if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
            content_length = v.trim().parse().unwrap_or(0).min(1 << 20);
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
    }))
}

pub fn query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').find_map(|kv| {
        let (k, v) = kv.split_once('=')?;
        if k == key {
            Some(v)
        } else {
            None
        }
    })
}

/// Handler returns (status, JSON body). M1 wires health/feature routes;
/// capture/translate routes answer 501 until their workers land (M2/M3).
pub type Handler = Box<dyn Fn(&Request) -> (u16, String) + Send + Sync>;

pub fn serve(listener: TcpListener, handler: std::sync::Arc<Handler>) {
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let handler = handler.clone();
        std::thread::spawn(move || {
            let _ = handle(stream, &handler);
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
    let (status, body) = if known {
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
        assert_eq!(query_param("id=ocr.local&x=1", "id"), Some("ocr.local"));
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
