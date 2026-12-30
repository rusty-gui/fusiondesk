//! PP-OCR pure-logic pipeline: detection preprocessing, DBNet
//! post-processing, recognition preprocessing and CTC greedy decoding.
//!
//! Everything in this module is model-free and unit-tested on synthetic
//! images / probability maps / logits, so CI can verify the decoding
//! math without any weights. The real `det.onnx` / `rec.onnx` /
//! `dict.txt` are NOT in the repo and NOT exercised in CI: they arrive
//! via the sidecar model pack (see `sidecar::ensure_pack`, SHA-256
//! verified download) and are only run by the `ppocr`-feature session
//! wiring in `sidecar.rs`. No API key is involved anywhere here.

use crate::RectSer;
use fusion_capture::image::FrameBuffer;
use fusion_capture::selection::Rect;

/// ImageNet normalization used by the PP-OCR detection model (RGB order).
pub const DET_MEAN: [f32; 3] = [0.485, 0.456, 0.406];
pub const DET_STD: [f32; 3] = [0.229, 0.224, 0.225];

/// NCHW f32 tensor with batch = 1, channels = 3 (RGB).
#[derive(Debug, Clone)]
pub struct Tensor {
    pub data: Vec<f32>,
    pub width: u32,
    pub height: u32,
}

impl Tensor {
    /// `[1, 3, H, W]`.
    pub fn shape(&self) -> [usize; 4] {
        [1, 3, self.height as usize, self.width as usize]
    }
}

/// Bilinear sample of one RGB pixel (0..=255 per channel) at fractional
/// source coordinates, clamped to the frame edges.
fn sample_rgb(frame: &FrameBuffer, sx: f32, sy: f32) -> [f32; 3] {
    let max_x = (frame.width - 1) as f32;
    let max_y = (frame.height - 1) as f32;
    let x = sx.clamp(0.0, max_x);
    let y = sy.clamp(0.0, max_y);
    let x0 = x.floor() as u32;
    let y0 = y.floor() as u32;
    let x1 = (x0 + 1).min(frame.width - 1);
    let y1 = (y0 + 1).min(frame.height - 1);
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;
    // FrameBuffer pixels are BGRA; convert to RGB here.
    let px = |cx: u32, cy: u32| -> [f32; 3] {
        let p = frame.pixel(cx, cy).unwrap_or([0, 0, 0, 0]);
        [p[2] as f32, p[1] as f32, p[0] as f32]
    };
    let (p00, p10, p01, p11) = (px(x0, y0), px(x1, y0), px(x0, y1), px(x1, y1));
    let mut out = [0f32; 3];
    for c in 0..3 {
        let top = p00[c] + (p10[c] - p00[c]) * fx;
        let bottom = p01[c] + (p11[c] - p01[c]) * fx;
        out[c] = top + (bottom - top) * fy;
    }
    out
}

/// Resize `frame` to `dst_w`×`dst_h` (bilinear, aspect handled by the
/// caller) and normalize per channel: `(v/255 - mean) / std`, NCHW.
fn resize_normalize(
    frame: &FrameBuffer,
    dst_w: u32,
    dst_h: u32,
    mean: [f32; 3],
    std: [f32; 3],
) -> Tensor {
    let (dw, dh) = (dst_w as usize, dst_h as usize);
    let mut data = vec![0f32; 3 * dw * dh];
    let scale_x = frame.width as f32 / dst_w as f32;
    let scale_y = frame.height as f32 / dst_h as f32;
    for y in 0..dh {
        // align_corners=false mapping.
        let sy = (y as f32 + 0.5) * scale_y - 0.5;
        for x in 0..dw {
            let sx = (x as f32 + 0.5) * scale_x - 0.5;
            let rgb = sample_rgb(frame, sx, sy);
            for c in 0..3 {
                data[c * dw * dh + y * dw + x] = (rgb[c] / 255.0 - mean[c]) / std[c];
            }
        }
    }
    Tensor { data, width: dst_w, height: dst_h }
}

// ---------------------------------------------------------------------
// 1. Detection preprocessing
// ---------------------------------------------------------------------

/// Detection input plus the scale factors needed to map detected boxes
/// back to original-image coordinates (`orig = resized / scale`).
#[derive(Debug, Clone)]
pub struct DetPreprocess {
    pub tensor: Tensor,
    pub scale_x: f32,
    pub scale_y: f32,
    pub orig_width: u32,
    pub orig_height: u32,
}

/// Target detection size: preserve aspect ratio, cap the longest side at
/// `limit_side_len` (only ever downscale), then round each side to the
/// nearest multiple of 32 (DBNet stride requirement), minimum 32.
/// Returns `(width, height)`.
pub fn det_target_size(width: u32, height: u32, limit_side_len: u32) -> (u32, u32) {
    let longest = width.max(height).max(1) as f32;
    let scale = if longest > limit_side_len as f32 {
        limit_side_len as f32 / longest
    } else {
        1.0
    };
    let round32 = |v: f32| -> u32 { (((v * scale) / 32.0).round() as u32 * 32).max(32) };
    (round32(width as f32), round32(height as f32))
}

/// Frame → DBNet input tensor (ImageNet mean/std, RGB, NCHW).
pub fn det_preprocess(frame: &FrameBuffer, limit_side_len: u32) -> Result<DetPreprocess, String> {
    if frame.is_empty() {
        return Err("PP-OCR det preprocess: empty frame".into());
    }
    if limit_side_len < 32 {
        return Err(format!(
            "PP-OCR det preprocess: limit_side_len {limit_side_len} < 32"
        ));
    }
    let (dst_w, dst_h) = det_target_size(frame.width, frame.height, limit_side_len);
    let tensor = resize_normalize(frame, dst_w, dst_h, DET_MEAN, DET_STD);
    Ok(DetPreprocess {
        scale_x: dst_w as f32 / frame.width as f32,
        scale_y: dst_h as f32 / frame.height as f32,
        orig_width: frame.width,
        orig_height: frame.height,
        tensor,
    })
}

// ---------------------------------------------------------------------
// 2. DBNet post-processing
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct DbNetConfig {
    /// Binarization threshold on the probability map.
    pub threshold: f32,
    /// Minimum mean probability inside a component to keep it.
    pub box_threshold: f32,
    /// Minimum component area in probability-map pixels.
    pub min_area: usize,
    /// Minimum box side in original-image pixels, after mapping back.
    pub min_box_side: i32,
    /// Unclip expansion ratio: distance = area * ratio / perimeter.
    pub unclip_ratio: f32,
    /// Keep at most this many boxes (highest scores win).
    pub max_candidates: usize,
}

impl Default for DbNetConfig {
    fn default() -> Self {
        // PP-OCR DBNet defaults (thresh 0.3 / box_thresh 0.6 / unclip 1.5).
        Self {
            threshold: 0.3,
            box_threshold: 0.6,
            min_area: 5,
            min_box_side: 3,
            unclip_ratio: 1.5,
            max_candidates: 1000,
        }
    }
}

/// One detected text box in original-image coordinates. Axis-aligned:
/// rotated text yields its bounding box (the rec crop is axis-aligned
/// too), which matches screenshot text but is a known limitation for
/// strongly rotated input.
#[derive(Debug, Clone, Copy)]
pub struct DetBox {
    pub rect: RectSer,
    /// Mean detection probability inside the component, 0..=1.
    pub score: f32,
}

/// DBNet probability map → text boxes in original-image coordinates,
/// sorted in reading order (rows top→bottom, left→right within a row).
///
/// Pipeline: threshold → 8-connected components (BFS) → min-area and
/// mean-score filtering → unclip expansion by `area * ratio / perimeter`
/// (perimeter approximated by the component bounding box) → map back
/// through `scale_x`/`scale_y` and clamp to the original image.
#[allow(clippy::too_many_arguments)]
pub fn dbnet_postprocess(
    prob: &[f32],
    width: u32,
    height: u32,
    scale_x: f32,
    scale_y: f32,
    orig_width: u32,
    orig_height: u32,
    cfg: &DbNetConfig,
) -> Result<Vec<DetBox>, String> {
    let (w, h) = (width as usize, height as usize);
    if prob.len() != w * h {
        return Err(format!(
            "PP-OCR DBNet: prob map has {} values for {width}x{height}",
            prob.len()
        ));
    }
    if scale_x <= 0.0 || scale_y <= 0.0 || orig_width == 0 || orig_height == 0 {
        return Err("PP-OCR DBNet: invalid scale or original size".into());
    }
    let mut visited = vec![false; w * h];
    let mut boxes: Vec<DetBox> = Vec::new();
    let mut stack: Vec<(usize, usize)> = Vec::new();

    for start in 0..w * h {
        if visited[start] || prob[start] <= cfg.threshold {
            continue;
        }
        // BFS one connected component.
        let (mut min_x, mut max_x) = (usize::MAX, 0usize);
        let (mut min_y, mut max_y) = (usize::MAX, 0usize);
        let mut area = 0usize;
        let mut prob_sum = 0f64;
        stack.clear();
        stack.push((start % w, start / w));
        visited[start] = true;
        while let Some((x, y)) = stack.pop() {
            area += 1;
            prob_sum += prob[y * w + x] as f64;
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
            for dy in -1i32..=1 {
                for dx in -1i32..=1 {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let nx = x as i32 + dx;
                    let ny = y as i32 + dy;
                    if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                        continue;
                    }
                    let idx = ny as usize * w + nx as usize;
                    if !visited[idx] && prob[idx] > cfg.threshold {
                        visited[idx] = true;
                        stack.push((nx as usize, ny as usize));
                    }
                }
            }
        }
        if area < cfg.min_area {
            continue;
        }
        let score = (prob_sum / area as f64) as f32;
        if score < cfg.box_threshold {
            continue;
        }
        // Unclip: expand the (shrunk) DBNet kernel back outwards.
        let bw = (max_x - min_x + 1) as f32;
        let bh = (max_y - min_y + 1) as f32;
        let perimeter = 2.0 * (bw + bh);
        let dist = if perimeter > 0.0 {
            area as f32 * cfg.unclip_ratio / perimeter
        } else {
            0.0
        };
        // Expanded box in prob-map coords, exclusive upper bounds.
        let ex0 = min_x as f32 - dist;
        let ey0 = min_y as f32 - dist;
        let ex1 = (max_x + 1) as f32 + dist;
        let ey1 = (max_y + 1) as f32 + dist;
        // Map back to the original image and clamp.
        let ox0 = ((ex0 / scale_x).floor() as i32).clamp(0, orig_width as i32);
        let oy0 = ((ey0 / scale_y).floor() as i32).clamp(0, orig_height as i32);
        let ox1 = ((ex1 / scale_x).ceil() as i32).clamp(0, orig_width as i32);
        let oy1 = ((ey1 / scale_y).ceil() as i32).clamp(0, orig_height as i32);
        let rect = RectSer { x: ox0, y: oy0, width: ox1 - ox0, height: oy1 - oy0 };
        if rect.width < cfg.min_box_side || rect.height < cfg.min_box_side {
            continue;
        }
        boxes.push(DetBox { rect, score });
    }

    if boxes.len() > cfg.max_candidates {
        boxes.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        boxes.truncate(cfg.max_candidates);
    }
    Ok(sort_reading_order(boxes))
}

/// Group box indices into text rows: a box joins a row when its vertical
/// overlap with the row's union rect exceeds half the smaller height.
/// Rows come back top→bottom, indices left→right within each row.
pub fn group_rows(boxes: &[DetBox]) -> Vec<Vec<usize>> {
    let mut order: Vec<usize> = (0..boxes.len()).collect();
    order.sort_by(|&a, &b| {
        let ca = boxes[a].rect.y as f32 + boxes[a].rect.height as f32 / 2.0;
        let cb = boxes[b].rect.y as f32 + boxes[b].rect.height as f32 / 2.0;
        ca.partial_cmp(&cb)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(boxes[a].rect.x.cmp(&boxes[b].rect.x))
    });
    let mut rows: Vec<(RectSer, Vec<usize>)> = Vec::new();
    for idx in order {
        let r = boxes[idx].rect;
        let mut placed = false;
        for (union, members) in rows.iter_mut() {
            let overlap =
                (union.y + union.height).min(r.y + r.height) - union.y.max(r.y);
            if overlap as f32 > 0.5 * union.height.min(r.height) as f32 {
                let x0 = union.x.min(r.x);
                let y0 = union.y.min(r.y);
                let x1 = (union.x + union.width).max(r.x + r.width);
                let y1 = (union.y + union.height).max(r.y + r.height);
                *union = RectSer { x: x0, y: y0, width: x1 - x0, height: y1 - y0 };
                members.push(idx);
                placed = true;
                break;
            }
        }
        if !placed {
            rows.push((r, vec![idx]));
        }
    }
    rows.sort_by_key(|(union, _)| union.y);
    rows.into_iter()
        .map(|(_, mut members)| {
            members.sort_by_key(|&i| boxes[i].rect.x);
            members
        })
        .collect()
}

/// Boxes sorted in reading order (row by row, left→right).
pub fn sort_reading_order(boxes: Vec<DetBox>) -> Vec<DetBox> {
    group_rows(&boxes)
        .into_iter()
        .flatten()
        .map(|i| boxes[i])
        .collect()
}

/// Merge same-row boxes into one line box each (union rect, area-weighted
/// score). Recognition still runs per original box; this is for callers
/// that want line geometry only.
pub fn merge_boxes_into_lines(boxes: &[DetBox]) -> Vec<DetBox> {
    group_rows(boxes)
        .into_iter()
        .map(|members| {
            let mut x0 = i32::MAX;
            let mut y0 = i32::MAX;
            let mut x1 = i32::MIN;
            let mut y1 = i32::MIN;
            let mut weighted = 0f64;
            let mut area_sum = 0f64;
            for &i in &members {
                let r = boxes[i].rect;
                x0 = x0.min(r.x);
                y0 = y0.min(r.y);
                x1 = x1.max(r.x + r.width);
                y1 = y1.max(r.y + r.height);
                let area = (r.width.max(0) * r.height.max(0)) as f64;
                weighted += boxes[i].score as f64 * area;
                area_sum += area;
            }
            DetBox {
                rect: RectSer { x: x0, y: y0, width: x1 - x0, height: y1 - y0 },
                score: if area_sum > 0.0 { (weighted / area_sum) as f32 } else { 0.0 },
            }
        })
        .collect()
}

// ---------------------------------------------------------------------
// 3. CTC greedy decoding
// ---------------------------------------------------------------------

/// Parse a PP-OCR `dict.txt`: one character (or token) per line. Lines
/// are kept verbatim apart from the line ending — a line containing a
/// single space is a real dictionary entry. A leading BOM is stripped.
pub fn parse_dict(text: &str) -> Vec<String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    text.lines().map(|l| l.trim_end_matches('\r').to_string()).collect()
}

#[derive(Debug, Clone)]
pub struct CtcResult {
    pub text: String,
    /// Mean per-character probability of emitted characters, 0..=1
    /// (0 when nothing was emitted).
    pub confidence: f32,
    /// Emitted class indices (blank = 0 never appears here).
    pub indices: Vec<usize>,
}

/// CTC greedy decode of `[T, C]` logits (row-major).
///
/// Class 0 is blank; class `i >= 1` maps to `dict[i - 1]`. One extra
/// class beyond the dictionary (`i == dict.len() + 1`) is the space
/// character PP-OCR appends when `use_space_char` is on. Consecutive
/// repeats collapse; a repeat separated by blank is emitted twice.
/// Rows that already look like probabilities (all in 0..=1, summing to
/// ~1 — PP-OCR rec exports softmax output) are used as-is for the
/// confidence; raw logits go through softmax.
pub fn ctc_greedy_decode(
    logits: &[f32],
    time_steps: usize,
    classes: usize,
    dict: &[String],
) -> Result<CtcResult, String> {
    if classes < 2 {
        return Err(format!("PP-OCR CTC: need >= 2 classes, got {classes}"));
    }
    if logits.len() != time_steps * classes {
        return Err(format!(
            "PP-OCR CTC: {} values for [{time_steps}, {classes}]",
            logits.len()
        ));
    }
    let mut text = String::new();
    let mut indices = Vec::new();
    let mut conf_sum = 0f64;
    let mut prev: Option<usize> = None;
    for t in 0..time_steps {
        let row = &logits[t * classes..(t + 1) * classes];
        let mut best = 0usize;
        let mut best_val = f32::NEG_INFINITY;
        for (i, &v) in row.iter().enumerate() {
            let v = if v.is_nan() { f32::NEG_INFINITY } else { v };
            if v > best_val {
                best_val = v;
                best = i;
            }
        }
        if !best_val.is_finite() {
            return Err(format!("PP-OCR CTC: timestep {t} has no finite logit"));
        }
        if best != 0 && prev != Some(best) {
            let ch: &str = if best - 1 < dict.len() {
                &dict[best - 1]
            } else if best == dict.len() + 1 {
                " "
            } else {
                return Err(format!(
                    "PP-OCR CTC: class {best} out of range for dictionary of {} entries \
                     (dict.txt does not match rec.onnx)",
                    dict.len()
                ));
            };
            text.push_str(ch);
            indices.push(best);
            conf_sum += class_probability(row, best) as f64;
        }
        prev = Some(best);
    }
    let confidence = if indices.is_empty() {
        0.0
    } else {
        (conf_sum / indices.len() as f64) as f32
    };
    Ok(CtcResult { text, confidence, indices })
}

fn class_probability(row: &[f32], idx: usize) -> f32 {
    let sum: f32 = row.iter().sum();
    let looks_like_probs =
        row.iter().all(|&v| (0.0..=1.0).contains(&v)) && (0.99..=1.01).contains(&sum);
    if looks_like_probs {
        return row[idx];
    }
    let max = row.iter().fold(f32::NEG_INFINITY, |a, &b| a.max(b));
    let denom: f32 = row.iter().map(|&v| (v - max).exp()).sum();
    if denom > 0.0 {
        (row[idx] - max).exp() / denom
    } else {
        0.0
    }
}

// ---------------------------------------------------------------------
// 4. Recognition preprocessing
// ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct RecConfig {
    /// Fixed input height (PP-OCR rec standard: 48).
    pub height: u32,
    /// Width cap; wider crops are squeezed to this (aspect distorted)
    /// rather than truncated, so no characters are cut off.
    pub max_width: u32,
}

impl Default for RecConfig {
    fn default() -> Self {
        Self { height: 48, max_width: 960 }
    }
}

/// Crop `rect` out of `frame`, resize to height 48 with width scaled by
/// the crop aspect ratio (clamped to `[8, max_width]`), normalize with
/// mean = std = 0.5 (PP-OCR rec convention, output range -1..=1).
pub fn rec_preprocess(
    frame: &FrameBuffer,
    rect: RectSer,
    cfg: &RecConfig,
) -> Result<Tensor, String> {
    let crop = frame.crop(Rect::from(rect));
    if crop.is_empty() {
        return Err(format!(
            "PP-OCR rec preprocess: box {rect:?} does not intersect the frame"
        ));
    }
    if cfg.height == 0 {
        return Err("PP-OCR rec preprocess: height must be > 0".into());
    }
    let ratio = crop.width as f32 / crop.height as f32;
    let max_w = cfg.max_width.max(8);
    let dst_w = ((cfg.height as f32 * ratio).round() as u32).clamp(8, max_w);
    Ok(resize_normalize(&crop, dst_w, cfg.height, [0.5; 3], [0.5; 3]))
}

#[cfg(test)]
mod tests {
    //! Synthetic-only tests: no real model weights exist in CI. The real
    //! det.onnx/rec.onnx/dict.txt are downloaded by the sidecar pack at
    //! runtime and are exercised only on a user machine with the
    //! `ppocr` feature enabled.
    use super::*;

    fn filled(w: u32, h: u32, bgra: [u8; 4]) -> FrameBuffer {
        let mut fb = FrameBuffer::new(w, h);
        fb.fill(bgra);
        fb
    }

    #[test]
    fn det_target_size_rounds_to_32_and_caps_longest_side() {
        assert_eq!(det_target_size(100, 50, 960), (96, 64));
        assert_eq!(det_target_size(10, 10, 960), (32, 32));
        assert_eq!(det_target_size(1920, 1080, 960), (960, 544));
        // No upscaling of small screenshots.
        assert_eq!(det_target_size(640, 480, 960), (640, 480));
    }

    #[test]
    fn det_preprocess_tensor_shape_scale_and_normalization() {
        // Pure red frame (BGRA): R channel must be the hot one, proving
        // the BGRA->RGB swizzle and ImageNet normalization.
        let frame = filled(100, 50, [0, 0, 255, 255]);
        let pre = det_preprocess(&frame, 960).unwrap();
        assert_eq!(pre.tensor.shape(), [1, 3, 64, 96]);
        assert_eq!(pre.tensor.data.len(), 3 * 64 * 96);
        assert!((pre.scale_x - 0.96).abs() < 1e-6);
        assert!((pre.scale_y - 1.28).abs() < 1e-6);
        let plane = 64 * 96;
        let r = pre.tensor.data[0];
        let g = pre.tensor.data[plane];
        let b = pre.tensor.data[2 * plane];
        assert!((r - (1.0 - DET_MEAN[0]) / DET_STD[0]).abs() < 1e-5, "r={r}");
        assert!((g - (0.0 - DET_MEAN[1]) / DET_STD[1]).abs() < 1e-5, "g={g}");
        assert!((b - (0.0 - DET_MEAN[2]) / DET_STD[2]).abs() < 1e-5, "b={b}");
        assert!(det_preprocess(&FrameBuffer::new(0, 0), 960).is_err());
    }

    /// Synthetic probability map: two strong text blobs, one 2px speckle
    /// (min-area filtered) and one weak blob (box-threshold filtered).
    fn synthetic_prob() -> Vec<f32> {
        let (w, h) = (64usize, 64usize);
        let mut prob = vec![0f32; w * h];
        let mut blob = |x0: usize, x1: usize, y0: usize, y1: usize, v: f32| {
            for y in y0..y1 {
                for x in x0..x1 {
                    prob[y * w + x] = v;
                }
            }
        };
        blob(10, 30, 10, 18, 0.9); // line 1
        blob(10, 25, 40, 48, 0.85); // line 2
        blob(50, 52, 50, 51, 0.95); // speckle: area 2 < min_area
        blob(40, 55, 10, 18, 0.4); // above thresh, below box_thresh
        prob
    }

    #[test]
    fn dbnet_postprocess_filters_unclips_and_sorts() {
        let prob = synthetic_prob();
        let boxes = dbnet_postprocess(&prob, 64, 64, 1.0, 1.0, 64, 64, &DbNetConfig::default())
            .unwrap();
        assert_eq!(boxes.len(), 2, "{boxes:?}");
        // Reading order: upper line first.
        assert!(boxes[0].rect.y < boxes[1].rect.y);
        assert!((boxes[0].score - 0.9).abs() < 1e-6);
        // Unclip: area 160, perimeter 56, dist = 160*1.5/56 ~= 4.29, so
        // x: floor(10-4.29)=5 .. ceil(30+4.29)=35.
        assert_eq!(boxes[0].rect.x, 5);
        assert_eq!(boxes[0].rect.width, 30);
        assert!(boxes[0].rect.y < 10 && boxes[0].rect.y + boxes[0].rect.height > 18);
    }

    #[test]
    fn dbnet_postprocess_maps_back_through_scale() {
        // Prob map at half resolution of a 128x128 original.
        let prob = synthetic_prob();
        let boxes =
            dbnet_postprocess(&prob, 64, 64, 0.5, 0.5, 128, 128, &DbNetConfig::default())
                .unwrap();
        assert_eq!(boxes.len(), 2);
        // Same blob as before: unclipped x 5.71..34.29 in prob coords
        // maps to floor(5.71/0.5)=11 .. ceil(34.29/0.5)=69.
        assert_eq!(boxes[0].rect.x, 11);
        assert_eq!(boxes[0].rect.width, 58);
        assert!(boxes[0].rect.x + boxes[0].rect.width <= 128);
        // Shape mismatch is an explicit error, never a panic.
        assert!(dbnet_postprocess(&prob[..10], 64, 64, 1.0, 1.0, 64, 64, &DbNetConfig::default())
            .is_err());
    }

    #[test]
    fn row_grouping_and_line_merge() {
        let mk = |x: i32, y: i32, w: i32, h: i32| DetBox {
            rect: RectSer { x, y, width: w, height: h },
            score: 0.9,
        };
        // Right box of row 1 listed first; row 2 below.
        let boxes = vec![mk(60, 10, 40, 12), mk(10, 11, 40, 12), mk(10, 40, 50, 12)];
        let rows = group_rows(&boxes);
        assert_eq!(rows, vec![vec![1, 0], vec![2]]);
        let lines = merge_boxes_into_lines(&boxes);
        assert_eq!(lines.len(), 2);
        assert_eq!(
            lines[0].rect,
            RectSer { x: 10, y: 10, width: 90, height: 13 }
        );
        assert_eq!(lines[1].rect.y, 40);
    }

    fn prob_rows(argmaxes: &[usize], classes: usize, peak: f32) -> Vec<f32> {
        let rest = (1.0 - peak) / (classes - 1) as f32;
        let mut out = Vec::new();
        for &a in argmaxes {
            for c in 0..classes {
                out.push(if c == a { peak } else { rest });
            }
        }
        out
    }

    #[test]
    fn ctc_greedy_collapses_repeats_and_blanks() {
        let dict = parse_dict("a\nb\nc\n");
        // a a blank a b b -> "aab" (repeat after blank is kept).
        let logits = prob_rows(&[1, 1, 0, 1, 2, 2], 4, 0.8);
        let res = ctc_greedy_decode(&logits, 6, 4, &dict).unwrap();
        assert_eq!(res.text, "aab");
        assert_eq!(res.indices, vec![1, 1, 2]);
        assert!((res.confidence - 0.8).abs() < 1e-5, "{}", res.confidence);
        // All blank -> empty text, zero confidence.
        let res = ctc_greedy_decode(&prob_rows(&[0, 0], 4, 0.9), 2, 4, &dict).unwrap();
        assert_eq!(res.text, "");
        assert_eq!(res.confidence, 0.0);
    }

    #[test]
    fn ctc_raw_logits_softmax_and_appended_space_class() {
        let dict = parse_dict("a\nb\n");
        // Classes = blank + a + b + appended space. Raw logits, not probs.
        let mut logits = Vec::new();
        for &a in &[1usize, 3, 2] {
            for c in 0..4 {
                logits.push(if c == a { 5.0 } else { 0.0 });
            }
        }
        let res = ctc_greedy_decode(&logits, 3, 4, &dict).unwrap();
        assert_eq!(res.text, "a b");
        assert!(res.confidence > 0.9, "{}", res.confidence);
        // Class beyond dict+space means dict.txt mismatches the model.
        let bad = prob_rows(&[5], 6, 0.9);
        assert!(ctc_greedy_decode(&bad, 1, 6, &dict).is_err());
        assert!(ctc_greedy_decode(&bad, 2, 6, &dict).is_err());
    }

    #[test]
    fn parse_dict_keeps_space_line_and_strips_bom_crlf() {
        let dict = parse_dict("\u{feff}a\r\n \r\n\u{4e2d}\r\n");
        assert_eq!(dict, vec!["a".to_string(), " ".to_string(), "\u{4e2d}".to_string()]);
    }

    #[test]
    fn rec_preprocess_height48_aspect_and_normalization() {
        let frame = filled(200, 100, [255, 255, 255, 255]);
        let rect = RectSer { x: 0, y: 0, width: 100, height: 50 };
        let t = rec_preprocess(&frame, rect, &RecConfig::default()).unwrap();
        assert_eq!(t.shape(), [1, 3, 48, 96]);
        // White with mean=std=0.5 normalizes to +1.
        assert!(t.data.iter().all(|&v| (v - 1.0).abs() < 1e-6));
        // Black -> -1; very wide crop clamps to max_width.
        let black = filled(1000, 10, [0, 0, 0, 255]);
        let t = rec_preprocess(
            &black,
            RectSer { x: 0, y: 0, width: 1000, height: 10 },
            &RecConfig::default(),
        )
        .unwrap();
        assert_eq!(t.shape(), [1, 3, 48, 960]);
        assert!(t.data.iter().all(|&v| (v + 1.0).abs() < 1e-6));
        // Box outside the frame is an explicit error.
        assert!(rec_preprocess(
            &frame,
            RectSer { x: 500, y: 500, width: 10, height: 10 },
            &RecConfig::default()
        )
        .is_err());
    }

    #[test]
    fn synthetic_pipeline_end_to_end_no_real_model() {
        // Chain the pure stages the way the sidecar session does, with a
        // synthetic prob map and synthetic rec logits standing in for
        // det.onnx / rec.onnx (real models need the sidecar download).
        let frame = filled(128, 64, [255, 255, 255, 255]);
        let pre = det_preprocess(&frame, 960).unwrap();
        assert_eq!(pre.tensor.shape(), [1, 3, 64, 128]);

        let (pw, ph) = (pre.tensor.width, pre.tensor.height);
        let mut prob = vec![0f32; (pw * ph) as usize];
        for y in 20..32usize {
            for x in 16..80usize {
                prob[y * pw as usize + x] = 0.92;
            }
        }
        let boxes = dbnet_postprocess(
            &prob,
            pw,
            ph,
            pre.scale_x,
            pre.scale_y,
            pre.orig_width,
            pre.orig_height,
            &DbNetConfig::default(),
        )
        .unwrap();
        assert_eq!(boxes.len(), 1);

        let rec = rec_preprocess(&frame, boxes[0].rect, &RecConfig::default()).unwrap();
        assert_eq!(rec.height, 48);

        let dict = parse_dict("h\ni\n");
        let logits = prob_rows(&[1, 1, 0, 2], 3, 0.85);
        let res = ctc_greedy_decode(&logits, 4, 3, &dict).unwrap();
        assert_eq!(res.text, "hi");
        assert!((res.confidence - 0.85).abs() < 1e-5);
    }
}
