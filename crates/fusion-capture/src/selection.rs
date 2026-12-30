//! Selection geometry and state machine (pure logic, no platform calls).
//!
//! Coordinates are in *virtual screen* space: with multiple monitors the
//! origin is the top-left of the primary display, so monitors left of /
//! above it have negative coordinates. All clamping here respects that.

/// Integer point in virtual-screen coordinates (may be negative).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

impl Point {
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

/// Float point, used where sub-pixel anchoring matters (pin zoom).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct FPoint {
    pub x: f32,
    pub y: f32,
}

impl FPoint {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
    pub fn distance_to(self, other: FPoint) -> f32 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        (dx * dx + dy * dy).sqrt()
    }
}

impl From<Point> for FPoint {
    fn from(p: Point) -> Self {
        Self::new(p.x as f32, p.y as f32)
    }
}

/// Axis-aligned rectangle. `width`/`height` are non-negative for any rect
/// produced by [`Rect::from_points`] / [`Rect::normalized`]; the fields are
/// public so callers may construct one directly, hence helpers use `abs`
/// where a sign would otherwise break them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Normalized rect spanning two drag corners, whatever direction the
    /// user dragged (right-to-left, bottom-to-top, diagonal, ...).
    pub fn from_points(a: Point, b: Point) -> Self {
        Self {
            x: a.x.min(b.x),
            y: a.y.min(b.y),
            width: (a.x - b.x).abs(),
            height: (a.y - b.y).abs(),
        }
    }

    /// Same area with non-negative size (fixes a directly-built rect).
    pub fn normalized(self) -> Self {
        Self {
            x: if self.width < 0 {
                self.x + self.width
            } else {
                self.x
            },
            y: if self.height < 0 {
                self.y + self.height
            } else {
                self.y
            },
            width: self.width.abs(),
            height: self.height.abs(),
        }
    }

    pub fn left(self) -> i32 {
        self.normalized().x
    }
    pub fn top(self) -> i32 {
        self.normalized().y
    }
    /// Exclusive right edge.
    pub fn right(self) -> i32 {
        let r = self.normalized();
        r.x + r.width
    }
    /// Exclusive bottom edge.
    pub fn bottom(self) -> i32 {
        let r = self.normalized();
        r.y + r.height
    }

    pub fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    pub fn area(self) -> i64 {
        (self.width as i64).abs() * (self.height as i64).abs()
    }

    pub fn contains(self, p: Point) -> bool {
        let r = self.normalized();
        p.x >= r.x && p.x < r.x + r.width && p.y >= r.y && p.y < r.y + r.height
    }

    /// Overlap of two rects, or `None` when they do not intersect
    /// (touching edges count as no overlap: the result would be empty).
    pub fn intersect(self, other: Rect) -> Option<Rect> {
        let a = self.normalized();
        let b = other.normalized();
        let x = a.x.max(b.x);
        let y = a.y.max(b.y);
        let right = (a.x + a.width).min(b.x + b.width);
        let bottom = (a.y + a.height).min(b.y + b.height);
        if right <= x || bottom <= y {
            None
        } else {
            Some(Rect::new(x, y, right - x, bottom - y))
        }
    }

    /// Clamp this rect inside `bounds` (the virtual screen, whose origin
    /// may be negative). A rect larger than the bounds shrinks to fit;
    /// one completely outside collapses to an empty rect at the nearest
    /// edge, so callers can test `is_empty()` instead of handling `None`.
    pub fn clamp_to(self, bounds: Rect) -> Rect {
        let b = bounds.normalized();
        match self.intersect(b) {
            Some(r) => r,
            None => {
                let r = self.normalized();
                Rect::new(
                    r.x.clamp(b.x, b.x + b.width),
                    r.y.clamp(b.y, b.y + b.height),
                    0,
                    0,
                )
            }
        }
    }

    /// Clamp a point into `bounds`, inclusive of the far edge so a drag
    /// can reach the last pixel row/column (right/bottom are exclusive
    /// for rects, but a corner point may sit exactly on them).
    pub fn clamp_point(bounds: Rect, p: Point) -> Point {
        let b = bounds.normalized();
        Point::new(
            p.x.clamp(b.x, b.x + b.width),
            p.y.clamp(b.y, b.y + b.height),
        )
    }

    /// Human label shown next to the selection, e.g. `800 × 600`.
    pub fn size_label(self) -> String {
        format!("{} × {}", self.width.abs(), self.height.abs())
    }
}

/// Bounding rect of a set of monitor rects = the virtual screen.
/// Returns an empty rect at the origin for no monitors.
pub fn virtual_screen_bounds(monitors: &[Rect]) -> Rect {
    let mut iter = monitors.iter().map(|r| r.normalized());
    let Some(first) = iter.next() else {
        return Rect::default();
    };
    let (mut l, mut t, mut r, mut b) = (first.x, first.y, first.right(), first.bottom());
    for m in iter {
        l = l.min(m.x);
        t = t.min(m.y);
        r = r.max(m.right());
        b = b.max(m.bottom());
    }
    Rect::new(l, t, r - l, b - t)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// Selection state machine driven by the native overlay.
///
/// Transitions:
/// - `Idle` --left down--> `Dragging`
/// - `Dragging` --move--> `Dragging` (current corner follows, clamped)
/// - `Dragging` --left up--> `Selected(rect)`, or `Idle` for a plain
///   click with no area (nothing to capture)
/// - `Selected` --left down--> `Dragging` (start a fresh selection)
/// - any state --Esc / right button--> `Idle` (cancel)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelectionState {
    #[default]
    Idle,
    Dragging {
        anchor: Point,
        current: Point,
    },
    Selected(Rect),
}

impl SelectionState {
    pub fn mouse_down(&mut self, p: Point, button: MouseButton, bounds: Rect) {
        match button {
            MouseButton::Right => self.cancel(),
            MouseButton::Left => {
                let p = Rect::clamp_point(bounds, p);
                *self = SelectionState::Dragging {
                    anchor: p,
                    current: p,
                };
            }
            MouseButton::Middle => {}
        }
    }

    pub fn mouse_move(&mut self, p: Point, bounds: Rect) {
        if let SelectionState::Dragging { current, .. } = self {
            *current = Rect::clamp_point(bounds, p);
        }
    }

    /// Finish a drag. Returns the final rect when one was selected.
    pub fn mouse_up(&mut self, p: Point, bounds: Rect) -> Option<Rect> {
        if let SelectionState::Dragging { anchor, .. } = *self {
            let rect = Rect::from_points(anchor, Rect::clamp_point(bounds, p)).clamp_to(bounds);
            if rect.is_empty() {
                *self = SelectionState::Idle;
                None
            } else {
                *self = SelectionState::Selected(rect);
                Some(rect)
            }
        } else {
            None
        }
    }

    /// Esc key: cancel whatever is in progress.
    pub fn key_escape(&mut self) {
        self.cancel();
    }

    /// Right-click / Esc: back to `Idle`, discarding any selection.
    pub fn cancel(&mut self) {
        *self = SelectionState::Idle;
    }

    /// The rect to draw right now: live drag rect or final selection.
    pub fn rect(&self) -> Option<Rect> {
        match *self {
            SelectionState::Idle => None,
            SelectionState::Dragging { anchor, current } => {
                Some(Rect::from_points(anchor, current))
            }
            SelectionState::Selected(r) => Some(r),
        }
    }

    pub fn is_dragging(&self) -> bool {
        matches!(self, SelectionState::Dragging { .. })
    }
}

// ---------------------------------------------------------------------------
// DPI conversion (per-monitor scale, e.g. 1.0 / 1.25 / 1.5 / 2.0)
// ---------------------------------------------------------------------------

fn sane_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

pub fn logical_to_physical_point(p: Point, scale: f32) -> Point {
    let s = sane_scale(scale);
    Point::new(
        (p.x as f32 * s).round() as i32,
        (p.y as f32 * s).round() as i32,
    )
}

pub fn physical_to_logical_point(p: Point, scale: f32) -> Point {
    let s = sane_scale(scale);
    Point::new(
        (p.x as f32 / s).round() as i32,
        (p.y as f32 / s).round() as i32,
    )
}

/// Convert by edges (not origin+size) so adjacent logical rects stay
/// adjacent in physical space with no 1px gaps or overlaps.
pub fn logical_to_physical_rect(r: Rect, scale: f32) -> Rect {
    let r = r.normalized();
    let tl = logical_to_physical_point(Point::new(r.x, r.y), scale);
    let br = logical_to_physical_point(Point::new(r.right(), r.bottom()), scale);
    Rect::from_points(tl, br)
}

pub fn physical_to_logical_rect(r: Rect, scale: f32) -> Rect {
    let r = r.normalized();
    let tl = physical_to_logical_point(Point::new(r.x, r.y), scale);
    let br = physical_to_logical_point(Point::new(r.right(), r.bottom()), scale);
    Rect::from_points(tl, br)
}

/// One monitor: physical bounds in virtual-screen coordinates + its scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Monitor {
    pub bounds: Rect,
    pub scale: f32,
}

impl Monitor {
    pub fn new(bounds: Rect, scale: f32) -> Self {
        Self {
            bounds,
            scale: sane_scale(scale),
        }
    }
}

/// Scale of the monitor containing `p` (physical virtual coordinates);
/// 1.0 when no monitor contains it.
pub fn scale_for_point(monitors: &[Monitor], p: Point) -> f32 {
    monitors
        .iter()
        .find(|m| m.bounds.contains(p))
        .map(|m| sane_scale(m.scale))
        .unwrap_or(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Two monitors: primary 1920x1080 at origin, secondary 1280x1024 to
    // its left (negative x) and slightly above.
    fn bounds() -> Rect {
        virtual_screen_bounds(&[
            Rect::new(0, 0, 1920, 1080),
            Rect::new(-1280, -100, 1280, 1024),
        ])
    }

    #[test]
    fn virtual_bounds_include_negative_origin() {
        assert_eq!(bounds(), Rect::new(-1280, -100, 3200, 1180));
        assert_eq!(virtual_screen_bounds(&[]), Rect::default());
    }

    #[test]
    fn normalize_drag_any_direction() {
        let a = Point::new(100, 200);
        let b = Point::new(300, 50);
        let want = Rect::new(100, 50, 200, 150);
        assert_eq!(Rect::from_points(a, b), want);
        assert_eq!(Rect::from_points(b, a), want);
        assert_eq!(
            Rect::from_points(Point::new(300, 200), Point::new(100, 50)),
            want
        );
        assert_eq!(Rect::new(300, 200, -200, -150).normalized(), want);
    }

    #[test]
    fn clamp_to_virtual_screen_with_negative_coords() {
        let b = bounds();
        // Partially off the left/top of the secondary monitor.
        assert_eq!(
            Rect::new(-1400, -200, 400, 400).clamp_to(b),
            Rect::new(-1280, -100, 280, 300)
        );
        // Fully inside the negative region: untouched.
        let inside = Rect::new(-1000, 0, 200, 200);
        assert_eq!(inside.clamp_to(b), inside);
        // Larger than the whole virtual screen: shrinks to it.
        assert_eq!(Rect::new(-9999, -9999, 99999, 99999).clamp_to(b), b);
        // Completely outside: empty, pinned to nearest edge.
        let out = Rect::new(5000, 5000, 100, 100).clamp_to(b);
        assert!(out.is_empty());
        assert_eq!((out.x, out.y), (1920, 1080));
    }

    #[test]
    fn intersect_and_contains() {
        let a = Rect::new(-100, -100, 200, 200);
        assert_eq!(
            a.intersect(Rect::new(0, 0, 200, 200)),
            Some(Rect::new(0, 0, 100, 100))
        );
        assert_eq!(a.intersect(Rect::new(100, 0, 10, 10)), None); // touching
        assert!(a.contains(Point::new(-100, -100)));
        assert!(!a.contains(Point::new(100, 0))); // exclusive right edge
    }

    #[test]
    fn size_label_format() {
        assert_eq!(Rect::new(0, 0, 800, 600).size_label(), "800 × 600");
        assert_eq!(Rect::new(5, 5, -800, -600).size_label(), "800 × 600");
    }

    #[test]
    fn state_machine_full_drag() {
        let b = bounds();
        let mut s = SelectionState::Idle;
        s.mouse_down(Point::new(300, 300), MouseButton::Left, b);
        assert!(s.is_dragging());
        // Drag up-left (reverse direction) past the secondary monitor edge.
        s.mouse_move(Point::new(-2000, 100), b);
        assert_eq!(s.rect(), Some(Rect::new(-1280, 100, 1580, 200)));
        let done = s.mouse_up(Point::new(100, 100), b);
        assert_eq!(done, Some(Rect::new(100, 100, 200, 200)));
        assert_eq!(s, SelectionState::Selected(Rect::new(100, 100, 200, 200)));
    }

    #[test]
    fn click_without_area_returns_to_idle() {
        let b = bounds();
        let mut s = SelectionState::Idle;
        s.mouse_down(Point::new(10, 10), MouseButton::Left, b);
        assert_eq!(s.mouse_up(Point::new(10, 10), b), None);
        assert_eq!(s, SelectionState::Idle);
    }

    #[test]
    fn esc_and_right_click_cancel() {
        let b = bounds();
        let mut s = SelectionState::Idle;
        s.mouse_down(Point::new(0, 0), MouseButton::Left, b);
        s.mouse_move(Point::new(50, 50), b);
        s.key_escape();
        assert_eq!(s, SelectionState::Idle);
        assert_eq!(s.rect(), None);

        s.mouse_down(Point::new(0, 0), MouseButton::Left, b);
        s.mouse_up(Point::new(50, 50), b);
        assert!(matches!(s, SelectionState::Selected(_)));
        s.mouse_down(Point::new(20, 20), MouseButton::Right, b);
        assert_eq!(s, SelectionState::Idle);
    }

    #[test]
    fn selected_then_left_down_starts_new_drag() {
        let b = bounds();
        let mut s = SelectionState::Selected(Rect::new(0, 0, 10, 10));
        s.mouse_down(Point::new(-500, -50), MouseButton::Left, b);
        assert_eq!(
            s,
            SelectionState::Dragging {
                anchor: Point::new(-500, -50),
                current: Point::new(-500, -50)
            }
        );
    }

    #[test]
    fn dpi_point_round_trip() {
        for scale in [1.0f32, 1.25, 1.5, 2.0] {
            let logical = Point::new(800, 600);
            let physical = logical_to_physical_point(logical, scale);
            assert_eq!(
                physical,
                Point::new(
                    (800.0 * scale).round() as i32,
                    (600.0 * scale).round() as i32
                )
            );
            assert_eq!(physical_to_logical_point(physical, scale), logical);
        }
        // Negative coordinates scale too.
        assert_eq!(
            logical_to_physical_point(Point::new(-1280, -100), 1.5),
            Point::new(-1920, -150)
        );
        // Bogus scale falls back to 1.0 instead of producing garbage.
        assert_eq!(
            logical_to_physical_point(Point::new(7, 9), 0.0),
            Point::new(7, 9)
        );
        assert_eq!(
            physical_to_logical_point(Point::new(7, 9), f32::NAN),
            Point::new(7, 9)
        );
    }

    #[test]
    fn dpi_rect_edges_stay_adjacent() {
        // Two side-by-side logical rects at 125% must share an edge.
        let a = logical_to_physical_rect(Rect::new(0, 0, 101, 50), 1.25);
        let b = logical_to_physical_rect(Rect::new(101, 0, 101, 50), 1.25);
        assert_eq!(a.right(), b.left());
        let back = physical_to_logical_rect(a, 1.25);
        assert_eq!(back, Rect::new(0, 0, 101, 50));
    }

    #[test]
    fn per_monitor_scale_lookup() {
        let monitors = [
            Monitor::new(Rect::new(0, 0, 1920, 1080), 1.0),
            Monitor::new(Rect::new(-1920, 0, 1920, 1080), 1.5),
        ];
        assert_eq!(scale_for_point(&monitors, Point::new(100, 100)), 1.0);
        assert_eq!(scale_for_point(&monitors, Point::new(-100, 100)), 1.5);
        assert_eq!(scale_for_point(&monitors, Point::new(9999, 100)), 1.0);
    }
}
