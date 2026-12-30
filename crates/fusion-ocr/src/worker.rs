//! OCR worker process (`--role=ocr`): JSON-lines on stdin/stdout.
//!
//! Commands:
//!   {"cmd":"recognize","bmp_base64":"...","config":{...}}
//!   {"cmd":"mosaic","bmp_base64":"...","config":{...}}
//!   {"cmd":"languages"}
//!   {"cmd":"tts","text":"...","tts":{...}}
//!   {"cmd":"shutdown"}
//!
//! After `idle_ttl_secs` without a command the process exits on its
//! own, returning 100% of its memory to the OS (architecture §6.1).
//!
//! Bounds: a request line over [`MAX_REQUEST_LINE_BYTES`] is rejected
//! without being buffered whole; at most one request may be pending
//! behind the one being handled (further requests get an immediate
//! `busy` error instead of queueing unboundedly); `shutdown` jumps
//! the queue — a pending request is dropped, never handled first.
//! `mosaic` always runs local tiers only (the image it inspects for
//! sensitive text must not be uploaded to find out it is sensitive)
//! and its hits carry only `kind` + `rect`, never the plaintext.

use crate::{available_system_languages, mosaic, recognize_tiered, tts, OcrConfig, Tier};
use fusion_capture::image::FrameBuffer;
use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

/// Hard cap on one stdin request line (a base64 BMP fits well under
/// this; anything bigger is rejected, not buffered).
pub const MAX_REQUEST_LINE_BYTES: usize = 64 * 1024 * 1024;
/// Hard cap on decoded BMP pixels, checked before any allocation.
pub const MAX_FRAME_PIXELS: u64 = 64 * 1024 * 1024;

fn base64_decode(s: &str) -> Result<Vec<u8>, String> {
    fn val(c: u8) -> Result<u32, String> {
        match c {
            b'A'..=b'Z' => Ok((c - b'A') as u32),
            b'a'..=b'z' => Ok((c - b'a' + 26) as u32),
            b'0'..=b'9' => Ok((c - b'0' + 52) as u32),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(format!("bad base64 char {}", c as char)),
        }
    }
    let clean: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    for chunk in clean.chunks(4) {
        if chunk.len() < 2 {
            return Err("truncated base64".into());
        }
        let pad = chunk.iter().filter(|&&c| c == b'=').count();
        let mut acc = 0u32;
        for i in 0..4 {
            acc <<= 6;
            if i < chunk.len() && chunk[i] != b'=' {
                acc |= val(chunk[i])?;
            }
        }
        out.push((acc >> 16) as u8);
        if pad < 2 {
            out.push((acc >> 8) as u8);
        }
        if pad < 1 {
            out.push(acc as u8);
        }
    }
    Ok(out)
}

/// Decode a 24/32-bit BMP (as produced by FrameBuffer::to_bmp_bytes).
/// Header claims are validated against the actual byte length and the
/// [`MAX_FRAME_PIXELS`] cap *before* allocating the frame, so a tiny
/// crafted header cannot force a multi-GB allocation.
pub fn frame_from_bmp(bytes: &[u8]) -> Result<FrameBuffer, String> {
    if bytes.len() < 54 || &bytes[0..2] != b"BM" {
        return Err("not a BMP".into());
    }
    let data_off = u32::from_le_bytes(bytes[10..14].try_into().unwrap()) as usize;
    let width = i32::from_le_bytes(bytes[18..22].try_into().unwrap());
    let height_raw = i32::from_le_bytes(bytes[22..26].try_into().unwrap());
    let bpp = u16::from_le_bytes(bytes[28..30].try_into().unwrap());
    if width <= 0 || height_raw == 0 || !(bpp == 24 || bpp == 32) {
        return Err(format!("unsupported BMP {width}x{height_raw} {bpp}bpp"));
    }
    let height = height_raw.unsigned_abs();
    let top_down = height_raw < 0;
    let pixels = width as u64 * height as u64;
    if pixels > MAX_FRAME_PIXELS {
        return Err(format!(
            "BMP {width}x{height} is {pixels} pixels, over the {MAX_FRAME_PIXELS} pixel limit"
        ));
    }
    let row_bytes = ((width as usize * bpp as usize + 31) / 32) * 4;
    let needed = row_bytes
        .checked_mul(height as usize)
        .and_then(|n| data_off.checked_add(n))
        .ok_or("BMP size overflow")?;
    if data_off < 54 || needed > bytes.len() {
        return Err(format!(
            "BMP truncated: {width}x{height} {bpp}bpp needs {needed} bytes, got {}",
            bytes.len()
        ));
    }
    let mut frame = FrameBuffer::new(width as u32, height);
    for row in 0..height as usize {
        let src_row = if top_down { row } else { height as usize - 1 - row };
        let src = data_off + src_row * row_bytes;
        for x in 0..width as usize {
            let o = src + x * (bpp as usize / 8);
            if o + 2 >= bytes.len() {
                return Err("BMP truncated".into());
            }
            let a = if bpp == 32 && o + 3 < bytes.len() { bytes[o + 3] } else { 255 };
            frame.set_pixel(x as u32, row as u32, [bytes[o], bytes[o + 1], bytes[o + 2], a]);
        }
    }
    Ok(frame)
}

/// Wire form of mosaic hits: `kind` + `rect` only. The matched
/// plaintext never crosses the wire (SensitiveHit also
/// skip-serializes it, belt and braces).
fn hits_json(hits: &[mosaic::SensitiveHit]) -> Vec<serde_json::Value> {
    hits.iter()
        .map(|h| serde_json::json!({"kind": h.kind, "rect": h.rect}))
        .collect()
}

fn handle(cmd: &serde_json::Value) -> serde_json::Value {
    let name = cmd.get("cmd").and_then(|v| v.as_str()).unwrap_or("");
    match name {
        "languages" => serde_json::json!({"ok": true, "languages": available_system_languages()}),
        "recognize" | "mosaic" => {
            let mut cfg: OcrConfig = cmd
                .get("config")
                .map(|c| serde_json::from_value(c.clone()).unwrap_or_default())
                .unwrap_or_default();
            if name == "mosaic" {
                // Forced local: never upload an image to a cloud
                // provider to check whether it contains sensitive
                // text, whatever the config says.
                cfg.tiers.retain(|t| *t != Tier::Cloud);
                cfg.allow_cloud_fallback = false;
            }
            let b64 = cmd.get("bmp_base64").and_then(|v| v.as_str()).unwrap_or("");
            let frame = match base64_decode(b64).and_then(|b| frame_from_bmp(&b)) {
                Ok(f) => f,
                Err(e) => return serde_json::json!({"ok": false, "error": e}),
            };
            match recognize_tiered(&frame, &cfg) {
                Ok(outcome) => {
                    if name == "mosaic" {
                        let hits = mosaic::find_sensitive(&outcome.lines);
                        let rects: Vec<_> = hits.iter().map(|h| h.rect).collect();
                        let mut masked = frame.clone();
                        mosaic::apply_mosaic(&mut masked, &rects);
                        let hits = hits_json(&hits);
                        serde_json::json!({
                            "ok": true, "engine": outcome.engine,
                            "hits": hits, "reports": outcome.reports,
                            "elapsed_ms": outcome.elapsed_ms,
                            "masked_width": masked.width, "masked_height": masked.height,
                        })
                    } else {
                        serde_json::json!({
                            "ok": true, "engine": outcome.engine,
                            "lines": outcome.lines, "reports": outcome.reports,
                            "elapsed_ms": outcome.elapsed_ms,
                        })
                    }
                }
                Err(e) => serde_json::json!({"ok": false, "error": e}),
            }
        }
        "tts" => {
            let text = cmd.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let cfg: tts::TtsConfig = cmd
                .get("tts")
                .map(|c| serde_json::from_value(c.clone()).unwrap_or_default())
                .unwrap_or_default();
            match tts::speak(text, &cfg) {
                Ok(()) => serde_json::json!({"ok": true}),
                Err(e) => serde_json::json!({"ok": false, "error": e}),
            }
        }
        "shutdown" => serde_json::json!({"ok": true, "bye": true}),
        other => serde_json::json!({"ok": false, "error": format!("unknown cmd: {other}")}),
    }
}

enum WorkerMsg {
    Line(String),
    /// A line over [`MAX_REQUEST_LINE_BYTES`]; its bytes were drained
    /// and discarded, only the rejection is delivered.
    TooLong,
    Shutdown,
}

/// Read one line with a hard byte cap. Returns `Ok(None)` at EOF,
/// `Ok(Some(Ok(line)))` for a line within `cap`, and
/// `Ok(Some(Err(())))` for an over-cap line (drained to its newline
/// so the stream resynchronises, never buffered whole).
fn read_capped_line<R: BufRead>(
    reader: &mut R,
    cap: usize,
) -> std::io::Result<Option<Result<String, ()>>> {
    let mut buf: Vec<u8> = Vec::new();
    let mut too_long = false;
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            // EOF: deliver a final unterminated line, if any.
            if buf.is_empty() && !too_long {
                return Ok(None);
            }
            break;
        }
        let (take, done) = match chunk.iter().position(|&b| b == b'\n') {
            Some(pos) => (pos, true),
            None => (chunk.len(), false),
        };
        if !too_long {
            if buf.len() + take > cap {
                too_long = true;
                buf = Vec::new(); // drop what we buffered; keep draining
            } else {
                buf.extend_from_slice(&chunk[..take]);
            }
        }
        reader.consume(take + usize::from(done));
        if done {
            break;
        }
    }
    if too_long {
        return Ok(Some(Err(())));
    }
    if buf.last() == Some(&b'\r') {
        buf.pop();
    }
    Ok(Some(Ok(String::from_utf8_lossy(&buf).into_owned())))
}

fn is_shutdown_line(line: &str) -> bool {
    // Shutdown lines are tiny; don't JSON-parse a multi-MB request
    // just to check. The substring gate keeps the parse rare.
    line.len() <= 4096
        && line.contains("\"shutdown\"")
        && serde_json::from_str::<serde_json::Value>(line)
            .map(|v| v.get("cmd").and_then(|c| c.as_str()) == Some("shutdown"))
            .unwrap_or(false)
}

fn write_line(out: &Arc<Mutex<std::io::Stdout>>, resp: &serde_json::Value) {
    if let Ok(mut guard) = out.lock() {
        let _ = writeln!(guard, "{resp}");
        let _ = guard.flush();
    }
}

pub fn run() -> Result<(), String> {
    let cfg = OcrConfig::default();
    let ttl = std::env::var("FUSION_OCR_IDLE_TTL_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(cfg.idle_ttl_secs);
    // Bounded pending: one request being handled + at most one queued.
    let (tx, rx) = mpsc::sync_channel::<WorkerMsg>(1);
    let shutdown_requested = Arc::new(AtomicBool::new(false));
    // Shared so the reader thread can answer `busy` immediately,
    // while the main thread is inside a long recognition.
    let stdout = Arc::new(Mutex::new(std::io::stdout()));
    {
        let shutdown_requested = Arc::clone(&shutdown_requested);
        let stdout = Arc::clone(&stdout);
        std::thread::spawn(move || {
            let stdin = std::io::stdin();
            let mut reader = stdin.lock();
            loop {
                let msg = match read_capped_line(&mut reader, MAX_REQUEST_LINE_BYTES) {
                    Ok(Some(Ok(line))) => {
                        if line.trim().is_empty() {
                            continue;
                        }
                        if is_shutdown_line(&line) {
                            // Priority: flag first, queue second. If
                            // the queue is full the flag alone makes
                            // the main thread drop the pending
                            // request and exit after the current one.
                            shutdown_requested.store(true, Ordering::SeqCst);
                            let _ = tx.try_send(WorkerMsg::Shutdown);
                            break;
                        }
                        WorkerMsg::Line(line)
                    }
                    Ok(Some(Err(()))) => WorkerMsg::TooLong,
                    Ok(None) | Err(_) => break,
                };
                match tx.try_send(msg) {
                    Ok(()) => {}
                    Err(mpsc::TrySendError::Full(_)) => {
                        write_line(
                            &stdout,
                            &serde_json::json!({
                                "ok": false, "busy": true,
                                "error": "busy: OCR worker already has a pending request",
                            }),
                        );
                    }
                    Err(mpsc::TrySendError::Disconnected(_)) => break,
                }
            }
        });
    }
    loop {
        // Shutdown priority: checked before waiting and again after
        // waking, so a queued request never runs ahead of it.
        if shutdown_requested.load(Ordering::SeqCst) {
            write_line(&stdout, &serde_json::json!({"ok": true, "bye": true}));
            return Ok(());
        }
        match rx.recv_timeout(Duration::from_secs(ttl.max(1))) {
            Ok(msg) => {
                if shutdown_requested.load(Ordering::SeqCst)
                    || matches!(msg, WorkerMsg::Shutdown)
                {
                    write_line(&stdout, &serde_json::json!({"ok": true, "bye": true}));
                    return Ok(());
                }
                let resp = match msg {
                    WorkerMsg::Line(line) => {
                        let cmd: serde_json::Value =
                            serde_json::from_str(&line).unwrap_or_else(|_| serde_json::json!({}));
                        handle(&cmd)
                    }
                    WorkerMsg::TooLong => serde_json::json!({
                        "ok": false,
                        "error": format!(
                            "request line exceeds {MAX_REQUEST_LINE_BYTES} bytes; rejected"
                        ),
                    }),
                    WorkerMsg::Shutdown => unreachable!("handled above"),
                };
                write_line(&stdout, &resp);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                eprintln!("fusion-ocr: idle {ttl}s, exiting (memory returned to OS)");
                return Ok(());
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bmp_roundtrip() {
        let mut frame = FrameBuffer::new(4, 3);
        frame.fill([10, 20, 30, 255]);
        frame.set_pixel(1, 1, [1, 2, 3, 255]);
        let back = frame_from_bmp(&frame.to_bmp_bytes()).unwrap();
        assert_eq!(back.width, 4);
        assert_eq!(back.pixel(1, 1), Some([1, 2, 3, 255]));
        assert_eq!(back.pixel(0, 0), Some([10, 20, 30, 255]));
    }

    #[test]
    fn base64_roundtrip() {
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
        assert!(base64_decode("!!").is_err());
    }

    #[test]
    fn unknown_cmd_is_error() {
        let resp = handle(&serde_json::json!({"cmd": "nope"}));
        assert_eq!(resp["ok"], false);
    }

    fn bmp_header(width: i32, height: i32, bpp: u16, data_off: u32) -> Vec<u8> {
        let mut b = vec![0u8; 54];
        b[0..2].copy_from_slice(b"BM");
        b[10..14].copy_from_slice(&data_off.to_le_bytes());
        b[18..22].copy_from_slice(&width.to_le_bytes());
        b[22..26].copy_from_slice(&height.to_le_bytes());
        b[28..30].copy_from_slice(&bpp.to_le_bytes());
        b
    }

    #[test]
    fn bmp_pixel_cap_checked_before_allocation() {
        // 54-byte header claiming 100k x 100k: rejected on pixel count,
        // not by trying to allocate 40 GB first.
        let err = frame_from_bmp(&bmp_header(100_000, 100_000, 32, 54)).unwrap_err();
        assert!(err.contains("pixel limit"), "{err}");
        // Within the pixel cap but the bytes are not there.
        let err = frame_from_bmp(&bmp_header(4000, 3000, 24, 54)).unwrap_err();
        assert!(err.contains("truncated"), "{err}");
        // Data offset pointing past the end / into the header.
        let err = frame_from_bmp(&bmp_header(4, 4, 32, 1_000_000)).unwrap_err();
        assert!(err.contains("truncated"), "{err}");
        assert!(frame_from_bmp(&bmp_header(4, 4, 32, 10)).is_err());
    }

    #[test]
    fn capped_line_rejects_and_resyncs() {
        let data = b"short\nthis-line-is-way-too-long\nnext\r\nlast-no-newline";
        let mut reader = std::io::Cursor::new(&data[..]);
        assert_eq!(
            read_capped_line(&mut reader, 8).unwrap(),
            Some(Ok("short".to_string()))
        );
        // Over cap: rejected, drained, next line intact.
        assert_eq!(read_capped_line(&mut reader, 8).unwrap(), Some(Err(())));
        assert_eq!(
            read_capped_line(&mut reader, 8).unwrap(),
            Some(Ok("next".to_string()))
        );
        // Final unterminated line still delivered; then EOF.
        assert_eq!(
            read_capped_line(&mut reader, 64).unwrap(),
            Some(Ok("last-no-newline".to_string()))
        );
        assert_eq!(read_capped_line(&mut reader, 64).unwrap(), None);
        // Exactly at cap is accepted.
        let mut reader = std::io::Cursor::new(&b"12345678\n"[..]);
        assert_eq!(
            read_capped_line(&mut reader, 8).unwrap(),
            Some(Ok("12345678".to_string()))
        );
    }

    #[test]
    fn shutdown_line_detection() {
        assert!(is_shutdown_line(r#"{"cmd":"shutdown"}"#));
        assert!(is_shutdown_line(r#"{"cmd": "shutdown"}"#));
        assert!(!is_shutdown_line(r#"{"cmd":"recognize","x":"shutdown"}"#));
        assert!(!is_shutdown_line("not json shutdown"));
    }

    #[test]
    fn mosaic_forces_local_tiers() {
        // Config asks for cloud only, with opt-in: mosaic must strip
        // it, leaving no tiers — the image is never uploaded to check
        // for sensitive text.
        let frame = FrameBuffer::new(4, 4);
        let b64 = crate::cloud::base64_encode(&frame.to_bmp_bytes());
        let mut cfg = OcrConfig::default();
        cfg.tiers = vec![Tier::Cloud];
        cfg.allow_cloud_fallback = true;
        cfg.cloud.provider = "vision".into();
        cfg.cloud.api_key = "k".into();
        cfg.cloud.base_url = "https://example.invalid/v1".into();
        cfg.cloud.model = "m".into();
        let resp = handle(&serde_json::json!({
            "cmd": "mosaic",
            "bmp_base64": b64,
            "config": serde_json::to_value(&cfg).unwrap(),
        }));
        assert_eq!(resp["ok"], false);
        assert!(
            resp["error"].as_str().unwrap().contains("no OCR tiers enabled"),
            "{resp}"
        );
    }

    #[test]
    fn hits_json_is_kind_and_rect_only() {
        let hits = vec![mosaic::SensitiveHit {
            kind: mosaic::SensitiveKind::Phone,
            text: "13800138000".into(),
            rect: crate::RectSer { x: 1, y: 2, width: 30, height: 10 },
        }];
        let json = serde_json::to_string(&hits_json(&hits)).unwrap();
        assert!(!json.contains("13800138000"), "{json}");
        assert!(!json.contains("\"text\""), "{json}");
        assert!(json.contains("\"kind\":\"Phone\""), "{json}");
        assert!(json.contains("\"rect\""), "{json}");
    }
}
