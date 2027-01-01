//! Annotation model + software rasterizer (pure logic).
//!
//! Items are stored as vector data (so undo/redo and re-rendering at a
//! different scale stay trivial) and painted onto a [`FrameBuffer`] by
//! [`AnnotationDoc::rasterize`]. Coordinates are image pixels, origin at
//! the captured image's top-left.
//!
//! Text uses a built-in 5x7 ASCII bitmap font — no font files, works
//! identically everywhere. Non-ASCII characters (e.g. CJK) are drawn as
//! a hollow box placeholder; real CJK text rendering is the native
//! layer's job (it can draw with the OS text stack over the same doc).

use crate::image::FrameBuffer;
use crate::selection::{Point, Rect};

/// RGBA color (converted to the buffer's BGRA layout when painting).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
    pub const RED: Color = Color::rgb(255, 59, 48);
    pub const GREEN: Color = Color::rgb(52, 199, 89);
    pub const BLUE: Color = Color::rgb(0, 122, 255);
    pub const YELLOW: Color = Color::rgb(255, 204, 0);
    pub const BLACK: Color = Color::rgb(0, 0, 0);
    pub const WHITE: Color = Color::rgb(255, 255, 255);

    pub fn to_bgra(self) -> [u8; 4] {
        [self.b, self.g, self.r, self.a]
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum AnnotationItem {
    Rect {
        rect: Rect,
        color: Color,
        width: u32,
    },
    Arrow {
        from: Point,
        to: Point,
        color: Color,
        width: u32,
    },
    Pen {
        points: Vec<Point>,
        color: Color,
        width: u32,
    },
    /// `size` is the approximate glyph height in pixels (the 5x7 font
    /// is scaled by `max(1, size / 7)`).
    Text {
        face: String,
        pos: Point,
        text: String,
        color: Color,
        size: u32,
    },
    /// Pixelate `rect` into `block`x`block` averaged cells.
    Mosaic {
        rect: Rect,
        block: u32,
    },
    Inpaint {
        rect: Rect,
    },
}

/// Ordered annotation list with undo/redo.
///
/// `add` clears the redo stack (standard editor semantics: a new edit
/// invalidates the undone future).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AnnotationDoc {
    items: Vec<AnnotationItem>,
    /// Undoable actions, in order (mirrors `items`; kept separate so
    /// future non-item actions — move, delete — have somewhere to live).
    undo_stack: Vec<AnnotationItem>,
    /// Undone actions available to redo, most recent last.
    redo_stack: Vec<AnnotationItem>,
}

impl AnnotationDoc {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn items(&self) -> &[AnnotationItem] {
        &self.items
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn add(&mut self, item: AnnotationItem) {
        self.undo_stack.push(item.clone());
        self.items.push(item);
        self.redo_stack.clear();
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Remove the most recent item. Returns `false` when nothing to undo.
    pub fn undo(&mut self) -> bool {
        match self.undo_stack.pop() {
            Some(item) => {
                self.items.pop();
                self.redo_stack.push(item);
                true
            }
            None => false,
        }
    }

    /// Re-apply the most recently undone item.
    pub fn redo(&mut self) -> bool {
        match self.redo_stack.pop() {
            Some(item) => {
                self.undo_stack.push(item.clone());
                self.items.push(item);
                true
            }
            None => false,
        }
    }

    pub fn clear(&mut self) {
        self.items.clear();
        self.undo_stack.clear();
        self.redo_stack.clear();
    }

    /// Paint every item, in insertion order, onto `fb`.
    pub fn rasterize(&self, fb: &mut FrameBuffer) {
        for item in &self.items {
            item.rasterize(fb);
        }
    }
}

impl AnnotationItem {
    pub fn rasterize(&self, fb: &mut FrameBuffer) {
        match self {
            AnnotationItem::Rect { rect, color, width } => {
                draw_rect_stroke(fb, *rect, *color, (*width).max(1));
            }
            AnnotationItem::Arrow {
                from,
                to,
                color,
                width,
            } => {
                draw_arrow(fb, *from, *to, *color, (*width).max(1));
            }
            AnnotationItem::Pen {
                points,
                color,
                width,
            } => {
                draw_pen(fb, points, *color, (*width).max(1));
            }
            AnnotationItem::Text {
                face: _,
                pos,
                text,
                color,
                size,
            } => {
                draw_text(fb, *pos, text, *color, *size);
            }
            AnnotationItem::Inpaint { rect } => fill_background(fb, *rect),
            AnnotationItem::Mosaic { rect, block } => {
                draw_mosaic(fb, *rect, (*block).max(1));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Painting primitives
// ---------------------------------------------------------------------------

/// Alpha-blend `color` over one pixel (source-over). Opaque colors are
/// a plain overwrite; fully transparent colors paint nothing.
fn blend_pixel(fb: &mut FrameBuffer, x: i32, y: i32, color: Color) {
    if color.a == 0 || x < 0 || y < 0 {
        return;
    }
    if color.a == 255 {
        fb.set_pixel(x as u32, y as u32, color.to_bgra());
        return;
    }
    let Some(dst) = fb.pixel(x as u32, y as u32) else {
        return;
    };
    let a = color.a as u32;
    let mix = |src: u8, dst: u8| ((src as u32 * a + dst as u32 * (255 - a)) / 255) as u8;
    fb.set_pixel(
        x as u32,
        y as u32,
        [
            mix(color.b, dst[0]),
            mix(color.g, dst[1]),
            mix(color.r, dst[2]),
            255,
        ],
    );
}

fn blend_rect(fb: &mut FrameBuffer, rect: Rect, color: Color) {
    let bounds = Rect::new(0, 0, fb.width as i32, fb.height as i32);
    let Some(r) = rect.intersect(bounds) else {
        return;
    };
    if color.a == 255 {
        fb.fill_rect(r, color.to_bgra());
        return;
    }
    for y in r.y..r.bottom() {
        for x in r.x..r.right() {
            blend_pixel(fb, x, y, color);
        }
    }
}

/// Square brush stamp of side `width`, centered on (x, y).
fn stamp(fb: &mut FrameBuffer, x: i32, y: i32, color: Color, width: u32) {
    let w = width as i32;
    let lo = -((w - 1) / 2);
    let hi = w / 2;
    for dy in lo..=hi {
        for dx in lo..=hi {
            blend_pixel(fb, x + dx, y + dy, color);
        }
    }
}

/// Bresenham line with a square brush — the workhorse for pen/arrow.
fn draw_line(fb: &mut FrameBuffer, from: Point, to: Point, color: Color, width: u32) {
    let (mut x, mut y) = (from.x, from.y);
    let dx = (to.x - from.x).abs();
    let dy = -(to.y - from.y).abs();
    let sx = if from.x < to.x { 1 } else { -1 };
    let sy = if from.y < to.y { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        stamp(fb, x, y, color, width);
        if x == to.x && y == to.y {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
    }
}

fn draw_rect_stroke(fb: &mut FrameBuffer, rect: Rect, color: Color, width: u32) {
    let r = rect.normalized();
    if r.is_empty() {
        return;
    }
    let w = (width as i32).min(r.width).min(r.height).max(1);
    if 2 * w >= r.width || 2 * w >= r.height {
        // Stroke covers the whole rect; fill once so semi-transparent
        // colors are not blended multiple times over themselves.
        blend_rect(fb, r, color);
        return;
    }
    // Four non-overlapping bands inside the rect (stroke never spills
    // outside it, and corners are painted exactly once).
    blend_rect(fb, Rect::new(r.x, r.y, r.width, w), color); // top
    blend_rect(fb, Rect::new(r.x, r.bottom() - w, r.width, w), color); // bottom
    blend_rect(fb, Rect::new(r.x, r.y + w, w, r.height - 2 * w), color); // left
    blend_rect(
        fb,
        Rect::new(r.right() - w, r.y + w, w, r.height - 2 * w),
        color,
    ); // right
}

fn draw_arrow(fb: &mut FrameBuffer, from: Point, to: Point, color: Color, width: u32) {
    draw_line(fb, from, to, color, width);
    let dx = (to.x - from.x) as f32;
    let dy = (to.y - from.y) as f32;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1.0 {
        return; // a dot: shaft stamp already painted it
    }
    // Head wings: from the tip, back along the shaft rotated ±~29°.
    let head = (len * 0.3)
        .clamp(6.0, 28.0)
        .max(width as f32 * 2.5)
        .min(len);
    let angle = dy.atan2(dx);
    for spread in [std::f32::consts::PI - 0.5, std::f32::consts::PI + 0.5] {
        let a = angle + spread;
        let wing = Point::new(
            (to.x as f32 + head * a.cos()).round() as i32,
            (to.y as f32 + head * a.sin()).round() as i32,
        );
        draw_line(fb, to, wing, color, width);
    }
}

fn draw_pen(fb: &mut FrameBuffer, points: &[Point], color: Color, width: u32) {
    match points {
        [] => {}
        [only] => stamp(fb, only.x, only.y, color, width),
        _ => {
            for pair in points.windows(2) {
                draw_line(fb, pair[0], pair[1], color, width);
            }
        }
    }
}

/// Interpolate from pixels outside the mask. No scratch frame or model required.
fn fill_background(fb: &mut FrameBuffer, rect: Rect) {
    let Some(r) = rect.intersect(Rect::new(0, 0, fb.width as i32, fb.height as i32)) else {
        return;
    };
    let blend = |a: Option<[u8; 4]>, b: Option<[u8; 4]>, i: i32, n: i32| match (a, b) {
        (Some(l), Some(h)) => Some(std::array::from_fn::<_, 4, _>(|k| {
            ((l[k] as i64 * (n - i) as i64 + h[k] as i64 * i as i64 + n as i64 / 2) / n as i64)
                as u8
        })),
        (a, b) => a.or(b),
    };
    for y in r.y..r.bottom() {
        let left = fb.pixel((r.x - 1) as u32, y as u32);
        let right = fb.pixel(r.right() as u32, y as u32);
        for x in r.x..r.right() {
            let h = blend(left, right, x - r.x + 1, r.width + 1);
            let v = blend(
                fb.pixel(x as u32, (r.y - 1) as u32),
                fb.pixel(x as u32, r.bottom() as u32),
                y - r.y + 1,
                r.height + 1,
            );
            fb.set_pixel_i32(x, y, blend(h, v, 1, 2).unwrap_or([0, 0, 0, 255]));
        }
    }
}

#[test]
fn background_fill_uses_only_exterior_samples() {
    let mut fb = FrameBuffer::new(5, 3);
    for y in 0..3 {
        for x in 0..5 {
            fb.set_pixel(x, y, [x as u8 * 20, 0, 0, 255]);
        }
    }
    let rect = Rect::new(1, 0, 3, 3);
    fb.fill_rect(rect, [255; 4]);
    AnnotationItem::Inpaint { rect }.rasterize(&mut fb);
    for x in 0..5 {
        assert_eq!(fb.pixel(x, 1), Some([x as u8 * 20, 0, 0, 255]));
    }
    fill_background(&mut fb, Rect::new(-1, -1, 8, 8));
    assert_eq!(fb.pixel(0, 0), Some([0, 0, 0, 255]));
}

fn draw_mosaic(fb: &mut FrameBuffer, rect: Rect, block: u32) {
    let bounds = Rect::new(0, 0, fb.width as i32, fb.height as i32);
    let Some(r) = rect.intersect(bounds) else {
        return;
    };
    let block = block.clamp(1, i32::MAX as u32) as i32;
    let mut cy = r.y;
    while cy < r.bottom() {
        let cell_h = block.min(r.bottom() - cy);
        let mut cx = r.x;
        while cx < r.right() {
            let cell_w = block.min(r.right() - cx);
            // Average the cell first, then fill — never read back
            // already-pixelated pixels within the same cell.
            let mut sum = [0u64; 4];
            for y in cy..cy + cell_h {
                for x in cx..cx + cell_w {
                    if let Some(px) = fb.pixel(x as u32, y as u32) {
                        for (s, v) in sum.iter_mut().zip(px.iter()) {
                            *s += *v as u64;
                        }
                    }
                }
            }
            let n = (cell_w * cell_h) as u64;
            let avg = [
                (sum[0] / n) as u8,
                (sum[1] / n) as u8,
                (sum[2] / n) as u8,
                (sum[3] / n) as u8,
            ];
            fb.fill_rect(Rect::new(cx, cy, cell_w, cell_h), avg);
            cx += block;
        }
        cy += block;
    }
}

// ---------------------------------------------------------------------------
// 5x7 ASCII bitmap font ('#' = painted). Non-ASCII -> hollow box.
// ---------------------------------------------------------------------------

fn glyph(c: char) -> Option<[&'static str; 7]> {
    Some(match c {
        ' ' => [
            ".....", ".....", ".....", ".....", ".....", ".....", ".....",
        ],
        '!' => [
            "..#..", "..#..", "..#..", "..#..", "..#..", ".....", "..#..",
        ],
        '"' => [
            ".#.#.", ".#.#.", ".#.#.", ".....", ".....", ".....", ".....",
        ],
        '#' => [
            ".#.#.", ".#.#.", "#####", ".#.#.", "#####", ".#.#.", ".#.#.",
        ],
        '$' => [
            "..#..", ".####", "#.#..", ".###.", "..#.#", "####.", "..#..",
        ],
        '%' => [
            "##...", "##.#.", "...#.", "..#..", ".#...", ".#.##", "...##",
        ],
        '&' => [
            ".##..", "#..#.", "#.#..", ".#...", "#.#.#", "#..#.", ".##.#",
        ],
        '\'' => [
            "..#..", "..#..", ".#...", ".....", ".....", ".....", ".....",
        ],
        '(' => [
            "...#.", "..#..", ".#...", ".#...", ".#...", "..#..", "...#.",
        ],
        ')' => [
            ".#...", "..#..", "...#.", "...#.", "...#.", "..#..", ".#...",
        ],
        '*' => [
            ".....", ".#.#.", "..#..", "#####", "..#..", ".#.#.", ".....",
        ],
        '+' => [
            ".....", "..#..", "..#..", "#####", "..#..", "..#..", ".....",
        ],
        ',' => [
            ".....", ".....", ".....", ".....", "..#..", "..#..", ".#...",
        ],
        '-' => [
            ".....", ".....", ".....", "#####", ".....", ".....", ".....",
        ],
        '.' => [
            ".....", ".....", ".....", ".....", ".....", ".....", "..#..",
        ],
        '/' => [
            "....#", "....#", "...#.", "..#..", ".#...", "#....", "#....",
        ],
        '0' => [
            ".###.", "#..##", "#.#.#", "##..#", "#...#", "#...#", ".###.",
        ],
        '1' => [
            "..#..", ".##..", "..#..", "..#..", "..#..", "..#..", ".###.",
        ],
        '2' => [
            ".###.", "#...#", "....#", "...#.", "..#..", ".#...", "#####",
        ],
        '3' => [
            "#####", "...#.", "..#..", "...#.", "....#", "#...#", ".###.",
        ],
        '4' => [
            "...#.", "..##.", ".#.#.", "#..#.", "#####", "...#.", "...#.",
        ],
        '5' => [
            "#####", "#....", "####.", "....#", "....#", "#...#", ".###.",
        ],
        '6' => [
            "..#..", ".#...", "#....", "####.", "#...#", "#...#", ".###.",
        ],
        '7' => [
            "#####", "....#", "...#.", "..#..", "..#..", "..#..", "..#..",
        ],
        '8' => [
            ".###.", "#...#", "#...#", ".###.", "#...#", "#...#", ".###.",
        ],
        '9' => [
            ".###.", "#...#", "#...#", ".####", "....#", "...#.", "..#..",
        ],
        ':' => [
            ".....", "..#..", ".....", ".....", "..#..", ".....", ".....",
        ],
        ';' => [
            ".....", "..#..", ".....", ".....", "..#..", "..#..", ".#...",
        ],
        '<' => [
            "...#.", "..#..", ".#...", "#....", ".#...", "..#..", "...#.",
        ],
        '=' => [
            ".....", ".....", "#####", ".....", "#####", ".....", ".....",
        ],
        '>' => [
            ".#...", "..#..", "...#.", "....#", "...#.", "..#..", ".#...",
        ],
        '?' => [
            ".###.", "#...#", "....#", "...#.", "..#..", ".....", "..#..",
        ],
        '@' => [
            ".###.", "#...#", "#.###", "#.#.#", "#.###", "#....", ".###.",
        ],
        'A' => [
            ".###.", "#...#", "#...#", "#####", "#...#", "#...#", "#...#",
        ],
        'B' => [
            "####.", "#...#", "#...#", "####.", "#...#", "#...#", "####.",
        ],
        'C' => [
            ".###.", "#...#", "#....", "#....", "#....", "#...#", ".###.",
        ],
        'D' => [
            "###..", "#..#.", "#...#", "#...#", "#...#", "#..#.", "###..",
        ],
        'E' => [
            "#####", "#....", "#....", "####.", "#....", "#....", "#####",
        ],
        'F' => [
            "#####", "#....", "#....", "####.", "#....", "#....", "#....",
        ],
        'G' => [
            ".###.", "#...#", "#....", "#.###", "#...#", "#...#", ".###.",
        ],
        'H' => [
            "#...#", "#...#", "#...#", "#####", "#...#", "#...#", "#...#",
        ],
        'I' => [
            ".###.", "..#..", "..#..", "..#..", "..#..", "..#..", ".###.",
        ],
        'J' => [
            "..###", "...#.", "...#.", "...#.", "...#.", "#..#.", ".##..",
        ],
        'K' => [
            "#...#", "#..#.", "#.#..", "##...", "#.#..", "#..#.", "#...#",
        ],
        'L' => [
            "#....", "#....", "#....", "#....", "#....", "#....", "#####",
        ],
        'M' => [
            "#...#", "##.##", "#.#.#", "#.#.#", "#...#", "#...#", "#...#",
        ],
        'N' => [
            "#...#", "##..#", "##..#", "#.#.#", "#..##", "#..##", "#...#",
        ],
        'O' => [
            ".###.", "#...#", "#...#", "#...#", "#...#", "#...#", ".###.",
        ],
        'P' => [
            "####.", "#...#", "#...#", "####.", "#....", "#....", "#....",
        ],
        'Q' => [
            ".###.", "#...#", "#...#", "#...#", "#.#.#", "#..#.", ".##.#",
        ],
        'R' => [
            "####.", "#...#", "#...#", "####.", "#.#..", "#..#.", "#...#",
        ],
        'S' => [
            ".####", "#....", "#....", ".###.", "....#", "....#", "####.",
        ],
        'T' => [
            "#####", "..#..", "..#..", "..#..", "..#..", "..#..", "..#..",
        ],
        'U' => [
            "#...#", "#...#", "#...#", "#...#", "#...#", "#...#", ".###.",
        ],
        'V' => [
            "#...#", "#...#", "#...#", "#...#", "#...#", ".#.#.", "..#..",
        ],
        'W' => [
            "#...#", "#...#", "#...#", "#.#.#", "#.#.#", "##.##", "#...#",
        ],
        'X' => [
            "#...#", ".#.#.", "..#..", "..#..", "..#..", ".#.#.", "#...#",
        ],
        'Y' => [
            "#...#", "#...#", ".#.#.", "..#..", "..#..", "..#..", "..#..",
        ],
        'Z' => [
            "#####", "....#", "...#.", "..#..", ".#...", "#....", "#####",
        ],
        '[' => [
            ".###.", ".#...", ".#...", ".#...", ".#...", ".#...", ".###.",
        ],
        '\\' => [
            "#....", "#....", ".#...", "..#..", "...#.", "....#", "....#",
        ],
        ']' => [
            ".###.", "...#.", "...#.", "...#.", "...#.", "...#.", ".###.",
        ],
        '^' => [
            "..#..", ".#.#.", ".....", ".....", ".....", ".....", ".....",
        ],
        '_' => [
            ".....", ".....", ".....", ".....", ".....", ".....", "#####",
        ],
        '`' => [
            ".#...", "..#..", "...#.", ".....", ".....", ".....", ".....",
        ],
        'a' => [
            ".....", ".....", ".###.", "....#", ".####", "#...#", ".####",
        ],
        'b' => [
            "#....", "#....", "####.", "#...#", "#...#", "#...#", "####.",
        ],
        'c' => [
            ".....", ".....", ".###.", "#....", "#....", "#...#", ".###.",
        ],
        'd' => [
            "....#", "....#", ".####", "#...#", "#...#", "#...#", ".####",
        ],
        'e' => [
            ".....", ".....", ".###.", "#...#", "#####", "#....", ".###.",
        ],
        'f' => [
            "..##.", ".#..#", ".#...", "####.", ".#...", ".#...", ".#...",
        ],
        'g' => [
            ".....", ".####", "#...#", "#...#", ".####", "....#", ".###.",
        ],
        'h' => [
            "#....", "#....", "####.", "#...#", "#...#", "#...#", "#...#",
        ],
        'i' => [
            "..#..", ".....", ".##..", "..#..", "..#..", "..#..", ".###.",
        ],
        'j' => [
            "...#.", ".....", "..##.", "...#.", "...#.", "#..#.", ".##..",
        ],
        'k' => [
            "#....", "#....", "#..#.", "#.#..", "##...", "#.#..", "#..#.",
        ],
        'l' => [
            ".##..", "..#..", "..#..", "..#..", "..#..", "..#..", ".###.",
        ],
        'm' => [
            ".....", ".....", "####.", "#.#.#", "#.#.#", "#...#", "#...#",
        ],
        'n' => [
            ".....", ".....", "####.", "#...#", "#...#", "#...#", "#...#",
        ],
        'o' => [
            ".....", ".....", ".###.", "#...#", "#...#", "#...#", ".###.",
        ],
        'p' => [
            ".....", "####.", "#...#", "#...#", "####.", "#....", "#....",
        ],
        'q' => [
            ".....", ".####", "#...#", "#...#", ".####", "....#", "....#",
        ],
        'r' => [
            ".....", ".....", "#.##.", "##..#", "#....", "#....", "#....",
        ],
        's' => [
            ".....", ".....", ".####", "#....", ".###.", "....#", "####.",
        ],
        't' => [
            ".#...", ".#...", "####.", ".#...", ".#...", ".#..#", "..##.",
        ],
        'u' => [
            ".....", ".....", "#...#", "#...#", "#...#", "#..##", ".##.#",
        ],
        'v' => [
            ".....", ".....", "#...#", "#...#", "#...#", ".#.#.", "..#..",
        ],
        'w' => [
            ".....", ".....", "#...#", "#.#.#", "#.#.#", "#.#.#", ".#.#.",
        ],
        'x' => [
            ".....", ".....", "#...#", ".#.#.", "..#..", ".#.#.", "#...#",
        ],
        'y' => [
            ".....", ".....", "#...#", "#...#", ".####", "....#", ".###.",
        ],
        'z' => [
            ".....", ".....", "#####", "...#.", "..#..", ".#...", "#####",
        ],
        '{' => [
            "...##", "..#..", "..#..", ".#...", "..#..", "..#..", "...##",
        ],
        '|' => [
            "..#..", "..#..", "..#..", "..#..", "..#..", "..#..", "..#..",
        ],
        '}' => [
            "##...", "..#..", "..#..", "...#.", "..#..", "..#..", "##...",
        ],
        '~' => [
            ".....", ".....", ".##.#", "#..##", ".....", ".....", ".....",
        ],
        _ => return None,
    })
}

/// Placeholder for characters the 5x7 font cannot represent (CJK etc.):
/// a hollow box the same size as a glyph cell.
const BOX_GLYPH: [&str; 7] = [
    "#####", "#...#", "#...#", "#...#", "#...#", "#...#", "#####",
];

fn draw_text(fb: &mut FrameBuffer, pos: Point, text: &str, color: Color, size: u32) {
    let scale = (size / 7).max(1) as i32;
    let advance = 6 * scale;
    let line_height = 8 * scale;
    let (mut cx, mut cy) = (pos.x, pos.y);
    for ch in text.chars() {
        if ch == '\n' {
            cx = pos.x;
            cy += line_height;
            continue;
        }
        let rows = glyph(ch).unwrap_or(BOX_GLYPH);
        for (row, line) in rows.iter().enumerate() {
            for (col, cell) in line.chars().enumerate() {
                if cell == '#' {
                    blend_rect(
                        fb,
                        Rect::new(
                            cx + col as i32 * scale,
                            cy + row as i32 * scale,
                            scale,
                            scale,
                        ),
                        color,
                    );
                }
            }
        }
        cx += advance;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WHITE_BG: [u8; 4] = [255, 255, 255, 255];

    fn canvas(w: u32, h: u32) -> FrameBuffer {
        let mut fb = FrameBuffer::new(w, h);
        fb.fill(WHITE_BG);
        fb
    }

    fn is_color(fb: &FrameBuffer, x: u32, y: u32, c: Color) -> bool {
        fb.pixel(x, y) == Some(c.to_bgra())
    }
    fn is_bg(fb: &FrameBuffer, x: u32, y: u32) -> bool {
        fb.pixel(x, y) == Some(WHITE_BG)
    }

    #[test]
    fn rect_stroke_paints_border_not_interior_or_outside() {
        let mut fb = canvas(40, 40);
        let mut doc = AnnotationDoc::new();
        doc.add(AnnotationItem::Rect {
            rect: Rect::new(5, 5, 20, 10),
            color: Color::RED,
            width: 2,
        });
        doc.rasterize(&mut fb);
        assert!(is_color(&fb, 5, 5, Color::RED)); // corner
        assert!(is_color(&fb, 24, 14, Color::RED)); // opposite corner
        assert!(is_color(&fb, 6, 9, Color::RED)); // left band, width 2
        assert!(is_bg(&fb, 15, 9)); // interior untouched
        assert!(is_bg(&fb, 4, 5)); // stroke stays inside the rect
        assert!(is_bg(&fb, 25, 5));
    }

    #[test]
    fn arrow_paints_shaft_tip_and_head_wings() {
        let mut fb = canvas(80, 40);
        AnnotationItem::Arrow {
            from: Point::new(5, 20),
            to: Point::new(65, 20),
            color: Color::BLUE,
            width: 1,
        }
        .rasterize(&mut fb);
        assert!(is_color(&fb, 35, 20, Color::BLUE)); // shaft middle
        assert!(is_color(&fb, 65, 20, Color::BLUE)); // tip
                                                     // Head wings spread off-axis behind the tip...
        let wing_pixels = (50..65)
            .flat_map(|x| (10..30).map(move |y| (x, y)))
            .filter(|&(x, y)| y != 20 && is_color(&fb, x, y, Color::BLUE))
            .count();
        assert!(
            wing_pixels >= 4,
            "expected arrowhead wings, got {wing_pixels}"
        );
        // ...but nothing far from the shaft line.
        assert!(is_bg(&fb, 35, 5));
        assert!(is_bg(&fb, 35, 35));
    }

    #[test]
    fn pen_polyline_and_thick_brush() {
        let mut fb = canvas(40, 40);
        AnnotationItem::Pen {
            points: vec![Point::new(2, 2), Point::new(20, 2), Point::new(20, 20)],
            color: Color::GREEN,
            width: 3,
        }
        .rasterize(&mut fb);
        assert!(is_color(&fb, 10, 2, Color::GREEN)); // horizontal segment
        assert!(is_color(&fb, 20, 10, Color::GREEN)); // vertical segment
        assert!(is_color(&fb, 10, 1, Color::GREEN)); // brush radius covers y=1
        assert!(is_color(&fb, 10, 3, Color::GREEN)); // ...and y=3
        assert!(is_bg(&fb, 10, 5)); // but not beyond the brush
        assert!(is_bg(&fb, 5, 15)); // inside the corner: untouched

        // Single point = one stamp; empty pen paints nothing (no panic).
        let mut fb2 = canvas(10, 10);
        AnnotationItem::Pen {
            points: vec![Point::new(5, 5)],
            color: Color::RED,
            width: 1,
        }
        .rasterize(&mut fb2);
        assert!(is_color(&fb2, 5, 5, Color::RED));
        AnnotationItem::Pen {
            points: vec![],
            color: Color::RED,
            width: 1,
        }
        .rasterize(&mut fb2);
    }

    #[test]
    fn diagonal_pen_is_connected() {
        let mut fb = canvas(20, 20);
        AnnotationItem::Pen {
            points: vec![Point::new(0, 0), Point::new(19, 19)],
            color: Color::BLACK,
            width: 1,
        }
        .rasterize(&mut fb);
        for i in 0..20 {
            assert!(is_color(&fb, i, i, Color::BLACK), "gap at {i}");
        }
    }

    #[test]
    fn mosaic_averages_each_block() {
        let mut fb = FrameBuffer::new(4, 4);
        fb.fill_rect(Rect::new(0, 0, 2, 4), [0, 0, 255, 255]); // left red
        fb.fill_rect(Rect::new(2, 0, 2, 4), [255, 0, 0, 255]); // right blue
                                                               // One 4x4 block over everything: uniform average (purple).
        AnnotationItem::Mosaic {
            rect: Rect::new(0, 0, 4, 4),
            block: 4,
        }
        .rasterize(&mut fb);
        assert_eq!(fb.pixel(0, 0), Some([127, 0, 127, 255]));
        assert_eq!(fb.pixel(3, 3), Some([127, 0, 127, 255]));

        // 2px blocks aligned with the halves preserve them.
        let mut fb = FrameBuffer::new(4, 4);
        fb.fill_rect(Rect::new(0, 0, 2, 4), [0, 0, 255, 255]);
        fb.fill_rect(Rect::new(2, 0, 2, 4), [255, 0, 0, 255]);
        AnnotationItem::Mosaic {
            rect: Rect::new(0, 0, 4, 4),
            block: 2,
        }
        .rasterize(&mut fb);
        assert_eq!(fb.pixel(0, 0), Some([0, 0, 255, 255]));
        assert_eq!(fb.pixel(3, 0), Some([255, 0, 0, 255]));
    }

    #[test]
    fn text_ascii_glyph_pixels() {
        let mut fb = canvas(30, 10);
        AnnotationItem::Text {
            face: "Auto".into(),
            pos: Point::new(0, 0),
            text: "A".into(),
            color: Color::BLACK,
            size: 7, // scale 1
        }
        .rasterize(&mut fb);
        // 'A' row 0 is ".###.", row 1 is "#...#".
        assert!(is_bg(&fb, 0, 0));
        assert!(is_color(&fb, 1, 0, Color::BLACK));
        assert!(is_color(&fb, 3, 0, Color::BLACK));
        assert!(is_color(&fb, 0, 1, Color::BLACK));
        assert!(is_bg(&fb, 2, 1));

        // Space paints nothing; second char advances 6px at scale 1.
        let mut fb = canvas(30, 10);
        AnnotationItem::Text {
            face: "Auto".into(),
            pos: Point::new(0, 0),
            text: " A".into(),
            color: Color::BLACK,
            size: 7,
        }
        .rasterize(&mut fb);
        assert!(is_bg(&fb, 1, 0));
        assert!(is_color(&fb, 7, 0, Color::BLACK));
    }

    #[test]
    fn text_scales_and_cjk_draws_box_placeholder() {
        let mut fb = canvas(40, 40);
        AnnotationItem::Text {
            face: "Auto".into(),
            pos: Point::new(0, 0),
            text: "中".into(), // not in the 5x7 font: hollow box
            color: Color::RED,
            size: 14, // scale 2
        }
        .rasterize(&mut fb);
        assert!(is_color(&fb, 0, 0, Color::RED)); // box corner (2x2 block)
        assert!(is_color(&fb, 1, 1, Color::RED));
        assert!(is_color(&fb, 9, 13, Color::RED)); // opposite corner
        assert!(is_bg(&fb, 4, 6)); // hollow center
    }

    #[test]
    fn semi_transparent_color_blends() {
        let mut fb = canvas(10, 10);
        AnnotationItem::Rect {
            rect: Rect::new(0, 0, 10, 10),
            color: Color::rgba(255, 0, 0, 128),
            width: 10,
        }
        .rasterize(&mut fb);
        // 128/255 red over white: r stays 255, g/b drop to ~127.
        assert_eq!(fb.pixel(5, 5), Some([127, 127, 255, 255]));
    }

    #[test]
    fn undo_redo_and_add_clears_redo() {
        let item = |x: i32| AnnotationItem::Rect {
            rect: Rect::new(x, 0, 5, 5),
            color: Color::RED,
            width: 1,
        };
        let mut doc = AnnotationDoc::new();
        assert!(!doc.undo());
        assert!(!doc.redo());
        doc.add(item(0));
        doc.add(item(10));
        doc.add(item(20));
        assert_eq!(doc.items().len(), 3);

        assert!(doc.undo());
        assert!(doc.undo());
        assert_eq!(doc.items().len(), 1);
        assert!(doc.can_redo());
        assert!(doc.redo());
        assert_eq!(doc.items().len(), 2);
        assert_eq!(doc.items()[1], item(10));

        // Undo then a fresh add: the undone item is gone for good.
        assert!(doc.undo());
        doc.add(item(99));
        assert!(!doc.can_redo());
        assert!(!doc.redo());
        assert_eq!(doc.items()[1], item(99));
    }

    #[test]
    fn rasterize_reflects_undo() {
        let mut doc = AnnotationDoc::new();
        doc.add(AnnotationItem::Rect {
            rect: Rect::new(0, 0, 10, 10),
            color: Color::RED,
            width: 1,
        });
        let mut fb = canvas(10, 10);
        doc.rasterize(&mut fb);
        assert!(is_color(&fb, 0, 0, Color::RED));

        doc.undo();
        let mut fb = canvas(10, 10);
        doc.rasterize(&mut fb);
        assert!(is_bg(&fb, 0, 0));
    }

    #[test]
    fn drawing_clips_at_buffer_edges() {
        let mut fb = canvas(10, 10);
        // Everything partially/fully outside: must not panic or wrap.
        let mut doc = AnnotationDoc::new();
        doc.add(AnnotationItem::Rect {
            rect: Rect::new(-5, -5, 10, 10),
            color: Color::RED,
            width: 2,
        });
        doc.add(AnnotationItem::Arrow {
            from: Point::new(-20, -20),
            to: Point::new(5, 5),
            color: Color::BLUE,
            width: 3,
        });
        doc.add(AnnotationItem::Text {
            face: "Auto".into(),
            pos: Point::new(8, 8),
            text: "HELLO".into(),
            color: Color::BLACK,
            size: 21,
        });
        doc.add(AnnotationItem::Mosaic {
            rect: Rect::new(50, 50, 10, 10),
            block: 4,
        });
        doc.rasterize(&mut fb);
    }
}
