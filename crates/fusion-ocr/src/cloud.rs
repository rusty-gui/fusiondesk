//! Cloud OCR fallback: ocr.space or an OpenAI-compatible vision model.
//! Keys come from user config at runtime — never hardcoded, never in
//! the repo. The image is sent only when this tier is reached *and*
//! the user opted in (`OcrConfig::allow_cloud_fallback`), always over
//! HTTPS, downsampled to a bounded payload; responses are read with a
//! hard size cap so a hostile/broken endpoint cannot balloon memory.

use crate::{OcrLine, OcrWord, RectSer};
use fusion_capture::image::FrameBuffer;
use serde::{Deserialize, Serialize};
use std::io::Read;

/// Longest edge (px) of an image uploaded to a cloud provider.
pub const MAX_UPLOAD_LONG_EDGE: u32 = 4096;
/// Hard cap on the encoded upload payload.
pub const MAX_UPLOAD_BYTES: usize = 16 * 1024 * 1024;
/// Hard cap on a provider response body.
pub const MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudConfig {
    /// "ocrspace" | "vision" | "" (disabled)
    pub provider: String,
    pub api_key: String,
    /// Vision endpoint base, e.g. https://api.openai.com/v1
    pub base_url: String,
    pub model: String,
    pub language: String,
}
impl Default for CloudConfig {
    fn default() -> Self {
        Self {
            provider: String::new(),
            api_key: String::new(),
            base_url: String::new(),
            model: String::new(),
            language: "chs".into(),
        }
    }
}

pub(crate) fn base64_encode(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        out.push(T[(b[0] >> 2) as usize] as char);
        out.push(T[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 { T[(((b[1] & 15) << 2) | (b[2] >> 6)) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[(b[2] & 63) as usize] as char } else { '=' });
    }
    out
}

pub fn recognize(frame: &FrameBuffer, cfg: &CloudConfig) -> Result<Vec<OcrLine>, String> {
    match cfg.provider.as_str() {
        "ocrspace" => ocr_space(frame, cfg),
        "vision" => vision(frame, cfg),
        "" => Err("cloud OCR not configured (set provider + your own api_key)".into()),
        other => Err(format!("unknown cloud OCR provider: {other}")),
    }
}

/// Dimensions to upload at: long edge capped at
/// [`MAX_UPLOAD_LONG_EDGE`] and pixel count capped so the 24-bit BMP
/// stays within [`MAX_UPLOAD_BYTES`]. Aspect preserved, never upscale.
pub fn target_upload_dims(width: u32, height: u32) -> (u32, u32) {
    if width == 0 || height == 0 {
        return (width, height);
    }
    let long = width.max(height) as f64;
    // BMP24 payload ≈ 3 bytes/px (+ row padding + 54-byte header);
    // budget pixels conservatively so the encoded form fits.
    let max_pixels = (MAX_UPLOAD_BYTES as f64 - 4096.0) / 3.0;
    let pixels = width as f64 * height as f64;
    let scale = (MAX_UPLOAD_LONG_EDGE as f64 / long)
        .min((max_pixels / pixels).sqrt())
        .min(1.0);
    if scale >= 1.0 {
        return (width, height);
    }
    (
        ((width as f64 * scale).floor() as u32).max(1),
        ((height as f64 * scale).floor() as u32).max(1),
    )
}

/// Nearest-neighbour downsample (OCR does not need a fancy filter,
/// and this keeps the worker dependency-free).
fn downsample(frame: &FrameBuffer, width: u32, height: u32) -> FrameBuffer {
    let mut out = FrameBuffer::new(width, height);
    for y in 0..height {
        let sy = (y as u64 * frame.height as u64 / height.max(1) as u64) as u32;
        for x in 0..width {
            let sx = (x as u64 * frame.width as u64 / width.max(1) as u64) as u32;
            let px = frame.pixel(
                sx.min(frame.width.saturating_sub(1)),
                sy.min(frame.height.saturating_sub(1)),
            );
            if let Some(px) = px {
                out.set_pixel(x, y, px);
            }
        }
    }
    out
}

/// Encode the frame for upload within the payload caps. Returns the
/// BMP bytes plus the factor that maps uploaded coordinates back to
/// original-frame coordinates (1.0 when no downsampling happened).
pub fn prepare_upload(frame: &FrameBuffer) -> Result<(Vec<u8>, f64, f64), String> {
    let (tw, th) = target_upload_dims(frame.width, frame.height);
    let scaled;
    let upload = if (tw, th) == (frame.width, frame.height) {
        frame
    } else {
        scaled = downsample(frame, tw, th);
        &scaled
    };
    let bmp = upload.to_bmp_bytes_24();
    if bmp.len() > MAX_UPLOAD_BYTES {
        return Err(format!(
            "cloud OCR upload too large: {} bytes after downsampling to {tw}x{th} \
             (limit {MAX_UPLOAD_BYTES})",
            bmp.len()
        ));
    }
    let fx = if tw > 0 {
        frame.width as f64 / tw as f64
    } else {
        1.0
    };
    let fy = if th > 0 {
        frame.height as f64 / th as f64
    } else {
        1.0
    };
    Ok((bmp, fx, fy))
}

/// Map provider-reported rects (uploaded-image coordinates) back to
/// original-frame coordinates after a downsample.
fn rescale_lines(lines: &mut [OcrLine], fx: f64, fy: f64) {
    if fx == 1.0 && fy == 1.0 {
        return;
    }
    fn scale_rect(r: &mut RectSer, fx: f64, fy: f64) {
        r.x = (r.x as f64 * fx).round() as i32;
        r.y = (r.y as f64 * fy).round() as i32;
        r.width = (r.width as f64 * fx).round() as i32;
        r.height = (r.height as f64 * fy).round() as i32;
    }
    for line in lines.iter_mut() {
        scale_rect(&mut line.rect, fx, fy);
        for word in line.words.iter_mut() {
            scale_rect(&mut word.rect, fx, fy);
        }
    }
}

/// Read a provider JSON response with a hard size cap
/// ([`MAX_RESPONSE_BYTES`]); one extra byte is read so an over-cap
/// body is an explicit error, not a silent truncation.
fn read_json_capped(resp: ureq::Response, what: &str) -> Result<serde_json::Value, String> {
    let mut bytes = Vec::new();
    resp.into_reader()
        .take(MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{what} read: {e}"))?;
    if bytes.len() as u64 > MAX_RESPONSE_BYTES {
        return Err(format!(
            "{what} response exceeds {MAX_RESPONSE_BYTES} bytes; refusing to parse"
        ));
    }
    serde_json::from_slice(&bytes).map_err(|e| format!("{what} parse: {e}"))
}

fn ocr_space(frame: &FrameBuffer, cfg: &CloudConfig) -> Result<Vec<OcrLine>, String> {
    if cfg.api_key.is_empty() {
        return Err("ocr.space needs your own api_key (free key at ocr.space)".into());
    }
    let (bmp, fx, fy) = prepare_upload(frame)?;
    let b64 = format!("data:image/bmp;base64,{}", base64_encode(&bmp));
    let resp = ureq::post("https://api.ocr.space/parse/image")
        .timeout(std::time::Duration::from_secs(60))
        .send_form(&[
            ("apikey", cfg.api_key.as_str()),
            ("base64Image", b64.as_str()),
            ("language", cfg.language.as_str()),
            ("isOverlayRequired", "true"),
            ("scale", "true"),
        ])
        .map_err(|e| format!("ocr.space request: {e}"))?;
    let resp = read_json_capped(resp, "ocr.space")?;
    let mut lines = parse_ocr_space(&resp)?;
    rescale_lines(&mut lines, fx, fy);
    Ok(lines)
}

/// Parse ocr.space overlay JSON into lines/words. Pure, unit-tested.
pub fn parse_ocr_space(resp: &serde_json::Value) -> Result<Vec<OcrLine>, String> {
    if resp.get("IsErroredOnProcessing").and_then(|v| v.as_bool()) == Some(true) {
        let msg = resp
            .get("ErrorMessage")
            .map(|v| v.to_string())
            .unwrap_or_else(|| "unknown".into());
        return Err(format!("ocr.space error: {msg}"));
    }
    let result = resp
        .get("ParsedResults")
        .and_then(|v| v.get(0))
        .ok_or("ocr.space: no ParsedResults")?;
    let mut lines = Vec::new();
    if let Some(overlay_lines) = result
        .pointer("/TextOverlay/Lines")
        .and_then(|v| v.as_array())
    {
        for l in overlay_lines {
            let mut words = Vec::new();
            let mut text_parts = Vec::new();
            if let Some(ws) = l.get("Words").and_then(|v| v.as_array()) {
                for w in ws {
                    let text = w.get("WordText").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    if text.is_empty() {
                        continue;
                    }
                    text_parts.push(text.clone());
                    words.push(OcrWord {
                        text,
                        rect: RectSer {
                            x: w.get("Left").and_then(|v| v.as_f64()).unwrap_or(0.0) as i32,
                            y: w.get("Top").and_then(|v| v.as_f64()).unwrap_or(0.0) as i32,
                            width: w.get("Width").and_then(|v| v.as_f64()).unwrap_or(0.0) as i32,
                            height: w.get("Height").and_then(|v| v.as_f64()).unwrap_or(0.0) as i32,
                        },
                        confidence: -1.0,
                    });
                }
            }
            if words.is_empty() {
                continue;
            }
            let x = words.iter().map(|w| w.rect.x).min().unwrap_or(0);
            let y = words.iter().map(|w| w.rect.y).min().unwrap_or(0);
            let right = words.iter().map(|w| w.rect.x + w.rect.width).max().unwrap_or(0);
            let bottom = words.iter().map(|w| w.rect.y + w.rect.height).max().unwrap_or(0);
            lines.push(OcrLine {
                text: text_parts.join(" "),
                rect: RectSer { x, y, width: right - x, height: bottom - y },
                words,
                confidence: -1.0,
            });
        }
    }
    if lines.is_empty() {
        // Fall back to plain ParsedText without boxes.
        if let Some(text) = result.get("ParsedText").and_then(|v| v.as_str()) {
            for (i, t) in text.lines().filter(|t| !t.trim().is_empty()).enumerate() {
                lines.push(OcrLine {
                    text: t.trim().to_string(),
                    rect: RectSer { x: 0, y: i as i32 * 20, width: 0, height: 20 },
                    words: Vec::new(),
                    confidence: -1.0,
                });
            }
        }
    }
    Ok(lines)
}

fn vision(frame: &FrameBuffer, cfg: &CloudConfig) -> Result<Vec<OcrLine>, String> {
    if cfg.api_key.is_empty() || cfg.base_url.is_empty() || cfg.model.is_empty() {
        return Err("vision OCR needs base_url + model + your own api_key".into());
    }
    // The screenshot and the API key must never travel in cleartext:
    // HTTPS only, no http:// exception (including "localhost" relays).
    let base = cfg.base_url.trim().trim_end_matches('/');
    if !base.to_ascii_lowercase().starts_with("https://") {
        return Err(format!(
            "vision OCR base_url must use https:// (got {base:?}); \
             refusing to send the image and api_key over cleartext"
        ));
    }
    let (bmp, _fx, _fy) = prepare_upload(frame)?;
    let b64 = base64_encode(&bmp);
    let url = format!("{base}/chat/completions");
    let body = serde_json::json!({
        "model": cfg.model,
        "messages": [{
            "role": "user",
            "content": [
                {"type": "text", "text": "Transcribe all text in this image exactly, one line per row. Output only the text."},
                {"type": "image_url", "image_url": {"url": format!("data:image/bmp;base64,{b64}")}}
            ]
        }],
        "max_tokens": 2048
    });
    let resp = ureq::post(&url)
        .timeout(std::time::Duration::from_secs(90))
        .set("Authorization", &format!("Bearer {}", cfg.api_key))
        .send_json(body)
        .map_err(|e| format!("vision OCR request: {e}"))?;
    let resp = read_json_capped(resp, "vision OCR")?;
    let text = resp
        .pointer("/choices/0/message/content")
        .and_then(|v| v.as_str())
        .ok_or("vision OCR: no content in response")?;
    Ok(text
        .lines()
        .filter(|t| !t.trim().is_empty())
        .enumerate()
        .map(|(i, t)| OcrLine {
            text: t.trim().to_string(),
            rect: RectSer { x: 0, y: i as i32 * 20, width: 0, height: 20 },
            words: Vec::new(),
            confidence: -1.0,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_overlay() {
        let resp = serde_json::json!({
            "IsErroredOnProcessing": false,
            "ParsedResults": [{
                "ParsedText": "hello world",
                "TextOverlay": {"Lines": [{"Words": [
                    {"WordText": "hello", "Left": 10, "Top": 5, "Width": 40, "Height": 12},
                    {"WordText": "world", "Left": 55, "Top": 5, "Width": 40, "Height": 12}
                ]}]}
            }]
        });
        let lines = parse_ocr_space(&resp).unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "hello world");
        assert_eq!(lines[0].words.len(), 2);
        assert_eq!(lines[0].rect.width, 85);
    }

    #[test]
    fn unconfigured_cloud_is_explicit() {
        let frame = FrameBuffer::new(4, 4);
        assert!(recognize(&frame, &CloudConfig::default()).is_err());
    }

    #[test]
    fn vision_requires_https() {
        let frame = FrameBuffer::new(4, 4);
        let mut cfg = CloudConfig {
            provider: "vision".into(),
            api_key: "k".into(),
            base_url: "http://api.example.com/v1".into(),
            model: "m".into(),
            language: String::new(),
        };
        // Rejected before any network traffic.
        let err = recognize(&frame, &cfg).unwrap_err();
        assert!(err.contains("https://"), "{err}");
        cfg.base_url = "api.example.com/v1".into();
        assert!(recognize(&frame, &cfg).unwrap_err().contains("https://"));
    }

    #[test]
    fn upload_dims_cap_long_edge_and_payload() {
        // Small frames pass through untouched.
        assert_eq!(target_upload_dims(1920, 1080), (1920, 1080));
        // Long edge > 4096 downsamples, aspect preserved.
        let (w, h) = target_upload_dims(8192, 1024);
        assert_eq!(w, MAX_UPLOAD_LONG_EDGE);
        assert_eq!(h, 512);
        // A 4096x4096 frame fits the long-edge cap but its BMP24 would
        // be ~50 MiB: pixel budget shrinks it under 16 MiB.
        let (w, h) = target_upload_dims(4096, 4096);
        assert!(w <= MAX_UPLOAD_LONG_EDGE && h <= MAX_UPLOAD_LONG_EDGE);
        assert!((w as usize * 3 + 3) / 4 * 4 * h as usize + 54 <= MAX_UPLOAD_BYTES);
        // Extreme aspect stays >= 1px on the short edge.
        let (w, h) = target_upload_dims(100_000, 10);
        assert_eq!(w, MAX_UPLOAD_LONG_EDGE);
        assert_eq!(h, 1);
    }

    #[test]
    fn prepare_upload_downsamples_and_reports_scale() {
        let mut frame = FrameBuffer::new(8192, 64);
        frame.fill([7, 8, 9, 255]);
        let (bmp, fx, fy) = prepare_upload(&frame).unwrap();
        assert!(bmp.len() <= MAX_UPLOAD_BYTES);
        assert_eq!(fx, 2.0);
        assert_eq!(fy, 2.0);
        // Small frame: no scaling.
        let (bmp, fx, fy) = prepare_upload(&FrameBuffer::new(8, 8)).unwrap();
        assert_eq!((fx, fy), (1.0, 1.0));
        assert!(bmp.len() < 1024);
    }

    #[test]
    fn rescale_maps_rects_back_to_original() {
        let mut lines = vec![OcrLine {
            text: "hi".into(),
            rect: RectSer { x: 10, y: 5, width: 40, height: 12 },
            words: vec![OcrWord {
                text: "hi".into(),
                rect: RectSer { x: 10, y: 5, width: 40, height: 12 },
                confidence: -1.0,
            }],
            confidence: -1.0,
        }];
        rescale_lines(&mut lines, 2.0, 2.0);
        assert_eq!(lines[0].rect.x, 20);
        assert_eq!(lines[0].words[0].rect.width, 80);
    }
}
