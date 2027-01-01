use fusion_capture::{desktop, windows};
use fusion_core::{
    features::{FeatureManager, FeaturesFile},
    platform::WorkerGuard,
};
use fusion_proto::WorkerKind;
use serde_json::{json, Value};
use std::{
    io::Read,
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    time::Duration,
};

pub fn message(text: &str, confirm: bool) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    let content: Vec<_> = text.encode_utf16().chain([0]).collect();
    let title: Vec<_> = "FusionDesk\0".encode_utf16().collect();
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            content.as_ptr(),
            title.as_ptr(),
            MB_TOPMOST
                | if confirm {
                    MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION
                } else {
                    MB_OK | MB_ICONINFORMATION
                },
        ) == IDYES
    }
}

pub fn configure() {
    let p = super::capture_options();
    let theme = super::current_skin();
    let rgb = |k: &str, d: u32| {
        p[k].as_str()
            .and_then(|s| s.strip_prefix('#'))
            .and_then(|s| u32::from_str_radix(s, 16).ok())
            .map(|v| v.swap_bytes() >> 8)
            .unwrap_or(d)
    };
    let _ = windows::OPTIONS.set(windows::CaptureOptions {
        last_dir: super::config_path().with_file_name("last-save-dir.txt"),
        ratio: p["ratio"] == true,
        dim: match p["emphasis"].as_str() {
            Some("仅边框") => 0,
            Some("轻度变暗") => 55,
            Some("深度变暗") => 165,
            _ => 105,
        },
        text_size: p["annotationSize"]
            .as_str()
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(36)
            .clamp(12, 96),
        text_face: p["annotationFont"]
            .as_str()
            .filter(|s| s.len() < 64)
            .unwrap_or("Auto")
            .into(),
        library: p["library"]
            .as_str()
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_absolute()),
        folder: p["folder"]
            .as_str()
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_absolute()),
        font: p["font"]
            .as_str()
            .filter(|s| s.len() < 64)
            .unwrap_or("Microsoft YaHei UI")
            .into(),
        size: p["size"]
            .as_str()
            .and_then(|s| s.parse::<i32>().ok())
            .unwrap_or(18)
            .clamp(14, 32),
        mag: p["mag"] != false,
        hints: p["hints"] != false,
        shadows: p["shadows"] != false,
        active: rgb("active", 0xff7a20),
        idle: rgb("idle", 0),
        radius: theme.material.pin_corner_radius as i32,
    });
}

pub fn capture(args: &[String]) -> Result<(), String> {
    windows::init_dpi_awareness();
    configure();
    let cfg = FeaturesFile::load(&super::config_path()).map_err(|e| e.to_string())?;
    let theme = super::current_skin();
    let rgb = |s: &str| {
        u32::from_str_radix(&s[1..7], 16)
            .unwrap_or_default()
            .swap_bytes()
            >> 8
    };
    let color = |key: &str| theme.palette.get(key).map(|s| rgb(s)).unwrap_or_default();
    let _ = windows::COLORS.set(windows::OverlayColors {
        border: rgb(&theme.capture.selection_border_color),
        bar: rgb(&theme.capture.toolbar_bg),
        accent: color("accent"),
        button: color("bgElevated"),
        text: color("textPrimary"),
        width: (theme.capture.selection_border_width.round() as i32).max(1),
    });
    let mut active = FeatureManager::from_config(&cfg);
    let _ = windows::PIN_READER.set(read_pin);
    if active.ensure_ready("translate.screenshot").is_ok()
        && active.ensure_ready("translate.selection").is_ok()
    {
        let _ = windows::PIN_TRANSLATE.set(translate_pin);
    }
    windows::INPAINT.store(
        active.ensure_ready("privacy.inpaint").is_ok(),
        std::sync::atomic::Ordering::Relaxed,
    );
    windows::SNAP.store(
        active.ensure_ready("capture.ui_snap").is_ok(),
        std::sync::atomic::Ordering::Relaxed,
    );
    if args.iter().any(|a| a == "--clipboard-pin") {
        let frame = desktop::clipboard_frame(true)?;
        windows::archive(&frame, "Pasted");
        return desktop::pin(frame);
    }
    if let Some(source) = args.iter().find_map(|a| a.strip_prefix("--preview=")) {
        return desktop::live_preview(source.parse().map_err(|_| "Bad preview source")?);
    }
    if args.iter().any(|a| a == "--mask") {
        let mut frame = windows::region()?;
        let lines = fusion_ocr::windows_ocr::recognize(&frame, "")?;
        let regions = fusion_ocr::mosaic::find_sensitive(&lines)
            .into_iter()
            .map(|h| h.rect)
            .collect::<Vec<_>>();
        if regions.is_empty() {
            return Err("No sensitive patterns detected. Review the image manually.".into());
        }
        fusion_ocr::mosaic::apply_mosaic(&mut frame, &regions);
        return desktop::pin(frame);
    }
    let cfg = FeaturesFile::load(&super::config_path()).map_err(|e| e.to_string())?;
    let mut m = FeatureManager::from_config(&cfg);
    windows::capture_with_options(
        m.ensure_ready("pin.static").is_ok(),
        m.ensure_ready("capture.annotate").is_ok(),
    )
    .map(|_| ())
}

pub fn vision(args: &[String]) -> Result<Value, String> {
    windows::init_dpi_awareness();
    configure();
    let frame = if args
        .iter()
        .any(|a| a == "--clipboard-image" || a == "--code-clipboard")
    {
        desktop::clipboard_frame(false)?
    } else {
        windows::region()?
    };
    if args.iter().any(|a| a.starts_with("--code")) {
        return fusion_ocr::barcode::decode(&frame);
    }
    let lines = fusion_ocr::windows_ocr::recognize(&frame, "")?;
    let text = lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if text.trim().is_empty() {
        return Err("No readable text found".into());
    }
    Ok(json!({"text":text,"lines":lines,"engine":"Windows.Media.Ocr"}))
}

fn launch(role: WorkerKind, arg: &str, pipe: bool, guard: &WorkerGuard) -> Result<Child, String> {
    let mut child = Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
        .arg(format!("--role={}", role.role_arg()))
        .arg(arg)
        .creation_flags(0x08000000)
        .stdin(Stdio::null())
        .stdout(if pipe { Stdio::piped() } else { Stdio::null() })
        .spawn()
        .map_err(|e| e.to_string())?;
    if let Err(e) = guard.adopt(&child) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(e.to_string());
    }
    Ok(child)
}

pub fn start_pin(
    manager: &mut FeatureManager,
    guard: &WorkerGuard,
    arg: &str,
) -> Result<Value, String> {
    let child = launch(WorkerKind::Capture, arg, false, guard)?;
    let pid = child.id();
    manager.track_worker(WorkerKind::Capture, child);
    Ok(json!({"accepted":true,"pid":pid}))
}

pub fn recognize(
    guard: &WorkerGuard,
    clip: bool,
    code: bool,
    manager: &std::sync::Mutex<FeatureManager>,
) -> Result<Value, String> {
    let mut child = launch(
        WorkerKind::Ocr,
        match (clip, code) {
            (true, true) => "--code-clipboard",
            (false, true) => "--code",
            (true, false) => "--clipboard-image",
            _ => "--region",
        },
        true,
        guard,
    )?;
    let mut stream = child.stdout.take().unwrap().take((4 << 20) + 1);
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut data = Vec::new();
        let _ = tx.send(stream.read_to_end(&mut data).map(|_| data));
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(90);
    let result = loop {
        match rx.recv_timeout(Duration::from_millis(200)) {
            Ok(Ok(data)) if data.len() <= 4 << 20 => {
                break serde_json::from_slice::<Value>(&data).map_err(|e| e.to_string())
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                if std::time::Instant::now() < deadline =>
            {
                let mut mgr = manager.lock().unwrap();
                if mgr
                    .ensure_ready(if code { "ocr.qrcode" } else { "ocr.local" })
                    .is_ok()
                    && (clip || mgr.ensure_ready("capture.basic").is_ok())
                {
                    continue;
                }
                break Err("OCR disabled".to_owned());
            }
            _ => break Err("OCR response timed out, failed or exceeded 4 MiB".to_owned()),
        }
    };
    if result.is_err() {
        let _ = child.kill();
    }
    let _ = child.wait();
    let response = result?;
    if let Some(e) = response["error"].as_str() {
        Err(e.into())
    } else {
        Ok(response)
    }
}

pub fn reply(result: Result<Value, String>) -> (u16, String) {
    match result {
        Ok(value) => (200, value.to_string()),
        Err(e) => (
            if e == "Selection cancelled" { 409 } else { 422 },
            json!({"error":e}).to_string(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires Windows OCR language"]
    fn generated_label() {
        let mut f = fusion_capture::FrameBuffer::new(780, 120);
        f.fill([255; 4]);
        windows::draw_text_system_font(
            &mut f,
            fusion_capture::Rect::new(20, 10, 740, 96),
            "FusionDesk 12345",
            fusion_capture::Color::BLACK,
        )
        .unwrap();
        let lines = fusion_ocr::windows_ocr::recognize(&f, "").unwrap();
        assert!(lines.iter().any(|l| l.text.contains("12345")), "{lines:?}");
    }
}

struct Words(fusion_ocr::select::WordSelection);
impl windows::PinText for Words {
    fn extend(&mut self, right: bool) -> bool {
        self.0.extend(right)
    }
    fn down(&mut self, x: i32, y: i32) {
        self.0.pointer_down(x, y);
    }
    fn drag(&mut self, x: i32, y: i32) {
        self.0.pointer_move(x, y);
    }
    fn up(&mut self) {
        self.0.pointer_up();
    }
    fn all(&mut self) {
        self.0.select_all();
    }
    fn selected(&self) -> String {
        self.0.selected_text()
    }
    fn boxes(&self) -> Vec<fusion_capture::Rect> {
        self.0
            .highlight_rects()
            .into_iter()
            .map(Into::into)
            .collect()
    }
}
fn read_pin(f: &fusion_capture::FrameBuffer) -> Result<Box<dyn windows::PinText>, String> {
    let cfg = FeaturesFile::load(&super::config_path()).map_err(|e| e.to_string())?;
    FeatureManager::from_config(&cfg)
        .ensure_ready("pin.ocr_select")
        .map_err(|e| e.to_string())?;
    let mut lines = match fusion_ocr::windows_ocr::recognize(f, "zh") {
        Ok(lines) => lines,
        Err(_) => fusion_ocr::windows_ocr::recognize(f, "")?,
    };
    // Use English casing only for spatially matching words with identical letters.
    if lines
        .iter()
        .any(|l| l.text.chars().any(|c| c.is_ascii_alphabetic()))
    {
        if let Ok(english) = fusion_ocr::windows_ocr::recognize(f, "en") {
            let mut alternatives = std::collections::HashMap::<String, Vec<_>>::new();
            for word in english.into_iter().flat_map(|l| l.words) {
                alternatives
                    .entry(word.text.to_ascii_lowercase())
                    .or_default()
                    .push(word);
            }
            for word in lines.iter_mut().flat_map(|l| l.words.iter_mut()) {
                if let Some(matches) = alternatives.get(&word.text.to_ascii_lowercase()) {
                    if let Some(other) = matches.iter().find(|other| {
                        let a = word.rect;
                        let b = other.rect;
                        (a.x - b.x).abs() < a.width.max(4) / 2
                            && (a.y - b.y).abs() < a.height.max(4) / 2
                    }) {
                        word.text.clone_from(&other.text);
                    }
                }
            }
        }
    }
    let words = fusion_ocr::select::WordSelection::from_lines(&lines).on_image(f);
    if words.word_count() == 0 {
        return Err("No text".into());
    }

    Ok(Box::new(Words(words)))
}

// A manual step requires a deliberate shortcut, never an input injection.
pub fn scroll() -> Result<(), String> {
    use std::ptr::null_mut;
    use windows_sys::Win32::UI::{
        Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, MOD_NOREPEAT},
        WindowsAndMessaging::*,
    };
    windows::init_dpi_awareness();
    configure();
    message("Select the content area. Scroll about half a screen, wait for paint, then press F8 for each new view. F7 undoes one step. F9 saves PNG. Esc cancels. This session ends after five minutes.",false);
    let (rect, first) = windows::scroll_region()?;
    if rect.height < 64 || rect.width < 24 {
        return Err("Choose a larger region".into());
    }
    let mut s = fusion_media::StitchSession::new(fusion_media::StitchConfig {
        min_overlap_rows: (rect.height as u32 / 3).max(16),
        ..Default::default()
    });
    s.push_frame(first)?;
    struct Keys(Vec<i32>);
    impl Drop for Keys {
        fn drop(&mut self) {
            for id in &self.0 {
                unsafe {
                    UnregisterHotKey(null_mut(), *id);
                }
            }
        }
    }
    let mut keys = Keys(Vec::new());
    let mut shifted = Vec::new();
    for key in [0x76, 0x77, 0x78, 27] {
        if unsafe { RegisterHotKey(null_mut(), key, MOD_NOREPEAT, key as u32) } == 0 {
            if key == 27
                || unsafe {
                    RegisterHotKey(
                        null_mut(),
                        key,
                        MOD_NOREPEAT | windows_sys::Win32::UI::Input::KeyboardAndMouse::MOD_SHIFT,
                        key as u32,
                    )
                } == 0
            {
                return Err(
                    "Scrolling capture controls unavailable. Check shortcut conflicts.".into(),
                );
            }
            shifted.push(format!("Shift+F{}", key - 0x6f));
        }
        keys.0.push(key);
    }
    if !shifted.is_empty() {
        message(
            &format!(
                "Occupied keys. Use {} during this capture.",
                shifted.join(", ")
            ),
            false,
        );
    }
    let start = std::time::Instant::now();
    let mut last_check = start;
    while start.elapsed() < Duration::from_secs(300) {
        if last_check.elapsed() >= Duration::from_secs(1) {
            let cfg = FeaturesFile::load(&super::config_path()).map_err(|e| e.to_string())?;
            if FeatureManager::from_config(&cfg)
                .ensure_ready("capture.scroll")
                .is_err()
            {
                return Ok(());
            }
            last_check = std::time::Instant::now();
        }
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        if unsafe { PeekMessageW(&mut msg, null_mut(), WM_HOTKEY, WM_HOTKEY, PM_REMOVE) } == 0 {
            std::thread::sleep(Duration::from_millis(45));
            continue;
        }
        match msg.wParam {
            27 => return Ok(()),
            0x76 => {
                if s.frames_accepted() > 1 && !s.undo() {
                    message("Undo history exhausted", false);
                }
            }
            0x77 => {
                if s.total_height() >= 100000
                    || s.total_height() as u64 * rect.width as u64 >= 200_000_000
                {
                    message("Session limit reached. Press F9 to save.", false);
                    continue;
                }
                let first = windows::read_region(rect)?;
                std::thread::sleep(Duration::from_millis(85));
                let next = windows::read_region(rect)?;
                let changed = first
                    .pixels
                    .iter()
                    .zip(next.pixels.iter())
                    .step_by(68)
                    .filter(|(a, b)| a.abs_diff(**b) > 12)
                    .count();
                if changed * 68 > next.pixels.len() / 50 {
                    message("Content is still moving. Wait and retry F8.", false);
                    continue;
                }
                drop(first);
                match s.push_frame(next) {
                    Ok(fusion_media::PushOutcome::Appended { .. }) => {}
                    Ok(_) => {
                        message("No new rows. Scroll down or press F9 to finish.", false);
                    }
                    Err(e) => {
                        message(
                            &format!("{e}. Reduce the scroll distance and retry."),
                            false,
                        );
                    }
                }
            }
            0x78 => {
                drop(keys);
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis();
                let Some(path) = windows::choose_save_path(
                    std::ptr::null_mut(),
                    &format!("Scroll-{stamp}"),
                    true,
                )?
                else {
                    return Ok(());
                };
                s.save_png_confirmed(&path)?;
                windows::remember_dir(&path);
                message(
                    &format!("Saved {} frames to {}", s.frames_accepted(), path.display()),
                    false,
                );
                return Ok(());
            }
            _ => {}
        }
    }
    Err("Scroll session timed out".into())
}

pub fn start_scroll(manager: &mut FeatureManager, guard: &WorkerGuard) -> Result<Value, String> {
    manager.reap_dead_workers();
    if manager
        .worker_children
        .iter()
        .any(|(role, _)| *role == WorkerKind::Media)
    {
        return Err("Scroll capture already active".into());
    }
    let child = launch(WorkerKind::Media, "--scroll", false, guard)?;
    let pid = child.id();
    manager.track_worker(WorkerKind::Media, child);
    Ok(json!({"accepted":true,"pid":pid}))
}

pub fn record_region(guard: &WorkerGuard) -> Result<fusion_capture::Rect, String> {
    let mut child = launch(WorkerKind::Media, "--record-region", true, guard)?;
    let deadline = std::time::Instant::now() + Duration::from_secs(90);
    while matches!(child.try_wait(), Ok(None)) {
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Region selection timed out".into());
        }
        std::thread::sleep(Duration::from_millis(35));
    }
    let mut line = String::new();
    child
        .stdout
        .take()
        .ok_or("No region stream")?
        .take(128)
        .read_to_string(&mut line)
        .map_err(|e| e.to_string())?;
    let coords: Vec<_> = line
        .split_whitespace()
        .filter_map(|v| v.parse::<i32>().ok())
        .collect();
    match coords.as_slice() {
        [x, y, w, h] if *w >= 16 && *h >= 16 => Ok(fusion_capture::Rect::new(*x, *y, *w, *h)),
        [] => Err("Selection cancelled".into()),
        _ => Err("Select a region of at least 16 by 16 pixels".into()),
    }
}

/// Short, non-activating startup card. Runs once per core, never in a worker.
pub fn splash() {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::{
        Graphics::Gdi::*, System::LibraryLoader::GetModuleHandleW, UI::WindowsAndMessaging::*,
    };
    unsafe {
        let mut enabled = 0i32;
        if SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            (&mut enabled as *mut i32).cast(),
            0,
        ) == 0
            || enabled == 0
        {
            return;
        }
        let module = GetModuleHandleW(null());
        let name: Vec<_> = "FusionDeskSplash\0".encode_utf16().collect();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(DefWindowProcW),
            hInstance: module,
            lpszClassName: name.as_ptr(),
            ..std::mem::zeroed()
        };
        if RegisterClassW(&wc) == 0 {
            return;
        }
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT,
            name.as_ptr(),
            name.as_ptr(),
            WS_POPUP,
            (GetSystemMetrics(SM_CXSCREEN) - 400) / 2,
            (GetSystemMetrics(SM_CYSCREEN) - 152) / 2,
            400,
            152,
            null_mut(),
            null_mut(),
            module,
            null(),
        );
        if hwnd.is_null() {
            return;
        }
        let reg = CreateRoundRectRgn(0, 0, 401, 153, 30, 30);
        if SetWindowRgn(hwnd, reg, 0) == 0 {
            DeleteObject(reg);
        }
        SetLayeredWindowAttributes(hwnd, 0, 0, LWA_ALPHA);
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        let dc = GetDC(hwnd);
        if dc.is_null() {
            DestroyWindow(hwnd);
            return;
        }
        let face: Vec<_> = "Segoe UI\0".encode_utf16().collect();
        let font = CreateFontW(-36, 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr());
        let prev = SelectObject(dc, font);
        SetBkMode(dc, 1);
        let fill = |y, h, w, color| {
            let b = CreateSolidBrush(color);
            let rc = windows_sys::Win32::Foundation::RECT {
                left: 0,
                right: w,
                top: y,
                bottom: y + h,
            };
            FillRect(dc, &rc, b);
            DeleteObject(b);
        };
        fill(0, 152, 400, 0x002a1c12);
        DrawIconEx(
            dc,
            46,
            41,
            LoadIconW(module, 101usize as _),
            64,
            64,
            0,
            null_mut(),
            DI_NORMAL,
        );
        let title: Vec<_> = "FusionDesk".encode_utf16().collect();
        SetTextColor(dc, 0xffffff);
        TextOutW(dc, 137, 49, title.as_ptr(), title.len() as i32);
        let start = std::time::Instant::now();
        loop {
            let t = (start.elapsed().as_secs_f32() / 0.85).min(1.);
            fill(147, 5, (400. * (1. - (1. - t).powi(3))) as i32, 0x00ffd345);
            SetLayeredWindowAttributes(
                hwnd,
                0,
                (255. * (t * 7.).min((1. - t) * 6.).min(1.)) as u8,
                LWA_ALPHA,
            );
            if t >= 1. {
                break;
            }
            std::thread::sleep(Duration::from_millis(16));
        }
        SelectObject(dc, prev);
        DeleteObject(font);
        ReleaseDC(hwnd, dc);
        DestroyWindow(hwnd);
    }
}

use fusion_capture::{Color, FrameBuffer, Rect};

fn direction(text: &str, mode: &str) -> String {
    if mode != "pair" {
        return mode.to_string();
    }
    if text
        .chars()
        .any(|c| matches!(c,'\u{3400}'..='\u{9fff}'|'\u{f900}'..='\u{faff}'))
    {
        "en"
    } else {
        "zh-CN"
    }
    .into()
}

// Send only OCR text. Keep line numbers local and split again if the
// provider merges lines so translations never shift into another box.
fn request_lines(lines: &[String], target: &str) -> Result<Vec<String>, String> {
    if lines.is_empty() {
        return Ok(vec![]);
    }
    let joined = lines.join("\n");
    if joined.len() <= 1400 || lines.len() == 1 {
        let resp = super::rpc_call(
            "/translate",
            Some(json!({"text":joined,"from":"auto","to":target})),
        )
        .map_err(|_| "翻译服务不可用，请检查网络与翻译设置")?;
        let data: Value =
            serde_json::from_str(resp.split_once("\r\n\r\n").ok_or("翻译响应无效")?.1)
                .map_err(|e| e.to_string())?;
        let result = data["outcomes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|o| o["text"].as_str())
            .find(|t| !t.trim().is_empty())
            .filter(|s| !s.trim().is_empty())
            .ok_or("未收到译文，原图已保留")?;
        if lines.len() == 1 {
            return Ok(vec![result
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")]);
        }
        let parts: Vec<_> = result
            .lines()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(String::from)
            .collect();
        if parts.len() == lines.len() {
            return Ok(parts);
        }
    }
    let mid = lines.len() / 2;
    let mut out = request_lines(&lines[..mid], target)?;
    out.extend(request_lines(&lines[mid..], target)?);
    Ok(out)
}

fn replace_line(frame: &mut FrameBuffer, r: Rect, text: &str) -> Result<(), String> {
    let mut patch = frame.crop(r);
    if patch.is_empty() {
        return Err("文字区域超出图像范围".into());
    }
    // Estimate the dominant surface instead of assuming a white document.
    let mut hist = [0usize; 4096];
    let index =
        |p: &[u8]| ((p[0] as usize >> 4) << 8) | ((p[1] as usize >> 4) << 4) | (p[2] as usize >> 4);
    for p in patch.pixels.chunks_exact(4) {
        hist[index(p)] += 1
    }
    let key = hist.iter().enumerate().max_by_key(|(_, n)| *n).unwrap().0;
    let mut totals = [0u64; 3];
    for p in patch.pixels.chunks_exact(4).filter(|p| index(p) == key) {
        for i in 0..3 {
            totals[i] += p[i] as u64
        }
    }
    let [b, g, red] = totals.map(|n| (n / hist[key] as u64) as u8);
    let light = red as u32 * 299 + g as u32 * 587 + b as u32 * 114 > 145000;
    let ink = if light {
        Color::rgb(23, 29, 39)
    } else {
        Color::rgb(248, 250, 252)
    };
    patch.fill([b, g, red, 255]);
    windows::draw_text_system_font(&mut patch, Rect::new(0, 0, r.width, r.height), text, ink)?;
    for y in 0..r.height as usize {
        let at = (r.y as usize + y) * frame.stride + r.x as usize * 4;
        let len = r.width as usize * 4;
        frame.pixels[at..at + len]
            .copy_from_slice(&patch.pixels[y * patch.stride..y * patch.stride + len]);
    }
    Ok(())
}

fn translate_pin(frame: &FrameBuffer, mode: &str) -> Result<FrameBuffer, String> {
    let cfg = FeaturesFile::load(&super::config_path()).map_err(|e| e.to_string())?;
    let mut features = FeatureManager::from_config(&cfg);
    for key in ["ocr.local", "translate.screenshot", "translate.selection"] {
        features.ensure_ready(key).map_err(|e| e.to_string())?;
    }
    let bounds = Rect::new(0, 0, frame.width as i32, frame.height as i32);
    let lines = fusion_ocr::windows_ocr::recognize(frame, "")?;
    let mut groups = std::collections::BTreeMap::<String, Vec<(Rect, String)>>::new();
    for line in lines {
        let r: Rect = line.rect.into();
        // OCR bounds often omit antialiasing and the bottom of descenders.
        let pad = (r.height / 9).clamp(2, 8);
        let Some(area) = bounds.intersect(Rect::new(
            r.x - pad,
            r.y - pad,
            r.width + 2 * pad,
            r.height + 2 * pad,
        )) else {
            continue;
        };
        if r.width < 1 || r.height < 1 || line.text.trim().is_empty() {
            continue;
        }
        groups
            .entry(direction(&line.text, mode))
            .or_default()
            .push((area, line.text));
    }
    if groups.is_empty() {
        return Err("没有识别到文字，请检查 Windows OCR 语言包".to_string());
    }
    let mut output = frame.clone();
    for (target, group) in groups {
        for chunk in group.chunks(20) {
            let source: Vec<_> = chunk.iter().map(|(_, t)| t.clone()).collect();
            let results = request_lines(&source, &target)?;
            for ((rect, old), new) in chunk.iter().zip(results) {
                if old.trim() != new.trim() {
                    replace_line(&mut output, *rect, &new)?;
                }
            }
        }
    }
    Ok(output)
}

#[cfg(test)]
mod image_translation_tests {
    use super::*;
    #[test]
    fn auto_pair_and_override() {
        assert_eq!(direction("Good morning", "pair"), "zh-CN");
        assert_eq!(direction("早上好", "pair"), "en");
        assert_eq!(direction("中文", "ja"), "ja");
    }
    #[test]
    fn replacement_is_local_and_visible() {
        for bg in [0u8, 255] {
            let mut f = FrameBuffer::new(280, 90);
            f.fill([bg, bg, bg, 255]);
            let area = Rect::new(10, 15, 240, 55);
            replace_line(&mut f, area, "Sample").unwrap();
            assert_eq!(f.pixel(1, 1), Some([bg, bg, bg, 255]));
            assert!(f.crop(area).pixels.chunks_exact(4).any(|p| p[0] != bg));
        }
    }
}
