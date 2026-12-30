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
}

#[derive(Debug, Clone, Default)]
pub struct WordSelection {
    words: Vec<FlatWord>,
    anchor: Option<usize>,
    focus: Option<usize>,
    dragging: bool,
}

impl WordSelection {
    pub fn from_lines(lines: &[OcrLine]) -> Self {
        let mut words = Vec::new();
        for (li, line) in lines.iter().enumerate() {
            if line.words.is_empty() {
                if !line.text.trim().is_empty() {
                    words.push(FlatWord { text: line.text.clone(), rect: line.rect, line: li });
                }
            } else {
                for w in &line.words {
                    words.push(FlatWord { text: w.text.clone(), rect: w.rect, line: li });
                }
            }
        }
        Self { words, anchor: None, focus: None, dragging: false }
    }

    pub fn word_count(&self) -> usize {
        self.words.len()
    }

    fn hit(&self, x: i32, y: i32) -> Option<usize> {
        // Exact hit first, then nearest word on the same visual row
        // (tolerance = half the word height) so drags don't drop out.
        if let Some(i) = self.words.iter().position(|w| {
            x >= w.rect.x && x < w.rect.x + w.rect.width && y >= w.rect.y && y < w.rect.y + w.rect.height
        }) {
            return Some(i);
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

    pub fn pointer_down(&mut self, x: i32, y: i32) -> PinWordAction {
        match self.hit(x, y) {
            Some(i) => {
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
        let Some((a, b)) = self.range() else { return String::new() };
        let mut out = String::new();
        for i in a..=b {
            let w = &self.words[i];
            if i > a {
                let prev = &self.words[i - 1];
                if w.line != prev.line {
                    out.push('\n');
                } else if !(is_cjk(prev.text.chars().last()) && is_cjk(w.text.chars().next())) {
                    out.push(' ');
                }
            }
            out.push_str(&w.text);
        }
        out
    }

    pub fn highlight_rects(&self) -> Vec<RectSer> {
        match self.range() {
            Some((a, b)) => self.words[a..=b].iter().map(|w| w.rect).collect(),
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
                rect: RectSer { x: 0, y: 0, width: 300, height: 20 },
                words: ["hello", "brave", "world"]
                    .iter()
                    .enumerate()
                    .map(|(i, t)| OcrWord {
                        text: t.to_string(),
                        rect: RectSer { x: i as i32 * 100, y: 0, width: 90, height: 20 },
                        confidence: 95.0,
                    })
                    .collect(),
                confidence: 95.0,
            },
            OcrLine {
                text: "你好世界".into(),
                rect: RectSer { x: 0, y: 30, width: 100, height: 20 },
                words: vec![
                    OcrWord { text: "你好".into(), rect: RectSer { x: 0, y: 30, width: 50, height: 20 }, confidence: 95.0 },
                    OcrWord { text: "世界".into(), rect: RectSer { x: 50, y: 30, width: 50, height: 20 }, confidence: 95.0 },
                ],
                confidence: 95.0,
            },
        ]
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
