//! FusionDesk OCR worker (M4): three-tier recognition, pin word
//! selection, sensitive-info auto-mosaic and TTS wiring.
//!
//! Tier order (first success wins, every failure is reported):
//!   1. System OCR — Windows.Media.Ocr (zero model download, language
//!      chosen from AvailableRecognizerLanguages). Windows only.
//!   2. PP-OCR ONNX sidecar — model pack downloaded on demand, SHA-256
//!      verified, never in the repo; session memory policy disables the
//!      CPU arena. Needs the `ppocr` cargo feature for a real session.
//!   3. Cloud fallback — ocr.space or an OpenAI-compatible vision model
//!      with the user's own key (passed in config, never hardcoded).
//!
//! The worker process exits after an idle TTL so the OS reclaims 100%
//! of its memory (architecture §1.2/§6).

pub mod cloud;
pub mod mosaic;
pub mod ppocr;
pub mod select;
pub mod sidecar;
pub mod tts;
pub mod worker;
#[cfg(windows)]
pub mod windows_ocr;

use fusion_capture::image::FrameBuffer;
use fusion_capture::selection::Rect;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct RectSer {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}
impl From<Rect> for RectSer {
    fn from(r: Rect) -> Self {
        Self { x: r.x, y: r.y, width: r.width, height: r.height }
    }
}
impl From<RectSer> for Rect {
    fn from(r: RectSer) -> Self {
        Rect::new(r.x, r.y, r.width, r.height)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrWord {
    pub text: String,
    pub rect: RectSer,
    /// 0..=100, -1 when the engine does not report confidence.
    pub confidence: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrLine {
    pub text: String,
    pub rect: RectSer,
    pub words: Vec<OcrWord>,
    pub confidence: f32,
}

pub trait OcrEngine: Send + Sync {
    fn name(&self) -> &str;
    fn recognize(&self, frame: &FrameBuffer) -> Result<Vec<OcrLine>, String>;
}

/// Which tiers to try, in order. Config-driven; disabled tiers are
/// skipped entirely (no process, no download, no network).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tier {
    System,
    PpOcr,
    Cloud,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrConfig {
    pub tiers: Vec<Tier>,
    /// Preferred recognizer language tag, e.g. "zh-Hans-CN" / "en-US".
    /// Empty = first available / user profile.
    pub language: String,
    /// Idle seconds before the worker exits (memory 100% returned).
    pub idle_ttl_secs: u64,
    pub sidecar: sidecar::SidecarConfig,
    pub cloud: cloud::CloudConfig,
}

impl Default for OcrConfig {
    fn default() -> Self {
        Self {
            tiers: vec![Tier::System, Tier::PpOcr, Tier::Cloud],
            language: String::new(),
            idle_ttl_secs: 90,
            sidecar: sidecar::SidecarConfig::default(),
            cloud: cloud::CloudConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TierReport {
    pub tier: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrOutcome {
    pub engine: String,
    pub lines: Vec<OcrLine>,
    pub reports: Vec<TierReport>,
}

/// Run the tier chain. A tier that returns zero lines counts as a
/// failure (fall through) unless it is the last enabled tier.
pub fn recognize_tiered(frame: &FrameBuffer, cfg: &OcrConfig) -> Result<OcrOutcome, String> {
    let mut reports = Vec::new();
    let n = cfg.tiers.len();
    for (i, tier) in cfg.tiers.iter().enumerate() {
        let result: Result<Vec<OcrLine>, String> = match tier {
            Tier::System => system_recognize(frame, &cfg.language),
            Tier::PpOcr => sidecar::recognize(frame, &cfg.sidecar),
            Tier::Cloud => cloud::recognize(frame, &cfg.cloud),
        };
        let name = match tier {
            Tier::System => "system-ocr",
            Tier::PpOcr => "pp-ocr",
            Tier::Cloud => "cloud-ocr",
        };
        match result {
            Ok(lines) if !lines.is_empty() || i + 1 == n => {
                reports.push(TierReport {
                    tier: name.into(),
                    ok: true,
                    detail: format!("{} lines", lines.len()),
                });
                return Ok(OcrOutcome { engine: name.into(), lines, reports });
            }
            Ok(_) => reports.push(TierReport {
                tier: name.into(),
                ok: false,
                detail: "no text found, falling through".into(),
            }),
            Err(e) => reports.push(TierReport { tier: name.into(), ok: false, detail: e }),
        }
    }
    let summary = reports
        .iter()
        .map(|r| format!("{}: {}", r.tier, r.detail))
        .collect::<Vec<_>>()
        .join("; ");
    Err(format!("all OCR tiers failed ({summary})"))
}

fn system_recognize(frame: &FrameBuffer, language: &str) -> Result<Vec<OcrLine>, String> {
    #[cfg(windows)]
    {
        windows_ocr::recognize(frame, language)
    }
    #[cfg(not(windows))]
    {
        let _ = (frame, language);
        Err("system OCR is Windows.Media.Ocr (Windows only); \
             Apple Vision lands with the macOS capture layer"
            .into())
    }
}

/// Languages the system recognizer can actually use (empty off Windows).
pub fn available_system_languages() -> Vec<String> {
    #[cfg(windows)]
    {
        windows_ocr::available_languages()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tier_chain_reports_every_failure() {
        // No system OCR on this platform, no sidecar pack, no cloud key:
        // the error must name all three tiers, never fail silently.
        let frame = FrameBuffer::new(8, 8);
        let cfg = OcrConfig::default();
        let err = recognize_tiered(&frame, &cfg).unwrap_err();
        assert!(err.contains("system-ocr"), "{err}");
        assert!(err.contains("pp-ocr"), "{err}");
        assert!(err.contains("cloud-ocr"), "{err}");
    }

    #[test]
    fn disabled_tiers_are_skipped() {
        let frame = FrameBuffer::new(8, 8);
        let mut cfg = OcrConfig::default();
        cfg.tiers = vec![Tier::Cloud];
        let err = recognize_tiered(&frame, &cfg).unwrap_err();
        assert!(!err.contains("pp-ocr"), "{err}");
    }
}
