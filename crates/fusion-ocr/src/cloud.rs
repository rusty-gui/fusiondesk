//! Cloud OCR fallback: ocr.space or an OpenAI-compatible vision model.
//! Keys come from user config at runtime — never hardcoded, never in
//! the repo. The image is sent only when this tier is reached.

use crate::{OcrLine, OcrWord, RectSer};
use fusion_capture::image::FrameBuffer;
use serde::{Deserialize, Serialize};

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

fn base64_encode(data: &[u8]) -> String {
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

fn ocr_space(frame: &FrameBuffer, cfg: &CloudConfig) -> Result<Vec<OcrLine>, String> {
    if cfg.api_key.is_empty() {
        return Err("ocr.space needs your own api_key (free key at ocr.space)".into());
    }
    let b64 = format!("data:image/bmp;base64,{}", base64_encode(&frame.to_bmp_bytes_24()));
    let resp: serde_json::Value = ureq::post("https://api.ocr.space/parse/image")
        .timeout(std::time::Duration::from_secs(60))
        .send_form(&[
            ("apikey", cfg.api_key.as_str()),
            ("base64Image", b64.as_str()),
            ("language", cfg.language.as_str()),
            ("isOverlayRequired", "true"),
            ("scale", "true"),
        ])
        .map_err(|e| format!("ocr.space request: {e}"))?
        .into_json()
        .map_err(|e| format!("ocr.space parse: {e}"))?;
    parse_ocr_space(&resp)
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
    let b64 = base64_encode(&frame.to_bmp_bytes_24());
    let url = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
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
    let resp: serde_json::Value = ureq::post(&url)
        .timeout(std::time::Duration::from_secs(90))
        .set("Authorization", &format!("Bearer {}", cfg.api_key))
        .send_json(body)
        .map_err(|e| format!("vision OCR request: {e}"))?
        .into_json()
        .map_err(|e| format!("vision OCR parse: {e}"))?;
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
}
