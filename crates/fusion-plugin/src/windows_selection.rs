//! Windows clipboard backend for selection capture.
//!
//! Multi-format snapshot: enumerate every clipboard format and copy its
//! raw bytes (skipping handle-based formats that cannot be duplicated
//! safely: CF_BITMAP, CF_METAFILEPICT, CF_ENHMETAFILE, CF_PALETTE,
//! CF_OWNERDISPLAY, CF_DSP*). Restore replays the bytes.
//!
//! NOTE: compiled in CI, runtime behaviour pending Gui's Windows machine.

#![cfg(windows)]

use crate::selection::{ClipboardBackend, ClipboardSnapshot};
use windows_sys::Win32::Foundation::{CloseHandle, HGLOBAL, HWND};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, CountClipboardFormats, EnumClipboardFormats, GetClipboardData,
    GetClipboardSequenceNumber, OpenClipboard,
};
use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, VK_C,
    VK_CONTROL, VK_MENU, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

const CF_UNICODETEXT: u32 = 13;
/// Formats whose handles cannot be byte-copied safely.
const SKIP_FORMATS: &[u32] = &[2, 3, 9, 14, 0x80, 0x81, 0x82, 0x83, 0x8E];

struct ClipboardGuard;
impl ClipboardGuard {
    fn open() -> Result<Self, String> {
        // Clipboard may be briefly held by another app; retry a few times.
        for _ in 0..10 {
            if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
                return Ok(Self);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        Err("OpenClipboard failed (held by another app)".into())
    }
}
impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe { CloseClipboard() };
    }
}

fn read_format_bytes(format: u32) -> Option<Vec<u8>> {
    // Registered clipboard markers can legally be zero-length HGLOBALs.
    // Do not mistake an invalid or non-memory handle for such a marker.
    unsafe {
        let h = GetClipboardData(format);
        if format >= 0xc000
            && !h.is_null()
            && GlobalSize(h) == 0
            && windows_sys::Win32::System::Memory::GlobalFlags(h) != 0x8000
        {
            return Some(Vec::new());
        }
    }
    read_bounded(format, 64 * 1024 * 1024)
}
fn read_bounded(format: u32, limit: usize) -> Option<Vec<u8>> {
    unsafe {
        let handle = GetClipboardData(format);
        if handle.is_null() {
            return None;
        }
        let size = GlobalSize(handle as HGLOBAL);
        if size == 0 || size > limit {
            return None;
        }
        let ptr = GlobalLock(handle as HGLOBAL) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
        GlobalUnlock(handle as HGLOBAL);
        Some(bytes)
    }
}

// Standard EDIT controls can expose only a caret through the legacy
// accessibility provider. Validate the selected range twice and return
// only that range. Never request text from password controls.
unsafe fn edit_selection() -> Result<Option<String>, String> {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let mut info: GUITHREADINFO = std::mem::zeroed();
    info.cbSize = std::mem::size_of::<GUITHREADINFO>() as u32;
    if GetGUIThreadInfo(0, &mut info) == 0 || info.hwndFocus.is_null() {
        return Ok(None);
    }
    let h = info.hwndFocus;
    let mut buf = [0u16; 256];
    let n = GetClassNameW(h, buf.as_mut_ptr(), 256);
    let name = String::from_utf16_lossy(&buf[..n as usize]).to_ascii_lowercase();
    if name != "edit" && !name.starts_with("windowsforms10.edit.") {
        return Ok(None);
    }
    let msg = |id, w, l| {
        let mut value = 0;
        (SendMessageTimeoutW(h, id, w, l, SMTO_ABORTIFHUNG, 150, &mut value) != 0).then_some(value)
    };
    const EM_GETSEL: u32 = 0xb0;
    const EM_GETPASSWORDCHAR: u32 = 0xd2;
    if GetWindowLongW(h, GWL_STYLE) & ES_PASSWORD != 0 || msg(EM_GETPASSWORDCHAR, 0, 0) != Some(0) {
        return Err("Cannot read protected text".into());
    }
    let Some(sel) = msg(EM_GETSEL, 0, 0) else {
        return Ok(None);
    };
    let (start, end) = (sel & 65535, (sel >> 16) & 65535);
    if start >= end {
        return Ok(None);
    }
    let mut units = vec![0u16; end + 1];
    let Some(n) = msg(WM_GETTEXT, units.len(), units.as_mut_ptr() as isize) else {
        return Ok(None);
    };
    if n != end
        || msg(EM_GETSEL, 0, 0) != Some(sel)
        || GetGUIThreadInfo(0, &mut info) == 0
        || info.hwndFocus != h
    {
        return Err("Selection changed".into());
    }
    let text = String::from_utf16_lossy(&units[start..end]);
    Ok((!text.trim().is_empty()).then_some(text))
}
pub struct WindowsClipboard;

impl ClipboardBackend for WindowsClipboard {
    fn sequence_number(&self) -> u32 {
        unsafe { GetClipboardSequenceNumber() }
    }

    fn snapshot(&self) -> Result<ClipboardSnapshot, String> {
        let attempt = || -> Result<ClipboardSnapshot, String> {
            let _guard = ClipboardGuard::open()?;
            let mut formats = Vec::new();
            let mut primary_bitmap = false;
            let mut total = 0usize;
            if unsafe { CountClipboardFormats() } > 0 {
                let mut format = 0u32;
                loop {
                    format = unsafe { EnumClipboardFormats(format) };
                    if format == 0 {
                        break;
                    }
                    if SKIP_FORMATS.contains(&format) {
                        if format == 2 {
                            // Duplicate device-dependent bitmaps through their packed DIB.
                            // Publishing a synthesized V5 alongside it can shift the pixels
                            // when a reader chooses V5 and interprets its masks differently.
                            if !formats.iter().any(|(fmt, _)| matches!(fmt, 8 | 17)) {
                                let bytes =
                                    read_format_bytes(8).ok_or("Bitmap could not be preserved")?;
                                total += bytes.len();
                                formats.push((8, bytes));
                                primary_bitmap = true;
                            }
                            continue;
                        }
                        return Err(
                            "Clipboard contains a format that cannot be safely restored".into()
                        );
                    }
                    if primary_bitmap && matches!(format, 8 | 17) {
                        continue;
                    }
                    // Only skip formats Windows synthesizes from an available
                    // primary format. Preserve registered binary and marker data.
                    let alternative = match format {
                        1 | 7 | 16 => Some(13),
                        8 => Some(17),
                        17 => Some(8),
                        _ => None,
                    };
                    let bytes = match read_format_bytes(format) {
                        Some(bytes) => bytes,
                        None if alternative.is_some_and(|alt| read_format_bytes(alt).is_some()) => {
                            continue
                        }
                        None => return Err("无法安全备份剪贴板，已保留原内容。".into()),
                    };
                    total += bytes.len();
                    if total > 64 << 20 || formats.len() >= 128 {
                        return Err("Clipboard snapshot exceeds budget".into());
                    }
                    formats.push((format, bytes));
                }
            }
            Ok(ClipboardSnapshot { formats })
        };
        let first = attempt();
        if first.is_ok() {
            return first;
        }
        std::thread::sleep(std::time::Duration::from_millis(45));
        attempt()
    }

    fn approve_unrestored_copy(&self) -> bool {
        // Never offer a destructive fallback while a screenshot is present.
        if [2, 8, 17].iter().any(|&id| unsafe {
            windows_sys::Win32::System::DataExchange::IsClipboardFormatAvailable(id) != 0
        }) {
            return false;
        }

        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        unsafe {
            let original = GetForegroundWindow();
            if original.is_null() {
                return false;
            }
            let text:Vec<u16>="无法直接读取选区，且当前剪贴板包含无法还原的数据。是否仅本次用选中文字替换剪贴板并翻译？选择“否”保留原内容。\0".encode_utf16().collect();
            let title: Vec<u16> = "FusionDesk · 划词翻译\0".encode_utf16().collect();
            let ok = MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                title.as_ptr(),
                MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2 | MB_TOPMOST,
            ) == IDYES;
            ok && GetForegroundWindow() == original
        }
    }
    fn restore(&self, snapshot: &ClipboardSnapshot, expected: u32) -> Result<(), String> {
        fusion_capture::desktop::publish(
            snapshot
                .formats
                .iter()
                .map(|(fmt, data)| (*fmt, data.as_slice())),
            Some(expected),
        )
    }

    fn owner(&self) -> usize {
        unsafe { windows_sys::Win32::System::DataExchange::GetClipboardOwner() as usize }
    }
    fn read_text(&self) -> Result<Option<String>, String> {
        let _guard = ClipboardGuard::open()?;
        Ok(unicode_text())
    }
    fn atomic_selection(
        &self,
        saved: &ClipboardSnapshot,
        seq: u32,
        owner: usize,
    ) -> Option<Result<Option<String>, String>> {
        Some(fusion_capture::desktop::publish_after_read(
            saved
                .formats
                .iter()
                .map(|(fmt, data)| (*fmt, data.as_slice())),
            None,
            || {
                if self.sequence_number() != seq && (owner == 0 || self.owner() != owner) {
                    return Err("Another application changed the clipboard".into());
                }
                Ok(unicode_text())
            },
        ))
    }
    fn read_copy(&self, seq: u32, owner: usize) -> Result<(Option<String>, u32), String> {
        let _guard = ClipboardGuard::open()?;
        if self.sequence_number() != seq && (owner == 0 || self.owner() != owner) {
            return Err("Another application changed the clipboard".into());
        }
        // GetClipboardData may itself trigger delayed rendering and advance
        // the sequence number. Record that final version before unlocking.
        let text = unicode_text();
        Ok((text, self.sequence_number()))
    }

    fn send_copy(&self) -> Result<(), String> {
        let key = |vk: u16, up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        let inputs = [
            key(VK_CONTROL, false),
            key(VK_C, false),
            key(VK_C, true),
            key(VK_CONTROL, true),
        ];
        let sent = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                std::mem::size_of::<INPUT>() as i32,
            )
        };
        if sent != inputs.len() as u32 {
            return Err(format!(
                "SendInput sent {sent}/{} events (UIPI?)",
                inputs.len()
            ));
        }
        Ok(())
    }

    fn modifiers_down(&self) -> bool {
        unsafe {
            [VK_CONTROL, VK_MENU, VK_SHIFT]
                .iter()
                .any(|&vk| GetAsyncKeyState(vk as i32) & 0x8000u16 as i16 != 0)
        }
    }

    fn selected_text(&self) -> Result<Option<String>, String> {
        use windows::Win32::{System::Com::*, UI::Accessibility::*};
        struct Apartment;
        impl Drop for Apartment {
            fn drop(&mut self) {
                unsafe { CoUninitialize() }
            }
        }
        unsafe {
            if let Some(value) = edit_selection()? {
                return Ok(Some(value));
            }
            let before = windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
            if before.is_null() || CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
                return Ok(None);
            }
            let _apt = Apartment;
            let Ok(client): windows::core::Result<IUIAutomation> =
                CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
            else {
                return Ok(None);
            };
            let Ok(focused) = client.GetFocusedElement() else {
                return Ok(None);
            };
            if focused.CurrentIsPassword().is_ok_and(|p| p.as_bool()) {
                return Err("Password fields cannot be translated".into());
            }
            // Browser and document selections often belong to the document
            // containing the focused link, not to the link itself.
            let walker = client.ControlViewWalker().ok();
            let mut node = focused.clone();
            let mut parts = Vec::new();
            let mut remaining = 65536usize;
            for _ in 0..12 {
                if node.CurrentProcessId().ok() != focused.CurrentProcessId().ok() {
                    break;
                }
                if let Ok(pattern) =
                    node.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
                {
                    if let Ok(ranges) = pattern.GetSelection() {
                        let n = ranges.Length().unwrap_or(0);
                        if n > 128 {
                            return Err("Too many selected ranges".into());
                        }
                        for i in 0..n {
                            let value = ranges
                                .GetElement(i)
                                .and_then(|r| r.GetText(remaining as i32 + 1))
                                .map_err(|_| "Selection changed")?;
                            if value.len() > remaining {
                                return Err("Selection is too long".into());
                            }
                            remaining -= value.len();
                            let part = value.to_string();
                            if !part.trim().is_empty() {
                                parts.push(part)
                            }
                        }
                        if !parts.is_empty() {
                            break;
                        }
                    }
                }
                let Some(parent) = walker.as_ref().and_then(|w| w.GetParentElement(&node).ok())
                else {
                    break;
                };
                if node.CurrentControlType().ok() == Some(UIA_WindowControlTypeId) {
                    break;
                }
                node = parent;
            }
            if parts.is_empty() {
                return Ok(None);
            }
            let text = parts.join("\n");
            if before != windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow()
                || !client
                    .GetFocusedElement()
                    .and_then(|now| client.CompareElements(&focused, &now))
                    .is_ok_and(|same| same.as_bool())
            {
                return Err("Focus changed during selection".into());
            }
            if text.len() > 65536 {
                return Err("Selection is too long".into());
            }
            Ok(Some(text))
        }
    }
    fn foreground_app(&self) -> String {
        unsafe {
            let hwnd: HWND = GetForegroundWindow();
            if hwnd.is_null() {
                return String::new();
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == 0 {
                return String::new();
            }
            let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if process.is_null() {
                return String::new();
            }
            let mut buf = vec![0u16; 1024];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(process, 0, buf.as_mut_ptr(), &mut len);
            CloseHandle(process);
            if ok == 0 {
                return String::new();
            }
            let path = String::from_utf16_lossy(&buf[..len as usize]);
            path.rsplit('\\').next().unwrap_or("").to_ascii_lowercase()
        }
    }
}

fn unicode_text() -> Option<String> {
    read_bounded(CF_UNICODETEXT, 128 * 1024).map(|bytes| {
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|u| *u != 0)
            .collect();
        String::from_utf16_lossy(&units)
    })
}
