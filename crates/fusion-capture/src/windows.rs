//! Native Windows layer: screen capture, selection overlay, pin windows.
//!
//! Capture strategy: DXGI Desktop Duplication is attempted first (fast,
//! hardware-accelerated content included); GDI BitBlt is the fallback and
//! the result is tagged with its source so callers never guess. All
//! geometry is physical pixels under Per-Monitor v2 DPI awareness
//! (GLM design review, 2026-12-30: mixed-DPI + negative virtual-screen
//! origins are the classic overlay bug).
//!
//! This module only drives the pure-logic state machines in
//! selection/toolbar/pin/annotate; it contains no geometry of its own.
//! Selection and annotation use physical pixels. A region-only caller takes the
//! crop directly, without writing the image to the clipboard or disk.

use crate::image::FrameBuffer;
use crate::pin::{PinAction, PinState};
use crate::selection::{FPoint, MouseButton, Point, Rect, SelectionState};
use crate::toolbar::{EditorState, ToolbarAction};
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureSource {
    Dxgi,
    Gdi,
}

pub struct CapturedFrame {
    pub frame: FrameBuffer,
    /// Virtual-screen origin (may be negative with left/top monitors).
    pub origin: Point,
    pub source: CaptureSource,
}

/// Declare Per-Monitor v2 DPI awareness before any window exists.
pub fn init_dpi_awareness() {
    use windows_sys::Win32::UI::HiDpi::{
        SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    };
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub fn virtual_screen_rect() -> Rect {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };
    unsafe {
        Rect {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

/// Capture the whole virtual screen. DXGI first, GDI fallback.
pub fn capture_virtual_screen() -> Result<CapturedFrame, String> {
    match dxgi::capture_primary() {
        Ok(frame) => {
            // DXGI duplication covers one output; when its frame does
            // not span the whole virtual screen (extra monitor to the
            // right/below keeps the origin at 0,0, so the origin check
            // in dxgi::capture_primary cannot catch it) the overlay
            // geometry would silently mismatch the frozen image.
            // Fall back to GDI, which composes every output.
            let vs = virtual_screen_rect();
            if frame.origin.x != vs.x
                || frame.origin.y != vs.y
                || frame.frame.width as i32 != vs.width
                || frame.frame.height as i32 != vs.height
            {
                eprintln!(
                    "fusion-capture: DXGI frame {}x{} at ({},{}) != virtual screen {}x{} at ({},{}), falling back to GDI",
                    frame.frame.width,
                    frame.frame.height,
                    frame.origin.x,
                    frame.origin.y,
                    vs.width,
                    vs.height,
                    vs.x,
                    vs.y
                );
                gdi::capture_virtual_screen()
            } else {
                Ok(frame)
            }
        }
        Err(dxgi_err) => {
            eprintln!("fusion-capture: DXGI unavailable ({dxgi_err}), falling back to GDI");
            gdi::capture_virtual_screen()
        }
    }
}

mod gdi {
    use super::{CaptureSource, CapturedFrame};
    use crate::image::FrameBuffer;
    use crate::selection::Point;
    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC,
        GetDIBits, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS,
        SRCCOPY,
    };

    pub fn capture_virtual_screen() -> Result<CapturedFrame, String> {
        region(super::virtual_screen_rect())
    }

    pub fn region(rect: crate::Rect) -> Result<CapturedFrame, String> {
        if rect.width <= 0 || rect.height <= 0 {
            return Err("virtual screen has no area".into());
        }
        unsafe {
            let screen_dc = GetDC(std::ptr::null_mut());
            if screen_dc.is_null() {
                return Err("GetDC failed".into());
            }
            let mem_dc = CreateCompatibleDC(screen_dc);
            let bmp = CreateCompatibleBitmap(screen_dc, rect.width, rect.height);
            if mem_dc.is_null() || bmp.is_null() {
                if !bmp.is_null() {
                    DeleteObject(bmp);
                }
                if !mem_dc.is_null() {
                    DeleteDC(mem_dc);
                }
                ReleaseDC(std::ptr::null_mut(), screen_dc);
                return Err("CreateCompatibleDC/Bitmap failed".into());
            }
            let old = SelectObject(mem_dc, bmp);
            let ok = BitBlt(
                mem_dc,
                0,
                0,
                rect.width,
                rect.height,
                screen_dc,
                rect.x,
                rect.y,
                SRCCOPY,
            );
            if ok == 0 {
                SelectObject(mem_dc, old);
                DeleteObject(bmp);
                DeleteDC(mem_dc);
                ReleaseDC(std::ptr::null_mut(), screen_dc);
                return Err("BitBlt failed".into());
            }
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: rect.width,
                biHeight: -rect.height, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..std::mem::zeroed()
            };
            let stride = (rect.width as usize) * 4;
            let mut pixels = vec![0u8; stride * rect.height as usize];
            SelectObject(mem_dc, old);
            let lines = GetDIBits(
                mem_dc,
                bmp,
                0,
                rect.height as u32,
                pixels.as_mut_ptr() as *mut core::ffi::c_void,
                &mut info,
                DIB_RGB_COLORS,
            );
            DeleteObject(bmp);
            DeleteDC(mem_dc);
            ReleaseDC(std::ptr::null_mut(), screen_dc);
            if lines != rect.height {
                return Err(format!(
                    "GetDIBits returned {lines} of {} lines",
                    rect.height
                ));
            }
            // GDI leaves alpha undefined; force opaque.
            for px in pixels.chunks_exact_mut(4) {
                px[3] = 0xFF;
            }
            let frame =
                FrameBuffer::from_pixels(rect.width as u32, rect.height as u32, stride, pixels)
                    .map_err(|e| e.to_string())?;
            Ok(CapturedFrame {
                frame,
                origin: Point {
                    x: rect.x,
                    y: rect.y,
                },
                source: CaptureSource::Gdi,
            })
        }
    }
}

mod dxgi {
    //! DXGI Desktop Duplication for the primary output, via the typed
    //! `windows` crate COM bindings. Any failure (no GPU in CI,
    //! ACCESS_LOST, unmapped HDR format) returns Err and the caller
    //! falls back to GDI — never a panic across the FFI boundary.
    use super::{CaptureSource, CapturedFrame};
    use crate::image::FrameBuffer;
    use crate::selection::Point;
    use windows::core::Interface;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Texture2D, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ,
        D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIOutput1, IDXGIResource};

    pub fn capture_primary() -> Result<CapturedFrame, String> {
        // DXGI duplication here covers the primary output only. With
        // extra monitors (virtual screen larger / negative origin) GDI
        // composes the whole desktop correctly, so defer to it.
        let vs = super::virtual_screen_rect();
        if vs.x != 0 || vs.y != 0 {
            return Err("multi-monitor virtual screen, GDI composes all outputs".into());
        }
        unsafe {
            let mut device = None;
            let mut context = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                None,
                Default::default(),
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
            let device = device.ok_or("D3D11CreateDevice returned no device")?;
            let context = context.ok_or("D3D11CreateDevice returned no context")?;

            let dxgi_device: IDXGIDevice = device
                .cast()
                .map_err(|e| format!("cast IDXGIDevice: {e}"))?;
            let adapter = dxgi_device
                .GetAdapter()
                .map_err(|e| format!("GetAdapter: {e}"))?;
            let output = adapter
                .EnumOutputs(0)
                .map_err(|e| format!("EnumOutputs: {e}"))?;
            let output1: IDXGIOutput1 = output
                .cast()
                .map_err(|e| format!("cast IDXGIOutput1: {e}"))?;
            let dupl = output1
                .DuplicateOutput(&device)
                .map_err(|e| format!("DuplicateOutput: {e}"))?;
            let mut info = Default::default();
            let mut resource: Option<IDXGIResource> = None;
            dupl.AcquireNextFrame(1000, &mut info, &mut resource)
                .map_err(|e| format!("AcquireNextFrame: {e}"))?;
            let Some(resource) = resource else {
                let _ = dupl.ReleaseFrame();
                return Err("AcquireNextFrame returned no resource".into());
            };
            let result = copy_frame(&device, &context, &resource);
            let _ = dupl.ReleaseFrame();
            result
        }
    }

    unsafe fn copy_frame(
        device: &windows::Win32::Graphics::Direct3D11::ID3D11Device,
        context: &windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext,
        resource: &IDXGIResource,
    ) -> Result<CapturedFrame, String> {
        let texture: ID3D11Texture2D = resource
            .cast()
            .map_err(|e| format!("cast ID3D11Texture2D: {e}"))?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut desc);
        if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
            return Err(format!("unsupported DXGI format {:?}", desc.Format));
        }
        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: desc.Width,
            Height: desc.Height,
            MipLevels: 1,
            ArraySize: 1,
            Format: desc.Format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging = None;
        device
            .CreateTexture2D(&staging_desc, None, Some(&mut staging))
            .map_err(|e| format!("CreateTexture2D staging: {e}"))?;
        let staging = staging.ok_or("CreateTexture2D returned no texture")?;
        context.CopyResource(&staging, &texture);
        let mut mapped = Default::default();
        context
            .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .map_err(|e| format!("Map staging: {e}"))?;
        let stride = (desc.Width as usize) * 4;
        let mut pixels = vec![0u8; stride * desc.Height as usize];
        for row in 0..desc.Height as usize {
            let src = (mapped.pData as *const u8).add(row * mapped.RowPitch as usize);
            pixels[row * stride..(row + 1) * stride]
                .copy_from_slice(std::slice::from_raw_parts(src, stride));
        }
        context.Unmap(&staging, 0);
        let frame = FrameBuffer::from_pixels(desc.Width, desc.Height, stride, pixels)
            .map_err(|e| e.to_string())?;
        Ok(CapturedFrame {
            frame,
            origin: Point { x: 0, y: 0 },
            source: CaptureSource::Dxgi,
        })
    }
}

/// How the overlay flow ended. Copy/save execute inside the overlay
/// (they need the frozen frame) and report `Completed`; pinning is
/// deferred to the caller so the frozen frame can be released first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OverlayOutcome {
    /// 贴图 chosen for this rect (screen coords); caller crops + pins.
    Pin(Rect),
    /// 复制/保存 succeeded; nothing left to do.
    Completed,
    /// Esc / right-click / 取消 button.
    Cancelled,
}

/// Shared state for the overlay/pin window procedures (single UI thread).
struct OverlayState {
    captured: CapturedFrame,
    selection: SelectionState,
    /// Post-selection editing phase (toolbar); inactive while dragging.
    editor: EditorState,
    outcome: Option<OverlayOutcome>,
    region_only: bool,
    allow_pin: bool,
    allow_markup: bool,
    face: String,
    text_size: i32,
    draft: Option<(Point, Vec<u16>)>,
    tool: u8,
    marks: crate::AnnotationDoc,
    locked: bool,
    resize: Option<(Rect, Point, i32, i32)>,
    stroke: Vec<Point>,
    preview: Option<FrameBuffer>,
}

#[test]
fn toolbar_anchor_is_local_even_when_the_desktop_origin_is_negative() {
    let mut editor = EditorState::new();
    editor.begin_editing(Rect::new(50, 40, 160, 100));
    let mut overlay = OverlayState {
        captured: CapturedFrame {
            frame: FrameBuffer::new(4096, 768),
            origin: Point { x: -1440, y: -240 },
            source: CaptureSource::Gdi,
        },
        selection: SelectionState::Idle,
        editor,
        outcome: None,
        region_only: false,
        allow_pin: true,
        allow_markup: true,
        face: prefs().text_face.clone(),
        text_size: prefs().text_size,
        draft: None,
        tool: 0,
        marks: crate::AnnotationDoc::new(),
        locked: false,
        resize: None,
        stroke: Vec::new(),
        preview: None,
    };
    let bar = overlay.layout().unwrap();
    assert_eq!(bar.bar.x, 1490);
    assert_eq!(bar.bar.y, 380 + crate::toolbar::BAR_OFFSET);
    let pin = bar
        .buttons
        .iter()
        .find(|b| b.action == ToolbarAction::Pin)
        .unwrap();
    assert_eq!(
        bar.action_at(Point {
            x: pin.rect.x + 2,
            y: pin.rect.y + 2
        }),
        Some(ToolbarAction::Pin)
    );
    overlay.resize = Some((Rect::new(50, 40, 160, 100), Point { x: 53, y: 43 }, -1, -1));
    assert!(!overlay.resize_to(Point { x: 53, y: 43 }));
    overlay.locked = true;
    assert!(overlay.resize_to(Point { x: -27, y: 43 }));
    assert_eq!(
        overlay.editor.selection(),
        Some(Rect::new(-30, -10, 240, 150))
    );
    overlay.locked = false;
    assert!(overlay.resize_to(Point { x: -57, y: -47 }));
    assert_eq!(
        overlay.editor.selection(),
        Some(Rect::new(-60, -50, 270, 190))
    );
    overlay.resize_to(Point { x: 500, y: 500 });
    assert_eq!(overlay.editor.selection(), Some(Rect::new(209, 139, 1, 1)));
}
impl OverlayState {
    fn handle(&self, p: Point) -> Option<(i32, i32)> {
        if let Some((_, _, dx, dy)) = self.resize {
            return Some((dx, dy));
        }
        let r = self.editor.selection()?;
        if p.x < r.x - 7 || p.x > r.right() + 7 || p.y < r.y - 7 || p.y > r.bottom() + 7 {
            return None;
        }
        let side = |v: i32, a: i32, b: i32| {
            if (v - a).abs() <= 7 && (v - a).abs() <= (v - b).abs() {
                -1
            } else if (v - b).abs() <= 7 {
                1
            } else {
                0
            }
        };
        let d = (side(p.x, r.x, r.right()), side(p.y, r.y, r.bottom()));
        (d != (0, 0)).then_some(d)
    }
    // Apply displacement from the original grab, including the final release.
    fn resize_to(&mut self, p: Point) -> bool {
        let Some((r, grab, dx, dy)) = self.resize else {
            return false;
        };
        let o = self.captured.origin;
        let b = self.local_bounds();
        let axis = |lo: i32, hi: i32, d: i32, delta: i32, min: i32, max: i32| match d {
            -1 => ((lo + delta).clamp(min, hi - 1), hi),
            1 => (lo, (hi + delta).clamp(lo + 1, max)),
            _ => (lo, hi),
        };
        let (x, end) = axis(r.x, r.right(), dx, p.x - grab.x, o.x, o.x + b.width);
        let (y, bot) = axis(r.y, r.bottom(), dy, p.y - grab.y, o.y, o.y + b.height);
        let next = if self.locked {
            let available = |lo: i32, hi: i32, d: i32, min: i32, max: i32| match d {
                -1 => hi - min,
                1 => max - lo,
                _ => (lo + hi - 2 * min).min(2 * max - lo - hi),
            };
            let mw = available(r.x, r.right(), dx, o.x, o.x + b.width);
            let mh = available(r.y, r.bottom(), dy, o.y, o.y + b.height);
            let sx = (end - x) as f64 / r.width as f64;
            let sy = (bot - y) as f64 / r.height as f64;
            let factor = if dx == 0 || (dy != 0 && (sy - 1.).abs() > (sx - 1.).abs()) {
                sy
            } else {
                sx
            };
            let scale = factor
                .min(mw as f64 / r.width as f64)
                .min(mh as f64 / r.height as f64);
            let w = ((r.width as f64 * scale).round() as i32).max(1);
            let h = ((r.height as f64 * scale).round() as i32).max(1);
            let at = |lo: i32, hi: i32, d: i32, len: i32| match d {
                -1 => hi - len,
                1 => lo,
                _ => lo + (hi - lo - len) / 2,
            };
            Rect::new(at(r.x, r.right(), dx, w), at(r.y, r.bottom(), dy, h), w, h)
        } else {
            Rect::new(x, y, end - x, bot - y)
        };
        if self.editor.selection() == Some(next) {
            return false;
        }
        self.editor.begin_editing(next);
        self.refresh();
        true
    }

    /// Overlay-local bounds (origin at 0,0; the window sits at the
    /// virtual-screen origin, which may be negative).
    fn local_bounds(&self) -> Rect {
        Rect::new(
            0,
            0,
            self.captured.frame.width as i32,
            self.captured.frame.height as i32,
        )
    }

    /// Screen rect -> overlay-local rect (paint / toolbar space).
    fn to_local(&self, rect: Rect) -> Rect {
        Rect::new(
            rect.x - self.captured.origin.x,
            rect.y - self.captured.origin.y,
            rect.width,
            rect.height,
        )
    }

    /// Crop the frozen frame to a screen-coords selection.
    fn crop(&self, rect: Rect) -> FrameBuffer {
        self.preview
            .clone()
            .unwrap_or_else(|| self.captured.frame.crop(self.to_local(rect)))
    }

    fn layout(&self) -> Option<crate::toolbar::ToolbarLayout> {
        let screen = self.editor.selection()?;
        let mut bounds = self.local_bounds();
        unsafe {
            use windows_sys::Win32::Graphics::Gdi::{
                GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
            };
            let anchor = windows_sys::Win32::Foundation::POINT {
                x: screen.x,
                y: screen.bottom() - 1,
            };
            let monitor = MonitorFromPoint(anchor, MONITOR_DEFAULTTONEAREST);
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(monitor, &mut info) != 0 {
                let r = info.rcMonitor;
                let area =
                    self.to_local(Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top));
                if let Some(clip) = bounds.intersect(area) {
                    bounds = clip;
                }
            }
        }
        let mut bar = crate::toolbar::layout_toolbar(self.to_local(screen), bounds);
        for b in &mut bar.buttons {
            if b.action == ToolbarAction::Annotate {
                b.enabled = self.allow_markup;
            }
            if b.action == ToolbarAction::Translate {
                b.enabled = self.allow_pin && PIN_TRANSLATE.get().is_some();
            }
            if b.action == ToolbarAction::Pin {
                b.enabled = self.allow_pin;
            }
        }
        Some(bar)
    }

    fn refresh(&mut self) {
        self.preview = None;
        if !self.marks.is_empty() {
            if let Some(rect) = self.editor.selection() {
                let mut frame = self.captured.frame.crop(self.to_local(rect));
                for item in self.marks.items() {
                    if let crate::AnnotationItem::Text {
                        pos,
                        text,
                        color,
                        size,
                        face,
                    } = item
                    {
                        let region =
                            Rect::new(pos.x, pos.y, (rect.width - pos.x).max(1), *size as i32);
                        if draw_face(&mut frame, region, text, *color, face).is_err() {
                            item.rasterize(&mut frame);
                        }
                    } else {
                        item.rasterize(&mut frame);
                    }
                }
                self.preview = Some(frame);
            }
        }
    }

    fn commit_text(&mut self) {
        if let Some((pos, units)) = self.draft.take() {
            let text = String::from_utf16_lossy(&units);
            if !text.trim().is_empty() && self.marks.items().len() < 256 {
                self.marks.add(crate::AnnotationItem::Text {
                    pos,
                    face: resolve_face(&self.face, &text).to_owned(),
                    text,
                    size: self.text_size as u32,
                    color: crate::Color::RED,
                });
                self.refresh();
            }
        }
    }

    fn draw_point(&mut self, p: Point) {
        if let Some(r) = self.editor.selection() {
            let point = Point {
                x: (p.x - r.x).clamp(0, r.width - 1),
                y: (p.y - r.y).clamp(0, r.height - 1),
            };
            if self.tool != 1 {
                self.stroke.truncate(1);
            }
            if self.stroke.len() < 8192 && self.stroke.last() != Some(&point) {
                self.stroke.push(point);
            }
        }
    }
    fn finish_stroke(&mut self, p: Point) {
        use crate::{AnnotationItem as Item, Color};
        self.draw_point(p);
        let points = std::mem::take(&mut self.stroke);
        if points.len() < 2 || self.marks.items().len() >= 256 {
            return;
        }
        let from = points[0];
        let to = *points.last().unwrap();
        let rect = Rect::from_points(from, to);
        let color = Color::RED;
        self.marks.add(match self.tool {
            2 => Item::Rect {
                rect,
                color,
                width: 3,
            },
            3 => Item::Arrow {
                from,
                to,
                color,
                width: 3,
            },
            5 => Item::Inpaint { rect },
            4 => Item::Mosaic { rect, block: 12 },
            _ => Item::Pen {
                points,
                color,
                width: 3,
            },
        });
        self.refresh();
    }
}

static OVERLAY: Mutex<Option<OverlayState>> = Mutex::new(None);

/// Adapter supplied by the executable to avoid a capture → OCR dependency cycle.
pub trait PinText: Send {
    fn extend(&mut self, right: bool) -> bool;
    fn down(&mut self, x: i32, y: i32);
    fn drag(&mut self, x: i32, y: i32);
    fn up(&mut self);
    fn all(&mut self);
    fn selected(&self) -> String;
    fn boxes(&self) -> Vec<Rect>;
}
pub type PinTranslator = fn(&FrameBuffer, &str) -> Result<FrameBuffer, String>;
pub static PIN_TRANSLATE: std::sync::OnceLock<PinTranslator> = std::sync::OnceLock::new();
static TRANSLATE_AFTER_PIN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);
pub type PinReader = fn(&FrameBuffer) -> Result<Box<dyn PinText>, String>;
pub static PIN_READER: std::sync::OnceLock<PinReader> = std::sync::OnceLock::new();
#[derive(Clone, Copy)]
pub struct OverlayColors {
    pub border: u32,
    pub bar: u32,
    pub accent: u32,
    pub button: u32,
    pub text: u32,
    pub width: i32,
}
pub static COLORS: std::sync::OnceLock<OverlayColors> = std::sync::OnceLock::new();
fn colors() -> OverlayColors {
    COLORS.get().copied().unwrap_or(OverlayColors {
        border: 0x00F6823B,
        bar: 0x002B1B18,
        accent: 0x00F6823B,
        button: 0x00453B33,
        text: 0xffffff,
        width: 2,
    })
}
pub static INPAINT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
pub static SNAP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
struct PinWindowState {
    original: Option<std::sync::Arc<FrameBuffer>>,
    image: std::sync::Arc<FrameBuffer>,
    words: Option<Box<dyn PinText>>,
    pending: bool,
    pin: PinState,
}

static PINS: Mutex<Vec<(isize, PinWindowState)>> = Mutex::new(Vec::new());

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Full capture flow: freeze screen -> overlay selection -> editing
/// toolbar -> pin / copy / save / cancel. Returns the pinned rect in
/// screen coordinates, or None when the flow ended via copy, save or
/// cancel (only pinning leaves a window behind to report on).
pub fn run_capture_flow() -> Result<Option<Rect>, String> {
    capture_with_options(true, true)
}

pub fn capture_with_options(pin: bool, markup: bool) -> Result<Option<Rect>, String> {
    if let Some((rect, frame)) = select_frame(false, pin, markup)? {
        pin_window::open(
            frame,
            FPoint {
                x: rect.x as f32,
                y: rect.y as f32,
            },
        )?;
        return Ok(Some(rect));
    }
    Ok(None)
}

pub fn scroll_region() -> Result<(Rect, FrameBuffer), String> {
    select_frame(true, false, false)?.ok_or_else(|| "Selection cancelled".into())
}
pub fn read_region(rect: Rect) -> Result<FrameBuffer, String> {
    if virtual_screen_rect().intersect(rect) != Some(rect) {
        return Err("Display geometry changed".into());
    }
    gdi::region(rect).map(|f| f.frame)
}

pub fn region() -> Result<FrameBuffer, String> {
    select_frame(true, false, false)?
        .map(|(_, f)| f)
        .ok_or_else(|| "Selection cancelled".into())
}

fn select_frame(
    region_only: bool,
    allow_pin: bool,
    allow_markup: bool,
) -> Result<Option<(Rect, FrameBuffer)>, String> {
    init_dpi_awareness();
    let captured = capture_virtual_screen()?;
    let bounds = Rect {
        x: captured.origin.x,
        y: captured.origin.y,
        width: captured.frame.width as i32,
        height: captured.frame.height as i32,
    };
    *OVERLAY.lock().unwrap() = Some(OverlayState {
        captured,
        selection: SelectionState::Idle,
        editor: EditorState::new(),
        outcome: None,
        region_only,
        allow_pin,
        allow_markup,
        face: prefs().text_face.clone(),
        text_size: prefs().text_size,
        draft: None,
        tool: 0,
        marks: crate::AnnotationDoc::new(),
        locked: false,
        resize: None,
        stroke: Vec::new(),
        preview: None,
    });
    let outcome = overlay::run(bounds);
    // Take the state out *before* opening any pin window: the crop is
    // copied out, then the frozen full-screen frame is dropped, so it
    // is never retained for the (unbounded) lifetime of a pin.
    let state = OVERLAY.lock().unwrap().take();
    let outcome = outcome?; // GetMessageW error etc.; state already freed
    match outcome {
        OverlayOutcome::Pin(rect) => {
            let mut s = state.ok_or("Missing capture state")?;
            let frame = s.preview.take().unwrap_or_else(|| s.crop(rect));
            if !s.region_only {
                archive(&frame, "Pinned");
            }
            Ok(Some((rect, frame)))
        }
        OverlayOutcome::Completed | OverlayOutcome::Cancelled => Ok(None),
    }
}

/// The user's Pictures folder (known-folder path, so OneDrive
/// redirection is honored), falling back to `%USERPROFILE%\Pictures`.
pub struct CaptureOptions {
    pub font: String,
    pub size: i32,
    pub mag: bool,
    pub hints: bool,
    pub shadows: bool,
    pub active: u32,
    pub idle: u32,
    pub last_dir: std::path::PathBuf,
    pub dim: u8,
    pub ratio: bool,
    pub text_size: i32,
    pub text_face: String,
    pub library: Option<std::path::PathBuf>,
    pub folder: Option<std::path::PathBuf>,
    pub radius: i32,
}
pub static OPTIONS: std::sync::OnceLock<CaptureOptions> = std::sync::OnceLock::new();
fn prefs() -> &'static CaptureOptions {
    OPTIONS.get_or_init(|| CaptureOptions {
        font: "Microsoft YaHei UI".into(),
        size: 18,
        mag: true,
        hints: true,
        shadows: true,
        active: 0xff7a20,
        idle: 0,
        last_dir: Default::default(),
        dim: 105,
        ratio: false,
        text_size: 36,
        text_face: "Auto".into(),
        library: None,
        folder: None,
        radius: 8,
    })
}
fn category_dir(root: &std::path::Path, category: &str) -> std::io::Result<std::path::PathBuf> {
    use std::os::windows::fs::MetadataExt;
    let mut dir = root.to_owned();
    for name in ["FusionDesk Library", category] {
        dir.push(name);
        std::fs::create_dir_all(&dir)?;
        if dir.symlink_metadata()?.file_attributes() & 0x400 != 0 {
            return Err(std::io::Error::other("Redirected folder"));
        }
    }
    Ok(dir)
}
pub fn archive(frame: &FrameBuffer, category: &str) {
    use std::io::Write;
    let Some(root) = &prefs().library else { return };
    let write = || -> std::io::Result<()> {
        let dir = category_dir(root, category)?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = dir.join(format!("FD-{stamp:020}.bmp"));
        std::fs::File::create_new(path)?.write_all(&frame.to_bmp_bytes())
    };
    if let Err(e) = write() {
        eprintln!("Library: {e}")
    }
}
pub fn cleanup_library(root: &std::path::Path, days: u64) {
    if !(1..=36500).contains(&days) || !root.is_absolute() || !root.is_dir() {
        return;
    }
    for category in ["Pinned", "Pasted", "Copied", "Saved"] {
        let Ok(dir) = category_dir(root, category) else {
            continue;
        };
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for e in entries.flatten() {
            let name = e.file_name();
            let Some(id) = name
                .to_str()
                .and_then(|n| n.strip_prefix("FD-"))
                .and_then(|n| n.strip_suffix(".bmp"))
            else {
                continue;
            };
            if id.len() != 20
                || !id.bytes().all(|b| b.is_ascii_digit())
                || !e.file_type().is_ok_and(|t| t.is_file())
            {
                continue;
            }
            if e.metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age.as_secs() >= days * 86400)
            {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}
pub fn save_dir() -> Result<std::path::PathBuf, String> {
    if let Some(folder) = &prefs().folder {
        return Ok(folder.clone());
    }
    Ok(pictures_dir()?.join("FusionDesk"))
}

pub fn pictures_dir() -> Result<std::path::PathBuf, String> {
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{FOLDERID_Pictures, SHGetKnownFolderPath};
    unsafe {
        let mut raw: windows_sys::core::PWSTR = std::ptr::null_mut();
        let hr = SHGetKnownFolderPath(&FOLDERID_Pictures, 0, std::ptr::null_mut(), &mut raw);
        if hr >= 0 && !raw.is_null() {
            let mut len = 0usize;
            while *raw.add(len) != 0 {
                len += 1;
            }
            let path = String::from_utf16_lossy(std::slice::from_raw_parts(raw, len));
            CoTaskMemFree(raw as *const core::ffi::c_void);
            if !path.is_empty() {
                return Ok(std::path::PathBuf::from(path));
            }
        }
    }
    match std::env::var_os("USERPROFILE") {
        Some(home) if !home.is_empty() => Ok(std::path::PathBuf::from(home).join("Pictures")),
        _ => Err("无法定位用户图片目录（SHGetKnownFolderPath 失败且无 USERPROFILE）".into()),
    }
}

/// 保存 action: write `frame` as a timestamped BMP under
/// `Pictures\FusionDesk\`, creating the folder. Same-second name
/// collisions get a `_1`, `_2`, ... suffix instead of overwriting.
/// Returns the path written (for logging); errors are user-facing
/// strings for the toolbar error strip.
pub fn choose_save_path(
    owner: windows_sys::Win32::Foundation::HWND,
    stem: &str,
    png_only: bool,
) -> Result<Option<std::path::PathBuf>, String> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::UI::Controls::Dialogs::*;
    let dir = std::fs::read_to_string(&prefs().last_dir)
        .ok()
        .map(std::path::PathBuf::from)
        .filter(|d| d.is_absolute() && d.is_dir())
        .unwrap_or(save_dir()?);
    if !dir.is_dir() {
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    }
    let init: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut file = vec![0u16; 32768];
    for (d, c) in file.iter_mut().zip(stem.encode_utf16()) {
        *d = c;
    }
    let filter = wide(if png_only {
        "PNG (*.png)\0*.png\0"
    } else {
        "PNG (*.png)\0*.png\0BMP (*.bmp)\0*.bmp\0"
    });
    let ext = wide("png");
    unsafe {
        let mut ofn: OPENFILENAMEW = std::mem::zeroed();
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.hwndOwner = owner;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.nFilterIndex = 1;
        ofn.lpstrFile = file.as_mut_ptr();
        ofn.nMaxFile = file.len() as u32;
        ofn.lpstrInitialDir = init.as_ptr();
        ofn.lpstrDefExt = ext.as_ptr();
        ofn.Flags = OFN_EXPLORER
            | OFN_OVERWRITEPROMPT
            | OFN_PATHMUSTEXIST
            | OFN_NOCHANGEDIR
            | OFN_HIDEREADONLY;
        if GetSaveFileNameW(&mut ofn) == 0 {
            let code = CommDlgExtendedError();
            return if code == 0 {
                Ok(None)
            } else {
                Err(format!("保存对话框错误 {code}"))
            };
        }
    }
    let n = file.iter().position(|&c| c == 0).unwrap_or(file.len());
    let path = std::path::PathBuf::from(std::ffi::OsString::from_wide(&file[..n]));
    let ext = path
        .extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    if ext != "png" && (png_only || ext != "bmp") {
        return Err("请选择支持的图片格式".into());
    }
    Ok(Some(path))
}
pub fn remember_dir(path: &std::path::Path) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::write(&prefs().last_dir, dir.to_string_lossy().as_bytes());
    }
}
fn save_to_pictures(
    owner: windows_sys::Win32::Foundation::HWND,
    frame: &FrameBuffer,
) -> Result<Option<std::path::PathBuf>, String> {
    let mut now = unsafe { std::mem::zeroed() };
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut now) };
    let base = crate::toolbar::bmp_file_name(
        now.wYear,
        now.wMonth,
        now.wDay,
        now.wHour,
        now.wMinute,
        now.wSecond,
    );
    let Some(path) = choose_save_path(owner, base.trim_end_matches(".bmp"), false)? else {
        return Ok(None);
    };
    let bytes = if path
        .extension()
        .unwrap_or_default()
        .eq_ignore_ascii_case("bmp")
    {
        frame.to_bmp_bytes()
    } else {
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, frame.width, frame.height);
        encoder.set_color(png::ColorType::Rgb);
        let mut rgb = Vec::with_capacity(frame.width as usize * frame.height as usize * 3);
        for row in frame
            .pixels
            .chunks_exact(frame.stride)
            .take(frame.height as usize)
        {
            for p in row[..frame.width as usize * 4].chunks_exact(4) {
                rgb.extend_from_slice(&[p[2], p[1], p[0]])
            }
        }
        {
            let mut writer = encoder.write_header().map_err(|e| e.to_string())?;
            writer.write_image_data(&rgb).map_err(|e| e.to_string())?;
            writer.finish().map_err(|e| e.to_string())?;
        }
        bytes
    };
    std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
    remember_dir(&path);
    Ok(Some(path))
}

mod overlay {
    use super::{
        copy_to_clipboard, save_to_pictures, wide, MouseButton, OverlayOutcome, Point, Rect,
        ToolbarAction, OVERLAY,
    };
    use crate::toolbar::{ToolbarKey, ToolbarLayout};
    use windows_sys::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint,
        FillRect, InvalidateRect, LineTo, MoveToEx, RoundRect, SelectObject, SetBkMode,
        SetTextColor, StretchDIBits, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CLEARTYPE_QUALITY,
        CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER,
        DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER, FF_DONTCARE, FW_NORMAL,
        OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, SRCCOPY, TRANSPARENT,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_C,
        VK_ESCAPE, VK_P, VK_RETURN, VK_S,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
        GetMessageW, LoadCursorW, PostQuitMessage, RegisterClassW, SetForegroundWindow, ShowWindow,
        TranslateMessage, IDC_CROSS, MSG, SW_SHOW, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONDOWN,
        WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN, WNDCLASSW, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_POPUP,
    };

    /// Not exported by windows-sys 0.59; the documented value.
    const WM_MOUSELEAVE: u32 = 0x02A3;

    // Queued mouse messages retain the exact press/release positions even
    // when the compositor is still displaying a previous frame.
    unsafe fn event_point(hwnd: HWND, lp: LPARAM) -> Point {
        let mut p = POINT {
            x: lp as i16 as i32,
            y: (lp >> 16) as i16 as i32,
        };
        if windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut p) == 0 {
            return cursor_screen();
        }
        Point { x: p.x, y: p.y }
    }
    fn cursor_screen() -> Point {
        let mut pt: POINT = unsafe { std::mem::zeroed() };
        unsafe { GetCursorPos(&mut pt) };
        Point { x: pt.x, y: pt.y }
    }

    /// Ask for one WM_MOUSELEAVE when the pointer exits the overlay
    /// (re-armed on every move; hover highlight must not stick).
    unsafe fn track_leave(hwnd: HWND) {
        let mut tme = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        TrackMouseEvent(&mut tme);
    }

    /// Screen point -> overlay-local point (toolbar/paint space).
    fn to_local(p: Point, origin: Point) -> Point {
        Point::new(p.x - origin.x, p.y - origin.y)
    }

    /// Execute a toolbar action. Pin/cancel/successful copy/save end
    /// the overlay; a failed copy/save records the error in the
    /// editor (red strip under the toolbar) and stays in the editing
    /// phase so the user can retry. The OVERLAY lock is never held
    /// across clipboard/file work.
    unsafe fn execute_action(hwnd: HWND, action: ToolbarAction) {
        match action {
            ToolbarAction::Cancel => {
                if let Ok(mut guard) = OVERLAY.lock() {
                    if let Some(s) = guard.as_mut() {
                        s.outcome = Some(OverlayOutcome::Cancelled);
                    }
                }
                DestroyWindow(hwnd);
            }
            ToolbarAction::Pin | ToolbarAction::Translate => {
                let mut finish = false;
                if let Ok(mut guard) = OVERLAY.lock() {
                    if let Some(s) = guard.as_mut() {
                        if let Some(rect) = s
                            .editor
                            .selection()
                            .filter(|_| s.allow_pin)
                            .filter(|r| !r.is_empty())
                        {
                            super::TRANSLATE_AFTER_PIN.store(
                                action == ToolbarAction::Translate,
                                std::sync::atomic::Ordering::Relaxed,
                            );
                            s.outcome = Some(OverlayOutcome::Pin(rect));
                            finish = true;
                        }
                    }
                }
                if finish {
                    DestroyWindow(hwnd);
                }
            }
            ToolbarAction::Copy | ToolbarAction::Save => {
                // Crop under the lock, execute without it.
                let crop = {
                    let guard = OVERLAY.lock().ok();
                    guard.as_ref().and_then(|g| {
                        g.as_ref().and_then(|s| {
                            s.editor
                                .selection()
                                .filter(|r| !r.is_empty())
                                .map(|r| s.crop(r))
                        })
                    })
                };
                let Some(crop) = crop.filter(|c| !c.is_empty()) else {
                    return; // empty selection: buttons are disabled anyway
                };
                let result = if action == ToolbarAction::Copy {
                    copy_to_clipboard(&crop).map(|()| None)
                } else {
                    match save_to_pictures(hwnd, &crop) {
                        Ok(None) => return,
                        other => other,
                    }
                };
                match result {
                    Ok(saved_path) => {
                        super::archive(
                            &crop,
                            if saved_path.is_some() {
                                "Saved"
                            } else {
                                "Copied"
                            },
                        );
                        if let Some(path) = saved_path {
                            eprintln!("fusion-capture: saved {}", path.display());
                        }
                        if let Ok(mut guard) = OVERLAY.lock() {
                            if let Some(s) = guard.as_mut() {
                                s.editor.clear_error();
                                s.outcome = Some(OverlayOutcome::Completed);
                            }
                        }
                        DestroyWindow(hwnd);
                    }
                    Err(message) => {
                        // Stay editing; error strip shows, retry allowed.
                        if let Ok(mut guard) = OVERLAY.lock() {
                            if let Some(s) = guard.as_mut() {
                                s.editor.set_error(message);
                            }
                        }
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                }
            }
            ToolbarAction::Annotate => {
                use windows_sys::Win32::UI::WindowsAndMessaging::*;
                let menu = CreatePopupMenu();
                if menu.is_null() {
                    return;
                }
                let active = OVERLAY.lock().unwrap().as_ref().map(|s| s.tool);
                for (i, name) in [
                    "选择   0",
                    "画笔   1",
                    "矩形   2",
                    "箭头   3",
                    "马赛克   4",
                    "填充   5",
                    "文字   6",
                    "撤销   Z",
                    "重做   Y",
                ]
                .iter()
                .enumerate()
                {
                    if i == 5 && !super::INPAINT.load(std::sync::atomic::Ordering::Relaxed) {
                        continue;
                    }
                    AppendMenuW(
                        menu,
                        if active == Some(i as u8) {
                            MF_CHECKED
                        } else {
                            MF_STRING
                        },
                        i + 1,
                        wide(name).as_ptr(),
                    );
                }
                const FACES: [&str; 6] = [
                    "Auto",
                    "Microsoft YaHei",
                    "Times New Roman",
                    "Segoe UI",
                    "SimSun",
                    "Consolas",
                ];
                const SIZES: [i32; 9] = [16, 20, 24, 28, 32, 36, 42, 48, 64];
                let fonts = CreatePopupMenu();
                let sizes = CreatePopupMenu();
                if let Some(s) = OVERLAY.lock().unwrap().as_ref() {
                    for (i, face) in FACES.iter().enumerate() {
                        AppendMenuW(
                            fonts,
                            if s.face == *face {
                                MF_CHECKED
                            } else {
                                MF_STRING
                            },
                            100 + i,
                            wide(if i == 0 {
                                "自动 · 微软雅黑 / Times New Roman"
                            } else {
                                face
                            })
                            .as_ptr(),
                        );
                    }
                    for (i, size) in SIZES.iter().enumerate() {
                        AppendMenuW(
                            sizes,
                            if s.text_size == *size {
                                MF_CHECKED
                            } else {
                                MF_STRING
                            },
                            200 + i,
                            wide(&format!("{size} px")).as_ptr(),
                        );
                    }
                }
                AppendMenuW(menu, MF_POPUP, fonts as usize, wide("文字字体").as_ptr());
                AppendMenuW(menu, MF_POPUP, sizes as usize, wide("文字大小").as_ptr());
                let p = cursor_screen();
                let id = TrackPopupMenu(
                    menu,
                    TPM_RETURNCMD | TPM_NONOTIFY,
                    p.x,
                    p.y,
                    0,
                    hwnd,
                    std::ptr::null(),
                );
                DestroyMenu(menu);
                if let Some(s) = OVERLAY.lock().unwrap().as_mut() {
                    if s.allow_markup {
                        match id {
                            100..=105 => {
                                s.face = FACES[id as usize - 100].into();
                                s.tool = 6;
                            }
                            200..=208 => {
                                s.text_size = SIZES[id as usize - 200];
                                s.tool = 6;
                            }
                            1..=7 => s.tool = (id - 1) as u8,
                            8 => {
                                s.marks.undo();
                                s.refresh()
                            }
                            9 => {
                                s.marks.redo();
                                s.refresh()
                            }
                            _ => {}
                        }
                    }
                }
                InvalidateRect(hwnd, std::ptr::null(), 0);
            }
        }
    }

    // A child EDIT keeps Windows text selection, paste and IME composition.
    const OPEN_INPUT: u32 = 0x8059;
    thread_local! {static INPUT:std::cell::Cell<(isize,isize)>=const{std::cell::Cell::new((0,0))};}
    unsafe fn open_input(hwnd: HWND) {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let spec = OVERLAY.lock().unwrap().as_ref().and_then(|s| {
            let pos = s.draft.as_ref()?.0;
            let r = s.editor.selection()?;
            let at = Point {
                x: r.x + pos.x,
                y: r.y + pos.y,
            };
            let area = s.to_local(monitor(at));
            let q = to_local(at, s.captured.origin);
            let w = 460.min(area.width);
            let h = s.text_size + 22;
            let y = if q.y + s.text_size + h + 6 <= area.bottom() {
                q.y + s.text_size + 6
            } else {
                (q.y - h - 4).max(area.y)
            };
            Some((
                q.x.clamp(area.x, area.right() - w),
                y,
                w,
                h,
                s.text_size,
                s.face.clone(),
            ))
        });
        let Some((x, y, w, h, size, face)) = spec else {
            return;
        };
        let edit = CreateWindowExW(
            WS_EX_CLIENTEDGE,
            wide("EDIT").as_ptr(),
            std::ptr::null(),
            WS_CHILD | WS_VISIBLE | ES_AUTOHSCROLL as u32,
            x,
            y,
            w,
            h,
            hwnd,
            std::ptr::null_mut(),
            GetModuleHandleW(std::ptr::null()),
            std::ptr::null(),
        );
        if edit.is_null() {
            return;
        }
        let font = CreateFontW(
            -size,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            1,
            0,
            0,
            5,
            0,
            wide(if face == "Auto" {
                "Microsoft YaHei"
            } else {
                &face
            })
            .as_ptr(),
        );
        SendMessageW(edit, WM_SETFONT, font as usize, 1);
        SendMessageW(edit, 0xc5, 256, 0);
        INPUT.set((edit as isize, font as isize));
        SetFocus(edit);
    }
    unsafe fn finish_input(hwnd: HWND, cancel: bool) {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let (edit, font) = INPUT.replace((0, 0));
        if edit == 0 {
            return;
        }
        let mut text = vec![0u16; 257];
        let n = GetWindowTextW(edit as HWND, text.as_mut_ptr(), 257);
        text.truncate(n.max(0) as usize);
        DestroyWindow(edit as HWND);
        if font != 0 {
            DeleteObject(font as _);
        }
        SetFocus(hwnd);
        if let Some(s) = OVERLAY.lock().unwrap().as_mut() {
            if cancel {
                s.draft = None;
            } else if let Some((_, buf)) = s.draft.as_mut() {
                *buf = text;
                s.commit_text();
            }
        }
        InvalidateRect(hwnd, std::ptr::null(), 0);
    }
    unsafe fn set_pointer(hit: Option<(i32, i32)>) {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let id = match hit {
            Some((0, _)) => IDC_SIZENS,
            Some((_, 0)) => IDC_SIZEWE,
            Some((x, y)) if x == y => IDC_SIZENWSE,
            Some(_) => IDC_SIZENESW,
            None => IDC_CROSS,
        };
        SetCursor(LoadCursorW(std::ptr::null_mut(), id));
    }
    extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            match msg {
                windows_sys::Win32::UI::WindowsAndMessaging::WM_SETCURSOR => {
                    let hit = OVERLAY
                        .try_lock()
                        .ok()
                        .and_then(|g| g.as_ref().and_then(|s| s.handle(cursor_screen())));
                    set_pointer(hit);
                    1
                }
                OPEN_INPUT => {
                    open_input(hwnd);
                    0
                }
                WM_LBUTTONDOWN => {
                    finish_input(hwnd, false);
                    let p = event_point(hwnd, lparam);
                    let mut action = None;
                    let mut clear_previous = false;
                    let mut start_drag = false;
                    let mut drawing = false;
                    if let Ok(mut guard) = OVERLAY.lock() {
                        if let Some(s) = guard.as_mut() {
                            s.commit_text();
                            if s.editor.is_editing() {
                                let layout = s.layout();
                                let local = to_local(p, s.captured.origin);
                                if let Some(r) = s.editor.selection() {
                                    if let Some((dx, dy)) = s.handle(p).filter(|_| {
                                        !layout.as_ref().is_some_and(|l| l.bar.contains(local))
                                    }) {
                                        s.locked=super::prefs().ratio ^ (windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyState(16)<0);
                                        s.resize = Some((r, p, dx, dy));
                                        set_pointer(Some((dx, dy)));
                                        SetCapture(hwnd);
                                        return 0;
                                    }
                                }
                                match layout.as_ref().and_then(|l| s.editor.click(l, local)) {
                                    Some(a) => action = Some(a),
                                    None => {
                                        // Press outside the enabled
                                        // buttons: if it landed on the
                                        // bar (disabled 标注 / padding)
                                        // ignore it; elsewhere begin a
                                        // fresh selection drag.
                                        let on_bar = layout
                                            .as_ref()
                                            .map(|l| l.bar.contains(local))
                                            .unwrap_or(false);
                                        if !on_bar
                                            && s.tool != 0
                                            && s.editor.selection().is_some_and(|r| r.contains(p))
                                        {
                                            if s.tool == 6 {
                                                if let Some(r) = s.editor.selection() {
                                                    s.draft = Some((
                                                        Point {
                                                            x: p.x - r.x,
                                                            y: (p.y - r.y).min(
                                                                (r.height - s.text_size).max(0),
                                                            ),
                                                        },
                                                        Vec::new(),
                                                    ));
                                                    windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(hwnd,OPEN_INPUT,0,0);
                                                }
                                                InvalidateRect(hwnd, std::ptr::null(), 0);
                                                return 0;
                                            }
                                            s.stroke.clear();
                                            s.draw_point(p);
                                            drawing = true;
                                        } else if !on_bar {
                                            s.tool = 0;
                                            s.stroke.clear();
                                            s.marks.clear();
                                            s.preview = None;
                                            s.editor.restart_selecting();
                                            clear_previous = true;
                                            start_drag = true;
                                        }
                                    }
                                }
                            } else {
                                start_drag = true;
                            }
                            if start_drag {
                                let bounds = Rect::new(
                                    s.captured.origin.x,
                                    s.captured.origin.y,
                                    s.captured.frame.width as i32,
                                    s.captured.frame.height as i32,
                                );
                                s.selection.mouse_down(p, MouseButton::Left, bounds);
                            }
                        }
                    }
                    if let Some(action) = action {
                        execute_action(hwnd, action);
                    } else if start_drag || drawing {
                        SetCapture(hwnd);
                        if clear_previous || drawing {
                            InvalidateRect(hwnd, std::ptr::null(), 0);
                        }
                    }
                    0
                }
                WM_MOUSEMOVE => {
                    track_leave(hwnd);
                    let p = event_point(hwnd, lparam);
                    let mut repaint = false;
                    if let Ok(mut guard) = OVERLAY.lock() {
                        if let Some(s) = guard.as_mut() {
                            if !s.editor.is_editing() {
                                let last = LAST.replace(Some(p));
                                if let Some(prev) = last.filter(|prev| monitor(*prev) == monitor(p))
                                {
                                    if super::prefs().mag {
                                        for pt in [prev, p] {
                                            let pt = to_local(pt, s.captured.origin);
                                            InvalidateRect(
                                                hwnd,
                                                &win_rect(Rect::new(
                                                    pt.x - 400,
                                                    pt.y - 320,
                                                    800,
                                                    640,
                                                )),
                                                0,
                                            );
                                        }
                                    }
                                } else {
                                    repaint = true;
                                }
                            }
                            if s.resize.is_some() {
                                repaint = s.resize_to(p);
                            } else if !s.stroke.is_empty() {
                                s.draw_point(p);
                                repaint = true;
                            } else if s.selection.is_dragging() {
                                let bounds = Rect::new(
                                    s.captured.origin.x,
                                    s.captured.origin.y,
                                    s.captured.frame.width as i32,
                                    s.captured.frame.height as i32,
                                );
                                let before = s.selection.rect();
                                if before.is_none_or(|v| v.is_empty()) {
                                    repaint = true;
                                }
                                s.selection.mouse_move(p, bounds);
                                for rect in [before, s.selection.rect()].into_iter().flatten() {
                                    let r = s.to_local(rect);
                                    InvalidateRect(
                                        hwnd,
                                        &win_rect(Rect::new(
                                            r.x - 24,
                                            r.y - 70,
                                            r.width.max(540) + 48,
                                            r.height + 98,
                                        )),
                                        0,
                                    );
                                }
                            } else if s.editor.is_editing() {
                                // Hover hit-test (incl. disabled 标注
                                // for its tooltip); repaint on change.
                                if let Some(layout) = s.layout() {
                                    let local = to_local(p, s.captured.origin);
                                    repaint = s.editor.update_hover(&layout, local);
                                }
                            }
                        }
                    }
                    if repaint {
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                    0
                }
                WM_MOUSELEAVE => {
                    let mut repaint = false;
                    if let Ok(mut guard) = OVERLAY.lock() {
                        if let Some(s) = guard.as_mut() {
                            repaint = s.editor.clear_hover();
                        }
                    }
                    if repaint {
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                    0
                }
                WM_LBUTTONUP => {
                    let p = event_point(hwnd, lparam);
                    ReleaseCapture();
                    let mut done = false;
                    if let Ok(mut guard) = OVERLAY.lock() {
                        if let Some(s) = guard.as_mut() {
                            let bounds = Rect::new(
                                s.captured.origin.x,
                                s.captured.origin.y,
                                s.captured.frame.width as i32,
                                s.captured.frame.height as i32,
                            );
                            if s.resize.is_some() {
                                if s.resize_to(p) {
                                    InvalidateRect(hwnd, std::ptr::null(), 0);
                                }
                                s.resize = None;
                                return 0;
                            }
                            // Selection finished -> editing phase with
                            // toolbar. No immediate pin any more. A
                            // plain click (no area) stays selecting.
                            if !s.stroke.is_empty() {
                                s.finish_stroke(p);
                            } else if let Some(rect) = s.selection.mouse_up(p, bounds) {
                                if s.region_only {
                                    s.outcome = Some(OverlayOutcome::Pin(rect));
                                    done = true;
                                } else {
                                    s.editor.begin_editing(rect);
                                }
                            }
                        }
                    }
                    if done {
                        DestroyWindow(hwnd);
                    } else {
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                    0
                }
                WM_RBUTTONDOWN => {
                    execute_action(hwnd, ToolbarAction::Cancel);
                    0
                }
                windows_sys::Win32::UI::WindowsAndMessaging::WM_CHAR => {
                    if let Some(s) = OVERLAY.lock().unwrap().as_mut() {
                        if let Some((_, buf)) = s.draft.as_mut() {
                            if wparam == 8 {
                                if matches!(buf.pop(), Some(0xdc00..=0xdfff)) {
                                    buf.pop();
                                }
                            } else if (32..=65535).contains(&wparam) && buf.len() < 256 {
                                buf.push(wparam as u16);
                            }
                            InvalidateRect(hwnd, std::ptr::null(), 0);
                        }
                    }
                    0
                }
                WM_KEYDOWN => {
                    if let Some(s) = OVERLAY.lock().unwrap().as_mut() {
                        if s.draft.is_some() {
                            if wparam == 27 {
                                s.draft = None;
                            } else if wparam == 13 {
                                s.commit_text();
                            }
                            InvalidateRect(hwnd, std::ptr::null(), 0);
                            return 0;
                        }
                    }
                    if super::prefs().mag && matches!(wparam, 16 | 67) {
                        if let Some(s) = OVERLAY.lock().unwrap().as_ref() {
                            if !s.editor.is_editing() {
                                if wparam == 16 {
                                    if lparam & (1 << 30) == 0 {
                                        RGB_MODE.set(!RGB_MODE.get());
                                        InvalidateRect(hwnd, std::ptr::null(), 0);
                                    }
                                } else {
                                    let _ = crate::desktop::copy_text(&color(s, cursor_screen()));
                                }
                                return 0;
                            }
                        }
                    }
                    if wparam == 9 && super::SNAP.load(std::sync::atomic::Ordering::Relaxed) {
                        if let Some(r) = crate::desktop::snap_window(
                            hwnd as isize,
                            cursor_screen(),
                            windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyState(16) < 0,
                        ) {
                            if let Some(s) = OVERLAY.lock().unwrap().as_mut() {
                                if !s.region_only {
                                    if let Some(rect) = r.intersect(super::virtual_screen_rect()) {
                                        s.marks.clear();
                                        s.stroke.clear();
                                        s.preview = None;
                                        s.tool = 0;
                                        s.editor.begin_editing(rect);
                                        InvalidateRect(hwnd, std::ptr::null(), 0);
                                    }
                                }
                            }
                        }
                        return 0;
                    }
                    if let Some(s) = OVERLAY.lock().unwrap().as_mut() {
                        if let Some(mut r) = s.editor.selection() {
                            if s.allow_markup
                                && ((0x30..=0x34).contains(&wparam)
                                    || wparam == 0x36
                                    || (wparam == 0x35
                                        && super::INPAINT
                                            .load(std::sync::atomic::Ordering::Relaxed)))
                            {
                                s.tool = (wparam - 0x30) as u8;
                            } else if s.allow_markup && matches!(wparam, 89 | 90) {
                                if wparam == 90 {
                                    s.marks.undo();
                                } else {
                                    s.marks.redo();
                                }
                                s.refresh();
                            } else if (37..=40).contains(&wparam) {
                                r.x += (wparam == 39) as i32 - (wparam == 37) as i32;
                                r.y += (wparam == 40) as i32 - (wparam == 38) as i32;
                                let bounds = s.local_bounds();
                                let origin = s.captured.origin;
                                r.x = r.x.clamp(origin.x, origin.x + bounds.width - r.width);
                                r.y = r.y.clamp(origin.y, origin.y + bounds.height - r.height);
                                s.editor.begin_editing(r);
                                s.refresh();
                            }
                            InvalidateRect(hwnd, std::ptr::null(), 0);
                        }
                    }
                    let key = if wparam == VK_ESCAPE as usize {
                        Some(ToolbarKey::Escape)
                    } else if wparam == VK_RETURN as usize {
                        Some(ToolbarKey::Enter)
                    } else if wparam == VK_P as usize {
                        Some(ToolbarKey::Char('P'))
                    } else if wparam == VK_C as usize {
                        Some(ToolbarKey::Char('C'))
                    } else if wparam == VK_S as usize {
                        Some(ToolbarKey::Char('S'))
                    } else {
                        None
                    };
                    if let Some(key) = key {
                        // Editor decides: P/C/S/Enter act only while
                        // editing a non-empty selection (Enter on an
                        // empty rect completes nothing); Esc cancels
                        // from any phase.
                        let action = OVERLAY
                            .lock()
                            .ok()
                            .and_then(|g| g.as_ref().and_then(|s| s.editor.key(key)));
                        if let Some(action) = action {
                            execute_action(hwnd, action);
                        }
                    }
                    0
                }
                WM_PAINT => {
                    paint(hwnd);
                    0
                }
                WM_DESTROY => {
                    let (_, font) = INPUT.replace((0, 0));
                    if font != 0 {
                        DeleteObject(font as _);
                    }
                    PostQuitMessage(0);
                    0
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
    }

    fn win_rect(r: Rect) -> windows_sys::Win32::Foundation::RECT {
        windows_sys::Win32::Foundation::RECT {
            left: r.x,
            top: r.y,
            right: r.right(),
            bottom: r.bottom(),
        }
    }

    /// Fill `rect` with a solid COLORREF (0x00BBGGRR); brush freed.
    unsafe fn fill(hdc: windows_sys::Win32::Graphics::Gdi::HDC, rect: Rect, color: u32) {
        let brush = CreateSolidBrush(color);
        if !brush.is_null() {
            FillRect(hdc, &win_rect(rect), brush);
            DeleteObject(brush);
        }
    }

    /// Only composite the exterior strips. No pixels in the captured frame change.
    unsafe fn shadow(dc: windows_sys::Win32::Graphics::Gdi::HDC, r: Rect) {
        use windows_sys::Win32::Graphics::Gdi::*;
        if r.width <= 0 || r.height <= 0 {
            return;
        }
        let src = CreateCompatibleDC(dc);
        if src.is_null() {
            return;
        }
        let tile = CreateCompatibleBitmap(dc, 1, 1);
        if tile.is_null() {
            DeleteDC(src);
            return;
        }
        let old = SelectObject(src, tile);
        let brush = CreateSolidBrush(super::prefs().active);
        FillRect(src, &win_rect(Rect::new(0, 0, 1, 1)), brush);
        DeleteObject(brush);
        for d in 1..=14 {
            let a = ((15 - d) * (15 - d) * 100 / 196) as u8;
            let edge = |x, y, w, h, alpha| {
                AlphaBlend(
                    dc,
                    x,
                    y,
                    w,
                    h,
                    src,
                    0,
                    0,
                    1,
                    1,
                    BLENDFUNCTION {
                        BlendOp: 0,
                        BlendFlags: 0,
                        SourceConstantAlpha: alpha,
                        AlphaFormat: 0,
                    },
                );
            };
            edge(r.x - d, r.y - d, r.width + 2 * d, 1, a / 2);
            edge(r.x - d, r.bottom() + d - 1, r.width + 2 * d, 1, a);
            edge(r.x - d, r.y - d + 1, 1, r.height + 2 * d - 2, a * 2 / 3);
            edge(
                r.right() + d - 1,
                r.y - d + 1,
                1,
                r.height + 2 * d - 2,
                a * 2 / 3,
            );
        }
        SelectObject(src, old);
        DeleteObject(tile);
        DeleteDC(src);
    }
    /// Draw the completion toolbar, error strip and tooltip from the
    /// pure-logic layout. Every GDI object created here is deleted.
    unsafe fn paint_toolbar(
        hdc: windows_sys::Win32::Graphics::Gdi::HDC,
        layout: &ToolbarLayout,
        hover: Option<ToolbarAction>,
        error: Option<&str>,
        tooltip: Option<&str>,
    ) {
        // CJK-capable UI font for button captions.
        let face = wide("Microsoft YaHei UI");
        let font = CreateFontW(
            -15,
            0,
            0,
            0,
            FW_NORMAL as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32,
            (DEFAULT_PITCH | FF_DONTCARE) as u32,
            face.as_ptr(),
        );
        let old_font = if font.is_null() {
            std::ptr::null_mut()
        } else {
            SelectObject(hdc, font)
        };
        SetBkMode(hdc, TRANSPARENT as i32);

        // Bar background (dark, rounded).
        let bar_brush = CreateSolidBrush(super::colors().bar); // #181B2B-ish dark
        let bar_pen = CreatePen(PS_SOLID, 1, 0x004A4038);
        if !bar_brush.is_null() && !bar_pen.is_null() {
            let old_brush = SelectObject(hdc, bar_brush);
            let old_pen = SelectObject(hdc, bar_pen);
            RoundRect(
                hdc,
                layout.bar.x,
                layout.bar.y,
                layout.bar.right(),
                layout.bar.bottom(),
                10,
                10,
            );
            SelectObject(hdc, old_pen);
            SelectObject(hdc, old_brush);
        }
        if !bar_pen.is_null() {
            DeleteObject(bar_pen);
        }
        if !bar_brush.is_null() {
            DeleteObject(bar_brush);
        }

        for button in &layout.buttons {
            let hovered = button.enabled && hover == Some(button.action);
            // Normal / hover-accent (#3B82F6) / disabled fills.
            let bg = if !button.enabled {
                0x00332E2A
            } else if hovered {
                super::colors().accent
            } else {
                super::colors().button
            };
            fill(hdc, button.rect, bg);
            SetTextColor(
                hdc,
                if button.enabled {
                    super::colors().text
                } else {
                    0x008A8A8A // grayed caption (incl. reserved 标注)
                },
            );
            let label = wide(button.label());
            let mut rc = win_rect(button.rect);
            DrawTextW(
                hdc,
                label.as_ptr(),
                (label.len() - 1) as i32,
                &mut rc,
                DT_CENTER | DT_SINGLELINE | DT_VCENTER,
            );
        }

        // Error strip under the toolbar: red text, editing continues.
        if let Some(error) = error {
            fill(hdc, layout.error_bar, 0x0014143C); // dark red-brown bg
            SetTextColor(hdc, 0x005050FF); // bright red text (BGR)
            let text = wide(error);
            let mut rc = win_rect(Rect::new(
                layout.error_bar.x + 8,
                layout.error_bar.y,
                (layout.error_bar.width - 16).max(0),
                layout.error_bar.height,
            ));
            DrawTextW(
                hdc,
                text.as_ptr(),
                (text.len() - 1) as i32,
                &mut rc,
                DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
            );
        }

        // Hover tooltip (disabled 标注 explanation).
        if let Some(tooltip) = tooltip {
            fill(hdc, layout.tooltip_bar, super::colors().bar);
            SetTextColor(hdc, 0x00D8D8D8);
            let text = wide(tooltip);
            let mut rc = win_rect(Rect::new(
                layout.tooltip_bar.x + 8,
                layout.tooltip_bar.y,
                (layout.tooltip_bar.width - 16).max(0),
                layout.tooltip_bar.height,
            ));
            DrawTextW(
                hdc,
                text.as_ptr(),
                (text.len() - 1) as i32,
                &mut rc,
                DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
            );
        }

        if !font.is_null() {
            SelectObject(hdc, old_font);
            DeleteObject(font);
        }
    }

    use windows_sys::Win32::Graphics::Gdi::{
        BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, FrameRect, GetMonitorInfoW,
        MonitorFromPoint, SetViewportOrgEx, HDC, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    thread_local! {
        static RGB_MODE:std::cell::Cell<bool>=const {std::cell::Cell::new(false)};
        static LAST:std::cell::Cell<Option<Point>>=const {std::cell::Cell::new(None)};
    }
    unsafe fn monitor(p: Point) -> Rect {
        let mut m: MONITORINFO = std::mem::zeroed();
        m.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(
            MonitorFromPoint(POINT { x: p.x, y: p.y }, MONITOR_DEFAULTTONEAREST),
            &mut m,
        ) == 0
        {
            return super::virtual_screen_rect();
        }
        let r = m.rcMonitor;
        Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top)
    }
    fn color(s: &super::OverlayState, p: Point) -> String {
        let pt = to_local(p, s.captured.origin);
        let [b, g, r, _] = s
            .captured
            .frame
            .pixel(pt.x as u32, pt.y as u32)
            .unwrap_or_default();
        if RGB_MODE.get() {
            format!("rgb({r}, {g}, {b})")
        } else {
            format!("#{r:02X}{g:02X}{b:02X}")
        }
    }
    unsafe fn plate(dc: HDC, r: Rect, text: &str) {
        let v = super::prefs();
        let brush = CreateSolidBrush(0x0029211e);
        let pen = CreatePen(PS_SOLID, 1, 0x005b514a);
        let b = SelectObject(dc, brush);
        let a = SelectObject(dc, pen);
        RoundRect(dc, r.x, r.y, r.right(), r.bottom(), 14, 14);
        SelectObject(dc, a);
        SelectObject(dc, b);
        DeleteObject(pen);
        DeleteObject(brush);
        let font = CreateFontW(
            -v.size,
            0,
            0,
            0,
            500,
            0,
            0,
            0,
            1,
            0,
            0,
            5,
            0,
            wide(&v.font).as_ptr(),
        );
        let old = SelectObject(dc, font);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, 0x00ebe6e3);
        let t = wide(text);
        DrawTextW(
            dc,
            t.as_ptr(),
            (t.len() - 1) as i32,
            &mut win_rect(r),
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        SelectObject(dc, old);
        DeleteObject(font);
    }
    unsafe fn hud(dc: HDC, s: &super::OverlayState) {
        let v = super::prefs();
        let p = if s.editor.is_editing() {
            s.editor
                .selection()
                .map(|r| Point {
                    x: r.x,
                    y: r.bottom() - 1,
                })
                .unwrap_or_else(cursor_screen)
        } else {
            LAST.get().unwrap_or_else(cursor_screen)
        };
        let area = s.to_local(monitor(p));
        let q = to_local(p, s.captured.origin);
        let h = v.size + 16;
        if v.hints {
            let msg = if s.editor.is_editing() {
                "P 贴图   C 复制   S 另存为   Shift 拖动切换比例   Esc 取消"
            } else if s.region_only {
                "拖动框选    松开确认    Esc 取消"
            } else if v.mag {
                "Tab 窗口    Shift+Tab 控件    Shift 色值格式    C 复制颜色    Esc 取消"
            } else {
                "Tab 窗口    Shift+Tab 控件    Esc 取消"
            };
            let mut tag = Rect::new(
                area.x + 18,
                area.bottom() - h - 20,
                (v.size * 34).min(area.width - 36),
                h,
            );
            if s.layout().is_some_and(|l| l.bar.intersect(tag).is_some()) {
                tag.y -= 72;
            }
            plate(dc, tag, msg);
        }
        if !v.mag || s.editor.is_editing() {
            return;
        }
        let w = 221.max(v.size * 10);
        let height = 153 + h * 2;
        let x = if q.x + 24 + w < area.right() {
            q.x + 24
        } else {
            (q.x - 24 - w).max(area.x)
        };
        let y = if q.y + 24 + height < area.bottom() {
            q.y + 24
        } else {
            (q.y - 24 - height).max(area.y)
        };
        fill(dc, Rect::new(x, y, w, height), 0x0029211e);
        let ox = x + (w - 221) / 2;
        let f = &s.captured.frame;
        for j in 0..9 {
            for i in 0..13 {
                let [b, g, r, _] = f
                    .pixel((q.x + i - 6) as u32, (q.y + j - 4) as u32)
                    .unwrap_or_default();
                fill(
                    dc,
                    Rect::new(ox + i * 17, y + j * 17, 16, 16),
                    u32::from_le_bytes([r, g, b, 0]),
                );
            }
        }
        for (d, c) in [(0, 0), (1, 0xffffff)] {
            let brush = CreateSolidBrush(c);
            FrameRect(
                dc,
                &win_rect(Rect::new(ox + 102 - d, y + 68 - d, 17 + d * 2, 17 + d * 2)),
                brush,
            );
            DeleteObject(brush);
        }
        plate(
            dc,
            Rect::new(x, y + 153, w, h),
            &format!("{} , {} px", p.x, p.y),
        );
        plate(dc, Rect::new(x, y + 153 + h, w, h), &color(s, p));
    }
    unsafe fn paint(hwnd: HWND) {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let target = BeginPaint(hwnd, &mut ps);
        let r = ps.rcPaint;
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        if w <= 0 || h <= 0 {
            EndPaint(hwnd, &ps);
            return;
        }
        let mem = CreateCompatibleDC(target);
        let bitmap = CreateCompatibleBitmap(target, w, h);
        let buffered = !mem.is_null() && !bitmap.is_null();
        let old = if buffered {
            SelectObject(mem, bitmap)
        } else {
            std::ptr::null_mut()
        };
        let hdc = if buffered {
            SetViewportOrgEx(mem, -r.left, -r.top, std::ptr::null_mut());
            mem
        } else {
            target
        };
        if let Ok(guard) = OVERLAY.lock() {
            if let Some(s) = guard.as_ref() {
                let f = &s.captured.frame;
                let mut info: BITMAPINFO = std::mem::zeroed();
                info.bmiHeader = BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: f.width as i32,
                    biHeight: -(f.height as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    ..std::mem::zeroed()
                };
                StretchDIBits(
                    hdc,
                    0,
                    0,
                    f.width as i32,
                    f.height as i32,
                    0,
                    0,
                    f.width as i32,
                    f.height as i32,
                    f.pixels.as_ptr() as *const core::ffi::c_void,
                    &info,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                );
                // Selection rect: live drag rect, or the finished
                // selection while editing.
                let rect = if s.editor.is_editing() {
                    s.editor.selection()
                } else {
                    s.selection.rect()
                };
                if let Some(rect) = rect {
                    let local = s.to_local(rect);
                    let alpha = super::prefs().dim;
                    if alpha != 0 {
                        use windows_sys::Win32::Graphics::Gdi::*;
                        let black = CreateCompatibleDC(hdc);
                        if !black.is_null() {
                            let swatch = CreateCompatibleBitmap(hdc, 1, 1);
                            let prev = SelectObject(black, swatch);
                            SetPixel(black, 0, 0, 0);
                            let state = SaveDC(hdc);
                            if state != 0 {
                                ExcludeClipRect(
                                    hdc,
                                    local.x,
                                    local.y,
                                    local.right(),
                                    local.bottom(),
                                );
                                GdiAlphaBlend(
                                    hdc,
                                    r.left,
                                    r.top,
                                    w,
                                    h,
                                    black,
                                    0,
                                    0,
                                    1,
                                    1,
                                    BLENDFUNCTION {
                                        BlendOp: 0,
                                        BlendFlags: 0,
                                        SourceConstantAlpha: alpha,
                                        AlphaFormat: 0,
                                    },
                                );
                                RestoreDC(hdc, state);
                            }
                            SelectObject(black, prev);
                            DeleteObject(swatch);
                            DeleteDC(black);
                        }
                    }
                    if let Some(img) = &s.preview {
                        info.bmiHeader.biWidth = local.width;
                        info.bmiHeader.biHeight = -local.height;
                        StretchDIBits(
                            hdc,
                            local.x,
                            local.y,
                            local.width,
                            local.height,
                            0,
                            0,
                            local.width,
                            local.height,
                            img.pixels.as_ptr().cast(),
                            &info,
                            DIB_RGB_COLORS,
                            SRCCOPY,
                        );
                    }
                    if let Some(first) = s.stroke.first() {
                        let guide = CreatePen(PS_SOLID, 2, 0x003030EF);
                        let old = SelectObject(hdc, guide);
                        MoveToEx(
                            hdc,
                            local.x + first.x,
                            local.y + first.y,
                            std::ptr::null_mut(),
                        );
                        for point in &s.stroke[1..] {
                            LineTo(hdc, local.x + point.x, local.y + point.y);
                        }
                        SelectObject(hdc, old);
                        DeleteObject(guide);
                    }
                    if let Some((pos, units)) = &s.draft {
                        let mut txt = units.clone();
                        txt.push(124);
                        let mut area = win_rect(Rect::new(
                            local.x + pos.x,
                            local.y + pos.y,
                            local.width - pos.x,
                            (local.height - pos.y).min(s.text_size),
                        ));
                        SetTextColor(hdc, 0x002222e8);
                        SetBkMode(hdc, TRANSPARENT as i32);
                        DrawTextW(
                            hdc,
                            txt.as_mut_ptr(),
                            txt.len() as i32,
                            &mut area,
                            DT_LEFT
                                | DT_VCENTER
                                | DT_SINGLELINE
                                | windows_sys::Win32::Graphics::Gdi::DT_NOPREFIX,
                        );
                    }
                    if super::prefs().shadows {
                        shadow(hdc, local);
                    }
                    // Selection border (accent blue) + size label.
                    let pen = CreatePen(PS_SOLID, super::colors().width, super::colors().border); // BGR for #3B82F6
                    if !pen.is_null() {
                        let old_pen = SelectObject(hdc, pen);
                        MoveToEx(hdc, local.x, local.y, std::ptr::null_mut());
                        LineTo(hdc, local.x + local.width, local.y);
                        LineTo(hdc, local.x + local.width, local.y + local.height);
                        LineTo(hdc, local.x, local.y + local.height);
                        LineTo(hdc, local.x, local.y);
                        SelectObject(hdc, old_pen);
                        DeleteObject(pen);
                    }
                    if s.editor.is_editing() {
                        use windows_sys::Win32::Graphics::Gdi::{CreateSolidBrush, Ellipse};
                        let brush = CreateSolidBrush(super::colors().border);
                        let pen = CreatePen(PS_SOLID, 1, 0xffffff);
                        if !brush.is_null() && !pen.is_null() {
                            let prev = SelectObject(hdc, brush);
                            let prev_pen = SelectObject(hdc, pen);
                            for i in 0..=2 {
                                for j in 0..=2 {
                                    if (i == 1 && j == 1)
                                        || (i == 1 && local.width < 24)
                                        || (j == 1 && local.height < 24)
                                    {
                                        continue;
                                    }
                                    let x = local.x + i * local.width / 2;
                                    let y = local.y + j * local.height / 2;
                                    Ellipse(hdc, x - 4, y - 4, x + 5, y + 5);
                                }
                            }
                            SelectObject(hdc, prev);
                            SelectObject(hdc, prev_pen);
                        }
                        if !brush.is_null() {
                            DeleteObject(brush);
                        }
                        if !pen.is_null() {
                            DeleteObject(pen);
                        }
                    }
                    let label = format!(
                        "{},{}    {}  {}",
                        rect.x,
                        rect.y,
                        rect.size_label(),
                        ["", "Pen", "Box", "Arrow", "Mosaic", "Fill", "Text"][s.tool as usize]
                    );
                    let size = super::prefs().size;
                    plate(
                        hdc,
                        Rect::new(local.x, (local.y - size - 24).max(0), size * 16, size + 16),
                        &label,
                    );
                }
                hud(hdc, s);
                if let Some(layout) = s.layout() {
                    paint_toolbar(
                        hdc,
                        &layout,
                        s.editor.hover(),
                        s.editor.error(),
                        s.editor.active_tooltip(),
                    );
                }
            }
        }
        if buffered {
            BitBlt(target, r.left, r.top, w, h, mem, r.left, r.top, SRCCOPY);
            SelectObject(mem, old);
        }
        if !bitmap.is_null() {
            DeleteObject(bitmap);
        }
        if !mem.is_null() {
            DeleteDC(mem);
        }
        EndPaint(hwnd, &ps);
    }

    pub fn run(bounds: Rect) -> Result<OverlayOutcome, String> {
        unsafe {
            let hinstance = GetModuleHandleW(std::ptr::null());
            LAST.set(Some(cursor_screen()));
            let class_name = wide("FusionDeskOverlay");
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinstance,
                hIcon: std::ptr::null_mut(),
                hCursor: LoadCursorW(std::ptr::null_mut(), IDC_CROSS),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class_name.as_ptr(),
            };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                class_name.as_ptr(),
                class_name.as_ptr(),
                WS_POPUP | windows_sys::Win32::UI::WindowsAndMessaging::WS_CLIPCHILDREN,
                bounds.x,
                bounds.y,
                bounds.width,
                bounds.height,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinstance,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                return Err("overlay CreateWindowExW failed".into());
            }
            // Only the child EDIT composes text. Pinyin must not consume S/P/C on the canvas.
            #[link(name = "imm32")]
            extern "system" {
                fn ImmAssociateContext(
                    window: HWND,
                    context: *mut std::ffi::c_void,
                ) -> *mut std::ffi::c_void;
            }
            ImmAssociateContext(hwnd, std::ptr::null_mut());
            ShowWindow(hwnd, SW_SHOW);
            // Keyboard shortcuts (P/C/S/Esc/Enter) need focus; the
            // overlay is topmost but that alone does not grant it.
            SetForegroundWindow(hwnd);
            SetFocus(hwnd);
            let mut msg: MSG = std::mem::zeroed();
            loop {
                let ret = GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0);
                if ret == -1 {
                    // Message-queue error, *not* a user cancel: report
                    // it as an error so callers can tell them apart.
                    let code = GetLastError();
                    DestroyWindow(hwnd);
                    return Err(format!("overlay GetMessageW failed (error {code})"));
                }
                if ret == 0 {
                    break; // WM_QUIT: an outcome was recorded (or cancel)
                }
                let child = INPUT.get().0;
                if child != 0
                    && msg.hwnd as isize == child
                    && msg.message == WM_KEYDOWN
                    && matches!(msg.wParam, 13 | 27)
                {
                    finish_input(hwnd, msg.wParam == 27);
                    continue;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let guard = OVERLAY.lock().unwrap();
        Ok(guard
            .as_ref()
            .and_then(|s| s.outcome)
            .unwrap_or(OverlayOutcome::Cancelled))
    }
}
pub(crate) mod pin_window {
    use super::{copy_to_clipboard, wide, FPoint, PinAction, PinState, PinWindowState, PINS};
    use crate::image::FrameBuffer;
    use windows_sys::Win32::Foundation::{GetLastError, HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        BeginPaint, EndPaint, InvalidateRect, StretchDIBits, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        DIB_RGB_COLORS, PAINTSTRUCT, SRCCOPY,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_C, VK_CONTROL, VK_ESCAPE,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
        GetMessageW, MoveWindow, PostQuitMessage, RegisterClassW, SetForegroundWindow,
        SetLayeredWindowAttributes, ShowWindow, TranslateMessage, LWA_ALPHA, MSG, SW_SHOW,
        WM_DESTROY, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
        WM_PAINT, WM_RBUTTONDOWN, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
        WS_POPUP,
    };

    // Keep all pin coordinates relative to the actual bitmap, including OCR and zoom.
    const EDGE: i32 = 2;
    fn outer(p: FPoint, w: u32, h: u32) -> (i32, i32, i32, i32) {
        (
            p.x as i32 - EDGE,
            p.y as i32 - EDGE,
            w as i32 + EDGE * 2,
            h as i32 + EDGE * 2,
        )
    }
    unsafe fn place(hwnd: HWND, p: FPoint, w: u32, h: u32) {
        let (x, y, w, h) = outer(p, w, h);
        MoveWindow(hwnd, x, y, w, h, 1);
        InvalidateRect(hwnd, std::ptr::null(), 0);
    }
    thread_local! {static RINGS:std::cell::Cell<[isize;4]>=const {std::cell::Cell::new([0;4])};}
    unsafe extern "system" fn shade(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        use windows_sys::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*};
        if msg == WM_PAINT {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(hwnd, &mut ps);
            let brush = CreateSolidBrush(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as u32);
            FillRect(dc, &ps.rcPaint, brush);
            DeleteObject(brush);
            EndPaint(hwnd, &ps);
            return 0;
        }
        DefWindowProcW(hwnd, msg, w, l)
    }
    unsafe fn halo(hwnd: HWND, resize: bool) {
        use windows_sys::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*};
        let mut r = std::mem::zeroed();
        if GetWindowRect(hwnd, &mut r) == 0 {
            return;
        }
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let v = super::prefs();
        let d = (2 * v.radius).clamp(0, w.min(h).max(0));
        if resize && d > 0 {
            let mask = CreateRoundRectRgn(0, 0, w + 1, h + 1, d, d);
            if SetWindowRgn(hwnd, mask, 1) == 0 {
                DeleteObject(mask);
            }
        }
        if !v.shadows {
            return;
        }
        let color = if GetForegroundWindow() == hwnd {
            v.active
        } else {
            v.idle
        };
        for (i, id) in RINGS.get().into_iter().enumerate() {
            if id == 0 {
                continue;
            }
            let win = id as HWND;
            let a = [2, 5, 9, 15][i];
            let b = [0, 2, 5, 9][i];
            if resize {
                let region =
                    CreateRoundRectRgn(0, 0, w + 2 * a + 1, h + 2 * a + 1, d + 2 * a, d + 2 * a);
                let hole = CreateRoundRectRgn(
                    a - b,
                    a - b,
                    w + a + b + 1,
                    h + a + b + 1,
                    d + 2 * b,
                    d + 2 * b,
                );
                CombineRgn(region, region, hole, RGN_DIFF);
                DeleteObject(hole);
                if SetWindowRgn(win, region, 0) == 0 {
                    DeleteObject(region);
                }
            }
            if SetWindowLongPtrW(win, GWLP_USERDATA, color as isize) != color as isize || resize {
                InvalidateRect(win, std::ptr::null(), 0);
            }
            SetWindowPos(
                win,
                std::ptr::null_mut(),
                r.left - a,
                r.top - a,
                w + a * 2,
                h + a * 2,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }
    // Keep the clipboard and GDI work outside the pin list lock.
    unsafe fn pin_command(hwnd: HWND, cmd: i32) {
        let automatic = cmd == 7;
        let cmd = if automatic { 1 } else { cmd };
        let handle = hwnd as isize;
        let mut pins = PINS.lock().unwrap();
        let Some((_, s)) = pins.iter_mut().find(|(h, _)| *h == handle) else {
            return;
        };
        if cmd == 6 {
            let selected = s.words.as_ref().map(|w| w.selected()).unwrap_or_default();
            drop(pins);
            if !selected.is_empty() {
                if let Err(e) = crate::desktop::copy_text(&selected) {
                    pin_error(hwnd, &e)
                }
            }
            return;
        }
        if s.pending {
            return;
        }
        if cmd == 5 {
            if let Some(orig) = s.original.take() {
                s.image = orig;
                s.words = None;
                drop(pins);
                pin_command(hwnd, 7);
            }
            InvalidateRect(hwnd, std::ptr::null(), 0);
            return;
        }
        if cmd == 1 && s.words.take().is_some() {
            InvalidateRect(hwnd, std::ptr::null(), 0);
            return;
        }
        if !(1..=4).contains(&cmd) {
            return;
        }
        let current = s.image.clone();
        let source = if cmd == 1 {
            current.clone()
        } else {
            s.original.clone().unwrap_or_else(|| current.clone())
        };
        s.pending = true;
        drop(pins);
        InvalidateRect(hwnd, std::ptr::null(), 0);
        std::thread::spawn(move || {
            let result = if cmd == 1 {
                super::PIN_READER
                    .get()
                    .ok_or_else(|| "请在设置中启用贴图 OCR".to_string())
                    .and_then(|f| f(&source))
                    .map(|w| (Some(w), None))
            } else {
                let dest = match cmd {
                    3 => "en",
                    4 => "zh-CN",
                    _ => "pair",
                };
                super::PIN_TRANSLATE
                    .get()
                    .ok_or_else(|| "请在设置中启用截图翻译".to_string())
                    .and_then(|f| f(&source, dest))
                    .map(|f| {
                        let text = super::PIN_READER.get().and_then(|read| read(&f).ok());
                        (text, Some(f))
                    })
            };
            let mut pins = PINS.lock().unwrap();
            let Some((_, s)) = pins
                .iter_mut()
                .find(|(h, s)| *h == handle && std::sync::Arc::ptr_eq(&s.image, &current))
            else {
                return;
            };
            s.pending = false;
            let err = match result {
                Ok((words, frame)) => {
                    s.words = words;
                    if let Some(f) = frame {
                        s.original = Some(source);
                        s.image = std::sync::Arc::new(f);
                    }
                    None
                }
                Err(_) if automatic => None,
                Err(e) => Some(e),
            };
            drop(pins);
            InvalidateRect(handle as HWND, std::ptr::null(), 0);
            if let Some(e) = err {
                pin_error(handle as HWND, &e)
            }
        });
    }
    unsafe fn pin_error(hwnd: HWND, text: &str) {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        if IsWindow(hwnd) != 0 {
            MessageBoxW(
                hwnd,
                wide(text).as_ptr(),
                wide("FusionDesk").as_ptr(),
                MB_OK | MB_ICONINFORMATION,
            );
        }
    }
    unsafe fn pin_menu(hwnd: HWND) {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let (reading, selected, busy, translated) = {
            let pins = PINS.lock().unwrap();
            let Some((_, s)) = pins.iter().find(|(h, _)| *h == hwnd as isize) else {
                return;
            };
            (
                s.words.is_some(),
                s.words.as_ref().is_some_and(|w| !w.selected().is_empty()),
                s.pending,
                s.original.is_some(),
            )
        };
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        for (id, label, enabled) in [
            (
                1,
                if reading {
                    "退出文字选择    T"
                } else {
                    "选择文字 (OCR)    T"
                },
                !busy,
            ),
            (6, "复制选中文字    Ctrl+C", selected),
            (2, "整图翻译 · 中英互译", !busy),
            (3, "翻译为英文    English", !busy),
            (4, "翻译为简体中文", !busy),
            (5, "还原原图", translated && !busy),
            (7, "关闭贴图    Esc", true),
        ] {
            if id == 2 || id == 7 {
                AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
            }
            AppendMenuW(
                menu,
                if enabled { MF_STRING } else { MF_GRAYED },
                id,
                wide(label).as_ptr(),
            );
        }
        let p = cursor();
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY,
            p.x as i32,
            p.y as i32,
            0,
            hwnd,
            std::ptr::null(),
        );
        DestroyMenu(menu);
        if cmd == 7 {
            DestroyWindow(hwnd);
        } else if cmd != 0 {
            pin_command(hwnd, cmd)
        }
    }
    unsafe fn init_halo(hwnd: HWND) {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let v = super::prefs();
        if v.shadows {
            let name = wide("FusionDeskShadow");
            let inst = GetModuleHandleW(std::ptr::null());
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(shade),
                hInstance: inst,
                lpszClassName: name.as_ptr(),
                ..std::mem::zeroed()
            });
            let mut rings = [0; 4];
            for (i, alpha) in [96, 60, 31, 12].into_iter().enumerate() {
                let win = CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_LAYERED | WS_EX_TRANSPARENT,
                    name.as_ptr(),
                    name.as_ptr(),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    hwnd,
                    std::ptr::null_mut(),
                    inst,
                    std::ptr::null(),
                );
                if !win.is_null() {
                    SetLayeredWindowAttributes(win, 0, alpha, LWA_ALPHA);
                    rings[i] = win as isize;
                }
            }
            RINGS.set(rings);
        }
        halo(hwnd, true);
    }
    unsafe fn frame(dc: windows_sys::Win32::Graphics::Gdi::HDC, w: i32, h: i32) {
        use windows_sys::Win32::Graphics::Gdi::*;
        for (inset, color) in [(0, 0x00291b12), (1, super::colors().border)] {
            let brush = CreateSolidBrush(color);
            if !brush.is_null() {
                let rect = windows_sys::Win32::Foundation::RECT {
                    left: inset,
                    top: inset,
                    right: w + EDGE * 2 - inset,
                    bottom: h + EDGE * 2 - inset,
                };
                FrameRect(dc, &rect, brush);
                DeleteObject(brush);
            }
        }
    }
    #[test]
    fn pin_frame_preserves_origin_and_content() {
        assert_eq!(
            outer(FPoint { x: -250., y: 60. }, 110, 50),
            (-252, 58, 114, 54)
        );
    }
    #[test]
    #[ignore = "opens a generated Windows pin for UI checks"]
    fn preview_generated_pin() {
        super::init_dpi_awareness();
        let mut f = FrameBuffer::new(356, 176);
        f.fill([244, 241, 236, 255]);
        super::draw_text_system_font(
            &mut f,
            crate::Rect::new(22, 42, 314, 86),
            "FusionDesk 12345",
            crate::Color::BLACK,
        )
        .unwrap();
        open(f, FPoint { x: 140., y: 140. }).unwrap();
    }
    fn now_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    // Client positions are from the queued mouse event. The global cursor may
    // already be several characters ahead when a frame is expensive to paint.
    fn text_point(lp: LPARAM, scale: f32) -> (i32, i32) {
        let image = |v: i32| ((v - EDGE) as f32 / scale).floor() as i32;
        (image(lp as i16 as i32), image((lp >> 16) as i16 as i32))
    }
    fn cursor() -> FPoint {
        let mut pt: POINT = unsafe { std::mem::zeroed() };
        unsafe { GetCursorPos(&mut pt) };
        FPoint {
            x: pt.x as f32,
            y: pt.y as f32,
        }
    }

    extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            match msg {
                0x0003 | 0x0005 | 0x0006 | 0x0007 | 0x0008 => {
                    let rc = DefWindowProcW(hwnd, msg, wparam, lparam);
                    if RINGS.get()[0] != 0 || msg == 5 {
                        halo(hwnd, msg == 5);
                    }
                    rc
                }
                WM_LBUTTONDOWN => {
                    let c = cursor();
                    let mut close = false;
                    if let Ok(mut pins) = PINS.lock() {
                        if let Some((_, s)) = pins.iter_mut().find(|(h, _)| *h == hwnd as isize) {
                            if s.pin.register_click(now_ms(), c) == PinAction::Close {
                                close = true;
                            } else if let Some(words) =
                                s.words.as_mut().filter(|_| GetKeyState(0x12) >= 0)
                            {
                                let (x, y) = text_point(lparam, s.pin.scale);
                                words.down(x, y);
                                InvalidateRect(hwnd, std::ptr::null(), 0);
                                if words.selected().is_empty() {
                                    s.pin.begin_drag(c);
                                }
                            } else {
                                s.pin.begin_drag(c);
                            }
                        }
                    }
                    if close {
                        DestroyWindow(hwnd);
                    } else {
                        // Take keyboard focus so Esc / Ctrl+C reach
                        // this pin (clicking is how the user picks it).
                        SetFocus(hwnd);
                        SetCapture(hwnd);
                    }
                    0
                }
                WM_RBUTTONDOWN => 0,
                windows_sys::Win32::UI::WindowsAndMessaging::WM_RBUTTONUP => {
                    pin_menu(hwnd);
                    0
                }
                WM_KEYDOWN => {
                    if wparam == 83 && GetKeyState(VK_CONTROL as i32) < 0 {
                        if lparam & (1 << 30) != 0 {
                            return 0;
                        }
                        let img = PINS
                            .lock()
                            .unwrap()
                            .iter()
                            .find(|(h, _)| *h == hwnd as isize)
                            .map(|(_, s)| s.image.clone());
                        if let Some(img) = img {
                            let msg = match super::save_to_pictures(hwnd, &img) {
                                Ok(_) => return 0,
                                Err(e) => e,
                            };
                            windows_sys::Win32::UI::WindowsAndMessaging::MessageBoxW(
                                hwnd,
                                wide(&msg).as_ptr(),
                                wide("FusionDesk").as_ptr(),
                                0,
                            );
                        }
                        return 0;
                    }
                    if matches!(wparam, 37..=40 | 48 | 187 | 189 | 107 | 109) {
                        let mut geom = None;
                        if let Some((_, s)) = PINS
                            .lock()
                            .unwrap()
                            .iter_mut()
                            .find(|(h, _)| *h == hwnd as isize)
                        {
                            if matches!(wparam, 37 | 39)
                                && GetKeyState(16) < 0
                                && s.words.as_mut().is_some_and(|w| w.extend(wparam == 39))
                            {
                                InvalidateRect(hwnd, std::ptr::null(), 0);
                                return 0;
                            }
                            let step = if GetKeyState(16) < 0 { 10.0 } else { 1.0 };
                            match wparam {
                                48 => {
                                    s.pin.set_scale(1.0);
                                    s.pin.set_opacity(1.0);
                                }
                                187 | 107 | 189 | 109 => {
                                    let (w, h) = s.pin.display_size_f();
                                    let center = FPoint {
                                        x: s.pin.pos.x + w * 0.5,
                                        y: s.pin.pos.y + h * 0.5,
                                    };
                                    s.pin.on_wheel(
                                        center,
                                        if matches!(wparam, 187 | 107) {
                                            1.0
                                        } else {
                                            -1.0
                                        },
                                    );
                                }
                                _ => s.pin.move_by(
                                    ((wparam == 39) as i32 - (wparam == 37) as i32) as f32 * step,
                                    ((wparam == 40) as i32 - (wparam == 38) as i32) as f32 * step,
                                ),
                            }
                            geom = Some((s.pin.pos, s.pin.display_size()));
                        }
                        if let Some((p, (w, h))) = geom {
                            if wparam == 48 {
                                SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
                            }
                            place(hwnd, p, w, h);
                        }
                        return 0;
                    }
                    if wparam == 84 && lparam & (1 << 30) == 0 {
                        pin_command(hwnd, 1);
                    } else if wparam == 65 && GetKeyState(VK_CONTROL as i32) < 0 {
                        if let Some((_, s)) = PINS
                            .lock()
                            .unwrap()
                            .iter_mut()
                            .find(|(h, _)| *h == hwnd as isize)
                        {
                            if let Some(words) = s.words.as_mut() {
                                words.all();
                                InvalidateRect(hwnd, std::ptr::null(), 0);
                            }
                        }
                    } else if wparam == VK_ESCAPE as usize {
                        DestroyWindow(hwnd);
                    } else if wparam == VK_C as usize && GetKeyState(VK_CONTROL as i32) < 0 {
                        let text = PINS
                            .lock()
                            .unwrap()
                            .iter()
                            .find(|(h, _)| *h == hwnd as isize)
                            .and_then(|(_, s)| s.words.as_ref().map(|w| w.selected()));
                        if let Some(text) = text.filter(|s| !s.is_empty()) {
                            if let Err(e) = crate::desktop::copy_text(&text) {
                                eprintln!("{e}");
                            }
                            return 0;
                        }
                        // Ctrl+C: copy the pinned image. Clone under
                        // the lock, clipboard work outside it.
                        let image = PINS.lock().ok().and_then(|pins| {
                            pins.iter()
                                .find(|(h, _)| *h == hwnd as isize)
                                .map(|(_, s)| s.image.clone())
                        });
                        if let Some(image) = image {
                            if let Err(e) = copy_to_clipboard(&image) {
                                eprintln!("fusion-capture: pin Ctrl+C copy failed: {e}");
                            }
                        }
                    }
                    0
                }
                WM_MOUSEMOVE => {
                    if wparam & 0x0001 != 0 {
                        // MK_LBUTTON
                        let c = cursor();
                        let mut pos = None;
                        if let Ok(mut pins) = PINS.lock() {
                            if let Some((_, s)) = pins.iter_mut().find(|(h, _)| *h == hwnd as isize)
                            {
                                if s.pin.is_dragging() {
                                    s.pin.drag_to(c);
                                    pos = Some((s.pin.pos, s.pin.display_size()));
                                } else if let Some(words) = s.words.as_mut() {
                                    let (x, y) = text_point(lparam, s.pin.scale);
                                    words.drag(x, y);
                                    InvalidateRect(hwnd, std::ptr::null(), 0);
                                }
                            }
                        }
                        if let Some((p, (w, h))) = pos {
                            place(hwnd, p, w, h);
                        }
                    }
                    0
                }
                WM_LBUTTONUP => {
                    ReleaseCapture();
                    if let Ok(mut pins) = PINS.lock() {
                        if let Some((_, s)) = pins.iter_mut().find(|(h, _)| *h == hwnd as isize) {
                            if let Some(words) = s.words.as_mut() {
                                let (x, y) = text_point(lparam, s.pin.scale);
                                words.drag(x, y);
                                words.up();
                                InvalidateRect(hwnd, std::ptr::null(), 0);
                            }
                            s.pin.end_drag();
                        }
                    }
                    0
                }
                WM_MOUSEWHEEL => {
                    // Raw wheel delta is in WHEEL_DELTA (120) units per
                    // notch; PinState::on_wheel expects notches (±1).
                    // Precision wheels send fractions of a notch, which
                    // the division preserves.
                    let notches = ((wparam >> 16) as i16) as f32 / 120.0;
                    let c = cursor();
                    let mut geom = None;
                    let mut alpha = None;
                    if let Ok(mut pins) = PINS.lock() {
                        if let Some((_, s)) = pins.iter_mut().find(|(h, _)| *h == hwnd as isize) {
                            if wparam & 0x0008 != 0 {
                                // MK_CONTROL: opacity, 0.05 per notch.
                                s.pin.adjust_opacity(0.05 * notches);
                                alpha = Some((s.pin.opacity * 255.0) as u8);
                            } else {
                                s.pin.on_wheel(c, notches);
                                geom = Some((s.pin.pos, s.pin.display_size()));
                            }
                        }
                    }
                    if let Some((p, (w, h))) = geom {
                        place(hwnd, p, w, h);
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                    if let Some(a) = alpha {
                        SetLayeredWindowAttributes(hwnd, 0, a, LWA_ALPHA);
                    }
                    0
                }
                WM_PAINT => {
                    let mut ps: PAINTSTRUCT = std::mem::zeroed();
                    let hdc = BeginPaint(hwnd, &mut ps);
                    if let Ok(pins) = PINS.lock() {
                        if let Some((_, s)) = pins.iter().find(|(h, _)| *h == hwnd as isize) {
                            let f = &s.image;
                            let (dw, dh) = s.pin.display_size();
                            let mut info: BITMAPINFO = std::mem::zeroed();
                            info.bmiHeader = BITMAPINFOHEADER {
                                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                                biWidth: f.width as i32,
                                biHeight: -(f.height as i32),
                                biPlanes: 1,
                                biBitCount: 32,
                                biCompression: BI_RGB,
                                ..std::mem::zeroed()
                            };
                            if s.pin.scale < 1.0 {
                                use windows_sys::Win32::Graphics::Gdi::*;
                                SetStretchBltMode(hdc, HALFTONE);
                                SetBrushOrgEx(hdc, 0, 0, std::ptr::null_mut());
                            }
                            frame(hdc, dw as i32, dh as i32);
                            StretchDIBits(
                                hdc,
                                EDGE,
                                EDGE,
                                dw as i32,
                                dh as i32,
                                0,
                                0,
                                f.width as i32,
                                f.height as i32,
                                f.pixels.as_ptr() as *const core::ffi::c_void,
                                &info,
                                DIB_RGB_COLORS,
                                SRCCOPY,
                            );
                            if s.pending {
                                use windows_sys::Win32::Graphics::Gdi::*;
                                let progress = wide("  正在处理…  ");
                                SetBkMode(hdc, OPAQUE as i32);
                                SetBkColor(hdc, 0x0033271b);
                                SetTextColor(hdc, 0xffffff);
                                TextOutW(hdc, 6, 6, progress.as_ptr(), (progress.len() - 1) as i32);
                            }
                            if let Some(words) = &s.words {
                                let rows = words.boxes();
                                if !rows.is_empty() {
                                    use windows_sys::Win32::Graphics::Gdi::*;
                                    // Composite only on screen, leaving saved and copied pixels intact.
                                    let src = CreateCompatibleDC(hdc);
                                    let blue = CreateCompatibleBitmap(hdc, 1, 1);
                                    if !src.is_null() && !blue.is_null() {
                                        let old = SelectObject(src, blue);
                                        SetPixel(src, 0, 0, 0x00ff801a);
                                        let blend = BLENDFUNCTION {
                                            BlendOp: 0,
                                            BlendFlags: 0,
                                            SourceConstantAlpha: 99,
                                            AlphaFormat: 0,
                                        };
                                        let px =
                                            |v: i32| EDGE + (v as f32 * s.pin.scale).round() as i32;
                                        for r in rows {
                                            let x = px(r.x);
                                            let y = px(r.y);
                                            GdiAlphaBlend(
                                                hdc,
                                                x,
                                                y,
                                                (px(r.right()) - x).max(1),
                                                (px(r.bottom()) - y).max(1),
                                                src,
                                                0,
                                                0,
                                                1,
                                                1,
                                                blend,
                                            );
                                        }
                                        SelectObject(src, old);
                                    }
                                    if !blue.is_null() {
                                        DeleteObject(blue);
                                    }
                                    if !src.is_null() {
                                        DeleteDC(src);
                                    }
                                }
                            }
                        }
                    }
                    EndPaint(hwnd, &ps);
                    0
                }
                WM_DESTROY => {
                    if let Ok(mut pins) = PINS.lock() {
                        pins.retain(|(h, _)| *h != hwnd as isize);
                        if pins.is_empty() {
                            PostQuitMessage(0);
                        }
                    }
                    0
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }
    }

    /// Open a pin window and pump messages until all pins close.
    pub fn open(image: FrameBuffer, pos: FPoint) -> Result<(), String> {
        unsafe {
            let hinstance = GetModuleHandleW(std::ptr::null());
            let class_name = wide("FusionDeskPin");
            let wc = WNDCLASSW {
                style: 0,
                lpfnWndProc: Some(wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinstance,
                hIcon: std::ptr::null_mut(),
                hCursor: std::ptr::null_mut(),
                hbrBackground: std::ptr::null_mut(),
                lpszMenuName: std::ptr::null(),
                lpszClassName: class_name.as_ptr(),
            };
            RegisterClassW(&wc);
            let pin = PinState::new(pos, (image.width, image.height));
            let (w, h) = pin.display_size();
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
                class_name.as_ptr(),
                class_name.as_ptr(),
                WS_POPUP,
                pos.x as i32 - EDGE,
                pos.y as i32 - EDGE,
                w as i32 + EDGE * 2,
                h as i32 + EDGE * 2,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinstance,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                return Err("pin CreateWindowExW failed".into());
            }
            SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
            PINS.lock().unwrap().push((
                hwnd as isize,
                PinWindowState {
                    image: std::sync::Arc::new(image),
                    pin,
                    original: None,
                    words: None,
                    pending: false,
                },
            ));
            ShowWindow(hwnd, SW_SHOW);
            init_halo(hwnd);
            if super::TRANSLATE_AFTER_PIN.swap(false, std::sync::atomic::Ordering::Relaxed) {
                pin_command(hwnd, 2);
            } else if super::PIN_READER.get().is_some() {
                pin_command(hwnd, 7);
            }
            // Focus so Esc / Ctrl+C work without a first click.
            SetForegroundWindow(hwnd);
            SetFocus(hwnd);
            let mut msg: MSG = std::mem::zeroed();
            loop {
                let ret = GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0);
                if ret == -1 {
                    // Message-queue error, not "all pins closed".
                    let code = GetLastError();
                    return Err(format!("pin GetMessageW failed (error {code})"));
                }
                if ret == 0 {
                    break; // WM_QUIT: last pin closed
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        Ok(())
    }
}

/// Publish both PNG and a compatibility DIB with one clipboard open.
pub fn copy_to_clipboard(frame: &FrameBuffer) -> Result<(), String> {
    crate::desktop::copy_image(frame)
}

/// Draw text into a frame with a real system font (Microsoft YaHei UI,
/// CJK-capable) via GDI: render into a 32-bit DIB section pre-filled
/// with the frame pixels, DrawTextW with ellipsis, read pixels back.
/// Font size binary-searches down until the text fits the rect width.
fn resolve_face<'a>(face: &'a str, text: &str) -> &'a str {
    if face == "Auto" {
        if text.is_ascii() {
            "Times New Roman"
        } else {
            "Microsoft YaHei"
        }
    } else {
        face
    }
}
pub fn draw_text_system_font(
    frame: &mut FrameBuffer,
    rect: Rect,
    text: &str,
    color: crate::annotate::Color,
) -> Result<(), String> {
    draw_face(frame, rect, text, color, "Microsoft YaHei UI")
}
fn draw_face(
    frame: &mut FrameBuffer,
    rect: Rect,
    text: &str,
    color: crate::annotate::Color,
    face: &str,
) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{RECT, SIZE};
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
        GetTextExtentPoint32W, SelectObject, SetBkMode, SetTextColor, BITMAPINFO, BITMAPINFOHEADER,
        BI_RGB, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_LEFT,
        DT_SINGLELINE, DT_VCENTER, FF_DONTCARE, FW_NORMAL, OUT_DEFAULT_PRECIS, TRANSPARENT,
    };
    if rect.width <= 0 || rect.height <= 0 || text.is_empty() {
        return Ok(());
    }
    unsafe {
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        if dc.is_null() {
            return Err("GDI CreateCompatibleDC failed".into());
        }
        let mut bmi: BITMAPINFO = std::mem::zeroed();
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: frame.width as i32,
            biHeight: -(frame.height as i32), // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..std::mem::zeroed()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let dib = CreateDIBSection(dc, &bmi, 0, &mut bits, std::ptr::null_mut(), 0);
        if dib.is_null() || bits.is_null() {
            DeleteDC(dc);
            return Err("GDI CreateDIBSection failed".into());
        }
        // Copy frame in (tight rows; DIB rows are width*4 for 32bpp).
        let dst = std::slice::from_raw_parts_mut(
            bits as *mut u8,
            frame.width as usize * frame.height as usize * 4,
        );
        for y in 0..frame.height as usize {
            let src = &frame.pixels[y * frame.stride..y * frame.stride + frame.width as usize * 4];
            dst[y * frame.width as usize * 4..(y + 1) * frame.width as usize * 4]
                .copy_from_slice(src);
        }
        let old_bmp = SelectObject(dc, dib);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(
            dc,
            (color.r as u32) | ((color.g as u32) << 8) | ((color.b as u32) << 16),
        );
        let wide_text = wide(text);
        let face = wide(face);
        // Largest size <= rect height whose extent fits rect width.
        let mut chosen = 1i32;
        let mut lo = 1i32;
        let mut hi = rect.height.max(8);
        while lo <= hi {
            let mid = (lo + hi) / 2;
            let font = CreateFontW(
                -mid,
                0,
                0,
                0,
                FW_NORMAL as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                OUT_DEFAULT_PRECIS as u32,
                CLIP_DEFAULT_PRECIS as u32,
                CLEARTYPE_QUALITY as u32,
                (DEFAULT_PITCH | FF_DONTCARE) as u32,
                face.as_ptr(),
            );
            if font.is_null() {
                break;
            }
            let old_font = SelectObject(dc, font);
            let mut size: SIZE = std::mem::zeroed();
            GetTextExtentPoint32W(
                dc,
                wide_text.as_ptr(),
                (wide_text.len() - 1) as i32,
                &mut size,
            );
            SelectObject(dc, old_font);
            DeleteObject(font);
            if size.cx <= rect.width && size.cy <= rect.height {
                chosen = mid;
                lo = mid + 1;
            } else {
                hi = mid - 1;
            }
        }
        let font = CreateFontW(
            -chosen,
            0,
            0,
            0,
            FW_NORMAL as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32,
            (DEFAULT_PITCH | FF_DONTCARE) as u32,
            face.as_ptr(),
        );
        if !font.is_null() {
            let old_font = SelectObject(dc, font);
            let mut rc = RECT {
                left: rect.x,
                top: rect.y,
                right: rect.x + rect.width,
                bottom: rect.y + rect.height,
            };
            DrawTextW(
                dc,
                wide_text.as_ptr(),
                (wide_text.len() - 1) as i32,
                &mut rc,
                DT_LEFT
                    | DT_SINGLELINE
                    | DT_VCENTER
                    | windows_sys::Win32::Graphics::Gdi::DT_NOPREFIX,
            );
            SelectObject(dc, old_font);
            DeleteObject(font);
        }
        windows_sys::Win32::Graphics::Gdi::GdiFlush();
        // Read back, preserving original alpha (GDI writes alpha=0).
        for y in 0..frame.height as usize {
            for x in 0..frame.width as usize {
                let o = (y * frame.width as usize + x) * 4;
                let alpha = frame.pixels[y * frame.stride + x * 4 + 3];
                frame.pixels[y * frame.stride + x * 4..y * frame.stride + x * 4 + 3]
                    .copy_from_slice(&dst[o..o + 3]);
                frame.pixels[y * frame.stride + x * 4 + 3] = alpha;
            }
        }
        SelectObject(dc, old_bmp);
        DeleteObject(dib);
        DeleteDC(dc);
    }
    Ok(())
}

#[test]
fn cleanup_respects_retention_and_other_files() {
    use std::{
        fs::File,
        time::{Duration, SystemTime},
    };
    let root = std::env::temp_dir().join(format!("fusiondesk-library-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let dir = category_dir(&root, "Pasted").unwrap();
    let old = dir.join("FD-01234567890123456789.bmp");
    let recent = dir.join("FD-01234567890123456780.bmp");
    let other = dir.join("holiday.bmp");
    for path in [&old, &other] {
        File::create_new(path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(172800))
            .unwrap();
    }
    File::create_new(&recent).unwrap();
    cleanup_library(&root, 0);
    assert!(old.exists());
    cleanup_library(&root, 1);
    assert!(!old.exists() && recent.exists() && other.exists());
    std::fs::remove_file(other).unwrap();
    std::fs::remove_file(recent).unwrap();
    for c in ["Pasted", "Pinned", "Copied", "Saved"] {
        std::fs::remove_dir(category_dir(&root, c).unwrap()).unwrap();
    }
    std::fs::remove_dir(root.join("FusionDesk Library")).unwrap();
    std::fs::remove_dir(root).unwrap();
}
