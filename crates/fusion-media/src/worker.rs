//! Media worker process (`--role=media`): JSON-lines on stdin/stdout.
//!
//! Commands:
//!   {"cmd":"stitch","action":"push","frames":[<frame>, ...]}
//!   {"cmd":"stitch","action":"undo"}
//!   {"cmd":"stitch","action":"finish","out_path":"long.bmp"}
//!   {"cmd":"stitch","action":"reset"}
//!   {"cmd":"record_plan","config":{...RecordConfig...}}
//!   {"cmd":"shutdown"}
//!
//! A `<frame>` is one of:
//!   {"path":"frame.bmp"}                          BMP file
//!   {"path":"frame.raw","width":W,"height":H}     raw tight BGRA file
//!   {"bmp_base64":"..."}                          small inline BMP
//!
//! `finish` writes a BMP to `out_path`, or returns `bmp_base64` when
//! `"return_bmp":true` (small results only). After the idle TTL
//! (`FUSION_MEDIA_IDLE_TTL_SECS`, default 90) without a command the
//! process exits on its own, returning 100% of its memory to the OS
//! (architecture §6.1) — same contract as the OCR worker.

use crate::record::{plan_recording, IdlePolicy, RecordConfig};
use crate::stitch::{PushOutcome, StitchConfig, StitchSession};
use fusion_capture::image::FrameBuffer;
use std::io::{BufRead, Read, Write};
use std::sync::mpsc;
use std::time::Duration;

// Base64/BMP helpers mirror fusion-ocr's worker (kept local so this
// crate does not depend on the OCR crate for ~80 lines of codec).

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

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

pub use fusion_capture::image::frame_from_bmp;

fn load_frame(spec: &serde_json::Value) -> Result<FrameBuffer, String> {
    if let Some(b64) = spec.get("bmp_base64").and_then(|v| v.as_str()) {
        return base64_decode(b64).and_then(|b| frame_from_bmp(&b));
    }
    let path = spec
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or("frame needs \"path\" or \"bmp_base64\"")?;
    const LIMIT: u64 = fusion_capture::image::MAX_FRAME_PIXELS * 4 + 4096;
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    file.take(LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > LIMIT {
        return Err("frame file too large".into());
    }
    match (
        spec.get("width").and_then(|v| v.as_u64()),
        spec.get("height").and_then(|v| v.as_u64()),
    ) {
        (Some(w), Some(h))
            if w > 0 && h > 0 && w <= fusion_capture::image::MAX_FRAME_PIXELS / h =>
        {
            if w * h * 4 != bytes.len() as u64 {
                return Err("raw frame length mismatch".into());
            }
            FrameBuffer::from_pixels(w as u32, h as u32, w as usize * 4, bytes)
        }
        (Some(_), _) | (_, Some(_)) => Err("invalid raw frame dimensions".into()),
        _ => frame_from_bmp(&bytes),
    }
}

fn outcome_json(o: &PushOutcome) -> serde_json::Value {
    match o {
        PushOutcome::FirstFrame { height } => {
            serde_json::json!({"outcome": "first_frame", "height": height})
        }
        PushOutcome::Appended {
            offset,
            zncc,
            new_rows,
            total_height,
        } => serde_json::json!({
            "outcome": "appended", "offset": offset, "zncc": zncc,
            "new_rows": new_rows, "total_height": total_height,
        }),
        PushOutcome::Duplicate { zncc } => {
            serde_json::json!({"outcome": "duplicate", "zncc": zncc})
        }
        PushOutcome::ScrolledBack { offset, zncc } => {
            serde_json::json!({"outcome": "scrolled_back", "offset": offset, "zncc": zncc})
        }
    }
}

/// Worker state: at most one stitch session at a time.
#[derive(Default)]
pub struct MediaWorker {
    session: Option<StitchSession>,
}

impl MediaWorker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn handle(&mut self, cmd: &serde_json::Value) -> serde_json::Value {
        let name = cmd.get("cmd").and_then(|v| v.as_str()).unwrap_or("");
        match name {
            "stitch" => self.handle_stitch(cmd),
            "record_plan" => {
                let cfg: RecordConfig = match cmd.get("config") {
                    Some(c) => match serde_json::from_value(c.clone()) {
                        Ok(cfg) => cfg,
                        Err(e) => {
                            return serde_json::json!({"ok": false, "error": format!("config: {e}")})
                        }
                    },
                    None => RecordConfig::default(),
                };
                match plan_recording(&cfg) {
                    Ok(plan) => serde_json::json!({
                        "ok": true,
                        "plan": serde_json::to_value(&plan).unwrap_or_default(),
                    }),
                    Err(e) => serde_json::json!({"ok": false, "error": e}),
                }
            }
            "shutdown" => serde_json::json!({"ok": true, "bye": true}),
            other => serde_json::json!({"ok": false, "error": format!("unknown cmd: {other}")}),
        }
    }

    fn handle_stitch(&mut self, cmd: &serde_json::Value) -> serde_json::Value {
        let action = cmd.get("action").and_then(|v| v.as_str()).unwrap_or("push");
        match action {
            "reset" => {
                self.session = None;
                serde_json::json!({"ok": true, "reset": true})
            }
            "undo" => match &mut self.session {
                Some(s) => serde_json::json!({
                    "ok": true, "undone": s.undo(), "total_height": s.total_height(),
                }),
                None => serde_json::json!({"ok": false, "error": "no stitch session"}),
            },
            "finish" => {
                let Some(s) = &self.session else {
                    return serde_json::json!({"ok": false, "error": "no stitch session"});
                };
                match s.finish() {
                    Ok(frame) => {
                        let mut resp = serde_json::json!({
                            "ok": true, "width": frame.width, "height": frame.height,
                            "header_rows": s.header_rows(), "footer_rows": s.footer_rows(),
                            "frames_accepted": s.frames_accepted(),
                        });
                        if let Some(out) = cmd.get("out_path").and_then(|v| v.as_str()) {
                            match std::fs::write(out, frame.to_bmp_bytes()) {
                                Ok(()) => resp["out_path"] = serde_json::json!(out),
                                Err(e) => {
                                    return serde_json::json!({
                                        "ok": false, "error": format!("write {out}: {e}")
                                    })
                                }
                            }
                        }
                        if cmd.get("return_bmp").and_then(|v| v.as_bool()) == Some(true) {
                            resp["bmp_base64"] =
                                serde_json::json!(base64_encode(&frame.to_bmp_bytes()));
                        }
                        resp
                    }
                    Err(e) => serde_json::json!({"ok": false, "error": e}),
                }
            }
            "push" => {
                let Some(frames) = cmd.get("frames").and_then(|v| v.as_array()) else {
                    return serde_json::json!({"ok": false, "error": "stitch push needs \"frames\": [...]"});
                };
                if self.session.is_none() {
                    let mut cfg = StitchConfig::default();
                    if let Some(v) = cmd.get("min_overlap_rows").and_then(|v| v.as_u64()) {
                        cfg.min_overlap_rows = v as u32;
                    }
                    if let Some(v) = cmd.get("min_zncc").and_then(|v| v.as_f64()) {
                        cfg.min_zncc = v as f32;
                    }
                    self.session = Some(StitchSession::new(cfg));
                }
                let session = self.session.as_mut().unwrap();
                let mut results = Vec::new();
                for spec in frames {
                    let frame = match load_frame(spec) {
                        Ok(f) => f,
                        Err(e) => {
                            return serde_json::json!({"ok": false, "error": e, "results": results})
                        }
                    };
                    match session.push_frame(frame) {
                        Ok(o) => results.push(outcome_json(&o)),
                        Err(e) => {
                            return serde_json::json!({"ok": false, "error": e, "results": results})
                        }
                    }
                }
                serde_json::json!({
                    "ok": true, "results": results,
                    "total_height": session.total_height(),
                    "header_rows": session.header_rows(),
                    "footer_rows": session.footer_rows(),
                })
            }
            other => {
                serde_json::json!({"ok": false, "error": format!("unknown stitch action: {other}")})
            }
        }
    }
}

/// `--role=media` entry point: JSON-lines loop with idle-TTL exit.
pub fn run() -> Result<(), String> {
    let policy = IdlePolicy::from_secs(
        std::env::var("FUSION_MEDIA_IDLE_TTL_SECS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(90),
    );
    let (tx, rx) = mpsc::sync_channel::<String>(0);
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut input = stdin.lock();
        loop {
            let mut line = String::new();
            let mut limited = input.by_ref().take(64 * 1024 * 1024 + 1);
            match limited.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) if limited.limit() == 0 => {
                    eprintln!("media request exceeds 64 MiB");
                    break;
                }
                Ok(_) => {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let stdout = std::io::stdout();
    let mut worker = MediaWorker::new();
    let mut last_activity = std::time::Instant::now();
    loop {
        let wait = policy.remaining(last_activity, std::time::Instant::now());
        match rx.recv_timeout(wait.max(Duration::from_millis(1))) {
            Ok(line) => {
                last_activity = std::time::Instant::now();
                if line.trim().is_empty() {
                    continue;
                }
                let cmd: serde_json::Value =
                    serde_json::from_str(&line).unwrap_or_else(|_| serde_json::json!({}));
                let shutdown = cmd.get("cmd").and_then(|v| v.as_str()) == Some("shutdown");
                drop(line);
                let resp = worker.handle(&cmd);
                drop(cmd);
                let mut out = stdout.lock();
                let _ = writeln!(out, "{resp}");
                let _ = out.flush();
                if shutdown {
                    return Ok(());
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if policy.should_exit(last_activity, std::time::Instant::now()) {
                    eprintln!(
                        "fusion-media: idle {}s, exiting (memory returned to OS)",
                        policy.ttl.as_secs()
                    );
                    return Ok(());
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hash_px(seed: u32, x: u32) -> [u8; 4] {
        let mut v = seed.wrapping_mul(2_654_435_761) ^ x.wrapping_mul(40_503);
        v ^= v >> 13;
        v = v.wrapping_mul(0x5bd1_e995);
        v ^= v >> 15;
        [v as u8, (v >> 8) as u8, (v >> 16) as u8, 255]
    }

    /// 32x(2 header + 30 content + 2 footer) frame at a scroll position.
    fn frame_b64(scroll: u32) -> String {
        let mut f = FrameBuffer::new(32, 34);
        for y in 0..34u32 {
            for x in 0..32u32 {
                let px = if y < 2 {
                    hash_px(10_000 + y, x)
                } else if y >= 32 {
                    hash_px(20_000 + y - 32, x)
                } else {
                    hash_px(scroll + y - 2, x)
                };
                f.set_pixel(x, y, px);
            }
        }
        base64_encode(&f.to_bmp_bytes())
    }

    #[test]
    fn bmp_and_base64_roundtrip() {
        let mut f = FrameBuffer::new(4, 3);
        f.fill([10, 20, 30, 255]);
        f.set_pixel(1, 1, [1, 2, 3, 255]);
        let back = frame_from_bmp(&f.to_bmp_bytes()).unwrap();
        assert_eq!(back.pixel(1, 1), Some([1, 2, 3, 255]));
        assert_eq!(
            base64_decode(&base64_encode(b"hello world")).unwrap(),
            b"hello world"
        );
        assert!(base64_decode("!!").is_err());
    }

    #[test]
    fn stitch_protocol_push_finish_undo() {
        let mut w = MediaWorker::new();
        let resp = w.handle(&serde_json::json!({
            "cmd": "stitch", "action": "push", "min_overlap_rows": 6,
            "frames": [
                {"bmp_base64": frame_b64(0)},
                {"bmp_base64": frame_b64(10)},
                {"bmp_base64": frame_b64(22)},
            ],
        }));
        assert_eq!(resp["ok"], true, "{resp}");
        assert_eq!(resp["results"][1]["outcome"], "appended");
        assert_eq!(resp["results"][1]["offset"], 10);
        assert_eq!(resp["total_height"], 34 + 22);
        assert_eq!(resp["header_rows"], 2);
        assert_eq!(resp["footer_rows"], 2);

        let resp = w.handle(&serde_json::json!({
            "cmd": "stitch", "action": "finish", "return_bmp": true,
        }));
        assert_eq!(resp["ok"], true);
        assert_eq!(resp["height"], 56);
        let bmp = base64_decode(resp["bmp_base64"].as_str().unwrap()).unwrap();
        assert_eq!(frame_from_bmp(&bmp).unwrap().height, 56);

        let resp = w.handle(&serde_json::json!({"cmd": "stitch", "action": "undo"}));
        assert_eq!(resp["undone"], true);
        assert_eq!(resp["total_height"], 44);

        let resp = w.handle(&serde_json::json!({"cmd": "stitch", "action": "reset"}));
        assert_eq!(resp["ok"], true);
        let resp = w.handle(&serde_json::json!({"cmd": "stitch", "action": "finish"}));
        assert_eq!(resp["ok"], false);
    }

    #[test]
    fn record_plan_protocol() {
        let mut w = MediaWorker::new();
        let resp = w.handle(&serde_json::json!({
            "cmd": "record_plan",
            "config": {
                "format": "mp4",
                "input": {"kind": "raw_pipe", "width": 1280, "height": 720, "fps": 30},
                "output_path": "rec.mp4",
                "available_encoders": ["nvenc"],
            },
        }));
        assert_eq!(resp["ok"], true, "{resp}");
        let cmds = resp["plan"]["commands"].as_array().unwrap();
        assert_eq!(cmds.len(), 2); // nvenc -> libx264
        assert!(cmds[0]["purpose"].as_str().unwrap().contains("h264_nvenc"));

        // Audio request surfaces the WASAPI not-implemented error.
        let resp = w.handle(&serde_json::json!({
            "cmd": "record_plan",
            "config": {"audio": {"enabled": true}},
        }));
        assert_eq!(resp["ok"], false);
        assert!(resp["error"].as_str().unwrap().contains("not implemented"));
    }

    #[test]
    fn unknown_cmd_and_shutdown() {
        let mut w = MediaWorker::new();
        assert_eq!(w.handle(&serde_json::json!({"cmd": "nope"}))["ok"], false);
        assert_eq!(
            w.handle(&serde_json::json!({"cmd": "shutdown"}))["bye"],
            true
        );
        assert_eq!(
            w.handle(&serde_json::json!({"cmd": "stitch", "action": "push"}))["ok"],
            false
        );
    }
}
