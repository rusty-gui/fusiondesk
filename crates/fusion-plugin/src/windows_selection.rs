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
use windows_sys::Win32::Foundation::{CloseHandle, GlobalFree, HANDLE, HGLOBAL, HWND};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, CountClipboardFormats, EmptyClipboard, EnumClipboardFormats, GetClipboardData,
    GetClipboardSequenceNumber, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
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
    unsafe {
        let handle = GetClipboardData(format);
        if handle.is_null() {
            return None;
        }
        let size = GlobalSize(handle as HGLOBAL);
        if size == 0 || size > 64 * 1024 * 1024 {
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

pub struct WindowsClipboard;

impl ClipboardBackend for WindowsClipboard {
    fn sequence_number(&self) -> u32 {
        unsafe { GetClipboardSequenceNumber() }
    }

    fn snapshot(&self) -> Result<ClipboardSnapshot, String> {
        let _guard = ClipboardGuard::open()?;
        let mut formats = Vec::new();
        if unsafe { CountClipboardFormats() } > 0 {
            let mut format = 0u32;
            loop {
                format = unsafe { EnumClipboardFormats(format) };
                if format == 0 {
                    break;
                }
                if SKIP_FORMATS.contains(&format) {
                    continue;
                }
                if let Some(bytes) = read_format_bytes(format) {
                    formats.push((format, bytes));
                }
            }
        }
        Ok(ClipboardSnapshot { formats })
    }

    fn restore(&self, snapshot: &ClipboardSnapshot) -> Result<(), String> {
        let _guard = ClipboardGuard::open()?;
        unsafe {
            if EmptyClipboard() == 0 {
                return Err("EmptyClipboard failed".into());
            }
            for (format, bytes) in &snapshot.formats {
                let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1));
                if mem.is_null() {
                    continue;
                }
                let ptr = GlobalLock(mem) as *mut u8;
                if ptr.is_null() {
                    GlobalFree(mem);
                    continue;
                }
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
                GlobalUnlock(mem);
                if SetClipboardData(*format, mem as HANDLE).is_null() {
                    GlobalFree(mem);
                }
            }
        }
        Ok(())
    }

    fn read_text(&self) -> Result<Option<String>, String> {
        let _guard = ClipboardGuard::open()?;
        Ok(read_format_bytes(CF_UNICODETEXT).map(|bytes| {
            let units: Vec<u16> = bytes
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .take_while(|&u| u != 0)
                .collect();
            String::from_utf16_lossy(&units)
        }))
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
