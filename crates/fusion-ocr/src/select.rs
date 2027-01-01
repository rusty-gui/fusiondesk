//! Pin word selection (Live-Text style): OCR word boxes overlaid on a
//! pinned screenshot; drag selects a contiguous word range, Ctrl+A
//! selects all, Ctrl+C copies. Pure logic — the native pin window
//! feeds pointer events (already converted to image coordinates) and
//! paints `highlight_rects()`.

use crate::{OcrLine, RectSer};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinWordAction {
    None,
    /// Selection changed; repaint highlights + show the floating bar.
    SelectionChanged,
    /// Copy requested (Ctrl+C): native layer puts `selected_text()`
    /// on the clipboard.
    Copy,
}

#[derive(Debug, Clone)]
struct FlatWord {
    text: String,
    rect: RectSer,
    line: usize,
    continuation: bool,
}

#[derive(Debug, Clone, Default)]
pub struct WordSelection {
    words: Vec<FlatWord>,
    anchor: Option<usize>,
    focus: Option<usize>,
    dragging: bool,
    continuous: bool,
    start_stop: Option<usize>,
    image_mode: bool,
}

impl WordSelection {
    pub fn from_lines(lines: &[OcrLine]) -> Self {
        let mut words = Vec::new();
        for (li, line) in lines.iter().enumerate() {
            if line.words.is_empty() {
                if !line.text.trim().is_empty() {
                    words.push(FlatWord {
                        text: line.text.clone(),
                        rect: line.rect,
                        line: li,
                        continuation: false,
                    });
                }
            } else {
                for w in &line.words {
                    words.push(FlatWord {
                        text: w.text.clone(),
                        rect: w.rect,
                        line: li,
                        continuation: false,
                    });
                }
            }
        }
        Self {
            words,
            anchor: None,
            focus: None,
            dragging: false,
            ..Default::default()
        }
    }

    /// OCR supplies word bounds. Approximate character stops inside each word.
    pub fn continuous(self) -> Self {
        self.split_cells(None)
    }
    pub fn on_image(self, frame: &fusion_capture::FrameBuffer) -> Self {
        self.split_cells(Some(frame))
    }
    fn split_cells(mut self, frame: Option<&fusion_capture::FrameBuffer>) -> Self {
        self.image_mode = frame.is_some();
        let mut cells = Vec::new();
        for mut w in self.words {
            if let Some(f) = frame {
                fit_height(&mut w.rect, f);
            }
            let n = w.text.chars().count() as i32;
            let cuts = frame.and_then(|f| boundaries(&w, f));
            for (i, c) in w.text.chars().enumerate() {
                let at = |k: i32| {
                    cuts.as_ref()
                        .map_or_else(|| w.rect.x + k * w.rect.width / n, |c| c[k as usize])
                };
                let x = at(i as i32);
                cells.push(FlatWord {
                    text: c.to_string(),
                    line: w.line,
                    continuation: i != 0,
                    rect: RectSer {
                        x,
                        width: (at(i as i32 + 1) - x).max(1),
                        ..w.rect
                    },
                });
            }
        }
        self.words = cells;
        self.continuous = true;
        self.clear();
        self
    }

    pub fn word_count(&self) -> usize {
        self.words.len()
    }

    fn hit(&self, x: i32, y: i32) -> Option<usize> {
        // Exact hit first, then nearest word on the same visual row
        // (tolerance = half the word height) so drags don't drop out.
        if let Some(i) = self.words.iter().position(|w| {
            x >= w.rect.x
                && x < w.rect.x + w.rect.width
                && y >= w.rect.y
                && y < w.rect.y + w.rect.height
        }) {
            return Some(i);
        }
        if self.continuous {
            // Only start near text. During a drag, allow the pointer to run
            // through whitespace or beyond the last line without getting stuck.
            let first = self.words.first()?;
            let last = self.words.last()?;
            if self.dragging && y < first.rect.y {
                return Some(0);
            }
            if self.dragging && y >= last.rect.y + last.rect.height {
                return Some(self.words.len() - 1);
            }
            return self
                .words
                .iter()
                .enumerate()
                .filter_map(|(i, w)| {
                    let r = w.rect;
                    let dx = (r.x - x).max(x - r.x - r.width).max(0);
                    let dy = (r.y - y).max(y - r.y - r.height).max(0);
                    if !self.dragging && (dx > r.height.max(8) / 2 || dy > 3) {
                        return None;
                    }
                    Some(((dy, dx), i))
                })
                .min_by_key(|p| p.0)
                .map(|p| p.1);
        }
        self.words
            .iter()
            .enumerate()
            .filter(|(_, w)| {
                let cy = w.rect.y + w.rect.height / 2;
                (y - cy).abs() <= (w.rect.height / 2).max(6)
            })
            .min_by_key(|(_, w)| {
                let cx = w.rect.x + w.rect.width / 2;
                (x - cx).abs()
            })
            .map(|(i, _)| i)
    }

    fn stop(&self, i: usize, x: i32, y: i32) -> usize {
        let r = self.words[i].rect;
        if i == 0 && y < r.y - 3 {
            return 0;
        }
        if i + 1 == self.words.len() && y > r.y + r.height + 3 {
            return i + 1;
        }
        i + usize::from(x >= r.x + (r.width + 1) / 2)
    }
    pub fn extend(&mut self, right: bool) -> bool {
        let Some(f) = self.focus else { return false };
        self.focus = Some(if right {
            (f + 1).min(self.words.len() - 1)
        } else {
            f.saturating_sub(1)
        });
        true
    }
    pub fn pointer_down(&mut self, x: i32, y: i32) -> PinWordAction {
        match self.hit(x, y) {
            Some(i) => {
                self.start_stop = self.image_mode.then(|| self.stop(i, x, y));
                self.anchor = Some(i);
                self.focus = Some(i);
                self.dragging = true;
                PinWordAction::SelectionChanged
            }
            None => {
                self.clear();
                PinWordAction::SelectionChanged
            }
        }
    }

    pub fn pointer_move(&mut self, x: i32, y: i32) -> PinWordAction {
        if !self.dragging {
            return PinWordAction::None;
        }
        match self.hit(x, y) {
            Some(i) if self.start_stop.is_some() => {
                let a = self.start_stop.unwrap();
                let b = self.stop(i, x, y);
                let (lo, hi) = if a < b {
                    (a, b - 1)
                } else if a > b {
                    (a - 1, b)
                } else {
                    (i, i)
                };
                self.anchor = Some(lo);
                self.focus = Some(hi);
                PinWordAction::SelectionChanged
            }
            Some(i) if Some(i) != self.focus => {
                self.focus = Some(i);
                PinWordAction::SelectionChanged
            }
            _ => PinWordAction::None,
        }
    }

    pub fn pointer_up(&mut self) -> PinWordAction {
        self.dragging = false;
        PinWordAction::None
    }

    pub fn select_all(&mut self) -> PinWordAction {
        if self.words.is_empty() {
            return PinWordAction::None;
        }
        self.anchor = Some(0);
        self.focus = Some(self.words.len() - 1);
        PinWordAction::SelectionChanged
    }

    pub fn clear(&mut self) {
        self.anchor = None;
        self.focus = None;
        self.dragging = false;
    }

    fn range(&self) -> Option<(usize, usize)> {
        match (self.anchor, self.focus) {
            (Some(a), Some(f)) => Some((a.min(f), a.max(f))),
            _ => None,
        }
    }

    pub fn has_selection(&self) -> bool {
        self.range().is_some()
    }

    /// Selected text: words joined by space, lines by newline. CJK
    /// neighbours join without a space.
    pub fn selected_text(&self) -> String {
        let Some((a, b)) = self.range() else {
            return String::new();
        };
        let mut out = String::new();
        for i in a..=b {
            let w = &self.words[i];
            if i > a {
                let prev = &self.words[i - 1];
                if w.line != prev.line {
                    out.push('\n');
                } else if !w.continuation
                    && !(is_cjk(prev.text.chars().last()) && is_cjk(w.text.chars().next()))
                {
                    out.push(' ');
                }
            }
            out.push_str(&w.text);
        }
        out
    }

    pub fn highlight_rects(&self) -> Vec<RectSer> {
        match self.range() {
            Some((a, b)) => {
                let mut rows: Vec<RectSer> = Vec::new();
                for i in a..=b {
                    let w = &self.words[i];
                    if i > a && w.line == self.words[i - 1].line && self.continuous {
                        let row = rows.last_mut().unwrap();
                        let right = (row.x + row.width).max(w.rect.x + w.rect.width);
                        let bottom = (row.y + row.height).max(w.rect.y + w.rect.height);
                        row.x = row.x.min(w.rect.x);
                        row.y = row.y.min(w.rect.y);
                        row.width = right - row.x;
                        row.height = bottom - row.y;
                    } else {
                        rows.push(w.rect)
                    }
                }
                rows
            }
            None => Vec::new(),
        }
    }

    /// Floating action bar anchor: above the first selected word.
    pub fn action_bar_anchor(&self) -> Option<(i32, i32)> {
        self.range().map(|(a, _)| {
            let r = self.words[a].rect;
            (r.x, (r.y - 36).max(0))
        })
    }
}

// Rotated OCR baselines can clip the top of a letter or include blank rows.
// Follow the connected band of text around the middle of the reported word.
fn fit_height(r: &mut RectSer, f: &fusion_capture::FrameBuffer) {
    if r.height < 5
        || r.width < 1
        || r.x < 0
        || r.y < 0
        || r.x + r.width > f.width as i32
        || r.y + r.height > f.height as i32
    {
        return;
    }
    let margin = r.height / 3;
    let top = (r.y - margin).max(0);
    let bottom = (r.y + r.height + margin).min(f.height as i32);
    let left = (r.x - 2).max(0);
    let right = (r.x + r.width + 2).min(f.width as i32);
    let mut rows = Vec::new();
    for y in top..bottom {
        let mut low = 255;
        let mut high = 0;
        for x in left..right {
            let Some([b, g, red, _]) = f.pixel(x as u32, y as u32) else {
                return;
            };
            let l = (red as i32 * 3 + g as i32 * 6 + b as i32) / 10;
            low = low.min(l);
            high = high.max(l);
        }
        if high - low >= 28 {
            rows.push(y)
        }
    }
    let mid = r.y + r.height / 2;
    let Some(index) = rows.iter().position(|&y| y >= mid) else {
        return;
    };
    let mut a = index;
    let mut b = index;
    let gap = (r.height / 6).max(2);
    while a > 0 && rows[a] - rows[a - 1] <= gap {
        a -= 1
    }
    while b + 1 < rows.len() && rows[b + 1] - rows[b] <= gap {
        b += 1
    }
    let h = rows[b] - rows[a] + 1;
    if h >= r.height / 2 && h <= r.height + margin {
        r.y = (rows[a] - 2).max(0);
        r.height = (rows[b] + 3).min(f.height as i32) - r.y;
    }
}

// Windows supplies word bounds. Find the whitespace between glyphs by
// measuring vertical contrast, independent of light/dark background.
fn boundaries(w: &FlatWord, f: &fusion_capture::FrameBuffer) -> Option<Vec<i32>> {
    let r = w.rect;
    let n = w.text.chars().count();
    if n < 2
        || r.width < n as i32
        || r.height < 2
        || r.x < 0
        || r.y < 0
        || r.x + r.width > f.width as i32
        || r.y + r.height > f.height as i32
    {
        return None;
    }
    let end = r.x + r.width;
    let mut gaps = Vec::new();
    let mut start = None;
    let mut ink = false;
    for x in r.x..end {
        let mut low = 255;
        let mut high = 0;
        for y in (r.y - 1).max(0)..(r.y + r.height + 1).min(f.height as i32) {
            let [b, g, red, _] = f.pixel(x as u32, y as u32)?;
            let l = (red as i32 * 3 + g as i32 * 6 + b as i32) / 10;
            low = low.min(l);
            high = high.max(l);
        }
        if high - low >= 28 {
            if let Some(first) = start.take() {
                gaps.push((first + x) / 2)
            }
            ink = true;
        } else if ink && start.is_none() {
            start = Some(x)
        }
    }
    let mut cuts = vec![r.x];
    if gaps.len() == n - 1 && w.text.is_ascii() {
        cuts.extend(gaps);
    } else {
        // Touching letters, punctuation, and internal gaps in ideographs.
        let widths: Vec<i64> = w
            .text
            .chars()
            .map(|c| match c {
                'i' | 'l' | 'I' | '!' | '.' | ',' | ':' | ';' | '|' => 24,
                'r' | 't' | 'f' | 'j' => 34,
                'm' | 'w' | 'M' | 'W' => 84,
                'A'..='Z' => 67,
                _ if c.is_ascii() => 54,
                _ => 100,
            })
            .collect();
        let total: i64 = widths.iter().sum();
        let mut sum = 0;
        for i in 1..n {
            sum += widths[i - 1];
            let target = r.x + ((sum * r.width as i64 + total / 2) / total) as i32;
            let radius =
                ((widths[i - 1].min(widths[i]) * r.width as i64 / total) as i32 / 3).max(1);
            let min = cuts[i - 1] + 1;
            let max = end - (n - i) as i32;
            let pos = gaps
                .iter()
                .copied()
                .filter(|&x| x >= min && x <= max && (x - target).abs() <= radius)
                .min_by_key(|x| (x - target).abs())
                .unwrap_or(target.clamp(min, max));
            cuts.push(pos);
        }
    }
    cuts.push(end);
    Some(cuts)
}
fn is_cjk(c: Option<char>) -> bool {
    matches!(c, Some('\u{4e00}'..='\u{9fff}' | '\u{3400}'..='\u{4dbf}'))
}

/// Actions on the floating bar over a pin selection. Anki export is a
/// placeholder until the vocab module lands (translate.vocab).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionAction {
    Copy,
    Translate,
    Speak,
    Anki,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::OcrWord;

    fn lines() -> Vec<OcrLine> {
        vec![
            OcrLine {
                text: "hello brave world".into(),
                rect: RectSer {
                    x: 0,
                    y: 0,
                    width: 300,
                    height: 20,
                },
                words: ["hello", "brave", "world"]
                    .iter()
                    .enumerate()
                    .map(|(i, t)| OcrWord {
                        text: t.to_string(),
                        rect: RectSer {
                            x: i as i32 * 100,
                            y: 0,
                            width: 90,
                            height: 20,
                        },
                        confidence: 95.0,
                    })
                    .collect(),
                confidence: 95.0,
            },
            OcrLine {
                text: "你好世界".into(),
                rect: RectSer {
                    x: 0,
                    y: 30,
                    width: 100,
                    height: 20,
                },
                words: vec![
                    OcrWord {
                        text: "你好".into(),
                        rect: RectSer {
                            x: 0,
                            y: 30,
                            width: 50,
                            height: 20,
                        },
                        confidence: 95.0,
                    },
                    OcrWord {
                        text: "世界".into(),
                        rect: RectSer {
                            x: 50,
                            y: 30,
                            width: 50,
                            height: 20,
                        },
                        confidence: 95.0,
                    },
                ],
                confidence: 95.0,
            },
        ]
    }

    #[test]
    fn continuous_partial_and_reverse() {
        let mut sel = WordSelection::from_lines(&lines()).continuous();
        sel.pointer_down(26, 35);
        sel.pointer_move(40, 10);
        assert_eq!(sel.selected_text(), "llo brave world\n你好");
        assert_eq!(sel.highlight_rects().len(), 2);
        sel.pointer_up();
        sel.pointer_down(20, 10);
        sel.pointer_move(55, 10);
        assert_eq!(sel.selected_text(), "ell");
    }

    #[test]
    fn continuous_whitespace_and_bounds() {
        let mut s = WordSelection::from_lines(&lines()).continuous();
        s.pointer_down(500, 10);
        assert!(!s.has_selection());
        s.pointer_down(40, 10);
        s.pointer_move(-50, -1);
        assert_eq!(s.selected_text(), "hel");
        s.pointer_move(0, 100);
        assert_eq!(s.selected_text(), "llo brave world\n你好世界");
    }

    #[test]
    fn image_selection_proportional_and_reverse() {
        let mut f = fusion_capture::FrameBuffer::new(300, 60);
        f.fill([255; 4]);
        let mut data = lines();
        data[0].words[0].text = "Wi".into();
        for x in (0..64).chain(76..90) {
            let i = x * 4 + f.stride;
            f.pixels[i..i + 3].fill(0);
        }
        let mut sel = WordSelection::from_lines(&data).on_image(&f);
        sel.pointer_down(71, 10);
        sel.pointer_move(89, 10);
        sel.pointer_up();
        assert_eq!(sel.selected_text(), "i");
        assert_eq!(sel.highlight_rects()[0].x, 70);
        sel.extend(false);
        assert_eq!(sel.selected_text(), "Wi");
        sel.pointer_down(69, 10);
        sel.pointer_move(0, 10);
        sel.pointer_up();
        assert_eq!(sel.selected_text(), "W");
        sel.pointer_down(48, 40);
        sel.pointer_move(26, 40);
        sel.pointer_up();
        assert_eq!(sel.selected_text(), "好");
    }

    #[test]
    fn drag_selects_range() {
        let mut sel = WordSelection::from_lines(&lines());
        sel.pointer_down(10, 10);
        sel.pointer_move(210, 10);
        sel.pointer_up();
        assert_eq!(sel.selected_text(), "hello brave world");
        assert_eq!(sel.highlight_rects().len(), 3);
    }

    #[test]
    fn reverse_drag_and_select_all() {
        let mut sel = WordSelection::from_lines(&lines());
        sel.pointer_down(210, 10);
        sel.pointer_move(110, 10);
        assert_eq!(sel.selected_text(), "brave world");
        sel.select_all();
        assert_eq!(sel.selected_text(), "hello brave world\n你好世界");
    }

    #[test]
    fn click_empty_clears() {
        let mut sel = WordSelection::from_lines(&lines());
        sel.select_all();
        sel.pointer_down(500, 500);
        assert!(!sel.has_selection());
        assert_eq!(sel.selected_text(), "");
    }
}
