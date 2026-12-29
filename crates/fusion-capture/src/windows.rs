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
//! selection/pin/annotate; it contains no geometry of its own.

use crate::image::FrameBuffer;
use crate::pin::{PinAction, PinState};
use crate::selection::{FPoint, MouseButton, Point, Rect, SelectionState};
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
        Ok(frame) => Ok(frame),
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

/// Shared state for the overlay/pin window procedures (single UI thread).
struct OverlayState {
    captured: CapturedFrame,
    selection: SelectionState,
    done: Option<Option<Rect>>, // Some(None)=cancelled, Some(Some(r))=selected (screen coords)
}

static OVERLAY: Mutex<Option<OverlayState>> = Mutex::new(None);

struct PinWindowState {
    image: FrameBuffer,
    pin: PinState,
}

static PINS: Mutex<Vec<(isize, PinWindowState)>> = Mutex::new(Vec::new());

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Full capture flow: freeze screen -> overlay selection -> pin the crop.
/// Returns the selected rect in screen coordinates, None if cancelled.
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
        done: None,
    });
    let selected = match overlay::run(bounds) {
        Ok(v) => v,
        Err(e) => {
            *OVERLAY.lock().unwrap() = None; // never retain the frozen frame
            return Err(e);
        }
    };
    if let Some(rect) = selected {
        // Crop relative to the frozen frame and pin it.
        let guard = OVERLAY.lock().unwrap();
        if let Some(state) = guard.as_ref() {
            let local = Rect {
                x: rect.x - state.captured.origin.x,
                y: rect.y - state.captured.origin.y,
                width: rect.width,
                height: rect.height,
            };
            let crop = state.captured.frame.crop(local);
            drop(guard);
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
    }
    *OVERLAY.lock().unwrap() = None; // free the frozen full-screen frame
    Ok(selected)
}

mod overlay {
    use super::{wide, MouseButton, Point, Rect, OVERLAY};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        BeginPaint, CreatePen, CreateSolidBrush, DeleteObject, EndPaint, FillRect, InvalidateRect,
        LineTo, MoveToEx, SelectObject, SetBkMode, SetTextColor, StretchDIBits, TextOutW,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, PAINTSTRUCT, PS_SOLID, SRCCOPY,
        TRANSPARENT,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        ReleaseCapture, SetCapture, VK_ESCAPE, VK_RETURN,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
        GetMessageW, LoadCursorW, PostQuitMessage, RegisterClassW, ShowWindow, TranslateMessage,
        IDC_CROSS, MSG, SW_SHOW, WM_DESTROY, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
        WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONDOWN, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_POPUP,
    };

    fn cursor_screen() -> Point {
        let mut pt: POINT = unsafe { std::mem::zeroed() };
        unsafe { GetCursorPos(&mut pt) };
        Point { x: pt.x, y: pt.y }
    }

    extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            match msg {
                WM_LBUTTONDOWN => {
                    let p = cursor_screen();
                    if let Ok(mut guard) = OVERLAY.lock() {
                        if let Some(s) = guard.as_mut() {
                            let bounds = Rect {
                                x: s.captured.origin.x,
                                y: s.captured.origin.y,
                                width: s.captured.frame.width as i32,
                                height: s.captured.frame.height as i32,
                            };
                            s.selection.mouse_down(p, MouseButton::Left, bounds);
                        }
                    }
                    SetCapture(hwnd);
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                    0
                }
                WM_MOUSEMOVE => {
                    let p = cursor_screen();
                    if let Ok(mut guard) = OVERLAY.lock() {
                        if let Some(s) = guard.as_mut() {
                            if s.selection.is_dragging() {
                                let bounds = Rect {
                                    x: s.captured.origin.x,
                                    y: s.captured.origin.y,
                                    width: s.captured.frame.width as i32,
                                    height: s.captured.frame.height as i32,
                                };
                                s.selection.mouse_move(p, bounds);
                            }
                        }
                    }
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                    0
                }
                WM_LBUTTONUP => {
                    let p = cursor_screen();
                    ReleaseCapture();
                    let mut finished = false;
                    if let Ok(mut guard) = OVERLAY.lock() {
                        if let Some(s) = guard.as_mut() {
                            let bounds = Rect {
                                x: s.captured.origin.x,
                                y: s.captured.origin.y,
                                width: s.captured.frame.width as i32,
                                height: s.captured.frame.height as i32,
                            };
                            if let Some(rect) = s.selection.mouse_up(p, bounds) {
                                s.done = Some(Some(rect));
                                finished = true;
                            }
                        }
                    }
                    if finished {
                        DestroyWindow(hwnd);
                    } else {
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                    0
                }
                WM_RBUTTONDOWN => {
                    if let Ok(mut guard) = OVERLAY.lock() {
                        if let Some(s) = guard.as_mut() {
                            s.selection.cancel();
                            s.done = Some(None);
                        }
                    }
                    DestroyWindow(hwnd);
                    0
                }
                WM_KEYDOWN => {
                    if wparam == VK_ESCAPE as usize {
                        if let Ok(mut guard) = OVERLAY.lock() {
                            if let Some(s) = guard.as_mut() {
                                s.selection.key_escape();
                                s.done = Some(None);
                            }
                        }
                        DestroyWindow(hwnd);
                    } else if wparam == VK_RETURN as usize {
                        let mut finished = false;
                        if let Ok(mut guard) = OVERLAY.lock() {
                            if let Some(s) = guard.as_mut() {
                                if let Some(rect) = s.selection.rect() {
                                    s.done = Some(Some(rect));
                                    finished = true;
                                }
                            }
                        }
                        if finished {
                            DestroyWindow(hwnd);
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
                if let Some(rect) = s.selection.rect() {
                    let lx = rect.x - s.captured.origin.x;
                    let ly = rect.y - s.captured.origin.y;
                    // Selection border (accent blue) + size label.
                    let pen = CreatePen(PS_SOLID, 2, 0x00F6823B); // BGR for #3B82F6
                    let old_pen = SelectObject(hdc, pen);
                    let brush = CreateSolidBrush(0x00F6823B);
                    let _ = brush;
                    MoveToEx(hdc, lx, ly, std::ptr::null_mut());
                    LineTo(hdc, lx + rect.width, ly);
                    LineTo(hdc, lx + rect.width, ly + rect.height);
                    LineTo(hdc, lx, ly + rect.height);
                    LineTo(hdc, lx, ly);
                    SelectObject(hdc, old_pen);
                    DeleteObject(pen);
                    let label = wide(&rect.size_label());
                    SetBkMode(hdc, TRANSPARENT as i32);
                    SetTextColor(hdc, 0x00FFFFFF);
                    let bg = windows_sys::Win32::Foundation::RECT {
                        left: lx,
                        top: (ly - 22).max(0),
                        right: lx + 140,
                        bottom: (ly - 22).max(0) + 20,
                    };
                    let bg_brush = CreateSolidBrush(0x002B1B18);
                    FillRect(hdc, &bg, bg_brush);
                    DeleteObject(bg_brush);
                    TextOutW(
                        hdc,
                        lx + 6,
                        (ly - 20).max(2),
                        label.as_ptr(),
                        (label.len() - 1) as i32,
                    );
                }
            }
        }
        EndPaint(hwnd, &ps);
    }

    pub fn run(bounds: Rect) -> Result<Option<Rect>, String> {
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
            ShowWindow(hwnd, SW_SHOW);
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        let guard = OVERLAY.lock().unwrap();
        Ok(guard.as_ref().and_then(|s| s.done).flatten())
    }
}

mod pin_window {
    use super::{wide, FPoint, PinAction, PinState, PinWindowState, PINS};
    use crate::image::FrameBuffer;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        BeginPaint, EndPaint, InvalidateRect, StretchDIBits, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        DIB_RGB_COLORS, PAINTSTRUCT, SRCCOPY,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetCursorPos,
        GetMessageW, MoveWindow, PostQuitMessage, RegisterClassW, SetLayeredWindowAttributes,
        ShowWindow, TranslateMessage, LWA_ALPHA, MSG, SW_SHOW, WM_DESTROY, WM_LBUTTONDOWN,
        WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WNDCLASSW, WS_EX_LAYERED,
        WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };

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
                                s.pin.begin_drag(c);
                            }
                        }
                    }
                    if close {
                        DestroyWindow(hwnd);
                    } else {
                        SetCapture(hwnd);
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
                    let delta = ((wparam >> 16) as i16) as i32;
                    let c = cursor();
                    let mut geom = None;
                    let mut alpha = None;
                    if let Ok(mut pins) = PINS.lock() {
                        if let Some((_, s)) = pins.iter_mut().find(|(h, _)| *h == hwnd as isize) {
                            if wparam & 0x0008 != 0 {
                                // MK_CONTROL: opacity
                                s.pin.adjust_opacity(if delta > 0 { 0.05 } else { -0.05 });
                                alpha = Some((s.pin.opacity * 255.0) as u8);
                            } else {
                                s.pin.on_wheel(c, delta as f32);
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
            SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
            PINS.lock()
                .unwrap()
                .push((hwnd as isize, PinWindowState { image, pin }));
            ShowWindow(hwnd, SW_SHOW);
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        Ok(())
    }
}

/// Copy a frame to the clipboard as CF_DIB.
pub fn copy_to_clipboard(frame: &FrameBuffer) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{HANDLE, HGLOBAL};
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE,
    };
    const CF_DIB: u32 = 8;
    let bmp = frame.to_bmp_bytes();
    if bmp.len() < 14 {
        return Err("empty frame".into());
    }
    let dib = &bmp[14..]; // strip BITMAPFILEHEADER
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return Err("OpenClipboard failed".into());
        }
        EmptyClipboard();
        let hmem: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, dib.len());
        if hmem.is_null() {
            CloseClipboard();
            return Err("GlobalAlloc failed".into());
        }
        let ptr = GlobalLock(hmem) as *mut u8;
        std::ptr::copy_nonoverlapping(dib.as_ptr(), ptr, dib.len());
        GlobalUnlock(hmem);
        let ok = SetClipboardData(CF_DIB, hmem as HANDLE);
        CloseClipboard();
        if ok.is_null() {
            return Err("SetClipboardData failed".into());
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
        let dst = std::slice::from_raw_parts_mut(bits as *mut u8, frame.width as usize * frame.height as usize * 4);
        for y in 0..frame.height as usize {
            let src = &frame.pixels[y * frame.stride..y * frame.stride + frame.width as usize * 4];
            dst[y * frame.width as usize * 4..(y + 1) * frame.width as usize * 4].copy_from_slice(src);
        }
        let old_bmp = SelectObject(dc, dib);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, (color.r as u32) | ((color.g as u32) << 8) | ((color.b as u32) << 16));
        let wide_text = wide(text);
        let face = wide("Microsoft YaHei UI");
        // Largest size <= rect height whose extent fits rect width.
        let mut chosen = 8i32;
        let mut lo = 8i32;
        let mut hi = rect.height.max(8);
        while lo <= hi {
            let mid = (lo + hi) / 2;
            let font = CreateFontW(-mid, 0, 0, 0, FW_NORMAL as i32, 0, 0, 0,
                DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32, CLIP_DEFAULT_PRECIS as u32,
                CLEARTYPE_QUALITY as u32, (DEFAULT_PITCH | FF_DONTCARE) as u32, face.as_ptr());
            if font.is_null() {
                break;
            }
            let old_font = SelectObject(dc, font);
            let mut size: SIZE = std::mem::zeroed();
            GetTextExtentPoint32W(dc, wide_text.as_ptr(), (wide_text.len() - 1) as i32, &mut size);
            SelectObject(dc, old_font);
            DeleteObject(font);
            if size.cx <= rect.width {
                chosen = mid;
                lo = mid + 1;
            } else {
                hi = mid - 1;
            }
        }
        let font = CreateFontW(-chosen, 0, 0, 0, FW_NORMAL as i32, 0, 0, 0,
            DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32, CLIP_DEFAULT_PRECIS as u32,
            CLEARTYPE_QUALITY as u32, (DEFAULT_PITCH | FF_DONTCARE) as u32, face.as_ptr());
        if !font.is_null() {
            let old_font = SelectObject(dc, font);
            let mut rc = RECT { left: rect.x, top: rect.y, right: rect.x + rect.width, bottom: rect.y + rect.height };
            DrawTextW(dc, wide_text.as_ptr(), (wide_text.len() - 1) as i32, &mut rc,
                DT_LEFT | DT_SINGLELINE | DT_VCENTER);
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
