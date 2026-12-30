//! Win32 adapters for image clipboard reads and live DWM previews.
use crate::{Color, FPoint, FrameBuffer, Rect};
use std::ptr::{null, null_mut};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM},
    Graphics::Dwm::*,
    System::{DataExchange::*, LibraryLoader::GetModuleHandleW, Memory::*},
    UI::WindowsAndMessaging::*,
};

pub fn decode_dib(dib: &[u8]) -> Result<FrameBuffer, String> {
    if dib.len() < 40 {
        return Err("Incomplete DIB".into());
    }
    let word = |i| u32::from_le_bytes(dib[i..i + 4].try_into().unwrap());
    let header = word(0) as usize;
    let compression = word(16);
    let bpp = u16::from_le_bytes([dib[14], dib[15]]);
    if !matches!(header, 40 | 52 | 56 | 108 | 124)
        || header > dib.len()
        || !matches!(bpp, 24 | 32)
        || dib[12..14] != [1, 0]
        || !matches!(compression, 0 | 3)
        || word(32) != 0
    {
        return Err("Unsupported clipboard bitmap layout".into());
    }
    let mut offset = header;
    if compression == 3 {
        if bpp != 32 || dib.len() < 52 || [word(40), word(44), word(48)] != [0xff0000, 0xff00, 0xff]
        {
            return Err("Unsupported DIB color masks".into());
        }
        offset = offset.max(52);
    }
    let mut bmp = vec![0u8; 14];
    bmp[..2].copy_from_slice(b"BM");
    bmp[10..14].copy_from_slice(&((14 + offset) as u32).to_le_bytes());
    bmp.extend_from_slice(dib);
    bmp[30..34].fill(0);
    crate::image::frame_from_bmp(&bmp)
}

struct Clipboard;
impl Drop for Clipboard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}
pub fn clipboard_frame(allow_text: bool) -> Result<FrameBuffer, String> {
    let (format, bytes) = unsafe {
        let mut opened = false;
        for delay in [5, 10, 20, 40, 80] {
            if OpenClipboard(null_mut()) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(delay));
        }
        if !opened {
            return Err("Clipboard is busy".into());
        }
        let _guard = Clipboard;
        let format = [8, 17, 13]
            .into_iter()
            .find(|&n| (n != 13 || allow_text) && IsClipboardFormatAvailable(n) != 0)
            .ok_or("Copy an image to the clipboard first")?;
        let h = GetClipboardData(format);
        if h.is_null() {
            return Err("No clipboard data".into());
        }
        let size = GlobalSize(h);
        if size == 0 || size > if format == 13 { 65536 } else { 96 << 20 } {
            return Err("Invalid clipboard size".into());
        }
        let p = GlobalLock(h);
        if p.is_null() {
            return Err("Cannot read clipboard".into());
        }
        let data = std::slice::from_raw_parts(p.cast::<u8>(), size).to_vec();
        GlobalUnlock(h);
        (format, data)
    };
    if format != 13 {
        return decode_dib(&bytes);
    }
    let data: Vec<_> = bytes
        .chunks_exact(2)
        .map(|b| u16::from_le_bytes([b[0], b[1]]))
        .take_while(|&u| u != 0)
        .collect();
    let text = String::from_utf16_lossy(&data);
    if text.trim().is_empty() || text.chars().count() > 512 {
        return Err("Pin requires 1–512 characters".into());
    }
    let rows: Vec<String> = text
        .lines()
        .flat_map(|s| {
            let chars = s.chars().collect::<Vec<_>>();
            chars
                .chunks(32)
                .map(|c| c.iter().collect::<String>())
                .collect::<Vec<_>>()
        })
        .collect();
    if rows.len() > 32 {
        return Err("Pin text too long".into());
    }
    let width = rows
        .iter()
        .map(|s| s.chars().count())
        .max()
        .unwrap_or(1)
        .max(5) as i32
        * 25
        + 32;
    let mut frame = FrameBuffer::new(width as _, 32 + rows.len() as u32 * 32);
    frame.fill([218, 246, 255, 255]);
    for (i, line) in rows.iter().enumerate() {
        super::windows::draw_text_system_font(
            &mut frame,
            Rect::new(16, 16 + i as i32 * 32, width - 32, 30),
            line,
            Color::BLACK,
        )?;
    }
    Ok(frame)
}

pub fn pin(frame: FrameBuffer) -> Result<(), String> {
    let mut cursor = unsafe { std::mem::zeroed() };
    unsafe {
        GetCursorPos(&mut cursor);
    }
    super::windows::pin_window::open(
        frame,
        FPoint {
            x: cursor.x as f32,
            y: cursor.y as f32,
        },
    )
}

extern "system" fn preview_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_LBUTTONDOWN => {
                SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION as usize, 0);
                0
            }
            WM_RBUTTONDOWN | WM_CLOSE => {
                DestroyWindow(hwnd);
                0
            }
            WM_KEYDOWN if wp == 27 => {
                DestroyWindow(hwnd);
                0
            }
            WM_TIMER => {
                if IsWindow(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as HWND) == 0 {
                    DestroyWindow(hwnd);
                }
                0
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

pub fn live_preview(source: isize) -> Result<(), String> {
    unsafe {
        let src = source as HWND;
        if src.is_null()
            || IsWindowVisible(src) == 0
            || src == GetDesktopWindow()
            || src == GetShellWindow()
        {
            return Err("Select a visible application window".into());
        }
        let class: Vec<_> = "FusionDeskLive\0".encode_utf16().collect();
        let module = GetModuleHandleW(null());
        let wc = WNDCLASSW {
            style: CS_DROPSHADOW,
            lpfnWndProc: Some(preview_proc),
            hInstance: module,
            lpszClassName: class.as_ptr(),
            hCursor: LoadCursorW(null_mut(), IDC_SIZEALL),
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);
        let win = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class.as_ptr(),
            class.as_ptr(),
            WS_POPUP | WS_BORDER,
            32,
            32,
            320,
            180,
            null_mut(),
            null_mut(),
            module,
            null(),
        );
        if win.is_null() {
            return Err("Preview window unavailable".into());
        }
        SetWindowLongPtrW(win, GWLP_USERDATA, source);
        let mut thumb = 0;
        if DwmRegisterThumbnail(win, src, &mut thumb) < 0 {
            DestroyWindow(win);
            return Err("DWM preview unavailable".into());
        }
        let result = (|| {
            let mut size: SIZE = std::mem::zeroed();
            if DwmQueryThumbnailSourceSize(thumb, &mut size) < 0 || size.cx <= 0 || size.cy <= 0 {
                return Err("Invalid source size".into());
            }
            let scale = (480.0 / size.cx as f64)
                .min(320.0 / size.cy as f64)
                .min(1.0);
            let (w, h) = (
                (size.cx as f64 * scale).round() as i32,
                (size.cy as f64 * scale).round() as i32,
            );
            SetWindowPos(win, HWND_TOPMOST, 32, 32, w + 2, h + 2, SWP_NOACTIVATE);
            let props = DWM_THUMBNAIL_PROPERTIES {
                dwFlags: DWM_TNP_VISIBLE | DWM_TNP_RECTDESTINATION,
                rcDestination: RECT {
                    left: 0,
                    top: 0,
                    right: w,
                    bottom: h,
                },
                fVisible: 1,
                ..std::mem::zeroed()
            };
            if DwmUpdateThumbnailProperties(thumb, &props) < 0 {
                return Err("Cannot display preview".into());
            }
            SetTimer(win, 1, 1000, None);
            ShowWindow(win, SW_SHOWNOACTIVATE);
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            Ok(())
        })();
        DwmUnregisterThumbnail(thumb);
        if IsWindow(win) != 0 {
            DestroyWindow(win);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dib_roundtrip_and_invalid_headers() {
        let mut img = FrameBuffer::new(3, 2);
        img.set_pixel(1, 1, [2, 4, 9, 255]);
        let data = img.to_bmp_bytes();
        assert_eq!(decode_dib(&data[14..]).unwrap(), img);
        assert!(decode_dib(&data[14..55]).is_err());
        assert!(decode_dib(&[255; 64]).is_err());
    }
}

struct Allocation(windows_sys::Win32::Foundation::HGLOBAL);
impl Drop for Allocation {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                windows_sys::Win32::Foundation::GlobalFree(self.0);
            }
        }
    }
}
struct Owner(HWND);
impl Drop for Owner {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

/// Stage every allocation before touching clipboard contents. An expected
/// sequence is checked while holding the clipboard, closing the restore race.
pub fn publish<'a>(
    formats: impl IntoIterator<Item = (u32, &'a [u8])>,
    expected: Option<u32>,
) -> Result<(), String> {
    publish_after_read(formats, expected, || Ok(()))
}
/// Read a delayed-rendered selection and restore the previous clipboard
/// in one critical section. CloseClipboard can advance the sequence number.
pub fn publish_after_read<'a, T>(
    formats: impl IntoIterator<Item = (u32, &'a [u8])>,
    expected: Option<u32>,
    read: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    unsafe {
        let mut allocations = Vec::new();
        for (format, data) in formats {
            if format == 0 || (data.is_empty() && format < 0xc000) {
                return Err("Invalid clipboard format or data".into());
            }
            let block = Allocation(GlobalAlloc(GMEM_MOVEABLE, data.len()));
            if block.0.is_null() {
                return Err("Clipboard allocation failed".into());
            }
            if data.is_empty() {
                allocations.push((format, block));
                continue;
            }
            let p = GlobalLock(block.0);
            if p.is_null() {
                return Err("Cannot lock clipboard allocation".into());
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), p.cast(), data.len());
            GlobalUnlock(block.0);
            allocations.push((format, block));
        }
        let class: Vec<_> = "STATIC\0".encode_utf16().collect();
        let owner = Owner(CreateWindowExW(
            0,
            class.as_ptr(),
            null(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            null_mut(),
            GetModuleHandleW(null()),
            null(),
        ));
        if owner.0.is_null() {
            return Err("Cannot create clipboard owner".into());
        }
        let mut opened = false;
        for delay in [5, 10, 20, 40, 80] {
            if OpenClipboard(owner.0) != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(delay));
        }
        if !opened {
            return Err("Clipboard is busy".into());
        }
        let _guard = Clipboard;
        if expected.is_some_and(|seq| seq != GetClipboardSequenceNumber()) {
            return Err("Clipboard changed, restore skipped".into());
        }
        let value = read()?;
        if EmptyClipboard() == 0 {
            return Err("Cannot clear clipboard".into());
        }
        let mut failed = Vec::new();
        for (format, mut mem) in allocations {
            if SetClipboardData(format, mem.0).is_null() {
                failed.push(format)
            } else {
                mem.0 = null_mut();
            }
        }
        if !failed.is_empty() {
            return Err(format!("Failed clipboard formats: {failed:?}"));
        }
        Ok(value)
    }
}

pub fn copy_text(text: &str) -> Result<(), String> {
    if text.contains('\0') {
        return Err("Embedded NUL in clipboard text".into());
    }
    let bytes = text
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect::<Vec<_>>();
    publish([(13, bytes.as_slice())], None)
}

fn png_bytes(frame: &FrameBuffer) -> Result<Vec<u8>, String> {
    if frame.is_empty() {
        return Err("Empty image".into());
    }
    let mut data = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut data, frame.width, frame.height);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        let mut writer = enc.write_header().map_err(|e| e.to_string())?;
        let mut stream = writer.stream_writer().map_err(|e| e.to_string())?;
        let mut row = Vec::with_capacity(frame.width as usize * 3);
        use std::io::Write;
        for bytes in frame
            .pixels
            .chunks_exact(frame.stride)
            .take(frame.height as usize)
        {
            row.clear();
            for px in bytes.chunks_exact(4).take(frame.width as usize) {
                row.extend_from_slice(&[px[2], px[1], px[0]]);
            }
            stream.write_all(&row).map_err(|e| e.to_string())?;
        }
        stream.finish().map_err(|e| e.to_string())?;
    }
    Ok(data)
}

pub fn copy_image(frame: &FrameBuffer) -> Result<(), String> {
    let png = png_bytes(frame)?;
    let bmp = frame.to_bmp_bytes_24();
    let name: Vec<_> = "PNG\0".encode_utf16().collect();
    let fmt = unsafe { RegisterClipboardFormatW(name.as_ptr()) };
    publish([(fmt, png.as_slice()), (8, &bmp[14..])], None)
}

#[cfg(test)]
mod png_tests {
    #[test]
    fn png_keeps_rgb_and_ignores_padding() {
        let frame =
            crate::FrameBuffer::from_pixels(1, 1, 8, vec![3, 2, 1, 0, 99, 99, 99, 99]).unwrap();
        let bytes = super::png_bytes(&frame).unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(bytes))
            .read_info()
            .unwrap();
        let mut rgb = [0; 3];
        reader.next_frame(&mut rgb).unwrap();
        assert_eq!(rgb, [1, 2, 3]);
    }
}

pub(crate) fn snap_window(overlay: isize, point: crate::Point, element: bool) -> Option<Rect> {
    struct Search {
        element: bool,
        overlay: isize,
        point: crate::Point,
        found: Option<Rect>,
    }
    extern "system" fn visit(hwnd: HWND, data: LPARAM) -> i32 {
        unsafe {
            let query = &mut *(data as *mut Search);
            if hwnd as isize == query.overlay
                || IsWindowVisible(hwnd) == 0
                || IsIconic(hwnd) != 0
                || hwnd == GetDesktopWindow()
                || hwnd == GetShellWindow()
            {
                return 1;
            }
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == std::process::id() {
                return 1;
            }
            let mut hidden = 0u32;
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED as u32,
                (&mut hidden as *mut u32).cast(),
                4,
            ) >= 0
                && hidden != 0
            {
                return 1;
            }
            let mut edge: RECT = std::mem::zeroed();
            if DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS as u32,
                (&mut edge as *mut RECT).cast(),
                std::mem::size_of::<RECT>() as u32,
            ) < 0
                && GetWindowRect(hwnd, &mut edge) == 0
            {
                return 1;
            }
            let r = Rect::new(
                edge.left,
                edge.top,
                edge.right - edge.left,
                edge.bottom - edge.top,
            );
            if r.contains(query.point) {
                let mut r = r;
                if query.element {
                    use windows_sys::Win32::UI::WindowsAndMessaging::*;
                    let mut parent = hwnd;
                    for _ in 0..32 {
                        let mut p = windows_sys::Win32::Foundation::POINT {
                            x: query.point.x,
                            y: query.point.y,
                        };
                        if windows_sys::Win32::Graphics::Gdi::ScreenToClient(parent, &mut p) == 0 {
                            break;
                        }
                        let child = ChildWindowFromPointEx(
                            parent,
                            p,
                            CWP_SKIPINVISIBLE | CWP_SKIPTRANSPARENT,
                        );
                        if child.is_null()
                            || child == parent
                            || GetWindowRect(child, &mut edge) == 0
                        {
                            break;
                        }
                        let Some(inner) = r.intersect(Rect::new(
                            edge.left,
                            edge.top,
                            edge.right - edge.left,
                            edge.bottom - edge.top,
                        )) else {
                            break;
                        };
                        r = inner;
                        parent = child;
                    }
                }
                query.found = Some(r);
                return 0;
            }
            1
        }
    }
    let mut query = Search {
        element,
        overlay,
        point,
        found: None,
    };
    unsafe {
        EnumWindows(Some(visit), (&mut query as *mut Search) as isize);
    }
    query.found
}
