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
//!      Explicit opt-in only: not in the default tier list, and a
//!      `Cloud` tier is skipped with an explicit error unless
//!      [`OcrConfig::allow_cloud_fallback`] is set, so a screenshot
//!      never leaves the machine by default or by stale config.
//!
//! The worker process exits after an idle TTL so the OS reclaims 100%
//! of its memory (architecture §1.2/§6).

pub mod barcode;
pub mod cloud;
pub mod mosaic;
pub mod ppocr;
pub mod select;
pub mod sidecar;
pub mod tts;
#[cfg(windows)]
pub mod windows_ocr;
pub mod worker;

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
        Self {
            x: r.x,
            y: r.y,
            width: r.width,
            height: r.height,
        }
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
    /// Explicit opt-in for sending the image to a cloud OCR provider.
    /// Default `false` (also for configs written before this field
    /// existed): a `Tier::Cloud` entry is then skipped with an
    /// explicit error instead of uploading anything.
    #[serde(default)]
    pub allow_cloud_fallback: bool,
}

impl Default for OcrConfig {
    fn default() -> Self {
        Self {
            // Local tiers only; cloud is opt-in (see above).
            tiers: vec![Tier::System, Tier::PpOcr],
            language: String::new(),
            idle_ttl_secs: 90,
            sidecar: sidecar::SidecarConfig::default(),
            cloud: cloud::CloudConfig::default(),
            allow_cloud_fallback: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TierReport {
    pub tier: String,
    pub ok: bool,
    pub detail: String,
    /// Wall time spent in this tier (0 for a tier skipped by policy).
    #[serde(default)]
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrOutcome {
    pub engine: String,
    pub lines: Vec<OcrLine>,
    pub reports: Vec<TierReport>,
    /// Total wall time of the whole tier chain.
    #[serde(default)]
    pub elapsed_ms: u64,
}

/// Run the tier chain. A tier that returns zero lines counts as a
/// failure (fall through) unless it is the last enabled tier. Every
/// tier is timed into its [`TierReport`]; the outcome carries the
/// total. A `Cloud` tier without
/// [`OcrConfig::allow_cloud_fallback`] is skipped with an explicit
/// error report — never silently, never uploaded.
pub fn recognize_tiered(frame: &FrameBuffer, cfg: &OcrConfig) -> Result<OcrOutcome, String> {
    let started = std::time::Instant::now();
    let mut reports = Vec::new();
    let n = cfg.tiers.len();
    for (i, tier) in cfg.tiers.iter().enumerate() {
        let name = match tier {
            Tier::System => "system-ocr",
            Tier::PpOcr => "pp-ocr",
            Tier::Cloud => "cloud-ocr",
        };
        let tier_started = std::time::Instant::now();
        let result: Result<Vec<OcrLine>, String> = match tier {
            Tier::System => system_recognize(frame, &cfg.language),
            Tier::PpOcr => sidecar::recognize(frame, &cfg.sidecar),
            Tier::Cloud if !cfg.allow_cloud_fallback => {
                Err("cloud OCR skipped: allow_cloud_fallback is false \
                 (explicit opt-in required before any image leaves this machine)"
                    .into())
            }
            Tier::Cloud => cloud::recognize(frame, &cfg.cloud),
        };
        let elapsed_ms = tier_started.elapsed().as_millis() as u64;
        match result {
            Ok(lines) if !lines.is_empty() || i + 1 == n => {
                reports.push(TierReport {
                    tier: name.into(),
                    ok: true,
                    detail: format!("{} lines", lines.len()),
                    elapsed_ms,
                });
                return Ok(OcrOutcome {
                    engine: name.into(),
                    lines,
                    reports,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                });
            }
            Ok(_) => reports.push(TierReport {
                tier: name.into(),
                ok: false,
                detail: "no text found, falling through".into(),
                elapsed_ms,
            }),
            Err(e) => reports.push(TierReport {
                tier: name.into(),
                ok: false,
                detail: e,
                elapsed_ms,
            }),
        }
    }
    if reports.is_empty() {
        return Err("no OCR tiers enabled".into());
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
        // Cloud only joins the chain on explicit opt-in.
        let frame = FrameBuffer::new(8, 8);
        let mut cfg = OcrConfig::default();
        cfg.tiers = vec![Tier::System, Tier::PpOcr, Tier::Cloud];
        cfg.allow_cloud_fallback = true;
        let err = recognize_tiered(&frame, &cfg).unwrap_err();
        assert!(err.contains("system-ocr"), "{err}");
        assert!(err.contains("pp-ocr"), "{err}");
        assert!(err.contains("cloud-ocr"), "{err}");
    }

    #[test]
    fn cloud_is_opt_in_and_not_in_default_tiers() {
        let cfg = OcrConfig::default();
        assert!(!cfg.allow_cloud_fallback);
        assert!(!cfg.tiers.contains(&Tier::Cloud), "{:?}", cfg.tiers);
        // A stale config that still lists Cloud (even fully configured)
        // must not upload without the opt-in flag.
        let frame = FrameBuffer::new(8, 8);
        let mut cfg = OcrConfig::default();
        cfg.tiers = vec![Tier::Cloud];
        cfg.cloud.provider = "vision".into();
        cfg.cloud.api_key = "k".into();
        cfg.cloud.base_url = "https://example.invalid/v1".into();
        cfg.cloud.model = "m".into();
        let err = recognize_tiered(&frame, &cfg).unwrap_err();
        assert!(err.contains("allow_cloud_fallback"), "{err}");
        // With opt-in the same config reaches the cloud tier (and fails
        // there on its own merits, not on policy).
        cfg.allow_cloud_fallback = true;
        cfg.cloud.provider = String::new();
        let err = recognize_tiered(&frame, &cfg).unwrap_err();
        assert!(err.contains("not configured"), "{err}");
        assert!(!err.contains("allow_cloud_fallback"), "{err}");
    }

    #[test]
    fn old_config_json_defaults_cloud_opt_in_off() {
        // Configs serialized before allow_cloud_fallback existed.
        let mut v = serde_json::to_value(OcrConfig::default()).unwrap();
        v.as_object_mut().unwrap().remove("allow_cloud_fallback");
        let cfg: OcrConfig = serde_json::from_value(v).unwrap();
        assert!(!cfg.allow_cloud_fallback);
        // TierReport / OcrOutcome likewise tolerate pre-timing JSON.
        let report: TierReport =
            serde_json::from_str(r#"{"tier":"pp-ocr","ok":true,"detail":"1 lines"}"#).unwrap();
        assert_eq!(report.elapsed_ms, 0);
    }

    #[test]
    fn disabled_tiers_are_skipped() {
        let frame = FrameBuffer::new(8, 8);
        let mut cfg = OcrConfig::default();
        cfg.tiers = vec![Tier::Cloud];
        cfg.allow_cloud_fallback = true;
        let err = recognize_tiered(&frame, &cfg).unwrap_err();
        assert!(!err.contains("pp-ocr"), "{err}");
        // No tiers at all is an explicit error, not an empty summary.
        cfg.tiers = Vec::new();
        assert!(recognize_tiered(&frame, &cfg)
            .unwrap_err()
            .contains("no OCR tiers enabled"));
    }
}
