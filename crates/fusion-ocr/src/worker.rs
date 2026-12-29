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

use crate::{available_system_languages, mosaic, recognize_tiered, tts, OcrConfig};
use fusion_capture::image::FrameBuffer;
use std::io::{BufRead, Write};
use std::sync::mpsc;
use std::time::Duration;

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
    let row_bytes = ((width as usize * bpp as usize + 31) / 32) * 4;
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

fn handle(cmd: &serde_json::Value) -> serde_json::Value {
    let name = cmd.get("cmd").and_then(|v| v.as_str()).unwrap_or("");
    match name {
        "languages" => serde_json::json!({"ok": true, "languages": available_system_languages()}),
        "recognize" | "mosaic" => {
            let cfg: OcrConfig = cmd
                .get("config")
                .map(|c| serde_json::from_value(c.clone()).unwrap_or_default())
                .unwrap_or_default();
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
                        serde_json::json!({
                            "ok": true, "engine": outcome.engine,
                            "hits": hits, "reports": outcome.reports,
                            "masked_width": masked.width, "masked_height": masked.height,
                        })
                    } else {
                        serde_json::json!({
                            "ok": true, "engine": outcome.engine,
                            "lines": outcome.lines, "reports": outcome.reports,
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

pub fn run() -> Result<(), String> {
    let cfg = OcrConfig::default();
    let ttl = std::env::var("FUSION_OCR_IDLE_TTL_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(cfg.idle_ttl_secs);
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        for line in stdin.lock().lines() {
            match line {
                Ok(l) => {
                    if tx.send(l).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    let stdout = std::io::stdout();
    loop {
        match rx.recv_timeout(Duration::from_secs(ttl.max(1))) {
            Ok(line) => {
                if line.trim().is_empty() {
                    continue;
                }
                let cmd: serde_json::Value =
                    serde_json::from_str(&line).unwrap_or_else(|_| serde_json::json!({}));
                let shutdown = cmd.get("cmd").and_then(|v| v.as_str()) == Some("shutdown");
                let resp = handle(&cmd);
                let mut out = stdout.lock();
                let _ = writeln!(out, "{resp}");
                let _ = out.flush();
                if shutdown {
                    return Ok(());
                }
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
}
