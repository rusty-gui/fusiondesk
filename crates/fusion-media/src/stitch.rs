//! Scrolling long-screenshot stitching (pure logic, no capture/OS calls).
//!
//! Pipeline per incoming frame:
//! 1. **Fixed header/footer detection** — rows that are byte-identical
//!    across frames at the top/bottom are the app's fixed bars; they are
//!    stripped before matching and re-attached once on export.
//! 2. **Coarse screening** — each content row gets a signature (binned
//!    luma + binned horizontal-gradient magnitude, a 1-D profile). Every
//!    candidate scroll offset is scored cheaply against the signatures.
//! 3. **ZNCC verification** — only the best few candidates (plus their
//!    ±1 neighbours) get a full zero-mean normalized cross-correlation
//!    over the overlap region; the winner must clear a threshold or the
//!    frame is rejected with state untouched.
//! 4. **Tiled canvas** — accepted new rows are appended to a
//!    [`TileCanvas`] of 2048-row tiles; once more than 8 tiles would be
//!    resident, the oldest tiles spill to temp files backed by `mmap`
//!    (`memmap2`), so a very long screenshot does not OOM the worker.
//! 5. **Rollback** — every accepted frame pushes a checkpoint; `undo`
//!    truncates the canvas back (including across spilled tiles) and
//!    restores the previous frame, so a bad stitch can be taken back.
//!
//! Offset convention: `offset = d > 0` means the content scrolled up by
//! `d` rows — current content row `r` shows what previous content row
//! `r + d` showed, and the bottom `d` rows of the current frame are new.
//! `d < 0` (scrolled back up) is detected and reported but appends
//! nothing; use `undo` to actually rewind the canvas.

use fusion_capture::image::FrameBuffer;
use memmap2::MmapMut;

use std::path::PathBuf;

/// Rows per canvas tile.
pub const TILE_ROWS: u32 = 2048;
/// Tiles kept in RAM before the oldest spill to mmap-backed temp files.
pub const MAX_MEM_TILES: usize = 8;

#[derive(Debug, Clone, Copy)]
pub struct StitchConfig {
    /// Minimum overlap (rows) required between consecutive frames.
    pub min_overlap_rows: u32,
    /// Minimum ZNCC score (0..=1) to accept an offset.
    pub min_zncc: f32,
    /// Candidates kept from coarse screening for ZNCC verification.
    pub coarse_candidates: usize,
    /// Cap on either fixed band, as a fraction of frame height.
    pub max_fixed_frac: f32,
}

impl Default for StitchConfig {
    fn default() -> Self {
        Self {
            min_overlap_rows: 16,
            min_zncc: 0.85,
            coarse_candidates: 8,
            max_fixed_frac: 1.0 / 3.0,
        }
    }
}

// ---------------------------------------------------------------------------
// Row signatures + fixed-band detection
// ---------------------------------------------------------------------------

const SIG_BINS: usize = 16;

/// Per-row signature: binned mean luma and binned mean horizontal
/// gradient magnitude. Two rows with near-equal signatures are likely
/// the same content row; used only to shortlist offsets for ZNCC.
#[derive(Debug, Clone, PartialEq)]
pub struct RowSignature {
    pub luma: [f32; SIG_BINS],
    pub grad: [f32; SIG_BINS],
}

fn luma(px: &[u8]) -> f32 {
    // BGRA; Rec.601 weights on (R,G,B) = px[2],px[1],px[0].
    0.114 * px[0] as f32 + 0.587 * px[1] as f32 + 0.299 * px[2] as f32
}

pub fn row_signature(frame: &FrameBuffer, y: u32) -> RowSignature {
    let w = frame.width as usize;
    let row = y as usize * frame.stride;
    let mut luma_sum = [0f32; SIG_BINS];
    let mut grad_sum = [0f32; SIG_BINS];
    let mut counts = [0f32; SIG_BINS];
    let mut prev_l = 0f32;
    for x in 0..w {
        let l = luma(&frame.pixels[row + x * 4..row + x * 4 + 4]);
        let bin = (x * SIG_BINS / w.max(1)).min(SIG_BINS - 1);
        luma_sum[bin] += l;
        if x > 0 {
            grad_sum[bin] += (l - prev_l).abs();
        }
        counts[bin] += 1.0;
        prev_l = l;
    }
    let mut sig = RowSignature {
        luma: [0.0; SIG_BINS],
        grad: [0.0; SIG_BINS],
    };
    for b in 0..SIG_BINS {
        let n = counts[b].max(1.0);
        sig.luma[b] = luma_sum[b] / n;
        sig.grad[b] = grad_sum[b] / n;
    }
    sig
}

pub fn frame_signatures(frame: &FrameBuffer) -> Vec<RowSignature> {
    (0..frame.height).map(|y| row_signature(frame, y)).collect()
}

fn sig_distance(a: &RowSignature, b: &RowSignature) -> f32 {
    let mut d = 0f32;
    for i in 0..SIG_BINS {
        d += (a.luma[i] - b.luma[i]).abs() + 2.0 * (a.grad[i] - b.grad[i]).abs();
    }
    d / SIG_BINS as f32
}

fn rows_equal(a: &FrameBuffer, ya: u32, b: &FrameBuffer, yb: u32) -> bool {
    if a.width != b.width {
        return false;
    }
    let n = a.width as usize * 4;
    let ra = ya as usize * a.stride;
    let rb = yb as usize * b.stride;
    a.pixels[ra..ra + n] == b.pixels[rb..rb + n]
}

/// Detect fixed header/footer row counts: rows identical (byte-exact)
/// at the same position in **every** frame, counted from the top and
/// from the bottom. Each band is capped at `max_fixed_frac` of the
/// height so a duplicate frame cannot claim the whole image as "fixed".
/// Needs ≥2 frames of equal size; otherwise returns `(0, 0)`.
pub fn detect_fixed_bands(frames: &[&FrameBuffer], max_fixed_frac: f32) -> (u32, u32) {
    if frames.len() < 2 {
        return (0, 0);
    }
    let (w, h) = (frames[0].width, frames[0].height);
    if frames.iter().any(|f| f.width != w || f.height != h) || h == 0 {
        return (0, 0);
    }
    let cap = ((h as f32 * max_fixed_frac) as u32).min(h / 2);
    let mut header = 0;
    while header < cap
        && frames[1..]
            .iter()
            .all(|f| rows_equal(frames[0], header, f, header))
    {
        header += 1;
    }
    let mut footer = 0;
    while footer < cap && header + footer < h {
        let y = h - 1 - footer;
        if frames[1..].iter().all(|f| rows_equal(frames[0], y, f, y)) {
            footer += 1;
        } else {
            break;
        }
    }
    (header, footer)
}

// ---------------------------------------------------------------------------
// Offset search: coarse signature screening -> ZNCC verification
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OffsetMatch {
    /// Signed scroll offset in rows (see module docs).
    pub offset: i32,
    /// ZNCC score of the winning offset, -1..=1.
    pub zncc: f32,
    /// Overlap height in rows at this offset.
    pub overlap_rows: u32,
}

/// ZNCC of the overlap between `prev` content rows and `cur` content
/// rows at signed `offset`, sampled on a grid (≤128 columns, ≤256 rows)
/// so verification stays cheap on large frames.
fn zncc_at(
    prev: &FrameBuffer,
    prev_top: u32,
    cur: &FrameBuffer,
    cur_top: u32,
    content_h: u32,
    offset: i32,
) -> Option<f32> {
    let overlap = content_h as i32 - offset.abs();
    if overlap <= 0 {
        return None;
    }
    // cur row r pairs with prev row r + offset; both must be in range.
    let r_start = (-offset).max(0);
    let r_end = r_start + overlap;
    let row_step = ((overlap as u32) / 256).max(1) as i32;
    let col_step = (prev.width / 128).max(1);
    let (mut n, mut sa, mut sb, mut saa, mut sbb, mut sab) = (0f64, 0f64, 0f64, 0f64, 0f64, 0f64);
    let mut r = r_start;
    while r < r_end {
        let py = prev_top as i32 + r + offset;
        let cy = cur_top as i32 + r;
        let prow = py as usize * prev.stride;
        let crow = cy as usize * cur.stride;
        let mut x = 0u32;
        while x < prev.width {
            let a = luma(&prev.pixels[prow + x as usize * 4..prow + x as usize * 4 + 4]) as f64;
            let b = luma(&cur.pixels[crow + x as usize * 4..crow + x as usize * 4 + 4]) as f64;
            n += 1.0;
            sa += a;
            sb += b;
            saa += a * a;
            sbb += b * b;
            sab += a * b;
            x += col_step;
        }
        r += row_step;
    }
    if n < 4.0 {
        return None;
    }
    let cov = sab - sa * sb / n;
    let va = saa - sa * sa / n;
    let vb = sbb - sb * sb / n;
    if va <= 1e-6 || vb <= 1e-6 {
        // (Near-)uniform overlap: identical flat regions match perfectly,
        // different flat levels do not match at all.
        let mean_diff = (sa / n - sb / n).abs();
        return Some(if va <= 1e-6 && vb <= 1e-6 && mean_diff < 1.0 {
            1.0
        } else {
            0.0
        });
    }
    Some((cov / (va.sqrt() * vb.sqrt())) as f32)
}

/// Find the scroll offset between two frames' content regions
/// (`header..height-footer`). Returns `None` when no offset clears
/// `cfg.min_zncc` — the caller must reject the frame, not guess.
pub fn find_offset(
    prev: &FrameBuffer,
    cur: &FrameBuffer,
    header: u32,
    footer: u32,
    cfg: &StitchConfig,
) -> Option<OffsetMatch> {
    if prev.width != cur.width || prev.height != cur.height {
        return None;
    }
    let content_h = prev.height.checked_sub(header + footer)?;
    let min_overlap = cfg.min_overlap_rows.max(1);
    if content_h <= min_overlap {
        return None;
    }
    let max_off = (content_h - min_overlap) as i32;

    // Coarse pass: mean signature distance over sampled overlap rows.
    let prev_sigs = frame_signatures(prev);
    let cur_sigs = frame_signatures(cur);
    let mut scored: Vec<(f32, i32)> = Vec::with_capacity((2 * max_off + 1) as usize);
    for offset in -max_off..=max_off {
        let overlap = content_h as i32 - offset.abs();
        let r_start = (-offset).max(0);
        let step = ((overlap as u32) / 64).max(1) as i32;
        let (mut total, mut count) = (0f32, 0u32);
        let mut r = r_start;
        while r < r_start + overlap {
            let p = &prev_sigs[(header as i32 + r + offset) as usize];
            let c = &cur_sigs[(header as i32 + r) as usize];
            total += sig_distance(p, c);
            count += 1;
            r += step;
        }
        scored.push((total / count.max(1) as f32, offset));
    }
    scored.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

    // ZNCC-verify the shortlist plus ±1 neighbours (coarse sampling can
    // be off by one row on periodic content).
    let mut candidates: Vec<i32> = Vec::new();
    for &(_, off) in scored.iter().take(cfg.coarse_candidates.max(1)) {
        for d in [off - 1, off, off + 1] {
            if d.abs() <= max_off && !candidates.contains(&d) {
                candidates.push(d);
            }
        }
    }
    let mut best: Option<OffsetMatch> = None;
    for off in candidates {
        if let Some(z) = zncc_at(prev, header, cur, header, content_h, off) {
            let m = OffsetMatch {
                offset: off,
                zncc: z,
                overlap_rows: (content_h as i32 - off.abs()) as u32,
            };
            // Tie-break toward the smaller |offset| (least assumed scroll).
            let better = match &best {
                None => true,
                Some(b) => {
                    z > b.zncc + 1e-6 || ((z - b.zncc).abs() <= 1e-6 && off.abs() < b.offset.abs())
                }
            };
            if better {
                best = Some(m);
            }
        }
    }
    best.filter(|m| m.zncc >= cfg.min_zncc)
}

// ---------------------------------------------------------------------------
// TileCanvas: 2048-row tiles, oldest spill to mmap temp files past 8 in RAM
// ---------------------------------------------------------------------------

enum Tile {
    Mem(Vec<u8>),
    Spilled { mmap: MmapMut },
}

impl Tile {
    fn as_slice(&self) -> &[u8] {
        match self {
            Tile::Mem(v) => v,
            Tile::Spilled { mmap, .. } => mmap,
        }
    }
    fn as_mut_slice(&mut self) -> &mut [u8] {
        match self {
            Tile::Mem(v) => v,
            Tile::Spilled { mmap, .. } => mmap,
        }
    }
}

/// Append-only tall canvas. Rows are tight BGRA (`width * 4` bytes).
/// At most `max_mem_tiles` tiles live in RAM; older tiles are written
/// to temp files and memory-mapped, so reads/writes (including
/// truncate-then-rewrite after an undo) keep working through the map.
/// Spill files are deleted when the canvas (or a truncated tile) drops.
pub struct TileCanvas {
    width: u32,
    tile_rows: u32,
    max_mem_tiles: usize,
    spill_dir: Option<PathBuf>,
    tiles: Vec<Tile>,
    /// Valid rows in the last tile (full tiles before it).
    last_used: u32,
    height: u32,
}

impl TileCanvas {
    pub fn new(width: u32) -> Self {
        let row_bytes = (width.max(1) as usize).saturating_mul(4);
        let rows = ((32 << 20) / row_bytes).clamp(1, TILE_ROWS as usize);
        let tiles = ((32 << 20) / (rows * row_bytes)).clamp(1, MAX_MEM_TILES);
        Self::with_limits(width, rows as u32, tiles, None)
    }

    /// Custom limits — mainly so tests can exercise spill with small
    /// tiles instead of allocating 9 × 2048 rows.
    pub fn with_limits(
        width: u32,
        tile_rows: u32,
        max_mem_tiles: usize,
        spill_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            width,
            tile_rows: tile_rows.max(1),
            max_mem_tiles: max_mem_tiles.max(1),
            spill_dir,
            tiles: Vec::new(),
            last_used: 0,
            height: 0,
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }
    pub fn height(&self) -> u32 {
        self.height
    }
    pub fn tile_count(&self) -> usize {
        self.tiles.len()
    }
    pub fn mem_tile_count(&self) -> usize {
        self.tiles
            .iter()
            .filter(|t| matches!(t, Tile::Mem(_)))
            .count()
    }
    pub fn spilled_tile_count(&self) -> usize {
        self.tiles
            .iter()
            .filter(|t| matches!(t, Tile::Spilled { .. }))
            .count()
    }
    fn row_bytes(&self) -> usize {
        self.width as usize * 4
    }
    fn tile_capacity_bytes(&self) -> usize {
        self.tile_rows as usize * self.row_bytes()
    }

    /// Move the oldest in-RAM tile to an mmap-backed temp file.
    fn spill_oldest(&mut self) -> Result<(), String> {
        let Some(idx) = self.tiles.iter().position(|t| matches!(t, Tile::Mem(_))) else {
            return Ok(());
        };
        let cap = self.tile_capacity_bytes();
        // Unnamed temporary files are reclaimed even when a worker is killed.
        let file = match self.spill_dir.as_ref() {
            Some(dir) => tempfile::tempfile_in(dir),
            None => tempfile::tempfile(),
        }
        .map_err(|e| format!("spill file: {e}"))?;
        file.set_len(cap as u64)
            .map_err(|e| format!("spill size: {e}"))?;
        // SAFETY: file was just created/truncated by us, sized to the
        // tile capacity, and only this canvas maps it; the map is
        // dropped before the file is removed (see Drop / truncate).
        let mut mmap =
            unsafe { MmapMut::map_mut(&file) }.map_err(|e| format!("spill mmap: {e}"))?;
        if let Tile::Mem(bytes) = &self.tiles[idx] {
            mmap[..bytes.len()].copy_from_slice(bytes);
        }
        mmap.flush().map_err(|e| format!("spill flush: {e}"))?;
        self.tiles[idx] = Tile::Spilled { mmap };
        Ok(())
    }

    fn start_tile(&mut self) -> Result<(), String> {
        while self.mem_tile_count() >= self.max_mem_tiles {
            self.spill_oldest()?;
        }
        self.tiles
            .push(Tile::Mem(Vec::with_capacity(self.tile_capacity_bytes())));
        self.last_used = 0;
        Ok(())
    }

    /// Append `count` rows of `frame` starting at `row_start`.
    pub fn append_rows(
        &mut self,
        frame: &FrameBuffer,
        row_start: u32,
        count: u32,
    ) -> Result<(), String> {
        if frame.width != self.width {
            return Err(format!(
                "canvas width {} != frame width {}",
                self.width, frame.width
            ));
        }
        if row_start + count > frame.height {
            return Err(format!(
                "rows {row_start}..{} beyond frame height {}",
                row_start + count,
                frame.height
            ));
        }
        let rb = self.row_bytes();
        let mut done = 0u32;
        while done < count {
            if self.tiles.is_empty() || self.last_used == self.tile_rows {
                self.start_tile()?;
            }
            let take = (self.tile_rows - self.last_used).min(count - done);
            let dst_off = self.last_used as usize * rb;
            let tile = self.tiles.last_mut().unwrap();
            match tile {
                Tile::Mem(v) => {
                    // Mem tile may be short after a truncate; grow to fit.
                    let need = dst_off + take as usize * rb;
                    if v.len() < need {
                        v.resize(need, 0);
                    }
                }
                Tile::Spilled { .. } => {} // mmap is full-capacity already
            }
            let dst = &mut tile.as_mut_slice()[dst_off..dst_off + take as usize * rb];
            for i in 0..take as usize {
                let src = (row_start + done) as usize * frame.stride + i * frame.stride;
                dst[i * rb..(i + 1) * rb].copy_from_slice(&frame.pixels[src..src + rb]);
            }
            self.last_used += take;
            self.height += take;
            done += take;
        }
        Ok(())
    }

    /// Shrink the canvas to `height` rows (undo). Tiles past the new
    /// end are dropped (spill files deleted); a partially-kept spilled
    /// tile stays mapped and later appends overwrite it in place.
    pub fn truncate(&mut self, height: u32) {
        if height >= self.height {
            return;
        }
        if height == 0 {
            self.tiles.clear();
            self.last_used = 0;
            self.height = 0;
            return;
        }
        let keep_tiles = ((height - 1) / self.tile_rows + 1) as usize;
        self.tiles.truncate(keep_tiles);
        self.last_used = height - (keep_tiles as u32 - 1) * self.tile_rows;
        self.height = height;
    }

    /// Copy canvas rows into `out` starting at `out_row`.
    pub fn copy_into(&self, out: &mut FrameBuffer, out_row: u32) -> Result<(), String> {
        if out.width != self.width || out_row + self.height > out.height {
            return Err("canvas does not fit target frame".into());
        }
        let rb = self.row_bytes();
        let mut y = 0u32;
        for (i, tile) in self.tiles.iter().enumerate() {
            let rows = if i + 1 == self.tiles.len() {
                self.last_used
            } else {
                self.tile_rows
            };
            let src = tile.as_slice();
            for r in 0..rows as usize {
                let dst = (out_row as usize + y as usize + r) * out.stride;
                out.pixels[dst..dst + rb].copy_from_slice(&src[r * rb..(r + 1) * rb]);
            }
            y += rows;
        }
        Ok(())
    }

    /// Materialize the whole canvas as one frame (reads spilled tiles
    /// back through their mmaps).
    pub fn export(&self) -> FrameBuffer {
        let mut out = FrameBuffer::new(self.width, self.height);
        if self.height > 0 {
            self.copy_into(&mut out, 0)
                .expect("export target sized to canvas");
        }
        out
    }
}

// ---------------------------------------------------------------------------
// StitchSession: stateful stitching with rollback
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PushOutcome {
    /// First frame stored; fixed bands not known until the second frame.
    FirstFrame { height: u32 },
    /// Frame accepted; `new_rows` appended to the canvas.
    Appended {
        offset: i32,
        zncc: f32,
        new_rows: u32,
        total_height: u32,
    },
    /// Same content as the previous frame; nothing appended.
    Duplicate { zncc: f32 },
    /// User scrolled back up; detected but nothing appended (see `undo`).
    ScrolledBack { offset: i32, zncc: f32 },
}

struct Checkpoint {
    canvas_height: u32,
    prev: Option<FrameBuffer>,
    header: u32,
    footer: u32,
    frames_accepted: u32,
}

/// One scrolling-capture session. Feed frames top-to-bottom as the user
/// scrolls; `finish` exports header + stitched content + footer.
pub struct StitchSession {
    cfg: StitchConfig,
    canvas: Option<TileCanvas>,
    /// Previous accepted frame (full, including fixed bars).
    prev: Option<FrameBuffer>,
    /// First frame, held until the second frame reveals the fixed bars.
    pending_first: Option<FrameBuffer>,
    header: u32,
    footer: u32,
    bands_locked: bool,
    frames_accepted: u32,
    undo_stack: Vec<Checkpoint>,
    // Test hooks for small tiles; None = production limits.
    tile_limits: Option<(u32, usize, Option<PathBuf>)>,
}

impl StitchSession {
    pub fn new(cfg: StitchConfig) -> Self {
        Self {
            cfg,
            canvas: None,
            prev: None,
            pending_first: None,
            header: 0,
            footer: 0,
            bands_locked: false,
            frames_accepted: 0,
            undo_stack: Vec::new(),
            tile_limits: None,
        }
    }

    /// Session with custom tile limits (tests / constrained devices).
    pub fn with_tile_limits(
        cfg: StitchConfig,
        tile_rows: u32,
        max_mem_tiles: usize,
        spill_dir: Option<PathBuf>,
    ) -> Self {
        let mut s = Self::new(cfg);
        s.tile_limits = Some((tile_rows, max_mem_tiles, spill_dir));
        s
    }

    pub fn header_rows(&self) -> u32 {
        self.header
    }
    pub fn footer_rows(&self) -> u32 {
        self.footer
    }
    pub fn frames_accepted(&self) -> u32 {
        self.frames_accepted
    }
    pub fn canvas_height(&self) -> u32 {
        self.canvas.as_ref().map(|c| c.height()).unwrap_or(0)
    }
    /// Height `finish` would export right now.
    pub fn total_height(&self) -> u32 {
        if let Some(f) = &self.pending_first {
            return f.height;
        }
        if self.canvas.is_none() {
            return 0;
        }
        self.header + self.canvas_height() + self.footer
    }
    pub fn spilled_tiles(&self) -> usize {
        self.canvas
            .as_ref()
            .map(|c| c.spilled_tile_count())
            .unwrap_or(0)
    }

    fn make_canvas(&self, width: u32) -> TileCanvas {
        match &self.tile_limits {
            Some((rows, mem, dir)) => TileCanvas::with_limits(width, *rows, *mem, dir.clone()),
            None => TileCanvas::new(width),
        }
    }

    // Move accepted frames into a bounded history. Spilling canvas tiles
    // alone cannot bound the full-size viewports retained for undo.
    fn remember(&mut self, cp: Checkpoint) {
        const MAX_BYTES: usize = 32 * 1024 * 1024;
        self.undo_stack.push(cp);
        let mut bytes = 0usize;
        let keep = self
            .undo_stack
            .iter()
            .rev()
            .take(64)
            .take_while(|item| {
                bytes = bytes.saturating_add(item.prev.as_ref().map_or(0, |f| f.pixels.capacity()));
                bytes <= MAX_BYTES
            })
            .count();
        self.undo_stack.drain(..self.undo_stack.len() - keep);
    }

    /// Push the next captured frame. On `Err` (no confident offset,
    /// size change, …) the session state is unchanged.
    pub fn push_frame(&mut self, frame: FrameBuffer) -> Result<PushOutcome, String> {
        if frame.is_empty() {
            return Err("empty frame".into());
        }
        // First frame: hold it until a second frame reveals fixed bars.
        if self.prev.is_none() && self.pending_first.is_none() && self.canvas.is_none() {
            let h = frame.height;
            self.undo_stack.push(Checkpoint {
                canvas_height: 0,
                prev: None,
                header: 0,
                footer: 0,
                frames_accepted: 0,
            });
            self.pending_first = Some(frame);
            self.frames_accepted = 1;
            return Ok(PushOutcome::FirstFrame { height: h });
        }

        let prev = self
            .prev
            .as_ref()
            .or(self.pending_first.as_ref())
            .expect("prev or pending_first set");
        if frame.width != prev.width || frame.height != prev.height {
            return Err(format!(
                "frame size {}x{} != session {}x{} (window resized? start a new session)",
                frame.width, frame.height, prev.width, prev.height
            ));
        }

        // Lock fixed bands from the first pair; later pairs can only
        // shrink them (a bar that changed once is not fixed).
        let (mut header, mut footer) = (self.header, self.footer);
        if !self.bands_locked {
            let (h, f) = detect_fixed_bands(&[prev, &frame], self.cfg.max_fixed_frac);
            header = h;
            footer = f;
        }

        let m = find_offset(prev, &frame, header, footer, &self.cfg).ok_or_else(|| {
            "no confident scroll offset (ZNCC below threshold); frame rejected".to_string()
        })?;

        if m.offset == 0 {
            return Ok(PushOutcome::Duplicate { zncc: m.zncc });
        }
        if m.offset < 0 {
            return Ok(PushOutcome::ScrolledBack {
                offset: m.offset,
                zncc: m.zncc,
            });
        }

        let content_h = frame.height - header - footer;
        let new_rows = m.offset as u32;
        let old_height = self.canvas_height();
        let start = header + content_h - new_rows;
        if let Some(canvas) = self.canvas.as_mut() {
            if let Err(e) = canvas.append_rows(&frame, start, new_rows) {
                canvas.truncate(old_height);
                return Err(e);
            }
        } else {
            let mut canvas = self.make_canvas(frame.width);
            canvas.append_rows(prev, header, content_h)?;
            canvas.append_rows(&frame, start, new_rows)?;
            self.canvas = Some(canvas);
        }
        let cp = Checkpoint {
            canvas_height: old_height,
            prev: self.prev.take().or_else(|| self.pending_first.take()),
            header: self.header,
            footer: self.footer,
            frames_accepted: self.frames_accepted,
        };
        self.remember(cp);
        self.header = header;
        self.footer = footer;
        self.bands_locked = true;
        self.prev = Some(frame);
        self.frames_accepted += 1;
        Ok(PushOutcome::Appended {
            offset: m.offset,
            zncc: m.zncc,
            new_rows,
            total_height: self.total_height(),
        })
    }

    /// Roll back the last accepted frame. Returns `false` when there is
    /// nothing to undo. Undoing the second frame returns to the
    /// pending-first state; undoing the first empties the session.
    pub fn undo(&mut self) -> bool {
        let Some(cp) = self.undo_stack.pop() else {
            return false;
        };
        if cp.frames_accepted == 0 {
            self.canvas = None;
            self.prev = None;
            self.pending_first = None;
            self.header = 0;
            self.footer = 0;
            self.bands_locked = false;
            self.frames_accepted = 0;
            return true;
        }
        if cp.canvas_height == 0 {
            // Back to just the first frame (bands unlock again).
            self.canvas = None;
            self.pending_first = cp.prev;
            self.prev = None;
            self.header = 0;
            self.footer = 0;
            self.bands_locked = false;
        } else {
            if let Some(canvas) = &mut self.canvas {
                canvas.truncate(cp.canvas_height);
            }
            self.prev = cp.prev;
            self.header = cp.header;
            self.footer = cp.footer;
        }
        self.frames_accepted = cp.frames_accepted;
        true
    }

    /// Encode one scanline at a time, including spilled tiles. Only a complete
    /// file is published and an existing destination is never overwritten.
    pub fn save_png(&self, path: &std::path::Path) -> Result<(), String> {
        self.write_png(path, false)
    }
    pub fn save_png_confirmed(&self, path: &std::path::Path) -> Result<(), String> {
        self.write_png(path, true)
    }
    fn write_png(&self, path: &std::path::Path, overwrite: bool) -> Result<(), String> {
        use std::io::Write;
        let frame = self
            .prev
            .as_ref()
            .or(self.pending_first.as_ref())
            .ok_or("Empty session")?;
        let height = self.total_height();
        let mut file = tempfile::NamedTempFile::new_in(path.parent().ok_or("No output folder")?)
            .map_err(|e| e.to_string())?;
        {
            let mut encoder = png::Encoder::new(file.as_file_mut(), frame.width, height);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_compression(png::Compression::Fast);
            let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
            let mut stream = writer.stream_writer().map_err(|e| e.to_string())?;
            let rb = frame.width as usize * 4;
            let mut row = Vec::with_capacity(frame.width as usize * 3);
            for y in 0..height {
                let bytes = if let Some(c) = self
                    .canvas
                    .as_ref()
                    .filter(|_| y >= self.header && y < height - self.footer)
                {
                    let index = y - self.header;
                    let tile = &c.tiles[(index / c.tile_rows) as usize];
                    let start = (index % c.tile_rows) as usize * rb;
                    &tile.as_slice()[start..start + rb]
                } else {
                    let src = if y >= height - self.footer {
                        frame.height - (height - y)
                    } else {
                        y
                    };
                    let start = src as usize * frame.stride;
                    &frame.pixels[start..start + rb]
                };
                row.clear();
                for px in bytes.chunks_exact(4) {
                    row.extend_from_slice(&[px[2], px[1], px[0]]);
                }
                stream.write_all(&row).map_err(|e| e.to_string())?;
            }
            stream.finish().map_err(|e| e.to_string())?;
            writer.finish().map_err(|e| e.to_string())?;
        }
        if overwrite {
            file.persist(path).map_err(|e| e.to_string())?;
        } else {
            file.persist_noclobber(path).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Export header (once) + stitched content + footer (once).
    pub fn finish(&self) -> Result<FrameBuffer, String> {
        if let Some(f) = &self.pending_first {
            return Ok(f.clone());
        }
        let (Some(canvas), Some(prev)) = (&self.canvas, &self.prev) else {
            return Err("no frames stitched yet".into());
        };
        let total = self.header + canvas.height() + self.footer;
        let mut out = FrameBuffer::new(prev.width, total);
        let rb = prev.width as usize * 4;
        for y in 0..self.header as usize {
            let src = y * prev.stride;
            out.pixels[y * out.stride..y * out.stride + rb]
                .copy_from_slice(&prev.pixels[src..src + rb]);
        }
        canvas.copy_into(&mut out, self.header)?;
        for i in 0..self.footer as usize {
            let src = (prev.height as usize - self.footer as usize + i) * prev.stride;
            let dst = (self.header as usize + canvas.height() as usize + i) * out.stride;
            out.pixels[dst..dst + rb].copy_from_slice(&prev.pixels[src..src + rb]);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: u32 = 64;
    const HEADER: u32 = 3;
    const FOOTER: u32 = 2;
    const CONTENT: u32 = 40;
    const H: u32 = HEADER + CONTENT + FOOTER;

    fn hash_px(seed: u32, x: u32) -> [u8; 4] {
        let mut v = seed.wrapping_mul(2_654_435_761) ^ x.wrapping_mul(40_503);
        v ^= v >> 13;
        v = v.wrapping_mul(0x5bd1_e995);
        v ^= v >> 15;
        [v as u8, (v >> 8) as u8, (v >> 16) as u8, 255]
    }

    /// Frame whose content shows global rows `scroll..scroll+CONTENT`,
    /// with fixed header/footer bars.
    fn frame_at(scroll: u32) -> FrameBuffer {
        let mut f = FrameBuffer::new(W, H);
        for y in 0..H {
            for x in 0..W {
                let px = if y < HEADER {
                    hash_px(10_000 + y, x)
                } else if y >= HEADER + CONTENT {
                    hash_px(20_000 + (y - HEADER - CONTENT), x)
                } else {
                    hash_px(scroll + (y - HEADER), x)
                };
                f.set_pixel(x, y, px);
            }
        }
        f
    }

    fn session() -> StitchSession {
        StitchSession::new(StitchConfig {
            min_overlap_rows: 8,
            ..Default::default()
        })
    }

    #[test]
    fn fixed_bands_detected_and_stripped() {
        let a = frame_at(0);
        let b = frame_at(12);
        let (h, f) = detect_fixed_bands(&[&a, &b], 1.0 / 3.0);
        assert_eq!((h, f), (HEADER, FOOTER));
        // Single frame / mismatched sizes: no bands claimed.
        assert_eq!(detect_fixed_bands(&[&a], 0.33), (0, 0));
        let small = FrameBuffer::new(W, 10);
        assert_eq!(detect_fixed_bands(&[&a, &small], 0.33), (0, 0));
    }

    #[test]
    fn offset_solved_exactly() {
        let cfg = StitchConfig {
            min_overlap_rows: 8,
            ..Default::default()
        };
        for scroll in [1u32, 5, 12, 25, 31] {
            let m = find_offset(&frame_at(0), &frame_at(scroll), HEADER, FOOTER, &cfg)
                .unwrap_or_else(|| panic!("no offset for scroll {scroll}"));
            assert_eq!(m.offset, scroll as i32, "scroll {scroll}");
            assert!(m.zncc > 0.99, "zncc {} for scroll {scroll}", m.zncc);
            assert_eq!(m.overlap_rows, CONTENT - scroll);
        }
        // Scrolled back up: negative offset.
        let m = find_offset(&frame_at(20), &frame_at(14), HEADER, FOOTER, &cfg).unwrap();
        assert_eq!(m.offset, -6);
        // Unrelated content: no confident offset.
        let mut alien = frame_at(0);
        for y in HEADER..HEADER + CONTENT {
            for x in 0..W {
                alien.set_pixel(x, y, hash_px(900_000 + y * 7, x * 3));
            }
        }
        assert!(find_offset(&frame_at(0), &alien, HEADER, FOOTER, &cfg).is_none());
    }

    #[test]
    fn stitch_height_and_content() {
        let mut s = session();
        assert!(matches!(
            s.push_frame(frame_at(0)).unwrap(),
            PushOutcome::FirstFrame { .. }
        ));
        // Duplicate frame appends nothing.
        assert!(matches!(
            s.push_frame(frame_at(0)).unwrap(),
            PushOutcome::Duplicate { .. }
        ));
        match s.push_frame(frame_at(12)).unwrap() {
            PushOutcome::Appended {
                offset,
                new_rows,
                total_height,
                ..
            } => {
                assert_eq!((offset, new_rows), (12, 12));
                assert_eq!(total_height, HEADER + CONTENT + 12 + FOOTER);
            }
            other => panic!("unexpected {other:?}"),
        }
        s.push_frame(frame_at(30)).unwrap();
        assert_eq!((s.header_rows(), s.footer_rows()), (HEADER, FOOTER));
        assert_eq!(s.total_height(), HEADER + CONTENT + 30 + FOOTER);
        let out = s.finish().unwrap();
        assert_eq!((out.width, out.height), (W, H + 30));
        // Header once at top, footer once at bottom, content continuous:
        // exported content row g must equal global row g for all g.
        let reference = frame_at(0);
        assert_eq!(out.pixel(5, 1), reference.pixel(5, 1)); // header
        assert_eq!(out.pixel(5, out.height - 1), reference.pixel(5, H - 1)); // footer
        for g in [0u32, 11, 12, 39, 40, 55, 69] {
            let expect = hash_px(g, 7);
            assert_eq!(out.pixel(7, HEADER + g), Some(expect), "global row {g}");
        }
    }

    #[test]
    fn rejected_frame_leaves_state_untouched() {
        let mut s = session();
        s.push_frame(frame_at(0)).unwrap();
        s.push_frame(frame_at(10)).unwrap();
        let before = s.total_height();
        let mut alien = frame_at(20);
        for y in HEADER..HEADER + CONTENT {
            for x in 0..W {
                alien.set_pixel(x, y, hash_px(555_000 + y, x));
            }
        }
        assert!(s.push_frame(alien).is_err());
        assert_eq!(s.total_height(), before);
        // Session still usable afterwards.
        assert!(matches!(
            s.push_frame(frame_at(18)).unwrap(),
            PushOutcome::Appended { offset: 8, .. }
        ));
        // Size change is an explicit error too.
        assert!(s.push_frame(FrameBuffer::new(W, H + 1)).is_err());
    }

    #[test]
    fn undo_rolls_back_last_frame() {
        let mut s = session();
        assert!(!s.undo());
        s.push_frame(frame_at(0)).unwrap();
        s.push_frame(frame_at(12)).unwrap();
        s.push_frame(frame_at(30)).unwrap();
        assert_eq!(s.total_height(), H + 30);
        assert!(s.undo());
        assert_eq!(s.total_height(), H + 12);
        assert_eq!(s.frames_accepted(), 2);
        // Re-push a different continuation after undo.
        s.push_frame(frame_at(20)).unwrap();
        assert_eq!(s.total_height(), H + 20);
        let out = s.finish().unwrap();
        assert_eq!(out.pixel(7, HEADER + 59), Some(hash_px(59, 7)));
        // Undo all the way down.
        assert!(s.undo());
        assert!(s.undo());
        assert_eq!(s.total_height(), H); // pending first frame
        assert!(s.undo());
        assert_eq!(s.total_height(), 0);
        assert!(!s.undo());
        assert!(s.finish().is_err());
    }

    #[test]
    fn tile_canvas_spills_and_reads_back() {
        // tile_rows=4, keep 2 in RAM: 20 rows => 5 tiles, 3 spilled.
        let mut canvas = TileCanvas::with_limits(W, 4, 2, None);
        let src = frame_at(0); // 45 rows available
        canvas.append_rows(&src, 0, 20).unwrap();
        assert_eq!(canvas.height(), 20);
        assert_eq!(canvas.tile_count(), 5);
        assert_eq!(canvas.mem_tile_count(), 2);
        assert_eq!(canvas.spilled_tile_count(), 3);
        let out = canvas.export();
        assert_eq!(out.height, 20);
        for y in 0..20 {
            assert_eq!(out.pixel(9, y), src.pixel(9, y), "row {y}");
        }
        // Truncate into a spilled tile, then overwrite through the mmap.
        canvas.truncate(6);
        assert_eq!(canvas.height(), 6);
        canvas.append_rows(&src, 30, 6).unwrap();
        let out = canvas.export();
        assert_eq!(out.height, 12);
        assert_eq!(out.pixel(9, 5), src.pixel(9, 5));
        assert_eq!(out.pixel(9, 6), src.pixel(9, 30));
        assert_eq!(out.pixel(9, 11), src.pixel(9, 35));
        // Width / range validation.
        assert!(canvas.append_rows(&FrameBuffer::new(8, 8), 0, 1).is_err());
        assert!(canvas.append_rows(&src, 44, 2).is_err());
    }

    #[test]
    fn session_spill_and_undo_across_tiles() {
        // Small tiles force spill inside a real session; undo must
        // truncate across spilled tiles and re-append correctly.
        let cfg = StitchConfig {
            min_overlap_rows: 8,
            ..Default::default()
        };
        let mut s = StitchSession::with_tile_limits(cfg, 16, 2, None);
        s.push_frame(frame_at(0)).unwrap();
        s.push_frame(frame_at(25)).unwrap();
        s.push_frame(frame_at(50)).unwrap();
        s.push_frame(frame_at(75)).unwrap();
        assert_eq!(s.canvas_height(), CONTENT + 75);
        assert!(
            s.spilled_tiles() > 0,
            "expected spill, got {}",
            s.spilled_tiles()
        );
        let out = s.finish().unwrap();
        assert_eq!(out.height, H + 75);
        assert_eq!(out.pixel(7, HEADER + 114), Some(hash_px(114, 7)));
        assert!(s.undo());
        assert_eq!(s.total_height(), H + 50);
        s.push_frame(frame_at(60)).unwrap();
        let out = s.finish().unwrap();
        assert_eq!(out.height, H + 60);
        assert_eq!(out.pixel(7, HEADER + 99), Some(hash_px(99, 7)));
    }

    #[test]
    fn png_streams_spills_and_never_overwrites() {
        let mut session = StitchSession::with_tile_limits(
            StitchConfig {
                min_overlap_rows: 8,
                ..Default::default()
            },
            8,
            1,
            None,
        );
        let dir = tempfile::tempdir().unwrap();
        for n in [0, 12, 24] {
            session.push_frame(frame_at(n)).unwrap();
            let file = dir.path().join(format!("{n}.png"));
            session.save_png(&file).unwrap();
            assert!(session.save_png(&file).is_err());
            let mut decoder =
                png::Decoder::new(std::io::BufReader::new(std::fs::File::open(file).unwrap()))
                    .read_info()
                    .unwrap();
            let mut rgb = vec![0; decoder.output_buffer_size().unwrap()];
            decoder.next_frame(&mut rgb).unwrap();
            let original = session.finish().unwrap();
            assert_eq!(rgb.len(), original.pixels.len() / 4 * 3);
            for (a, b) in rgb.chunks_exact(3).zip(original.pixels.chunks_exact(4)) {
                assert_eq!(a, [b[2], b[1], b[0]]);
            }
        }
        assert!(session.spilled_tiles() > 0);
    }

    #[test]
    fn history_is_bounded_and_keeps_latest() {
        let mut s = session();
        for n in 0..70 {
            s.remember(Checkpoint {
                canvas_height: n,
                prev: None,
                header: 0,
                footer: 0,
                frames_accepted: n,
            });
        }
        assert_eq!(s.undo_stack.len(), 64);
        for n in 70..73 {
            s.remember(Checkpoint {
                canvas_height: n,
                prev: Some(FrameBuffer::new(2048, 2048)),
                header: 0,
                footer: 0,
                frames_accepted: n,
            });
        }
        assert_eq!(s.undo_stack.len(), 2);
        assert_eq!(s.undo_stack[0].canvas_height, 71);
    }

    #[test]
    fn production_tile_constants() {
        for width in [320, 1920, 3840, 7680] {
            let canvas = TileCanvas::new(width);
            assert!(canvas.max_mem_tiles * canvas.tile_capacity_bytes() <= 32 << 20);
        }
        assert_eq!(TILE_ROWS, 2048);
        assert_eq!(MAX_MEM_TILES, 8);
        let c = TileCanvas::new(100);
        assert_eq!((c.width(), c.height(), c.tile_count()), (100, 0, 0));
    }
}
