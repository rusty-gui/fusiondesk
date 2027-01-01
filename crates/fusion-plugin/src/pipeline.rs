//! Screenshot-translate pipeline: capture (SHM) -> OCR -> translate ->
//! panel or in-place overlay. Zero disk writes: the frame arrives via
//! shared memory or an in-memory buffer, OCR reads pixels, translation
//! is text-only, and the overlay is rendered into a cloned frame.
//!
//! OCR backends are pluggable; M3 ships the interface plus an external
//! Tesseract adapter (subprocess, TSV word boxes) and a system-OCR
//! placeholder (Windows.Media.Ocr / Apple Vision land in M4).

use crate::services::{CancelToken, ServiceRegistry, TranslateRequest};
use fusion_capture::annotate::{AnnotationDoc, AnnotationItem, Color};
use fusion_capture::image::FrameBuffer;
use fusion_capture::selection::{Point, Rect};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OcrWord {
    pub text: String,
    pub rect: RectSer,
    /// 0..=100, -1 when the engine does not report confidence.
    pub confidence: f32,
}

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

/// System OCR placeholder: real Windows.Media.Ocr / Vision wiring is M4.
/// Returns an explicit error instead of pretending to recognize.
pub struct SystemOcrPlaceholder;
impl OcrEngine for SystemOcrPlaceholder {
    fn name(&self) -> &str {
        "system-ocr"
    }
    fn recognize(&self, _frame: &FrameBuffer) -> Result<Vec<OcrLine>, String> {
        Err("system OCR not wired yet (M4); use tesseract or cloud OCR".into())
    }
}

/// External Tesseract adapter. The image is piped via stdin as BMP and
/// TSV is read from stdout — still zero disk writes.
pub struct TesseractOcr {
    pub program: String,
    pub languages: String,
    pub timeout: Duration,
}

impl Default for TesseractOcr {
    fn default() -> Self {
        Self {
            program: "tesseract".into(),
            languages: "chi_sim+eng".into(),
            timeout: Duration::from_secs(30),
        }
    }
}

/// Parse Tesseract TSV into lines (level 5 = word rows grouped by
/// block/par/line). Pure function, unit-tested.
pub fn parse_tesseract_tsv(tsv: &str) -> Vec<OcrLine> {
    let mut lines: Vec<OcrLine> = Vec::new();
    let mut current_key: Option<(String, String, String)> = None;
    for row in tsv.lines().skip(1) {
        let cols: Vec<&str> = row.split('\t').collect();
        if cols.len() < 12 || cols[0] != "5" {
            continue;
        }
        let text = cols[11].trim();
        if text.is_empty() {
            continue;
        }
        let parse_i = |i: usize| cols[i].parse::<i32>().unwrap_or(0);
        let word = OcrWord {
            text: text.to_string(),
            rect: RectSer {
                x: parse_i(6),
                y: parse_i(7),
                width: parse_i(8),
                height: parse_i(9),
            },
            confidence: cols[10].parse::<f32>().unwrap_or(-1.0),
        };
        let key = (
            cols[2].to_string(),
            cols[3].to_string(),
            cols[4].to_string(),
        );
        if current_key.as_ref() != Some(&key) {
            lines.push(OcrLine {
                text: String::new(),
                rect: word.rect,
                words: Vec::new(),
                confidence: 0.0,
            });
            current_key = Some(key);
        }
        let line = lines.last_mut().unwrap();
        // Union the word box into the line box.
        let x1 = line.rect.x.min(word.rect.x);
        let y1 = line.rect.y.min(word.rect.y);
        let x2 = (line.rect.x + line.rect.width).max(word.rect.x + word.rect.width);
        let y2 = (line.rect.y + line.rect.height).max(word.rect.y + word.rect.height);
        line.rect = RectSer {
            x: x1,
            y: y1,
            width: x2 - x1,
            height: y2 - y1,
        };
        if !line.text.is_empty() {
            line.text.push(' ');
        }
        line.text.push_str(&word.text);
        line.words.push(word);
    }
    for line in &mut lines {
        let confs: Vec<f32> = line
            .words
            .iter()
            .map(|w| w.confidence)
            .filter(|c| *c >= 0.0)
            .collect();
        line.confidence = if confs.is_empty() {
            -1.0
        } else {
            confs.iter().sum::<f32>() / confs.len() as f32
        };
        line.text = postprocess_ocr_text(&line.text);
    }
    lines.retain(|l| !l.text.trim().is_empty());
    lines
}

/// OCR post-processing: collapse spaces between CJK characters (engines
/// love inserting them), normalize whitespace.
pub fn postprocess_ocr_text(text: &str) -> String {
    fn is_cjk(c: char) -> bool {
        ('\u{4e00}'..='\u{9fff}').contains(&c)
            || ('\u{3400}'..='\u{4dbf}').contains(&c)
            || ('\u{3040}'..='\u{30ff}').contains(&c)
            || ('\u{ac00}'..='\u{d7af}').contains(&c)
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    for (i, &c) in chars.iter().enumerate() {
        if c == ' ' {
            let prev = chars[..i].iter().rev().find(|p| **p != ' ');
            let next = chars[i + 1..].iter().find(|n| **n != ' ');
            if let (Some(&p), Some(&n)) = (prev, next) {
                if is_cjk(p) && is_cjk(n) {
                    continue;
                }
            }
        }
        out.push(c);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl OcrEngine for TesseractOcr {
    fn name(&self) -> &str {
        "tesseract"
    }
    fn recognize(&self, frame: &FrameBuffer) -> Result<Vec<OcrLine>, String> {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let bmp = frame.to_bmp_bytes();
        let mut child = Command::new(&self.program)
            .args([
                "stdin",
                "stdout",
                "-l",
                &self.languages,
                "--psm",
                "6",
                "-c",
                "tessedit_create_tsv=1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("tesseract spawn ({}): {e}", self.program))?;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(&bmp)
            .map_err(|e| format!("tesseract stdin: {e}"))?;
        let output = child
            .wait_with_output()
            .map_err(|e| format!("tesseract wait: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "tesseract failed: {}",
                String::from_utf8_lossy(&output.stderr)
                    .chars()
                    .take(200)
                    .collect::<String>()
            ));
        }
        Ok(parse_tesseract_tsv(&String::from_utf8_lossy(
            &output.stdout,
        )))
    }
}

/// Should this OCR line be sent for translation? Icons produce no text;
/// pure numbers/symbols and low-confidence noise are skipped so we never
/// "translate" a toolbar glyph or a page number.
pub fn is_translatable(line: &OcrLine) -> bool {
    let text = line.text.trim();
    if text.chars().count() < 2 {
        return false;
    }
    if line.confidence >= 0.0 && line.confidence < 30.0 {
        return false;
    }
    let letters = text.chars().filter(|c| c.is_alphabetic()).count();
    letters >= 2
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputMode {
    /// Text panel: original + translation cards.
    Panel,
    /// Translation drawn over the original text in the image.
    Overlay,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranslatedLine {
    pub original: String,
    pub translated: String,
    pub rect: RectSer,
    pub skipped: bool,
}

#[derive(Debug)]
pub struct PipelineResult {
    pub lines: Vec<TranslatedLine>,
    /// Present in Overlay mode: frame with translations drawn in place.
    pub overlay: Option<FrameBuffer>,
    pub engine: String,
}

/// Sample the background colour just outside a line box (median of the
/// border ring) so the overlay patch blends with the screenshot.
pub fn sample_background(frame: &FrameBuffer, rect: Rect) -> [u8; 4] {
    let mut samples: Vec<[u8; 4]> = Vec::new();
    let ring = [
        (rect.x - 2, rect.y - 2),
        (rect.x + rect.width / 2, rect.y - 2),
        (rect.x + rect.width + 2, rect.y - 2),
        (rect.x - 2, rect.y + rect.height / 2),
        (rect.x + rect.width + 2, rect.y + rect.height / 2),
        (rect.x - 2, rect.y + rect.height + 2),
        (rect.x + rect.width / 2, rect.y + rect.height + 2),
        (rect.x + rect.width + 2, rect.y + rect.height + 2),
    ];
    for (x, y) in ring {
        if x >= 0 && y >= 0 {
            if let Some(px) = frame.pixel(x as u32, y as u32) {
                samples.push(px);
            }
        }
    }
    if samples.is_empty() {
        return [255, 255, 255, 255];
    }
    let mut median = [0u8; 4];
    for ch in 0..3 {
        let mut vals: Vec<u8> = samples.iter().map(|s| s[ch]).collect();
        vals.sort_unstable();
        median[ch] = vals[vals.len() / 2];
    }
    median[3] = 255;
    median
}

fn is_dark(bgra: [u8; 4]) -> bool {
    // Rec. 601 luma on B,G,R.
    (0.114 * bgra[0] as f32 + 0.587 * bgra[1] as f32 + 0.299 * bgra[2] as f32) < 128.0
}

/// Render translations over the original line boxes. On Windows the
/// text is drawn with a real CJK system font (Microsoft YaHei UI via
/// GDI, size fitted to the box); elsewhere the capture crate's ASCII
/// bitmap font is the fallback.
pub fn render_overlay(frame: &FrameBuffer, lines: &[TranslatedLine]) -> FrameBuffer {
    let mut out = frame.clone();
    #[allow(unused_mut)]
    let mut doc = AnnotationDoc::default();
    for line in lines {
        if line.skipped || line.translated.is_empty() {
            continue;
        }
        let rect: Rect = line.rect.into();
        let bg = sample_background(frame, rect);
        out.fill_rect(rect, bg);
        let color = if is_dark(bg) {
            Color {
                r: 255,
                g: 255,
                b: 255,
                a: 255,
            }
        } else {
            Color {
                r: 20,
                g: 20,
                b: 20,
                a: 255,
            }
        };
        #[cfg(windows)]
        {
            let _ = fusion_capture::windows::draw_text_system_font(
                &mut out,
                rect,
                &line.translated,
                color,
            );
        }
        #[cfg(not(windows))]
        doc.add(AnnotationItem::Text {
            pos: Point::new(rect.x, rect.y),
            text: line.translated.clone(),
            color,
            size: rect.height.max(7) as u32,
            face: "Auto".into(),
        });
    }
    doc.rasterize(&mut out);
    out
}

/// Full chain. `frame` may come from SHM (see [`frame_from_shm`]) or
/// directly from capture; either way nothing touches disk.
pub fn screenshot_translate(
    frame: &FrameBuffer,
    ocr: &dyn OcrEngine,
    registry: &ServiceRegistry,
    from: &str,
    to: &str,
    mode: OutputMode,
    cancel: &Arc<CancelToken>,
) -> Result<PipelineResult, String> {
    let ocr_lines = ocr.recognize(frame)?;
    // Batch: join translatable lines with a sentinel, one request per
    // service, split back — keeps line alignment with 1 round-trip.
    let flags: Vec<bool> = ocr_lines.iter().map(is_translatable).collect();
    let batch: Vec<&OcrLine> = ocr_lines
        .iter()
        .zip(&flags)
        .filter(|(_, f)| **f)
        .map(|(l, _)| l)
        .collect();
    let mut translations: Vec<String> = Vec::new();
    if !batch.is_empty() {
        let joined = batch
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let outcomes = registry.translate_all(
            &TranslateRequest::new(joined, from, to),
            cancel,
            Duration::from_secs(20),
        );
        let best = outcomes.iter().find(|o| o.ok).ok_or_else(|| {
            outcomes
                .iter()
                .filter_map(|o| o.error.clone())
                .collect::<Vec<_>>()
                .join("; ")
        })?;
        translations = best.text.lines().map(|s| s.trim().to_string()).collect();
        // If the service merged lines, fall back to per-line requests.
        if translations.len() != batch.len() {
            translations.clear();
            for line in &batch {
                let outcomes = registry.translate_all(
                    &TranslateRequest::new(line.text.clone(), from, to),
                    cancel,
                    Duration::from_secs(20),
                );
                translations.push(
                    outcomes
                        .iter()
                        .find(|o| o.ok)
                        .map(|o| o.text.clone())
                        .unwrap_or_default(),
                );
            }
        }
    }
    let mut iter = translations.into_iter();
    let lines: Vec<TranslatedLine> = ocr_lines
        .into_iter()
        .zip(flags)
        .map(|(line, translatable)| TranslatedLine {
            original: line.text.clone(),
            translated: if translatable {
                iter.next().unwrap_or_default()
            } else {
                String::new()
            },
            rect: line.rect,
            skipped: !translatable,
        })
        .collect();
    let overlay = match mode {
        OutputMode::Overlay => Some(render_overlay(frame, &lines)),
        OutputMode::Panel => None,
    };
    Ok(PipelineResult {
        lines,
        overlay,
        engine: ocr.name().to_string(),
    })
}

/// Read a frame out of an SHM slot (seqlock-stable read, zero disk).
pub fn frame_from_shm(slot: &fusion_shm::ShmSlot) -> Result<FrameBuffer, String> {
    let header = *slot.header();
    slot.read_frame(|pixels| {
        FrameBuffer::from_pixels(
            header.width,
            header.height,
            header.stride as usize,
            pixels.to_vec(),
        )
    })
    .ok_or_else(|| "shm frame unstable (writer active)".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::{TranslateOutcome, TranslateService};

    const TSV: &str = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n\
5\t1\t1\t1\t1\t1\t10\t20\t50\t16\t95\tHello\n\
5\t1\t1\t1\t1\t2\t65\t20\t60\t16\t93\tworld\n\
5\t1\t1\t1\t2\t1\t10\t50\t30\t16\t88\t12345\n\
5\t1\t1\t1\t3\t1\t10\t80\t40\t16\t20\tnoise\n";

    #[test]
    fn tsv_grouped_into_lines() {
        let lines = parse_tesseract_tsv(TSV);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0].text, "Hello world");
        assert_eq!(
            lines[0].rect,
            RectSer {
                x: 10,
                y: 20,
                width: 115,
                height: 16
            }
        );
        assert!(lines[0].confidence > 90.0);
    }

    #[test]
    fn translatable_filter() {
        let lines = parse_tesseract_tsv(TSV);
        assert!(is_translatable(&lines[0])); // Hello world
        assert!(!is_translatable(&lines[1])); // pure digits
        assert!(!is_translatable(&lines[2])); // low confidence
    }

    #[test]
    fn cjk_space_postprocess() {
        assert_eq!(postprocess_ocr_text("你 好 世 界"), "你好世界");
        assert_eq!(postprocess_ocr_text("hello   world"), "hello world");
        assert_eq!(postprocess_ocr_text("使用 Rust 语言"), "使用 Rust 语言");
    }

    struct FakeOcr;
    impl OcrEngine for FakeOcr {
        fn name(&self) -> &str {
            "fake"
        }
        fn recognize(&self, _f: &FrameBuffer) -> Result<Vec<OcrLine>, String> {
            Ok(parse_tesseract_tsv(TSV))
        }
    }

    struct FakeTranslate;
    impl TranslateService for FakeTranslate {
        fn name(&self) -> &str {
            "fake"
        }
        fn translate(
            &self,
            req: &crate::services::TranslateRequest,
            _c: &CancelToken,
        ) -> Result<String, String> {
            Ok(req
                .text
                .lines()
                .map(|l| format!("译:{l}"))
                .collect::<Vec<_>>()
                .join("\n"))
        }
    }

    #[test]
    fn pipeline_panel_and_overlay() {
        let frame = FrameBuffer::new(200, 120);
        let mut reg = ServiceRegistry::new();
        reg.register("1", Arc::new(FakeTranslate));
        let result = screenshot_translate(
            &frame,
            &FakeOcr,
            &reg,
            "en",
            "zh-CN",
            OutputMode::Overlay,
            &CancelToken::new(),
        )
        .unwrap();
        assert_eq!(result.lines.len(), 3);
        assert_eq!(result.lines[0].translated, "译:Hello world");
        assert!(result.lines[1].skipped && result.lines[2].skipped);
        let overlay = result.overlay.unwrap();
        assert_eq!(overlay.width, 200);
        // Overlay patch differs from the blank frame inside the line box.
        assert_ne!(overlay.pixel(12, 22), frame.pixel(12, 22));
        let _ = TranslateOutcome {
            instance: "x".into(),
            ok: true,
            text: String::new(),
            error: None,
            elapsed_ms: 0,
            streamed: false,
        };
    }
}
