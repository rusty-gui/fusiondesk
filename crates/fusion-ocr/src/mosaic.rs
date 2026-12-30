//! Auto-mosaic: find sensitive strings in OCR lines (phone / email /
//! CN ID with Mod 11-2 checksum / bank card with Luhn), map them back
//! to character sub-rectangles via word-box interpolation, and pixelate
//! exactly those regions. Avatar/face detection is an interface
//! placeholder (SCRFD model is an on-demand sidecar, M4+).

use crate::{OcrLine, RectSer};
use fusion_capture::image::FrameBuffer;
use fusion_capture::selection::Rect;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SensitiveKind {
    Phone,
    Email,
    CnId,
    BankCard,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SensitiveHit {
    pub kind: SensitiveKind,
    /// Matched text, in-process only: `skip_serializing` guarantees a
    /// hit can never leak the sensitive plaintext over the worker
    /// protocol or into a log — only `kind` + `rect` cross the wire.
    #[serde(skip_serializing, default)]
    pub text: String,
    pub rect: RectSer,
}

/// CN resident ID checksum (GB 11643 Mod 11-2).
pub fn cn_id_valid(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 18 {
        return false;
    }
    const W: [u32; 17] = [7, 9, 10, 5, 8, 4, 2, 1, 6, 3, 7, 9, 10, 5, 8, 4, 2];
    const CHECK: &[u8; 11] = b"10X98765432";
    let mut sum = 0u32;
    for i in 0..17 {
        if !bytes[i].is_ascii_digit() {
            return false;
        }
        sum += (bytes[i] - b'0') as u32 * W[i];
    }
    let expected = CHECK[(sum % 11) as usize] as char;
    s.chars().nth(17).map(|c| c.to_ascii_uppercase()) == Some(expected)
}

pub fn luhn_valid(s: &str) -> bool {
    let digits: Vec<u32> = s.chars().filter_map(|c| c.to_digit(10)).collect();
    if digits.len() < 13 || digits.len() > 19 || digits.len() != s.len() {
        return false;
    }
    let mut sum = 0u32;
    for (i, d) in digits.iter().rev().enumerate() {
        let mut v = *d;
        if i % 2 == 1 {
            v *= 2;
            if v > 9 {
                v -= 9;
            }
        }
        sum += v;
    }
    sum % 10 == 0
}

fn is_phone(s: &str) -> bool {
    s.len() == 11
        && s.starts_with('1')
        && s.chars().all(|c| c.is_ascii_digit())
        && matches!(s.as_bytes()[1], b'3'..=b'9')
}

fn is_email(s: &str) -> bool {
    let mut parts = s.split('@');
    let (Some(local), Some(domain), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || "@._%+-".contains(c))
}

/// Scan one text run for sensitive substrings; returns (start,end,kind)
/// in char indices. Longest/checksummed matches win over phone-shaped
/// substrings inside an ID/card number.
pub fn scan_text(text: &str) -> Vec<(usize, usize, SensitiveKind)> {
    let chars: Vec<char> = text.chars().collect();
    let mut hits: Vec<(usize, usize, SensitiveKind)> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        // Email: expand around '@'
        if chars[i] == '@' {
            let mut a = i;
            while a > 0 && (chars[a - 1].is_ascii_alphanumeric() || "._%+-".contains(chars[a - 1])) {
                a -= 1;
            }
            let mut b = i + 1;
            while b < chars.len() && (chars[b].is_ascii_alphanumeric() || ".-".contains(chars[b])) {
                b += 1;
            }
            let cand: String = chars[a..b].iter().collect();
            if is_email(&cand) {
                hits.push((a, b, SensitiveKind::Email));
                i = b;
                continue;
            }
        }
        // Digit runs (allow trailing X for CN ID)
        if chars[i].is_ascii_digit() {
            let mut b = i;
            while b < chars.len() && chars[b].is_ascii_digit() {
                b += 1;
            }
            let run: String = chars[i..b].iter().collect();
            // CN ID: 17 digits + check char
            if run.len() == 17 && b < chars.len() && (chars[b].is_ascii_digit() || chars[b] == 'X' || chars[b] == 'x') {
                let cand: String = chars[i..=b].iter().collect();
                if cn_id_valid(&cand) {
                    hits.push((i, b + 1, SensitiveKind::CnId));
                    i = b + 1;
                    continue;
                }
            }
            if run.len() == 18 && cn_id_valid(&run) {
                hits.push((i, b, SensitiveKind::CnId));
            } else if (13..=19).contains(&run.len()) && luhn_valid(&run) {
                hits.push((i, b, SensitiveKind::BankCard));
            } else if is_phone(&run) {
                hits.push((i, b, SensitiveKind::Phone));
            } else if run.len() > 11 {
                // Phone embedded in a longer digit run: check windows.
                let mut found = false;
                for a in i..=(b - 11) {
                    let cand: String = chars[a..a + 11].iter().collect();
                    if is_phone(&cand) {
                        hits.push((a, a + 11, SensitiveKind::Phone));
                        found = true;
                        break;
                    }
                }
                let _ = found;
            }
            i = b;
            continue;
        }
        i += 1;
    }
    hits
}

/// Map a char range inside an OCR line to a pixel rect by interpolating
/// across word boxes (character width weighted). Falls back to the line
/// rect proportionally when word boxes are missing.
pub fn char_range_rect(line: &OcrLine, start: usize, end: usize) -> RectSer {
    let total: usize = line.text.chars().count().max(1);
    if line.words.is_empty() {
        let x = line.rect.x + (line.rect.width as f32 * start as f32 / total as f32) as i32;
        let w = (line.rect.width as f32 * (end - start) as f32 / total as f32) as i32;
        return RectSer { x, y: line.rect.y, width: w.max(1), height: line.rect.height };
    }
    // Walk words accumulating char offsets (words joined by single space
    // in line.text for engines that report words; approximate otherwise).
    let mut offset = 0usize;
    let mut left: Option<i32> = None;
    let mut right: Option<i32> = None;
    for word in &line.words {
        let wlen = word.text.chars().count().max(1);
        let wstart = offset;
        let wend = offset + wlen;
        if end > wstart && start < wend {
            let a = start.max(wstart) - wstart;
            let b = end.min(wend) - wstart;
            let x0 = word.rect.x + (word.rect.width as f32 * a as f32 / wlen as f32) as i32;
            let x1 = word.rect.x + (word.rect.width as f32 * b as f32 / wlen as f32) as i32;
            left = Some(left.map_or(x0, |l: i32| l.min(x0)));
            right = Some(right.map_or(x1, |r: i32| r.max(x1)));
        }
        offset = wend + 1; // joining space
    }
    match (left, right) {
        (Some(l), Some(r)) => RectSer {
            x: l,
            y: line.rect.y,
            width: (r - l).max(1),
            height: line.rect.height,
        },
        _ => line.rect,
    }
}

pub fn find_sensitive(lines: &[OcrLine]) -> Vec<SensitiveHit> {
    let mut hits = Vec::new();
    for line in lines {
        for (a, b, kind) in scan_text(&line.text) {
            let text: String = line.text.chars().skip(a).take(b - a).collect();
            hits.push(SensitiveHit { kind, text, rect: char_range_rect(line, a, b) });
        }
    }
    hits
}

/// Pixelate rects in-place (block average). Block size ~ rect height/2.
pub fn apply_mosaic(frame: &mut FrameBuffer, rects: &[RectSer]) {
    for r in rects {
        let rect: Rect = (*r).into();
        let bounds = Rect::new(0, 0, frame.width as i32, frame.height as i32);
        let Some(r) = rect.intersect(bounds) else { continue };
        let block = (r.height / 2).clamp(4, 24);
        let mut y = r.y;
        while y < r.y + r.height {
            let mut x = r.x;
            while x < r.x + r.width {
                let bw = block.min(r.x + r.width - x);
                let bh = block.min(r.y + r.height - y);
                let (mut sb, mut sg, mut sr, mut n) = (0u64, 0u64, 0u64, 0u64);
                for yy in y..y + bh {
                    for xx in x..x + bw {
                        if let Some(p) = frame.pixel(xx as u32, yy as u32) {
                            sb += p[0] as u64;
                            sg += p[1] as u64;
                            sr += p[2] as u64;
                            n += 1;
                        }
                    }
                }
                if n > 0 {
                    let avg = [(sb / n) as u8, (sg / n) as u8, (sr / n) as u8, 255];
                    frame.fill_rect(Rect::new(x, y, bw, bh), avg);
                }
                x += block;
            }
            y += block;
        }
    }
}

/// Face/avatar detection interface. Real SCRFD+MobileFaceNet runs as an
/// on-demand sidecar model; until the pack is present this returns an
/// explicit error instead of silently skipping faces.
pub trait FaceDetector: Send + Sync {
    fn detect(&self, frame: &FrameBuffer) -> Result<Vec<RectSer>, String>;
}
pub struct SidecarFaceDetector {
    pub model_dir: String,
}
impl FaceDetector for SidecarFaceDetector {
    fn detect(&self, _frame: &FrameBuffer) -> Result<Vec<RectSer>, String> {
        Err(format!(
            "face detection model pack not installed ({}); \
             text auto-mosaic still applies",
            if self.model_dir.is_empty() { "no dir configured" } else { &self.model_dir }
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OcrWord;

    #[test]
    fn checksums() {
        assert!(cn_id_valid("11010519491231002X")); // classic GB11643 example
        assert!(!cn_id_valid("110105194912310021"));
        assert!(luhn_valid("4242424242424242"));
        assert!(!luhn_valid("4242424242424241"));
    }

    #[test]
    fn scan_kinds() {
        let hits = scan_text("电话13800138000 邮箱 a.b@example.com 卡4242424242424242");
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].2, SensitiveKind::Phone);
        assert_eq!(hits[1].2, SensitiveKind::Email);
        assert_eq!(hits[2].2, SensitiveKind::BankCard);
        assert!(scan_text("普通文字 12345").is_empty());
    }

    #[test]
    fn mosaic_changes_pixels_only_in_rect() {
        let mut frame = FrameBuffer::new(100, 40);
        frame.fill([200, 200, 200, 255]);
        frame.fill_rect(Rect::new(10, 10, 40, 20), [0, 0, 0, 255]);
        let before = frame.pixel(90, 35);
        apply_mosaic(&mut frame, &[RectSer { x: 10, y: 10, width: 40, height: 20 }]);
        assert_eq!(frame.pixel(90, 35), before);
    }

    #[test]
    fn char_rect_maps_inside_line() {
        let line = OcrLine {
            text: "call 13800138000 now".into(),
            rect: RectSer { x: 0, y: 0, width: 200, height: 20 },
            words: vec![
                OcrWord { text: "call".into(), rect: RectSer { x: 0, y: 0, width: 40, height: 20 }, confidence: 90.0 },
                OcrWord { text: "13800138000".into(), rect: RectSer { x: 50, y: 0, width: 110, height: 20 }, confidence: 90.0 },
                OcrWord { text: "now".into(), rect: RectSer { x: 170, y: 0, width: 30, height: 20 }, confidence: 90.0 },
            ],
            confidence: 90.0,
        };
        let hits = find_sensitive(&[line]);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rect.x, 50);
        assert_eq!(hits[0].rect.width, 110);
    }

    #[test]
    fn serialized_hit_never_contains_plaintext() {
        let line = OcrLine {
            text: "call 13800138000 now".into(),
            rect: RectSer { x: 0, y: 0, width: 200, height: 20 },
            words: Vec::new(),
            confidence: 90.0,
        };
        let hits = find_sensitive(&[line]);
        assert_eq!(hits[0].text, "13800138000"); // in-process only
        let json = serde_json::to_string(&hits).unwrap();
        assert!(!json.contains("13800138000"), "{json}");
        assert!(!json.contains("\"text\""), "{json}");
        assert!(json.contains("Phone"), "{json}");
        assert!(json.contains("\"rect\""), "{json}");
    }
}
