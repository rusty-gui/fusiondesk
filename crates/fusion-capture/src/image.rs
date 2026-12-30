//! In-memory BGRA frame buffer + BMP encoding (pure logic).
//!
//! Pixel layout is BGRA, 4 bytes per pixel, matching both the Windows
//! GDI/DXGI capture formats and 32-bit BMP, so no channel swizzle is
//! needed on either side. `stride` is bytes per row and may exceed
//! `width * 4` when wrapping a capture surface with row padding.

use crate::selection::Rect;

/// One BGRA pixel: `[blue, green, red, alpha]`.
pub type Bgra = [u8; 4];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameBuffer {
    pub width: u32,
    pub height: u32,
    /// Bytes per row (>= width * 4).
    pub stride: usize,
    pub pixels: Vec<u8>,
}

pub const MAX_FRAME_PIXELS: u64 = 64 * 1024 * 1024;

/// Decode a 24/32-bit BMP (as produced by FrameBuffer::to_bmp_bytes).
/// Header claims are validated against the actual byte length and the
/// [`MAX_FRAME_PIXELS`] cap *before* allocating the frame, so a tiny
/// crafted header cannot force a multi-GB allocation.
pub fn frame_from_bmp(bytes: &[u8]) -> Result<FrameBuffer, String> {
    if bytes.len() < 54 || &bytes[0..2] != b"BM" {
        return Err("not a BMP".into());
    }
    let data_off = u32::from_le_bytes(bytes[10..14].try_into().unwrap()) as usize;
    let width = i32::from_le_bytes(bytes[18..22].try_into().unwrap());
    let height_raw = i32::from_le_bytes(bytes[22..26].try_into().unwrap());
    let bpp = u16::from_le_bytes(bytes[28..30].try_into().unwrap());
    if width <= 0 || height_raw == 0 || !(bpp == 24 || bpp == 32) {
        return Err(format!("unsupported BMP {width}x{height_raw} {bpp}bpp"));
    }
    let height = height_raw.unsigned_abs();
    let top_down = height_raw < 0;
    let pixels = width as u64 * height as u64;
    if pixels > MAX_FRAME_PIXELS {
        return Err(format!(
            "BMP {width}x{height} is {pixels} pixels, over the {MAX_FRAME_PIXELS} pixel limit"
        ));
    }
    let row_bytes = ((width as usize * bpp as usize + 31) / 32) * 4;
    let needed = row_bytes
        .checked_mul(height as usize)
        .and_then(|n| data_off.checked_add(n))
        .ok_or("BMP size overflow")?;
    if data_off < 54 || needed > bytes.len() {
        return Err(format!(
            "BMP truncated: {width}x{height} {bpp}bpp needs {needed} bytes, got {}",
            bytes.len()
        ));
    }
    let mut frame = FrameBuffer::new(width as u32, height);
    for row in 0..height as usize {
        let src_row = if top_down {
            row
        } else {
            height as usize - 1 - row
        };
        let src = data_off + src_row * row_bytes;
        for x in 0..width as usize {
            let o = src + x * (bpp as usize / 8);
            if o + 2 >= bytes.len() {
                return Err("BMP truncated".into());
            }
            let a = if bpp == 32 && o + 3 < bytes.len() {
                bytes[o + 3]
            } else {
                255
            };
            frame.set_pixel(
                x as u32,
                row as u32,
                [bytes[o], bytes[o + 1], bytes[o + 2], a],
            );
        }
    }
    Ok(frame)
}

impl FrameBuffer {
    /// Zero-filled (transparent black) buffer with tight stride.
    pub fn new(width: u32, height: u32) -> Self {
        let stride = width as usize * 4;
        Self {
            width,
            height,
            stride,
            pixels: vec![0; stride * height as usize],
        }
    }

    /// Wrap existing pixels (e.g. from a capture surface with padding).
    pub fn from_pixels(
        width: u32,
        height: u32,
        stride: usize,
        pixels: Vec<u8>,
    ) -> Result<Self, String> {
        if stride < width as usize * 4 {
            return Err(format!(
                "stride {stride} too small for width {width} (need >= {})",
                width as usize * 4
            ));
        }
        let need = stride
            .checked_mul(height as usize)
            .ok_or("frame size overflow")?;
        if pixels.len() < need {
            return Err(format!(
                "pixel buffer too small: {} bytes, need {need}",
                pixels.len()
            ));
        }
        Ok(Self {
            width,
            height,
            stride,
            pixels,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    fn offset(&self, x: u32, y: u32) -> Option<usize> {
        if x < self.width && y < self.height {
            Some(y as usize * self.stride + x as usize * 4)
        } else {
            None
        }
    }

    /// Read a pixel; `None` outside the buffer.
    pub fn pixel(&self, x: u32, y: u32) -> Option<Bgra> {
        let o = self.offset(x, y)?;
        Some([
            self.pixels[o],
            self.pixels[o + 1],
            self.pixels[o + 2],
            self.pixels[o + 3],
        ])
    }

    /// Write a pixel. Returns `false` (and writes nothing) outside.
    pub fn set_pixel(&mut self, x: u32, y: u32, px: Bgra) -> bool {
        match self.offset(x, y) {
            Some(o) => {
                self.pixels[o..o + 4].copy_from_slice(&px);
                true
            }
            None => false,
        }
    }

    /// Signed-coordinate write for drawing code; clips silently.
    pub fn set_pixel_i32(&mut self, x: i32, y: i32, px: Bgra) -> bool {
        if x < 0 || y < 0 {
            return false;
        }
        self.set_pixel(x as u32, y as u32, px)
    }

    pub fn fill(&mut self, px: Bgra) {
        for y in 0..self.height {
            let row = y as usize * self.stride;
            for x in 0..self.width as usize {
                let o = row + x * 4;
                self.pixels[o..o + 4].copy_from_slice(&px);
            }
        }
    }

    /// Fill a rect, clipped to the buffer (rect may be negative-origin,
    /// partially or fully outside, or un-normalized).
    pub fn fill_rect(&mut self, rect: Rect, px: Bgra) {
        let bounds = Rect::new(0, 0, self.width as i32, self.height as i32);
        let Some(r) = rect.intersect(bounds) else {
            return;
        };
        for y in r.y..r.y + r.height {
            let row = y as usize * self.stride;
            for x in r.x..r.x + r.width {
                let o = row + x as usize * 4;
                self.pixels[o..o + 4].copy_from_slice(&px);
            }
        }
    }

    /// Copy out a sub-rectangle as a new tight-stride buffer. The rect is
    /// clipped to the buffer; a fully-outside or empty rect yields a
    /// 0x0 buffer (check `is_empty()`).
    pub fn crop(&self, rect: Rect) -> FrameBuffer {
        let bounds = Rect::new(0, 0, self.width as i32, self.height as i32);
        let Some(r) = rect.intersect(bounds) else {
            return FrameBuffer::new(0, 0);
        };
        let mut out = FrameBuffer::new(r.width as u32, r.height as u32);
        let row_bytes = r.width as usize * 4;
        for row in 0..r.height as usize {
            let src = (r.y as usize + row) * self.stride + r.x as usize * 4;
            let dst = row * out.stride;
            out.pixels[dst..dst + row_bytes].copy_from_slice(&self.pixels[src..src + row_bytes]);
        }
        out
    }

    /// 32-bit BMP (BGRA, alpha preserved). See [`Self::to_bmp_bytes_bpp`].
    pub fn to_bmp_bytes(&self) -> Vec<u8> {
        self.to_bmp_bytes_bpp(32).expect("32bpp always supported")
    }

    /// 24-bit BMP (BGR, alpha dropped) — smaller, for clipboard targets
    /// that mishandle 32-bit alpha.
    pub fn to_bmp_bytes_24(&self) -> Vec<u8> {
        self.to_bmp_bytes_bpp(24).expect("24bpp always supported")
    }

    /// Encode as a Windows BMP: 14-byte file header + 40-byte
    /// BITMAPINFOHEADER, uncompressed (BI_RGB), bottom-up rows.
    /// `bpp` must be 24 or 32.
    pub fn to_bmp_bytes_bpp(&self, bpp: u16) -> Result<Vec<u8>, String> {
        if bpp != 24 && bpp != 32 {
            return Err(format!("unsupported BMP bit depth {bpp} (want 24 or 32)"));
        }
        let bytes_pp = (bpp / 8) as usize;
        // BMP rows are padded up to a multiple of 4 bytes.
        let row_bytes = (self.width as usize * bytes_pp + 3) & !3;
        let image_size = row_bytes * self.height as usize;
        let data_offset = 14 + 40;
        let file_size = data_offset + image_size;

        let mut out = Vec::with_capacity(file_size);
        // BITMAPFILEHEADER
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&(file_size as u32).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // reserved
        out.extend_from_slice(&0u16.to_le_bytes()); // reserved
        out.extend_from_slice(&(data_offset as u32).to_le_bytes());
        // BITMAPINFOHEADER
        out.extend_from_slice(&40u32.to_le_bytes());
        out.extend_from_slice(&(self.width as i32).to_le_bytes());
        // Positive height = bottom-up row order.
        out.extend_from_slice(&(self.height as i32).to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&bpp.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB, no compression
        out.extend_from_slice(&(image_size as u32).to_le_bytes());
        out.extend_from_slice(&2835i32.to_le_bytes()); // ~72 DPI, x
        out.extend_from_slice(&2835i32.to_le_bytes()); // ~72 DPI, y
        out.extend_from_slice(&0u32.to_le_bytes()); // palette colors
        out.extend_from_slice(&0u32.to_le_bytes()); // important colors
        debug_assert_eq!(out.len(), data_offset);

        let padding = row_bytes - self.width as usize * bytes_pp;
        for y in (0..self.height).rev() {
            let row = y as usize * self.stride;
            for x in 0..self.width as usize {
                let o = row + x * 4;
                out.extend_from_slice(&self.pixels[o..o + bytes_pp]);
            }
            out.resize(out.len() + padding, 0);
        }
        debug_assert_eq!(out.len(), file_size);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Bgra = [0, 0, 255, 255];
    const GREEN: Bgra = [0, 255, 0, 255];
    const BLUE: Bgra = [255, 0, 0, 255];

    fn sample() -> FrameBuffer {
        // 3x2, every pixel distinct: value = index in B channel.
        let mut fb = FrameBuffer::new(3, 2);
        for y in 0..2 {
            for x in 0..3 {
                fb.set_pixel(x, y, [(y * 3 + x) as u8, 0, 0, 255]);
            }
        }
        fb
    }

    #[test]
    fn new_is_zeroed_tight_stride() {
        let fb = FrameBuffer::new(4, 3);
        assert_eq!(fb.stride, 16);
        assert_eq!(fb.pixels.len(), 48);
        assert_eq!(fb.pixel(3, 2), Some([0, 0, 0, 0]));
        assert!(FrameBuffer::new(0, 0).is_empty());
    }

    #[test]
    fn pixel_read_write_and_bounds() {
        let mut fb = FrameBuffer::new(2, 2);
        assert!(fb.set_pixel(1, 0, RED));
        assert_eq!(fb.pixel(1, 0), Some(RED));
        assert_eq!(fb.pixel(0, 0), Some([0, 0, 0, 0]));
        assert!(!fb.set_pixel(2, 0, RED));
        assert!(!fb.set_pixel_i32(-1, 0, RED));
        assert_eq!(fb.pixel(2, 0), None);
        assert_eq!(fb.pixel(0, 2), None);
    }

    #[test]
    fn from_pixels_validates_stride_and_size() {
        // Padded stride (capture surface style) is accepted and honored.
        let mut px = vec![0u8; 16 * 2];
        px[16..20].copy_from_slice(&GREEN); // row 1, x=0 with stride 16
        let fb = FrameBuffer::from_pixels(2, 2, 16, px).unwrap();
        assert_eq!(fb.pixel(0, 1), Some(GREEN));
        assert!(FrameBuffer::from_pixels(2, 2, 4, vec![0; 64]).is_err());
        assert!(FrameBuffer::from_pixels(2, 2, 8, vec![0; 8]).is_err());
    }

    #[test]
    fn fill_and_fill_rect_clipped() {
        let mut fb = FrameBuffer::new(4, 4);
        fb.fill(BLUE);
        assert_eq!(fb.pixel(3, 3), Some(BLUE));
        // Partially outside on the top-left.
        fb.fill_rect(Rect::new(-2, -2, 4, 4), RED);
        assert_eq!(fb.pixel(0, 0), Some(RED));
        assert_eq!(fb.pixel(1, 1), Some(RED));
        assert_eq!(fb.pixel(2, 2), Some(BLUE));
        // Fully outside: no-op, no panic.
        fb.fill_rect(Rect::new(100, 100, 5, 5), GREEN);
        assert_eq!(fb.pixel(3, 3), Some(BLUE));
    }

    #[test]
    fn crop_copies_region() {
        let fb = sample();
        let c = fb.crop(Rect::new(1, 0, 2, 2));
        assert_eq!((c.width, c.height, c.stride), (2, 2, 8));
        assert_eq!(c.pixel(0, 0), Some([1, 0, 0, 255]));
        assert_eq!(c.pixel(1, 1), Some([5, 0, 0, 255]));
        // Original untouched.
        assert_eq!(fb.pixel(1, 0), Some([1, 0, 0, 255]));
    }

    #[test]
    fn crop_clips_and_empty_outside() {
        let fb = sample();
        let c = fb.crop(Rect::new(-1, -1, 3, 3));
        assert_eq!((c.width, c.height), (2, 2));
        assert_eq!(c.pixel(0, 0), Some([0, 0, 0, 255]));
        assert!(fb.crop(Rect::new(10, 10, 5, 5)).is_empty());
        assert!(fb.crop(Rect::new(0, 0, 0, 2)).is_empty());
    }

    fn u32_at(b: &[u8], off: usize) -> u32 {
        u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
    }
    fn u16_at(b: &[u8], off: usize) -> u16 {
        u16::from_le_bytes(b[off..off + 2].try_into().unwrap())
    }

    #[test]
    fn bmp32_header_and_bottom_up_rows() {
        let mut fb = FrameBuffer::new(2, 2);
        fb.set_pixel(0, 0, RED); // top-left
        fb.set_pixel(0, 1, BLUE); // bottom-left
        let bmp = fb.to_bmp_bytes();
        assert_eq!(&bmp[0..2], b"BM");
        assert_eq!(u32_at(&bmp, 2) as usize, bmp.len()); // file size
        assert_eq!(u32_at(&bmp, 10), 54); // data offset
        assert_eq!(u32_at(&bmp, 14), 40); // info header size
        assert_eq!(u32_at(&bmp, 18), 2); // width
        assert_eq!(u32_at(&bmp, 22), 2); // height (positive = bottom-up)
        assert_eq!(u16_at(&bmp, 28), 32); // bpp
        assert_eq!(bmp.len(), 54 + 2 * 2 * 4);
        // First stored row is the image's bottom row.
        assert_eq!(&bmp[54..58], &BLUE);
        // Second stored row starts with the top-left pixel.
        assert_eq!(&bmp[54 + 8..54 + 12], &RED);
    }

    #[test]
    fn bmp24_drops_alpha_and_pads_rows() {
        let mut fb = FrameBuffer::new(3, 1); // 3px * 3B = 9 -> padded to 12
        fb.set_pixel(0, 0, [10, 20, 30, 40]);
        fb.set_pixel(2, 0, RED);
        let bmp = fb.to_bmp_bytes_24();
        assert_eq!(u16_at(&bmp, 28), 24);
        assert_eq!(bmp.len(), 54 + 12);
        assert_eq!(&bmp[54..57], &[10, 20, 30]); // BGR, no alpha
        assert_eq!(&bmp[54 + 6..54 + 9], &[0, 0, 255]);
        assert_eq!(&bmp[54 + 9..54 + 12], &[0, 0, 0]); // padding
    }

    #[test]
    fn bmp_rejects_other_depths_and_handles_empty() {
        let fb = FrameBuffer::new(1, 1);
        assert!(fb.to_bmp_bytes_bpp(8).is_err());
        let empty = FrameBuffer::new(0, 0).to_bmp_bytes();
        assert_eq!(empty.len(), 54);
        assert_eq!(&empty[0..2], b"BM");
    }
}
