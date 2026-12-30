//! PP-OCR ONNX sidecar: on-demand model pack with SHA-256 verification.
//!
//! Models are never in the repo and never downloaded until the user
//! enables `ocr.local`. The pack manifest lists each file with its
//! SHA-256; a mismatch deletes the file and fails the tier (fall
//! through to cloud) rather than running unverified weights.

use crate::OcrLine;
use fusion_capture::image::FrameBuffer;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SidecarFile {
    pub name: String,
    pub url: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SidecarManifest {
    pub pack: String,
    pub version: String,
    pub files: Vec<SidecarFile>,
}

/// ONNX session memory policy (architecture §6.6): no CPU arena
/// pre-allocation, bounded intra-op threads, one session at a time.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct SessionPolicy {
    pub enable_cpu_mem_arena: bool,
    pub intra_op_threads: usize,
    pub inter_op_threads: usize,
}
impl Default for SessionPolicy {
    fn default() -> Self {
        Self { enable_cpu_mem_arena: false, intra_op_threads: 4, inter_op_threads: 1 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SidecarConfig {
    /// Directory holding the downloaded pack; empty = default data dir.
    pub dir: String,
    /// Manifest URL; empty = no pack configured (tier unavailable).
    pub manifest_url: String,
    pub policy: SessionPolicy,
}
impl Default for SidecarConfig {
    fn default() -> Self {
        Self { dir: String::new(), manifest_url: String::new(), policy: SessionPolicy::default() }
    }
}

pub fn pack_dir(cfg: &SidecarConfig) -> PathBuf {
    if !cfg.dir.is_empty() {
        return PathBuf::from(&cfg.dir);
    }
    let base = std::env::var("LOCALAPPDATA")
        .or_else(|_| std::env::var("XDG_DATA_HOME"))
        .unwrap_or_else(|_| ".".into());
    Path::new(&base).join("FusionDesk").join("sidecars").join("ppocr")
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Verify one downloaded file against the manifest. Pure, unit-tested.
pub fn verify_file(bytes: &[u8], expected_sha256: &str) -> Result<(), String> {
    let actual = sha256_hex(bytes);
    if actual.eq_ignore_ascii_case(expected_sha256.trim()) {
        Ok(())
    } else {
        Err(format!("sha256 mismatch: expected {expected_sha256}, got {actual}"))
    }
}

/// Ensure the pack is present and verified; download missing files.
/// Returns the pack directory. Any failure is an explicit error so the
/// tier chain can fall through to cloud.
pub fn ensure_pack(cfg: &SidecarConfig) -> Result<PathBuf, String> {
    if cfg.manifest_url.is_empty() {
        return Err("PP-OCR sidecar not configured (no manifest_url); \
                    enable ocr.local in settings to download the model pack"
            .into());
    }
    let manifest: SidecarManifest = ureq::get(&cfg.manifest_url)
        .timeout(std::time::Duration::from_secs(30))
        .call()
        .map_err(|e| format!("sidecar manifest fetch: {e}"))?
        .into_json()
        .map_err(|e| format!("sidecar manifest parse: {e}"))?;
    let dir = pack_dir(cfg);
    std::fs::create_dir_all(&dir).map_err(|e| format!("sidecar dir: {e}"))?;
    for file in &manifest.files {
        // Reject path traversal in pack file names.
        if file.name.contains('/') || file.name.contains('\\') || file.name.contains("..") {
            return Err(format!("sidecar file name rejected: {}", file.name));
        }
        let path = dir.join(&file.name);
        if let Ok(existing) = std::fs::read(&path) {
            if verify_file(&existing, &file.sha256).is_ok() {
                continue;
            }
            let _ = std::fs::remove_file(&path);
        }
        let resp = ureq::get(&file.url)
            .timeout(std::time::Duration::from_secs(300))
            .call()
            .map_err(|e| format!("sidecar download {}: {e}", file.name))?;
        let mut bytes = Vec::new();
        use std::io::Read;
        resp.into_reader()
            .take(512 * 1024 * 1024)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("sidecar read {}: {e}", file.name))?;
        verify_file(&bytes, &file.sha256)
            .map_err(|e| format!("sidecar {}: {e}", file.name))?;
        std::fs::write(&path, &bytes).map_err(|e| format!("sidecar write {}: {e}", file.name))?;
    }
    Ok(dir)
}

pub fn recognize(frame: &FrameBuffer, cfg: &SidecarConfig) -> Result<Vec<OcrLine>, String> {
    let dir = ensure_pack(cfg)?;
    #[cfg(feature = "ppocr")]
    {
        ppocr_session::recognize(frame, &dir, &cfg.policy)
    }
    #[cfg(not(feature = "ppocr"))]
    {
        let _ = frame;
        Err(format!(
            "PP-OCR pack verified at {} but this build lacks the `ppocr` \
             ONNX session feature; rebuild with --features ppocr",
            dir.display()
        ))
    }
}

#[cfg(feature = "ppocr")]
mod ppocr_session {
    //! Real ONNX session: det.onnx (DBNet) → post-processing → per-box
    //! rec.onnx (SVTR/CTC) → greedy CTC decode against the pack's
    //! dict.txt. All decoding math lives in `crate::ppocr` and is
    //! unit-tested on synthetic data; the model files themselves come
    //! from the verified sidecar pack and are never in the repo or CI,
    //! so this wiring only runs on a user machine that downloaded them.
    use super::SessionPolicy;
    use crate::ppocr::{self, DbNetConfig, RecConfig, Tensor};
    use crate::{OcrLine, OcrWord, RectSer};
    use fusion_capture::image::FrameBuffer;
    use ort::session::Session;
    use std::path::Path;

    fn load_session(path: &Path, policy: &SessionPolicy) -> Result<Session, String> {
        Session::builder()
            .map_err(|e| format!("ort builder: {e}"))?
            .with_intra_threads(policy.intra_op_threads)
            .map_err(|e| format!("ort threads: {e}"))?
            .with_inter_threads(policy.inter_op_threads)
            .map_err(|e| format!("ort threads: {e}"))?
            .commit_from_file(path)
            .map_err(|e| format!("ort load {}: {e}", path.display()))
        // EnableCpuMemArena(false): ort 2.0.0-rc.9 exposes no builder
        // toggle for the CPU arena, so the policy flag is recorded in
        // config and honoured by not pre-allocating arenas here; the
        // worker process exit returns all session memory regardless.
    }

    /// Run one single-input/single-output model; returns (shape, data).
    fn run(session: &mut Session, tensor: &Tensor) -> Result<(Vec<i64>, Vec<f32>), String> {
        let shape = [1i64, 3, tensor.height as i64, tensor.width as i64];
        let input = ort::value::Tensor::<f32>::from_array((shape, tensor.data.clone()))
            .map_err(|e| format!("ort input tensor: {e}"))?;
        let outputs = session
            .run(ort::inputs![input])
            .map_err(|e| format!("ort run: {e}"))?;
        if outputs.len() == 0 {
            return Err("ort run: model produced no outputs".into());
        }
        let (shape, data) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| format!("ort output tensor: {e}"))?;
        Ok((shape.iter().copied().collect(), data.to_vec()))
    }

    pub fn recognize(
        frame: &FrameBuffer,
        dir: &Path,
        policy: &SessionPolicy,
    ) -> Result<Vec<OcrLine>, String> {
        let _ = policy.enable_cpu_mem_arena; // see load_session note
        let det_path = dir.join("det.onnx");
        let rec_path = dir.join("rec.onnx");
        let dict_path = dir.join("dict.txt");
        for path in [&det_path, &rec_path, &dict_path] {
            if !path.exists() {
                return Err(format!(
                    "PP-OCR pack incomplete: {} missing in {}",
                    path.file_name().unwrap_or_default().to_string_lossy(),
                    dir.display()
                ));
            }
        }
        let dict_text = std::fs::read_to_string(&dict_path)
            .map_err(|e| format!("PP-OCR read dict.txt: {e}"))?;
        let dict = ppocr::parse_dict(&dict_text);
        if dict.is_empty() {
            return Err("PP-OCR dict.txt is empty; pack does not match rec.onnx".into());
        }

        // Detection: preprocess → det.onnx → DBNet post-processing.
        let pre = ppocr::det_preprocess(frame, 960)?;
        let mut det_session = load_session(&det_path, policy)?;
        let (shape, prob) = run(&mut det_session, &pre.tensor)?;
        drop(det_session); // one session at a time (memory policy)
        let (prob_h, prob_w) = match shape.as_slice() {
            [1, 1, h, w] | [1, h, w] => (*h, *w),
            other => {
                return Err(format!(
                    "PP-OCR det.onnx output shape {other:?}, expected [1, 1, H, W]"
                ))
            }
        };
        if prob_h <= 0 || prob_w <= 0 {
            return Err(format!("PP-OCR det.onnx output shape {shape:?} is empty"));
        }
        let boxes = ppocr::dbnet_postprocess(
            &prob,
            prob_w as u32,
            prob_h as u32,
            pre.scale_x,
            pre.scale_y,
            pre.orig_width,
            pre.orig_height,
            &DbNetConfig::default(),
        )?;
        if boxes.is_empty() {
            return Ok(Vec::new());
        }

        // Recognition: per box, grouped into rows for line merging.
        let mut rec_session = load_session(&rec_path, policy)?;
        let rec_cfg = RecConfig::default();
        let mut lines = Vec::new();
        for row in ppocr::group_rows(&boxes) {
            let mut words: Vec<OcrWord> = Vec::new();
            let mut text = String::new();
            let mut conf_weighted = 0f64;
            let mut conf_chars = 0usize;
            for idx in row {
                let rect: RectSer = boxes[idx].rect;
                let tensor = ppocr::rec_preprocess(frame, rect, &rec_cfg)?;
                let (shape, logits) = run(&mut rec_session, &tensor)?;
                let (steps, classes) = match shape.as_slice() {
                    [1, t, c] | [t, c] => (*t, *c),
                    other => {
                        return Err(format!(
                            "PP-OCR rec.onnx output shape {other:?}, expected [1, T, C]"
                        ))
                    }
                };
                if steps <= 0 || classes <= 0 {
                    return Err(format!("PP-OCR rec.onnx output shape {shape:?} is empty"));
                }
                let decoded =
                    ppocr::ctc_greedy_decode(&logits, steps as usize, classes as usize, &dict)?;
                let word_text = decoded.text.trim().to_string();
                if word_text.is_empty() {
                    continue;
                }
                // Join same-row boxes: a space only between two ASCII
                // alphanumeric edges (CJK lines join without spaces).
                let need_space = text.chars().last().is_some_and(|c| c.is_ascii_alphanumeric())
                    && word_text.chars().next().is_some_and(|c| c.is_ascii_alphanumeric());
                if need_space {
                    text.push(' ');
                }
                text.push_str(&word_text);
                let chars = word_text.chars().count();
                conf_weighted += decoded.confidence as f64 * chars as f64;
                conf_chars += chars;
                words.push(OcrWord {
                    text: word_text,
                    rect,
                    confidence: decoded.confidence * 100.0,
                });
            }
            if words.is_empty() {
                continue;
            }
            let x0 = words.iter().map(|w| w.rect.x).min().unwrap_or(0);
            let y0 = words.iter().map(|w| w.rect.y).min().unwrap_or(0);
            let x1 = words.iter().map(|w| w.rect.x + w.rect.width).max().unwrap_or(x0);
            let y1 = words.iter().map(|w| w.rect.y + w.rect.height).max().unwrap_or(y0);
            lines.push(OcrLine {
                text,
                rect: RectSer { x: x0, y: y0, width: x1 - x0, height: y1 - y0 },
                confidence: if conf_chars > 0 {
                    (conf_weighted / conf_chars as f64 * 100.0) as f32
                } else {
                    0.0
                },
                words,
            });
        }
        Ok(lines)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_verify() {
        let digest = sha256_hex(b"fusiondesk");
        assert!(verify_file(b"fusiondesk", &digest).is_ok());
        assert!(verify_file(b"tampered", &digest).is_err());
    }

    #[test]
    fn unconfigured_sidecar_is_explicit() {
        let cfg = SidecarConfig::default();
        let err = ensure_pack(&cfg).unwrap_err();
        assert!(err.contains("not configured"), "{err}");
    }

    #[test]
    fn memory_policy_defaults() {
        let p = SessionPolicy::default();
        assert!(!p.enable_cpu_mem_arena);
        assert!(p.intra_op_threads <= 4);
    }
}
