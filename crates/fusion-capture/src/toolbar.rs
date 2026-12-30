//! Completion toolbar + editing-phase state (pure logic, no platform
//! calls). After a drag selection finishes the overlay enters the
//! *editing* phase instead of pinning immediately: a toolbar under the
//! selection offers 贴图 (pin) / 复制 (copy) / 保存 (save) / 标注
//! (annotate) / 取消 (cancel). The native layer only draws
//! the rects computed here and forwards mouse/keyboard events; every
//! layout, hit-test, enable/disable and key-mapping decision lives in
//! this module so it is unit-testable off Windows.
//!
//! Coordinates are whatever space the caller works in (the overlay
//! passes overlay-local pixels: selection and bounds already shifted
//! by the virtual-screen origin), as long as selection, bounds and
//! hit points share it.
//!
//! The native editor enables annotation when allowed by the feature profile.

use crate::selection::{Point, Rect};

/// What a toolbar button / shortcut asks the native layer to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolbarAction {
    /// 贴图 — pin the crop as a floating window.
    Pin,
    /// 复制 — copy the crop to the clipboard.
    Copy,
    /// 保存 — write the crop as a BMP under Pictures/FusionDesk.
    Save,
    /// 标注 — enabled by the native editor when markup is available.
    Annotate,
    Translate,
    /// 取消 — abandon the capture.
    Cancel,
}

impl ToolbarAction {
    /// Buttons left-to-right, in display order.
    pub const ALL: [ToolbarAction; 6] = [
        ToolbarAction::Pin,
        ToolbarAction::Copy,
        ToolbarAction::Save,
        ToolbarAction::Annotate,
        ToolbarAction::Translate,
        ToolbarAction::Cancel,
    ];

    /// Button caption, shortcut hint included (标注 has none yet).
    pub fn label(self) -> &'static str {
        match self {
            ToolbarAction::Pin => "贴图 (P)",
            ToolbarAction::Copy => "复制 (C)",
            ToolbarAction::Save => "保存 (S)",
            ToolbarAction::Annotate => "标注",
            ToolbarAction::Translate => "在线翻译",
            ToolbarAction::Cancel => "取消 (Esc)",
        }
    }

    /// Hover tooltip, where one exists. Only the disabled 标注 slot
    /// needs one (it explains why it does nothing).
    pub fn tooltip(self) -> Option<&'static str> {
        match self {
            ToolbarAction::Annotate => Some(ANNOTATE_TOOLTIP),
            _ => None,
        }
    }

    /// Whether the action may run for a selection of this emptiness.
    /// An empty selection disables *every* button (nothing to pin,
    /// copy or save; 取消 is disabled too — Esc/right-click still
    /// abandon the flow at the keyboard level), and 标注 is disabled
    /// unconditionally until the annotation UI lands.
    pub fn is_enabled(self, selection_empty: bool) -> bool {
        !selection_empty && self != ToolbarAction::Annotate
    }
}

/// Tooltip on the reserved, disabled 标注 button.
pub const ANNOTATE_TOOLTIP: &str =
    "标注  1 画笔  2 矩形  3 箭头  4 马赛克  5 填充  6 文字  0 选择  Z 撤销  Y 重做";

// ---------------------------------------------------------------------------
// Layout
// ---------------------------------------------------------------------------

pub const BUTTON_WIDTH: i32 = 88;
pub const BUTTON_HEIGHT: i32 = 32;
pub const BUTTON_GAP: i32 = 6;
pub const BAR_PADDING: i32 = 8;
/// Gap between the selection edge and the toolbar.
pub const BAR_OFFSET: i32 = 5;
/// Height of the red error strip drawn under the toolbar. Space for
/// it is reserved during placement even when no error is showing, so
/// an error appearing never makes the toolbar jump.
pub const ERROR_BAR_HEIGHT: i32 = 26;
pub const ERROR_BAR_GAP: i32 = 4;
/// Height of the hover tooltip strip (标注 explanation).
pub const TOOLTIP_HEIGHT: i32 = 24;

/// One laid-out button: geometry plus everything the painter needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolbarButton {
    pub action: ToolbarAction,
    pub rect: Rect,
    pub enabled: bool,
}

impl ToolbarButton {
    pub fn label(&self) -> &'static str {
        self.action.label()
    }
    pub fn tooltip(&self) -> Option<&'static str> {
        self.action.tooltip()
    }
}

/// Full toolbar geometry for one selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolbarLayout {
    /// Toolbar background rect.
    pub bar: Rect,
    pub buttons: Vec<ToolbarButton>,
    /// Red error strip under the bar; draw it only when an error is
    /// set, but its space is always reserved by placement.
    pub error_bar: Rect,
    /// Tooltip strip (above the bar when it fits, else below the
    /// error strip); draw it only while a button with a tooltip is
    /// hovered.
    pub tooltip_bar: Rect,
}

impl ToolbarLayout {
    /// Button under `p`, enabled or not (hover/tooltip tracking needs
    /// the disabled 标注 button too). `None` outside every button —
    /// including bar padding and gaps.
    pub fn button_at(&self, p: Point) -> Option<&ToolbarButton> {
        self.buttons.iter().find(|b| b.rect.contains(p))
    }

    /// Action a click at `p` triggers: only an *enabled* button
    /// counts, so clicking 标注 (or anything with an empty selection)
    /// is a no-op rather than a surprise.
    pub fn action_at(&self, p: Point) -> Option<ToolbarAction> {
        self.button_at(p).filter(|b| b.enabled).map(|b| b.action)
    }
}

/// Lay the toolbar out for `selection` inside `bounds` (the overlay).
///
/// Place the toolbar below the selection, aligned with its left edge. If it
/// does not fit below, place it immediately above the selection
/// instead; finally clamped inside `bounds` on both axes (tiny
/// screens / edge selections). Buttons shrink (never below 24px)
/// when `bounds` is narrower than the natural bar width.
pub fn layout_toolbar(selection: Rect, bounds: Rect) -> ToolbarLayout {
    let sel = selection.normalized();
    let bounds = bounds.normalized();
    let n = ToolbarAction::ALL.len() as i32;

    let natural_w = n * BUTTON_WIDTH + (n - 1) * BUTTON_GAP + 2 * BAR_PADDING;
    let bar_w = natural_w.min(bounds.width.max(0));
    let inner = (bar_w - 2 * BAR_PADDING - (n - 1) * BUTTON_GAP).max(0);
    let btn_w = (inner / n).clamp(0, BUTTON_WIDTH);
    let bar_h = BUTTON_HEIGHT + 2 * BAR_PADDING;
    // Recompute from the (possibly shrunk) buttons so padding stays
    // symmetric instead of leaving a dead strip on the right.
    let bar_w = n * btn_w + (n - 1) * BUTTON_GAP + 2 * BAR_PADDING;

    // Horizontal: left edge aligned with the selection, clamped.
    let mut x = sel.x;
    x = x.clamp(bounds.x, (bounds.right() - bar_w).max(bounds.x));

    // Vertical: prefer below whenever the toolbar itself fits, else above,
    // then clamp (a selection filling the whole screen still gets a
    // reachable toolbar, overlapping the selection edge).
    let below_y = sel.bottom() + BAR_OFFSET;
    let below_need = bar_h;
    let mut y = if below_y + below_need <= bounds.bottom() {
        below_y
    } else if sel.y - BAR_OFFSET - bar_h >= bounds.y {
        sel.y - BAR_OFFSET - bar_h
    } else {
        sel.bottom() - bar_h - BAR_OFFSET
    };
    y = y.clamp(bounds.y, (bounds.bottom() - bar_h).max(bounds.y));

    let bar = Rect::new(x, y, bar_w, bar_h);
    let selection_empty = sel.is_empty();
    let buttons = ToolbarAction::ALL
        .iter()
        .enumerate()
        .map(|(i, &action)| ToolbarButton {
            action,
            rect: Rect::new(
                x + BAR_PADDING + i as i32 * (btn_w + BUTTON_GAP),
                y + BAR_PADDING,
                btn_w,
                BUTTON_HEIGHT,
            ),
            enabled: action.is_enabled(selection_empty),
        })
        .collect();

    let error_bar = Rect::new(
        x,
        if y + bar_h + ERROR_BAR_GAP + ERROR_BAR_HEIGHT <= bounds.bottom() {
            y + bar_h + ERROR_BAR_GAP
        } else {
            (y - ERROR_BAR_GAP - ERROR_BAR_HEIGHT).max(bounds.y)
        },
        bar_w,
        ERROR_BAR_HEIGHT,
    );
    // Tooltip above the bar when there is room, else under the error
    // strip, clamped either way.
    let tooltip_y = if y - ERROR_BAR_GAP - TOOLTIP_HEIGHT >= bounds.y {
        y - ERROR_BAR_GAP - TOOLTIP_HEIGHT
    } else {
        error_bar.bottom() + ERROR_BAR_GAP
    };
    let tooltip_bar = Rect::new(
        x,
        tooltip_y.clamp(bounds.y, (bounds.bottom() - TOOLTIP_HEIGHT).max(bounds.y)),
        bar_w,
        TOOLTIP_HEIGHT,
    );

    ToolbarLayout {
        bar,
        buttons,
        error_bar,
        tooltip_bar,
    }
}

// ---------------------------------------------------------------------------
// Keyboard
// ---------------------------------------------------------------------------

/// Keys the editing phase understands. The native layer maps VK codes
/// onto this; letter keys arrive already decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolbarKey {
    Char(char),
    Escape,
    Enter,
}

/// Shortcut mapping: P 贴图 / C 复制 / S 保存 / Esc 取消 / Enter 贴图
/// (confirm = pin, the historical default action). Case-insensitive;
/// anything else is not a toolbar shortcut.
pub fn action_for_key(key: ToolbarKey) -> Option<ToolbarAction> {
    match key {
        ToolbarKey::Escape => Some(ToolbarAction::Cancel),
        ToolbarKey::Enter => Some(ToolbarAction::Pin),
        ToolbarKey::Char(c) => match c.to_ascii_uppercase() {
            'P' => Some(ToolbarAction::Pin),
            'C' => Some(ToolbarAction::Copy),
            'S' => Some(ToolbarAction::Save),
            _ => None,
        },
    }
}

// ---------------------------------------------------------------------------
// Editing-phase state
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EditPhase {
    /// Still dragging / no selection yet; toolbar not shown.
    #[default]
    Selecting,
    /// Selection finished, toolbar shown, waiting for an action.
    Editing,
}

/// State of the post-selection editing phase.
///
/// The native layer executes the action this state hands back
/// (pin/copy/save/cancel). A failed execution is reported through
/// [`EditorState::set_error`]: the phase stays `Editing`, the error
/// shows in the red strip under the toolbar, and the same (or a
/// different) action can simply be retried. Only a success — or
/// cancel — ends the flow, and that decision is the caller's.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EditorState {
    phase: EditPhase,
    selection: Option<Rect>,
    hover: Option<ToolbarAction>,
    error: Option<String>,
}

impl EditorState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn phase(&self) -> EditPhase {
        self.phase
    }

    pub fn is_editing(&self) -> bool {
        self.phase == EditPhase::Editing
    }

    /// The finished selection, once editing. Kept even if empty so
    /// the toolbar can render its all-disabled state.
    pub fn selection(&self) -> Option<Rect> {
        self.selection
    }

    pub fn hover(&self) -> Option<ToolbarAction> {
        self.hover
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Drag finished with `rect`: enter editing, toolbar appears.
    /// Any previous error/hover is cleared (fresh selection).
    pub fn begin_editing(&mut self, rect: Rect) {
        self.phase = EditPhase::Editing;
        self.selection = Some(rect.normalized());
        self.hover = None;
        self.error = None;
    }

    /// Back to selecting (user pressed on empty overlay area to drag
    /// a fresh selection). Clears selection, hover and error.
    pub fn restart_selecting(&mut self) {
        *self = Self::default();
    }

    /// Current toolbar geometry, or `None` while still selecting.
    pub fn layout(&self, bounds: Rect) -> Option<ToolbarLayout> {
        if !self.is_editing() {
            return None;
        }
        Some(layout_toolbar(self.selection.unwrap_or_default(), bounds))
    }

    /// Mouse moved: update hover from the layout (disabled buttons
    /// hover too, for the 标注 tooltip; the painter highlights only
    /// enabled ones). Returns true when hover changed, i.e. a repaint
    /// is worthwhile.
    pub fn update_hover(&mut self, layout: &ToolbarLayout, p: Point) -> bool {
        let next = if self.is_editing() {
            layout.button_at(p).map(|b| b.action)
        } else {
            None
        };
        let changed = next != self.hover;
        self.hover = next;
        changed
    }

    /// Pointer left the overlay (WM_MOUSELEAVE): clear hover.
    /// Returns true when that changed anything.
    pub fn clear_hover(&mut self) -> bool {
        let changed = self.hover.is_some();
        self.hover = None;
        changed
    }

    /// Tooltip to show right now: the hovered button's, if it has one.
    pub fn active_tooltip(&self) -> Option<&'static str> {
        if !self.is_editing() {
            return None;
        }
        self.hover.and_then(|a| a.tooltip())
    }

    /// A click at `p`: the enabled action under it, if any. Clicks on
    /// disabled buttons / padding / outside the bar return `None`
    /// (the caller may treat an outside-bar click as re-select).
    pub fn click(&self, layout: &ToolbarLayout, p: Point) -> Option<ToolbarAction> {
        if !self.is_editing() {
            return None;
        }
        layout.action_at(p)
    }

    /// A key press. Shortcuts act only while editing a non-empty
    /// selection — in particular Enter/P/C/S with no (or an empty)
    /// selection complete nothing. Esc cancels from any phase: it is
    /// the flow-level abandon, not the (possibly disabled) button.
    pub fn key(&self, key: ToolbarKey) -> Option<ToolbarAction> {
        let action = action_for_key(key)?;
        if action == ToolbarAction::Cancel {
            return Some(action);
        }
        if !self.is_editing() || self.selection.map(|r| r.is_empty()).unwrap_or(true) {
            return None;
        }
        action.is_enabled(false).then_some(action)
    }

    /// Execution of an action failed: stay editing, show `message`
    /// in the error strip, allow retry. Hover is kept so the button
    /// the user just used stays highlighted.
    pub fn set_error(&mut self, message: impl Into<String>) {
        self.error = Some(message.into());
    }

    pub fn clear_error(&mut self) {
        self.error = None;
    }
}

// ---------------------------------------------------------------------------
// Save-to-file naming (保存 action)
// ---------------------------------------------------------------------------

/// Timestamped BMP file name for the 保存 action, e.g.
/// `FusionDesk_20261230_082742.bmp`. Pure formatting; the native
/// layer supplies local time and the Pictures/FusionDesk directory,
/// and de-duplicates same-second collisions.
pub fn bmp_file_name(
    year: u16,
    month: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
) -> String {
    format!("FusionDesk_{year:04}{month:02}{day:02}_{hour:02}{minute:02}{second:02}.bmp")
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOUNDS: Rect = Rect::new(0, 0, 1920, 1080);

    fn layout(sel: Rect) -> ToolbarLayout {
        layout_toolbar(sel, BOUNDS)
    }

    #[test]
    fn buttons_in_order_with_labels_and_annotate_disabled() {
        let l = layout(Rect::new(100, 100, 400, 300));
        let actions: Vec<_> = l.buttons.iter().map(|b| b.action).collect();
        assert_eq!(actions, ToolbarAction::ALL.to_vec());
        let labels: Vec<_> = l.buttons.iter().map(|b| b.label()).collect();
        assert_eq!(
            labels,
            [
                "贴图 (P)",
                "复制 (C)",
                "保存 (S)",
                "标注",
                "在线翻译",
                "取消 (Esc)"
            ]
        );
        for b in &l.buttons {
            assert_eq!(
                b.enabled,
                b.action != ToolbarAction::Annotate,
                "{:?} enabled state",
                b.action
            );
        }
        // Only 标注 carries a tooltip, and it says annotation UI is
        // not in this round.
        assert_eq!(ToolbarAction::Annotate.tooltip(), Some(ANNOTATE_TOOLTIP));
        assert!(ANNOTATE_TOOLTIP.contains("标注"));
        for a in ToolbarAction::ALL {
            if a != ToolbarAction::Annotate {
                assert_eq!(a.tooltip(), None);
            }
        }
    }

    #[test]
    fn empty_selection_disables_everything() {
        for sel in [Rect::new(100, 100, 0, 0), Rect::new(100, 100, 0, 50)] {
            let l = layout(sel);
            assert!(l.buttons.iter().all(|b| !b.enabled), "{sel:?}");
            // No click anywhere triggers an action...
            for b in &l.buttons {
                let center = Point::new(b.rect.x + 4, b.rect.y + 4);
                assert_eq!(l.action_at(center), None);
                // ...but hit-testing still finds the button (tooltip).
                assert_eq!(l.button_at(center).map(|b| b.action), Some(b.action));
            }
        }
    }

    #[test]
    fn layout_below_selection_left_aligned() {
        let sel = Rect::new(100, 100, 400, 300); // right=500, bottom=400
        let l = layout(sel);
        assert_eq!(l.bar.x, sel.x);
        assert_eq!(l.bar.y, sel.bottom() + BAR_OFFSET);
        assert_eq!(l.bar.height, BUTTON_HEIGHT + 2 * BAR_PADDING);
        // Buttons inside the bar, left-to-right, no overlap.
        for pair in l.buttons.windows(2) {
            assert!(pair[0].rect.right() <= pair[1].rect.x);
            assert_eq!(pair[1].rect.x - pair[0].rect.right(), BUTTON_GAP);
        }
        for b in &l.buttons {
            assert!(b.rect.x >= l.bar.x && b.rect.right() <= l.bar.right());
            assert!(b.rect.y >= l.bar.y && b.rect.bottom() <= l.bar.bottom());
        }
        // Error strip directly under the bar, same span.
        assert_eq!(l.error_bar.x, l.bar.x);
        assert_eq!(l.error_bar.width, l.bar.width);
        assert_eq!(l.error_bar.y, l.bar.bottom() + ERROR_BAR_GAP);
        assert_eq!(l.error_bar.height, ERROR_BAR_HEIGHT);
    }

    #[test]
    fn toolbar_needs_no_unused_error_space() {
        let b = Rect::new(1920, 200, 1600, 900);
        let h = BUTTON_HEIGHT + 2 * BAR_PADDING;
        let sel = Rect::new(2090, b.bottom() - BAR_OFFSET - h - 100, 210, 100);
        let layout = layout_toolbar(sel, b);
        assert_eq!(layout.bar.bottom(), b.bottom());
        assert_eq!(layout.bar.x, sel.x);
        assert!(layout.error_bar.bottom() <= layout.bar.y);
    }
    #[test]
    fn layout_flips_above_when_no_room_below() {
        // Selection bottom near the screen bottom: bar + reserved
        // error strip would overflow, so the toolbar goes above.
        let sel = Rect::new(100, 700, 400, 360); // bottom=1060 of 1080
        let l = layout(sel);
        assert_eq!(l.bar.bottom(), sel.y - BAR_OFFSET);
        assert!(l.bar.y >= BOUNDS.y);
        // Error strip still directly under the bar.
        assert_eq!(l.error_bar.y, l.bar.bottom() + ERROR_BAR_GAP);
    }

    #[test]
    fn layout_clamps_into_bounds_at_edges() {
        // Selection hard against the right/bottom edges.
        let sel = Rect::new(1800, 900, 120, 180);
        let l = layout(sel);
        assert!(l.bar.x >= BOUNDS.x && l.bar.right() <= BOUNDS.right());
        assert!(l.bar.y >= BOUNDS.y && l.bar.bottom() <= BOUNDS.bottom());
        assert!(l.error_bar.bottom() <= BOUNDS.bottom());
        assert!(l.tooltip_bar.bottom() <= BOUNDS.bottom());
        // Selection at the top-left corner: toolbar below it, x clamped.
        let l = layout(Rect::new(0, 0, 50, 50));
        assert_eq!(l.bar.x, BOUNDS.x);
        assert_eq!(l.bar.y, 50 + BAR_OFFSET);
        // Full-screen selection: toolbar still fully inside bounds.
        let l = layout(BOUNDS);
        assert!(l.bar.x >= 0 && l.bar.right() <= BOUNDS.right());
        assert!(l.bar.y >= 0 && l.bar.bottom() <= BOUNDS.bottom());
        // Negative-origin bounds (overlay-local space need not start
        // at 0,0 for the math to hold).
        let neg = Rect::new(-1920, -100, 3840, 1180);
        let l = layout_toolbar(Rect::new(-1900, 900, 300, 150), neg);
        assert!(l.bar.x >= neg.x && l.bar.right() <= neg.right());
        assert!(l.bar.y >= neg.y && l.bar.bottom() <= neg.bottom());
    }

    #[test]
    fn layout_shrinks_buttons_on_narrow_bounds() {
        let narrow = Rect::new(0, 0, 320, 600);
        let l = layout_toolbar(Rect::new(10, 10, 300, 200), narrow);
        assert!(l.bar.width <= narrow.width);
        assert!(l.bar.right() <= narrow.right());
        assert!(l.buttons.iter().all(|b| b.rect.width < BUTTON_WIDTH));
        assert!(l.buttons.iter().all(|b| b.rect.right() <= l.bar.right()));
    }

    #[test]
    fn hit_test_centers_gaps_and_padding() {
        let l = layout(Rect::new(100, 100, 400, 300));
        for b in &l.buttons {
            let center = Point::new(b.rect.x + b.rect.width / 2, b.rect.y + b.rect.height / 2);
            assert_eq!(l.button_at(center).map(|x| x.action), Some(b.action));
            if b.enabled {
                assert_eq!(l.action_at(center), Some(b.action));
            } else {
                // 标注: found for hover/tooltip, never actionable.
                assert_eq!(b.action, ToolbarAction::Annotate);
                assert_eq!(l.action_at(center), None);
            }
        }
        // Gap between buttons, bar padding, and outside the bar: miss.
        let gap = Point::new(l.buttons[0].rect.right() + 1, l.buttons[0].rect.y + 4);
        assert_eq!(l.button_at(gap), None);
        assert_eq!(l.button_at(Point::new(l.bar.x + 1, l.bar.y + 1)), None);
        assert_eq!(l.button_at(Point::new(l.bar.x - 1, l.bar.y)), None);
        assert_eq!(l.action_at(Point::new(0, 0)), None);
    }

    #[test]
    fn key_mapping() {
        assert_eq!(
            action_for_key(ToolbarKey::Char('P')),
            Some(ToolbarAction::Pin)
        );
        assert_eq!(
            action_for_key(ToolbarKey::Char('p')),
            Some(ToolbarAction::Pin)
        );
        assert_eq!(
            action_for_key(ToolbarKey::Char('C')),
            Some(ToolbarAction::Copy)
        );
        assert_eq!(
            action_for_key(ToolbarKey::Char('s')),
            Some(ToolbarAction::Save)
        );
        assert_eq!(
            action_for_key(ToolbarKey::Escape),
            Some(ToolbarAction::Cancel)
        );
        // Enter confirms = pin.
        assert_eq!(action_for_key(ToolbarKey::Enter), Some(ToolbarAction::Pin));
        assert_eq!(action_for_key(ToolbarKey::Char('X')), None);
        assert_eq!(action_for_key(ToolbarKey::Char('A')), None);
    }

    #[test]
    fn editor_enters_editing_and_dispatches_click_and_keys() {
        let mut e = EditorState::new();
        assert!(!e.is_editing());
        assert!(e.layout(BOUNDS).is_none());
        // Shortcuts do nothing before a selection exists (Enter with
        // an empty/no rect must not complete anything).
        assert_eq!(e.key(ToolbarKey::Enter), None);
        assert_eq!(e.key(ToolbarKey::Char('P')), None);
        // Esc still abandons from the selecting phase.
        assert_eq!(e.key(ToolbarKey::Escape), Some(ToolbarAction::Cancel));

        e.begin_editing(Rect::new(100, 100, 400, 300));
        assert!(e.is_editing());
        assert_eq!(e.selection(), Some(Rect::new(100, 100, 400, 300)));
        let l = e.layout(BOUNDS).unwrap();
        let pin_center = Point::new(l.buttons[0].rect.x + 4, l.buttons[0].rect.y + 4);
        assert_eq!(e.click(&l, pin_center), Some(ToolbarAction::Pin));
        assert_eq!(e.key(ToolbarKey::Char('C')), Some(ToolbarAction::Copy));
        assert_eq!(e.key(ToolbarKey::Char('S')), Some(ToolbarAction::Save));
        assert_eq!(e.key(ToolbarKey::Enter), Some(ToolbarAction::Pin));
        assert_eq!(e.key(ToolbarKey::Escape), Some(ToolbarAction::Cancel));
    }

    #[test]
    fn editor_empty_selection_blocks_actions_but_not_esc() {
        let mut e = EditorState::new();
        e.begin_editing(Rect::new(100, 100, 0, 0));
        let l = e.layout(BOUNDS).unwrap();
        assert!(l.buttons.iter().all(|b| !b.enabled));
        assert_eq!(e.key(ToolbarKey::Enter), None);
        assert_eq!(e.key(ToolbarKey::Char('P')), None);
        assert_eq!(e.key(ToolbarKey::Char('C')), None);
        assert_eq!(e.key(ToolbarKey::Char('S')), None);
        assert_eq!(e.key(ToolbarKey::Escape), Some(ToolbarAction::Cancel));
    }

    #[test]
    fn editor_hover_tracks_including_disabled_annotate() {
        let mut e = EditorState::new();
        e.begin_editing(Rect::new(100, 100, 400, 300));
        let l = e.layout(BOUNDS).unwrap();
        let center = |b: &ToolbarButton| {
            Point::new(b.rect.x + b.rect.width / 2, b.rect.y + b.rect.height / 2)
        };
        assert!(e.update_hover(&l, center(&l.buttons[0])));
        assert_eq!(e.hover(), Some(ToolbarAction::Pin));
        assert_eq!(e.active_tooltip(), None);
        // Same spot again: no change, no repaint needed.
        assert!(!e.update_hover(&l, center(&l.buttons[0])));
        // Hovering disabled 标注: hover registers, tooltip shows,
        // click still does nothing.
        let annotate = &l.buttons[3];
        assert_eq!(annotate.action, ToolbarAction::Annotate);
        assert!(e.update_hover(&l, center(annotate)));
        assert_eq!(e.hover(), Some(ToolbarAction::Annotate));
        assert_eq!(e.active_tooltip(), Some(ANNOTATE_TOOLTIP));
        assert_eq!(e.click(&l, center(annotate)), None);
        // Moving off the bar and leaving the window both clear hover.
        assert!(e.update_hover(&l, Point::new(0, 0)));
        assert_eq!(e.hover(), None);
        assert!(e.update_hover(&l, center(&l.buttons[1])));
        assert!(e.clear_hover());
        assert_eq!(e.hover(), None);
        assert!(!e.clear_hover());
    }

    #[test]
    fn editor_error_keeps_editing_and_allows_retry() {
        let mut e = EditorState::new();
        e.begin_editing(Rect::new(100, 100, 400, 300));
        e.set_error("保存失败：磁盘已满");
        assert!(e.is_editing(), "error must not leave the editing phase");
        assert_eq!(e.error(), Some("保存失败：磁盘已满"));
        assert_eq!(e.selection(), Some(Rect::new(100, 100, 400, 300)));
        // Retry the same action, or pick another: both still dispatch.
        assert_eq!(e.key(ToolbarKey::Char('S')), Some(ToolbarAction::Save));
        assert_eq!(e.key(ToolbarKey::Char('C')), Some(ToolbarAction::Copy));
        let l = e.layout(BOUNDS).unwrap();
        let save_center = Point::new(l.buttons[2].rect.x + 4, l.buttons[2].rect.y + 4);
        assert_eq!(e.click(&l, save_center), Some(ToolbarAction::Save));
        // A fresh selection clears the stale error.
        e.begin_editing(Rect::new(0, 0, 10, 10));
        assert_eq!(e.error(), None);
        // Restarting selection clears everything.
        e.set_error("x");
        e.restart_selecting();
        assert!(!e.is_editing());
        assert_eq!(e.selection(), None);
        assert_eq!(e.error(), None);
        assert_eq!(e.hover(), None);
    }

    #[test]
    fn bmp_file_name_is_timestamped() {
        assert_eq!(
            bmp_file_name(2026, 12, 30, 8, 27, 42),
            "FusionDesk_20261230_082742.bmp"
        );
        assert_eq!(
            bmp_file_name(2027, 1, 2, 0, 0, 5),
            "FusionDesk_20270102_000005.bmp"
        );
    }
}
