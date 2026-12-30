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
//! Flow: freeze screen -> drag selection -> *editing* phase with the
//! completion toolbar (贴图 P / 复制 C / 保存 S / 标注 reserved /
//! 取消 Esc, Enter = 贴图) -> execute the chosen action. A failed
//! copy/save keeps the overlay in the editing phase with a red error
//! strip under the toolbar, ready to retry. Annotation UI is not in
//! this round; the 标注 button is disabled with an explanatory
//! tooltip (see toolbar::ANNOTATE_TOOLTIP).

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
        let rect = super::virtual_screen_rect();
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
            let lines = GetDIBits(
                mem_dc,
                bmp,
                0,
                rect.height as u32,
                pixels.as_mut_ptr() as *mut core::ffi::c_void,
                &mut info,
                DIB_RGB_COLORS,
            );
            SelectObject(mem_dc, old);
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
    /// User motion setting + toolbar entrance / hover animations.
    /// Animations start only after the freeze + selection, so the
    /// capture path itself has zero animation delay.
    motion: crate::motion::MotionMode,
    toolbar_anim: crate::motion::Anim,
    hover_anim: crate::motion::Anim,
    hover_entering: bool,
}

/// Read `motion_mode` from features.json (same config core writes),
/// env `FUSIONDESK_MOTION` wins. Minimal scan: capture has no serde
/// dependency by design.
fn motion_mode() -> crate::motion::MotionMode {
    if let Ok(v) = std::env::var("FUSIONDESK_MOTION") {
        if let Some(m) = crate::motion::MotionMode::from_str(v.trim()) {
            return m;
        }
    }
    let path = std::env::var("FUSIONDESK_CONFIG").map(std::path::PathBuf::from).unwrap_or_else(|_| {
        let base = std::env::var("APPDATA").unwrap_or_else(|_| ".".into());
        std::path::Path::new(&base).join("FusionDesk").join("features.json")
    });
    if let Ok(text) = std::fs::read_to_string(path) {
        if let Some(at) = text.find("\"motion_mode\"") {
            let rest = &text[at..];
            for name in ["full", "reduced", "off"] {
                if rest[..rest.len().min(64)].contains(&format!("\"{name}\"")) {
                    return crate::motion::MotionMode::from_str(name).unwrap();
                }
            }
        }
    }
    crate::motion::MotionMode::Full
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl OverlayState {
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
        self.captured.frame.crop(self.to_local(rect))
    }
}

static OVERLAY: Mutex<Option<OverlayState>> = Mutex::new(None);

struct PinWindowState {
    image: FrameBuffer,
    pin: PinState,
    motion: crate::motion::MotionMode,
    entrance: crate::motion::Anim,
    /// Resting geometry the entrance scale animates around.
    rest_pos: FPoint,
    rest_size: (u32, u32),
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
        motion: motion_mode(),
        toolbar_anim: crate::motion::Anim::done(),
        hover_anim: crate::motion::Anim::done(),
        hover_entering: false,
    });
    let outcome = overlay::run(bounds);
    // Take the state out *before* opening any pin window: the crop is
    // copied out, then the frozen full-screen frame is dropped, so it
    // is never retained for the (unbounded) lifetime of a pin.
    let state = OVERLAY.lock().unwrap().take();
    let outcome = outcome?; // GetMessageW error etc.; state already freed
    match outcome {
        OverlayOutcome::Pin(rect) => {
            if let Some(state) = state {
                let crop = state.crop(rect);
                drop(state); // release the frozen frame before pinning
                if !crop.is_empty() {
                    pin_window::open(
                        crop,
                        FPoint {
                            x: rect.x as f32,
                            y: rect.y as f32,
                        },
                    )?;
                }
            }
            Ok(Some(rect))
        }
        OverlayOutcome::Completed | OverlayOutcome::Cancelled => Ok(None),
    }
}

/// The user's Pictures folder (known-folder path, so OneDrive
/// redirection is honored), falling back to `%USERPROFILE%\Pictures`.
fn pictures_dir() -> Result<std::path::PathBuf, String> {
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
pub fn save_to_pictures(frame: &FrameBuffer) -> Result<std::path::PathBuf, String> {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    if frame.is_empty() {
        return Err("保存失败：选区为空".into());
    }
    let dir = pictures_dir()?.join("FusionDesk");
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("保存失败：无法创建目录 {}（{e}）", dir.display()))?;
    let mut now: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut now) };
    let base = crate::toolbar::bmp_file_name(
        now.wYear,
        now.wMonth,
        now.wDay,
        now.wHour,
        now.wMinute,
        now.wSecond,
    );
    let stem = base.trim_end_matches(".bmp");
    let mut path = dir.join(&base);
    for n in 1..1000 {
        if !path.exists() {
            break;
        }
        path = dir.join(format!("{stem}_{n}.bmp"));
    }
    std::fs::write(&path, frame.to_bmp_bytes())
        .map_err(|e| format!("保存失败：无法写入 {}（{e}）", path.display()))?;
    Ok(path)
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
        SetTextColor, StretchDIBits, TextOutW, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS,
        DT_CENTER,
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
        GetMessageW, KillTimer, LoadCursorW, PostQuitMessage, RegisterClassW, SetForegroundWindow,
        SetLayeredWindowAttributes, SetTimer, ShowWindow, TranslateMessage, IDC_CROSS, LWA_ALPHA,
        MSG, SW_SHOW, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
        WM_PAINT, WM_RBUTTONDOWN, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_POPUP,
    };

    /// Animation frame timer; exists only while an animation runs.
    const ANIM_TIMER: usize = 1;
    unsafe fn arm_anim_timer(hwnd: HWND) {
        SetTimer(hwnd, ANIM_TIMER, 16, None);
    }

    /// Not exported by windows-sys 0.59; the documented value.
    const WM_MOUSELEAVE: u32 = 0x02A3;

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
            ToolbarAction::Pin => {
                let mut finish = false;
                if let Ok(mut guard) = OVERLAY.lock() {
                    if let Some(s) = guard.as_mut() {
                        if let Some(rect) = s.editor.selection().filter(|r| !r.is_empty()) {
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
                    save_to_pictures(&crop).map(Some)
                };
                match result {
                    Ok(saved_path) => {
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
                // Reserved slot, disabled until the annotation UI
                // lands; clicks/keys never produce this action.
            }
        }
    }

    extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            match msg {
                WM_LBUTTONDOWN => {
                    let p = cursor_screen();
                    let mut action = None;
                    let mut start_drag = false;
                    if let Ok(mut guard) = OVERLAY.lock() {
                        if let Some(s) = guard.as_mut() {
                            if s.editor.is_editing() {
                                let layout = s.editor.layout(s.local_bounds());
                                let local = to_local(p, s.captured.origin);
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
                                        if !on_bar {
                                            s.editor.restart_selecting();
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
                    } else if start_drag {
                        SetCapture(hwnd);
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                    0
                }
                WM_MOUSEMOVE => {
                    track_leave(hwnd);
                    let p = cursor_screen();
                    let mut repaint = false;
                    if let Ok(mut guard) = OVERLAY.lock() {
                        if let Some(s) = guard.as_mut() {
                            if s.selection.is_dragging() {
                                let bounds = Rect::new(
                                    s.captured.origin.x,
                                    s.captured.origin.y,
                                    s.captured.frame.width as i32,
                                    s.captured.frame.height as i32,
                                );
                                s.selection.mouse_move(p, bounds);
                                repaint = true;
                            } else if s.editor.is_editing() {
                                // Hover hit-test (incl. disabled 标注
                                // for its tooltip); repaint on change.
                                if let Some(layout) = s.editor.layout(s.local_bounds()) {
                                    let local = to_local(p, s.captured.origin);
                                    repaint = s.editor.update_hover(&layout, local);
                                    if repaint {
                                        s.hover_entering = s.editor.hover().is_some();
                                        s.hover_anim = crate::motion::Anim::new(
                                            super::now_ms(),
                                            crate::motion::MICRO_MS,
                                            s.motion,
                                        );
                                    }
                                }
                            }
                        }
                    }
                    if repaint {
                        arm_anim_timer(hwnd);
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                    0
                }
                WM_MOUSELEAVE => {
                    let mut repaint = false;
                    if let Ok(mut guard) = OVERLAY.lock() {
                        if let Some(s) = guard.as_mut() {
                            repaint = s.editor.clear_hover();
                            if repaint {
                                s.hover_entering = false;
                                s.hover_anim = crate::motion::Anim::new(
                                    super::now_ms(),
                                    crate::motion::MICRO_MS,
                                    s.motion,
                                );
                            }
                        }
                    }
                    if repaint {
                        arm_anim_timer(hwnd);
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                    0
                }
                WM_TIMER => {
                    let now = super::now_ms();
                    let running = OVERLAY
                        .lock()
                        .ok()
                        .and_then(|g| {
                            g.as_ref().map(|s| {
                                s.toolbar_anim.is_running(now)
                                    || s.hover_anim.is_running(now)
                            })
                        })
                        .unwrap_or(false);
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                    if !running {
                        KillTimer(hwnd, ANIM_TIMER);
                    }
                    0
                }
                WM_LBUTTONUP => {
                    let p = cursor_screen();
                    ReleaseCapture();
                    if let Ok(mut guard) = OVERLAY.lock() {
                        if let Some(s) = guard.as_mut() {
                            let bounds = Rect::new(
                                s.captured.origin.x,
                                s.captured.origin.y,
                                s.captured.frame.width as i32,
                                s.captured.frame.height as i32,
                            );
                            // Selection finished -> editing phase with
                            // toolbar. No immediate pin any more. A
                            // plain click (no area) stays selecting.
                            if let Some(rect) = s.selection.mouse_up(p, bounds) {
                                s.editor.begin_editing(rect);
                                s.toolbar_anim = crate::motion::Anim::new(
                                    super::now_ms(),
                                    crate::motion::STATE_MS,
                                    s.motion,
                                );
                            }
                        }
                    }
                    arm_anim_timer(hwnd);
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                    0
                }
                WM_RBUTTONDOWN => {
                    execute_action(hwnd, ToolbarAction::Cancel);
                    0
                }
                WM_KEYDOWN => {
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

    /// Draw the completion toolbar, error strip and tooltip from the
    /// pure-logic layout. Every GDI object created here is deleted.
    unsafe fn paint_toolbar(
        hdc: windows_sys::Win32::Graphics::Gdi::HDC,
        layout: &ToolbarLayout,
        hover: Option<ToolbarAction>,
        error: Option<&str>,
        tooltip: Option<&str>,
        alpha: f32,
        y_offset: i32,
        hover_blend: f32,
    ) {
        // Entrance fade-rise: shift the whole bar and blend its colors
        // toward the frozen frame's darkness (GDI has no per-fill
        // alpha); hover highlight cross-fades via color lerp.
        let shift = |r: Rect| Rect::new(r.x, r.y + y_offset, r.width, r.height);
        let fade = |c: u32| crate::motion::lerp_color(0x00101010, c, alpha);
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
        let bar_brush = CreateSolidBrush(fade(0x002B1B18)); // #181B2B-ish dark
        let bar_pen = CreatePen(PS_SOLID, 1, 0x004A4038);
        if !bar_brush.is_null() && !bar_pen.is_null() {
            let old_brush = SelectObject(hdc, bar_brush);
            let old_pen = SelectObject(hdc, bar_pen);
            let bar = shift(layout.bar);
            RoundRect(
                hdc,
                bar.x,
                bar.y,
                bar.right(),
                bar.bottom(),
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
                crate::motion::lerp_color(0x00453B33, 0x00F6823B, hover_blend)
            } else {
                0x00453B33
            };
            fill(hdc, shift(button.rect), fade(bg));
            SetTextColor(
                hdc,
                if button.enabled {
                    0x00FFFFFF
                } else {
                    0x008A8A8A // grayed caption (incl. reserved 标注)
                },
            );
            let label = wide(button.label());
            let mut rc = win_rect(shift(button.rect));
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
            fill(hdc, shift(layout.error_bar), fade(0x0014143C)); // dark red-brown bg
            SetTextColor(hdc, 0x005050FF); // bright red text (BGR)
            let text = wide(error);
            let mut rc = win_rect(Rect::new(
                layout.error_bar.x + 8,
                layout.error_bar.y + y_offset,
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
            fill(hdc, shift(layout.tooltip_bar), fade(0x002B1B18));
            SetTextColor(hdc, 0x00D8D8D8);
            let text = wide(tooltip);
            let mut rc = win_rect(Rect::new(
                layout.tooltip_bar.x + 8,
                layout.tooltip_bar.y + y_offset,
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

    unsafe fn paint(hwnd: HWND) {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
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
                    // Selection border (accent blue) + size label.
                    let pen = CreatePen(PS_SOLID, 2, 0x00F6823B); // BGR for #3B82F6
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
                    let label = wide(&rect.size_label());
                    SetBkMode(hdc, TRANSPARENT as i32);
                    SetTextColor(hdc, 0x00FFFFFF);
                    let bg = Rect::new(local.x, (local.y - 22).max(0), 140, 20);
                    fill(hdc, bg, 0x002B1B18);
                    TextOutW(
                        hdc,
                        local.x + 6,
                        (local.y - 20).max(2),
                        label.as_ptr(),
                        (label.len() - 1) as i32,
                    );
                }
                if let Some(layout) = s.editor.layout(s.local_bounds()) {
                    let now = super::now_ms();
                    let (alpha, y_off) =
                        crate::motion::toolbar_entrance(&s.toolbar_anim, now);
                    paint_toolbar(
                        hdc,
                        &layout,
                        s.editor.hover(),
                        s.editor.error(),
                        s.editor.active_tooltip(),
                        alpha,
                        y_off.round() as i32,
                        crate::motion::hover_blend(&s.hover_anim, now, s.hover_entering),
                    );
                }
            }
        }
        EndPaint(hwnd, &ps);
    }

    pub fn run(bounds: Rect) -> Result<OverlayOutcome, String> {
        unsafe {
            let hinstance = GetModuleHandleW(std::ptr::null());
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
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
                class_name.as_ptr(),
                class_name.as_ptr(),
                WS_POPUP,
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
            // A WS_EX_LAYERED window stays invisible until its layered
            // attributes are set; alpha 255 = fully opaque frozen frame.
            SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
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
mod pin_window {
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
        GetMessageW, KillTimer, MoveWindow, PostQuitMessage, RegisterClassW, SetForegroundWindow,
        SetLayeredWindowAttributes, SetTimer, ShowWindow, TranslateMessage, LWA_ALPHA, MSG,
        SW_SHOW, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
        WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONDOWN, WM_TIMER, WNDCLASSW, WS_EX_LAYERED,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };

    const ANIM_TIMER: usize = 1;

    fn now_ms() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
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
                WM_LBUTTONDOWN => {
                    let c = cursor();
                    let mut close = false;
                    if let Ok(mut pins) = PINS.lock() {
                        if let Some((_, s)) = pins.iter_mut().find(|(h, _)| *h == hwnd as isize) {
                            if s.pin.register_click(now_ms(), c) == PinAction::Close {
                                close = true;
                            } else {
                                s.entrance = crate::motion::Anim::done();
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
                // Right-click closes the pin (same as double-click/Esc).
                WM_RBUTTONDOWN => {
                    DestroyWindow(hwnd);
                    0
                }
                WM_KEYDOWN => {
                    if wparam == VK_ESCAPE as usize {
                        DestroyWindow(hwnd);
                    } else if wparam == VK_C as usize && GetKeyState(VK_CONTROL as i32) < 0 {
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
                                s.pin.drag_to(c);
                                pos = Some((s.pin.pos, s.pin.display_size()));
                            }
                        }
                        if let Some((p, (w, h))) = pos {
                            MoveWindow(hwnd, p.x as i32, p.y as i32, w as i32, h as i32, 1);
                        }
                    }
                    0
                }
                WM_LBUTTONUP => {
                    ReleaseCapture();
                    if let Ok(mut pins) = PINS.lock() {
                        if let Some((_, s)) = pins.iter_mut().find(|(h, _)| *h == hwnd as isize) {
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
                            s.entrance = crate::motion::Anim::done();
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
                        MoveWindow(hwnd, p.x as i32, p.y as i32, w as i32, h as i32, 1);
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                    if let Some(a) = alpha {
                        SetLayeredWindowAttributes(hwnd, 0, a, LWA_ALPHA);
                    }
                    0
                }
                WM_TIMER => {
                    // Entrance: fade + scale 0.96 -> 1 around center,
                    // then restore resting geometry/opacity exactly.
                    let now = super::now_ms();
                    let mut geom = None;
                    let mut alpha = 255u8;
                    let mut running = false;
                    if let Ok(pins) = PINS.lock() {
                        if let Some((_, s)) = pins.iter().find(|(h, _)| *h == hwnd as isize) {
                            running = s.entrance.is_running(now);
                            let (a, scale) =
                                crate::motion::pin_entrance(&s.entrance, now, s.motion);
                            alpha = (a * s.pin.opacity * 255.0) as u8;
                            let (rw, rh) = (s.rest_size.0 as f32, s.rest_size.1 as f32);
                            let (w, h) = (rw * scale, rh * scale);
                            geom = Some((
                                (s.rest_pos.x + (rw - w) / 2.0) as i32,
                                (s.rest_pos.y + (rh - h) / 2.0) as i32,
                                w.max(1.0) as i32,
                                h.max(1.0) as i32,
                            ));
                        }
                    }
                    if let Some((x, y, w, h)) = geom {
                        MoveWindow(hwnd, x, y, w, h, 1);
                    }
                    SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                    if !running {
                        KillTimer(hwnd, ANIM_TIMER);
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
                            StretchDIBits(
                                hdc,
                                0,
                                0,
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
                pos.x as i32,
                pos.y as i32,
                w as i32,
                h as i32,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinstance,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                return Err("pin CreateWindowExW failed".into());
            }
            let motion = super::motion_mode();
            let entrance =
                crate::motion::Anim::new(super::now_ms(), crate::motion::STATE_MS, motion);
            let (alpha0, _) = crate::motion::pin_entrance(&entrance, super::now_ms(), motion);
            SetLayeredWindowAttributes(hwnd, 0, (alpha0 * 255.0) as u8, LWA_ALPHA);
            PINS.lock().unwrap().push((
                hwnd as isize,
                PinWindowState {
                    image,
                    pin,
                    motion,
                    entrance,
                    rest_pos: pos,
                    rest_size: (w, h),
                },
            ));
            ShowWindow(hwnd, SW_SHOW);
            if entrance.is_running(super::now_ms()) {
                SetTimer(hwnd, ANIM_TIMER, 16, None);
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

/// Copy a frame to the clipboard as CF_DIB.
///
/// Ordering matters: the global block is allocated and filled
/// *before* the clipboard is opened/emptied, so a failure along the
/// way never destroys the user's previous clipboard contents. On
/// success the system owns the block; on any failure it is freed.
pub fn copy_to_clipboard(frame: &FrameBuffer) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE,
    };
    const CF_DIB: u32 = 8;
    if frame.is_empty() {
        return Err("复制失败：选区为空".into());
    }
    let bmp = frame.to_bmp_bytes();
    if bmp.len() < 14 {
        return Err("复制失败：空图像".into());
    }
    let dib = &bmp[14..]; // strip BITMAPFILEHEADER
    unsafe {
        // 1. Allocate + fill first; clipboard untouched until ready.
        let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, dib.len());
        if hmem.is_null() {
            return Err("复制失败：GlobalAlloc 失败".into());
        }
        let ptr = GlobalLock(hmem) as *mut u8;
        if ptr.is_null() {
            GlobalFree(hmem);
            return Err("复制失败：GlobalLock 失败".into());
        }
        std::ptr::copy_nonoverlapping(dib.as_ptr(), ptr, dib.len());
        GlobalUnlock(hmem);
        // 2. Only now open and empty the clipboard.
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            GlobalFree(hmem);
            return Err("复制失败：OpenClipboard 失败（剪贴板被占用？）".into());
        }
        if EmptyClipboard() == 0 {
            CloseClipboard();
            GlobalFree(hmem);
            return Err("复制失败：EmptyClipboard 失败".into());
        }
        // 3. Hand ownership to the system; free only on failure.
        let ok = SetClipboardData(CF_DIB, hmem as HANDLE);
        CloseClipboard();
        if ok.is_null() {
            GlobalFree(hmem);
            return Err("复制失败：SetClipboardData 失败".into());
        }
    }
    Ok(())
}

/// Draw text into a frame with a real system font (Microsoft YaHei UI,
/// CJK-capable) via GDI: render into a 32-bit DIB section pre-filled
/// with the frame pixels, DrawTextW with ellipsis, read pixels back.
/// Font size binary-searches down until the text fits the rect width.
pub fn draw_text_system_font(
    frame: &mut FrameBuffer,
    rect: Rect,
    text: &str,
    color: crate::annotate::Color,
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
        let face = wide("Microsoft YaHei UI");
        // Largest size <= rect height whose extent fits rect width.
        let mut chosen = 8i32;
        let mut lo = 8i32;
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
            if size.cx <= rect.width {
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
                DT_LEFT | DT_SINGLELINE | DT_VCENTER,
            );
            SelectObject(dc, old_font);
            DeleteObject(font);
        }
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
