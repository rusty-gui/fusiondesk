//! Pinned-screenshot window state (pure logic).
//!
//! A pin floats the captured image on screen: drag to move, wheel to
//! zoom around the cursor, adjust opacity, double-click to close.
//! The native layer owns the actual window; this is the math it applies.

use crate::selection::FPoint;

pub const MIN_SCALE: f32 = 0.1;
pub const MAX_SCALE: f32 = 4.0;
pub const MIN_OPACITY: f32 = 0.4;
pub const MAX_OPACITY: f32 = 1.0;
/// Two clicks closer than this in time may be a double-click...
pub const DOUBLE_CLICK_MAX_MS: u64 = 400;
/// ...provided the cursor barely moved between them (logical px).
pub const DOUBLE_CLICK_MAX_DIST: f32 = 6.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinAction {
    None,
    /// Double-click: the native layer should close the pin window.
    Close,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PinState {
    /// Top-left of the pin window in screen coordinates (float so zoom
    /// anchoring does not accumulate rounding drift).
    pub pos: FPoint,
    pub scale: f32,
    pub opacity: f32,
    /// Captured image size at scale 1.0.
    pub original_size: (u32, u32),
    /// Cursor offset from `pos` while dragging, `None` when not dragging.
    drag_offset: Option<FPoint>,
    /// (timestamp_ms, position) of the previous click, for double-click.
    last_click: Option<(u64, FPoint)>,
}

impl PinState {
    pub fn new(pos: FPoint, original_size: (u32, u32)) -> Self {
        Self {
            pos,
            scale: 1.0,
            opacity: 1.0,
            original_size,
            drag_offset: None,
            last_click: None,
        }
    }

    /// On-screen size at the current scale (at least 1x1).
    pub fn display_size(&self) -> (u32, u32) {
        let (w, h) = self.display_size_f();
        ((w.round() as u32).max(1), (h.round() as u32).max(1))
    }

    pub fn display_size_f(&self) -> (f32, f32) {
        (
            self.original_size.0 as f32 * self.scale,
            self.original_size.1 as f32 * self.scale,
        )
    }

    pub fn contains(&self, cursor: FPoint) -> bool {
        let (w, h) = self.display_size_f();
        cursor.x >= self.pos.x
            && cursor.x < self.pos.x + w
            && cursor.y >= self.pos.y
            && cursor.y < self.pos.y + h
    }

    // -- dragging ---------------------------------------------------------

    pub fn begin_drag(&mut self, cursor: FPoint) {
        self.drag_offset = Some(FPoint::new(cursor.x - self.pos.x, cursor.y - self.pos.y));
    }

    pub fn drag_to(&mut self, cursor: FPoint) {
        if let Some(off) = self.drag_offset {
            self.pos = FPoint::new(cursor.x - off.x, cursor.y - off.y);
        }
    }

    pub fn end_drag(&mut self) {
        self.drag_offset = None;
    }

    pub fn is_dragging(&self) -> bool {
        self.drag_offset.is_some()
    }

    pub fn move_by(&mut self, dx: f32, dy: f32) {
        self.pos.x += dx;
        self.pos.y += dy;
    }

    // -- zoom / opacity ---------------------------------------------------

    /// Zoom by `factor` (>1 in, <1 out), keeping the image point under
    /// `cursor` fixed on screen. Scale clamps to [0.1, 4.0]; when the
    /// clamp bites, anchoring uses the clamped scale so the pin does
    /// not jump.
    pub fn zoom_at(&mut self, cursor: FPoint, factor: f32) {
        if !factor.is_finite() || factor <= 0.0 {
            return;
        }
        let old = self.scale;
        let new = (old * factor).clamp(MIN_SCALE, MAX_SCALE);
        if (new - old).abs() < f32::EPSILON {
            return;
        }
        let ratio = new / old;
        self.pos = FPoint::new(
            cursor.x - (cursor.x - self.pos.x) * ratio,
            cursor.y - (cursor.y - self.pos.y) * ratio,
        );
        self.scale = new;
    }

    /// Mouse-wheel zoom: each notch (`delta` = ±1, sign = direction)
    /// scales by 10%. Fractional deltas (precision wheels) work too.
    pub fn on_wheel(&mut self, cursor: FPoint, delta: f32) {
        self.zoom_at(cursor, 1.1f32.powf(delta));
    }

    pub fn set_scale(&mut self, scale: f32) {
        if scale.is_finite() {
            self.scale = scale.clamp(MIN_SCALE, MAX_SCALE);
        }
    }

    pub fn set_opacity(&mut self, opacity: f32) {
        if opacity.is_finite() {
            self.opacity = opacity.clamp(MIN_OPACITY, MAX_OPACITY);
        }
    }

    pub fn adjust_opacity(&mut self, delta: f32) {
        self.set_opacity(self.opacity + delta);
    }

    // -- double-click to close -------------------------------------------

    /// Pure double-click predicate (also used directly by tests/tools).
    pub fn is_double_click(prev_ms: u64, prev_pos: FPoint, now_ms: u64, pos: FPoint) -> bool {
        now_ms >= prev_ms
            && now_ms - prev_ms < DOUBLE_CLICK_MAX_MS
            && prev_pos.distance_to(pos) <= DOUBLE_CLICK_MAX_DIST
    }

    /// Register a click; returns `Close` on a double-click (and resets,
    /// so a third click starts a fresh pair instead of closing again).
    pub fn register_click(&mut self, now_ms: u64, pos: FPoint) -> PinAction {
        if let Some((prev_ms, prev_pos)) = self.last_click {
            if Self::is_double_click(prev_ms, prev_pos, now_ms, pos) {
                self.last_click = None;
                return PinAction::Close;
            }
        }
        self.last_click = Some((now_ms, pos));
        PinAction::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pin() -> PinState {
        PinState::new(FPoint::new(100.0, 100.0), (800, 600))
    }

    #[test]
    fn display_size_scales_and_floors_at_one() {
        let mut p = pin();
        assert_eq!(p.display_size(), (800, 600));
        p.set_scale(0.5);
        assert_eq!(p.display_size(), (400, 300));
        p.set_scale(2.0);
        assert_eq!(p.display_size(), (1600, 1200));
        let tiny = PinState::new(FPoint::default(), (3, 3));
        let mut tiny = tiny;
        tiny.set_scale(MIN_SCALE);
        assert_eq!(tiny.display_size(), (1, 1));
    }

    #[test]
    fn drag_moves_by_cursor_offset() {
        let mut p = pin();
        p.drag_to(FPoint::new(500.0, 500.0)); // not dragging: no-op
        assert_eq!(p.pos, FPoint::new(100.0, 100.0));
        p.begin_drag(FPoint::new(150.0, 130.0)); // grab 50,30 inside
        assert!(p.is_dragging());
        p.drag_to(FPoint::new(250.0, 230.0));
        assert_eq!(p.pos, FPoint::new(200.0, 200.0));
        p.end_drag();
        p.drag_to(FPoint::new(0.0, 0.0));
        assert_eq!(p.pos, FPoint::new(200.0, 200.0));
        p.move_by(-10.0, 5.0);
        assert_eq!(p.pos, FPoint::new(190.0, 205.0));
    }

    #[test]
    fn zoom_keeps_cursor_anchor_fixed() {
        let mut p = pin();
        let cursor = FPoint::new(300.0, 250.0); // 200,150 into the image
        p.zoom_at(cursor, 2.0);
        assert_eq!(p.scale, 2.0);
        // The anchored image point (200,150 at scale 1) is now at
        // pos + 2*(200,150) and must still sit under the cursor.
        assert_eq!(p.pos, FPoint::new(-100.0, -50.0));
        assert_eq!(p.pos.x + 200.0 * p.scale, cursor.x);
        assert_eq!(p.pos.y + 150.0 * p.scale, cursor.y);
        // Zoom back out around the same cursor restores the origin.
        p.zoom_at(cursor, 0.5);
        assert_eq!(p.scale, 1.0);
        assert_eq!(p.pos, FPoint::new(100.0, 100.0));
    }

    #[test]
    fn zoom_clamps_without_jumping() {
        let mut p = pin();
        let cursor = FPoint::new(100.0, 100.0); // exactly at the corner
        p.zoom_at(cursor, 100.0);
        assert_eq!(p.scale, MAX_SCALE);
        assert_eq!(p.pos, cursor); // corner anchor: pos unchanged
        p.zoom_at(cursor, 100.0); // already at max: no movement at all
        assert_eq!(p.scale, MAX_SCALE);
        assert_eq!(p.pos, cursor);
        p.zoom_at(cursor, 0.0001);
        assert_eq!(p.scale, MIN_SCALE);
        // Invalid factors are ignored.
        p.zoom_at(cursor, 0.0);
        p.zoom_at(cursor, f32::NAN);
        assert_eq!(p.scale, MIN_SCALE);
    }

    #[test]
    fn wheel_zoom_and_opacity_clamp() {
        let mut p = pin();
        p.on_wheel(FPoint::new(100.0, 100.0), 1.0);
        assert!((p.scale - 1.1).abs() < 1e-6);
        p.on_wheel(FPoint::new(100.0, 100.0), -1.0);
        assert!((p.scale - 1.0).abs() < 1e-6);

        p.set_opacity(0.1);
        assert_eq!(p.opacity, MIN_OPACITY);
        p.set_opacity(2.0);
        assert_eq!(p.opacity, MAX_OPACITY);
        p.adjust_opacity(-0.25);
        assert!((p.opacity - 0.75).abs() < 1e-6);
        p.adjust_opacity(-1.0);
        assert_eq!(p.opacity, MIN_OPACITY);
    }

    #[test]
    fn contains_uses_display_size() {
        let mut p = pin();
        assert!(p.contains(FPoint::new(100.0, 100.0)));
        assert!(p.contains(FPoint::new(899.0, 699.0)));
        assert!(!p.contains(FPoint::new(900.0, 100.0)));
        p.set_scale(0.5);
        assert!(!p.contains(FPoint::new(600.0, 100.0)));
        assert!(p.contains(FPoint::new(499.0, 399.0)));
    }

    #[test]
    fn double_click_timing_and_distance() {
        let a = FPoint::new(200.0, 200.0);
        assert!(PinState::is_double_click(1000, a, 1300, a));
        assert!(PinState::is_double_click(
            1000,
            a,
            1399,
            FPoint::new(204.0, 203.0)
        ));
        // Exactly 400ms is not "< 400ms".
        assert!(!PinState::is_double_click(1000, a, 1400, a));
        // Too far apart.
        assert!(!PinState::is_double_click(
            1000,
            a,
            1100,
            FPoint::new(220.0, 200.0)
        ));
        // Clock going backwards never counts.
        assert!(!PinState::is_double_click(1000, a, 900, a));
    }

    #[test]
    fn register_click_closes_on_double_and_resets() {
        let mut p = pin();
        let at = FPoint::new(200.0, 200.0);
        assert_eq!(p.register_click(1000, at), PinAction::None);
        assert_eq!(p.register_click(1200, at), PinAction::Close);
        // Third click is a fresh first click, not another close.
        assert_eq!(p.register_click(1300, at), PinAction::None);
        // Slow pair does not close; the second click becomes the new first.
        assert_eq!(p.register_click(2000, at), PinAction::None);
        assert_eq!(p.register_click(2100, at), PinAction::Close);
    }
}
