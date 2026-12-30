//! WebView UI shell logic for FusionDesk.
//!
//! Two pieces, deliberately split so the logic is testable without a GUI:
//!
//! * [`UiLifecycle`] — a pure state machine deciding when the WebView is
//!   created, hidden-but-retained, or destroyed, trading memory against
//!   reopen latency. The clock is injected (`now_ms` parameters), never read
//!   directly.
//! * [`apply_theme_js`] — generates the JS that swaps theme CSS in a live
//!   page via two `<style>` nodes, so a skin switch never reloads the page
//!   (no white flash, no lost scroll/form state).
//!
//! The actual wry host lives behind the optional `webview` feature
//! (`fusion_ui::webview`), so default builds depend on no GUI toolkit.

use fusion_proto::ThemeTokens;

pub mod pages;

/// How long `Balanced` mode keeps a hidden WebView alive after close,
/// hoping the user reopens it. Long enough to cover "closed by accident /
/// quick re-check", short enough that the WebView's memory is not held
/// hostage all day.
pub const BALANCED_RETENTION_MS: u64 = 45_000;

/// Memory-vs-latency policy for the UI WebView. User-facing setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UiMode {
    /// Destroy the WebView the moment the window closes. Lowest idle
    /// memory; every open pays full WebView startup.
    Strict,
    /// Hide on close, destroy after [`BALANCED_RETENTION_MS`] if not
    /// reopened. Reopens inside the window are instant.
    #[default]
    Balanced,
    /// Keep the WebView resident forever once created. Instant reopen,
    /// permanently holds WebView memory.
    Warm,
}

impl UiMode {
    pub fn as_str(self) -> &'static str {
        match self {
            UiMode::Strict => "strict",
            UiMode::Balanced => "balanced",
            UiMode::Warm => "warm",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "strict" => Some(UiMode::Strict),
            "balanced" => Some(UiMode::Balanced),
            "warm" => Some(UiMode::Warm),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiState {
    /// No WebView exists.
    Destroyed,
    Visible,
    /// Window closed but the WebView is retained (Balanced grace period or
    /// Warm residency).
    HiddenRetained,
}

/// What the host must do after a lifecycle call. The state machine decides,
/// the host executes: create/show/hide/destroy the real window + WebView.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiAction {
    None,
    CreateWebView,
    ShowExisting,
    HideWebView,
    DestroyWebView,
}

/// Pure lifecycle state machine. All times are monotonic milliseconds from
/// an injected clock (any epoch; only differences matter).
#[derive(Debug, Clone)]
pub struct UiLifecycle {
    mode: UiMode,
    state: UiState,
    hidden_since_ms: Option<u64>,
    created_count: u64,
    destroyed_count: u64,
}

impl UiLifecycle {
    pub fn new(mode: UiMode) -> Self {
        Self {
            mode,
            state: UiState::Destroyed,
            hidden_since_ms: None,
            created_count: 0,
            destroyed_count: 0,
        }
    }

    pub fn mode(&self) -> UiMode {
        self.mode
    }

    pub fn state(&self) -> UiState {
        self.state
    }

    /// A WebView exists (visible or retained).
    pub fn is_alive(&self) -> bool {
        self.state != UiState::Destroyed
    }

    pub fn is_visible(&self) -> bool {
        self.state == UiState::Visible
    }

    pub fn created_count(&self) -> u64 {
        self.created_count
    }

    pub fn destroyed_count(&self) -> u64 {
        self.destroyed_count
    }

    /// When a retained WebView will be destroyed if not reopened
    /// (Balanced + hidden only).
    pub fn retention_deadline_ms(&self) -> Option<u64> {
        match (self.mode, self.state, self.hidden_since_ms) {
            (UiMode::Balanced, UiState::HiddenRetained, Some(since)) => {
                Some(since.saturating_add(BALANCED_RETENTION_MS))
            }
            _ => None,
        }
    }

    /// User asked to open the UI.
    pub fn on_open(&mut self, _now_ms: u64) -> UiAction {
        match self.state {
            UiState::Destroyed => {
                self.state = UiState::Visible;
                self.hidden_since_ms = None;
                self.created_count += 1;
                UiAction::CreateWebView
            }
            UiState::HiddenRetained => {
                self.state = UiState::Visible;
                self.hidden_since_ms = None;
                UiAction::ShowExisting
            }
            UiState::Visible => UiAction::None, // already open; idempotent
        }
    }

    /// User closed the window.
    pub fn on_close(&mut self, now_ms: u64) -> UiAction {
        if self.state != UiState::Visible {
            return UiAction::None;
        }
        match self.mode {
            UiMode::Strict => {
                self.state = UiState::Destroyed;
                self.hidden_since_ms = None;
                self.destroyed_count += 1;
                UiAction::DestroyWebView
            }
            UiMode::Balanced | UiMode::Warm => {
                self.state = UiState::HiddenRetained;
                self.hidden_since_ms = Some(now_ms);
                UiAction::HideWebView
            }
        }
    }

    /// Periodic check (host timer): destroy a Balanced WebView whose
    /// retention window has elapsed.
    pub fn tick(&mut self, now_ms: u64) -> UiAction {
        if let Some(deadline) = self.retention_deadline_ms() {
            if now_ms >= deadline {
                self.state = UiState::Destroyed;
                self.hidden_since_ms = None;
                self.destroyed_count += 1;
                return UiAction::DestroyWebView;
            }
        }
        UiAction::None
    }

    /// Switch policy at runtime. Switching to Strict destroys a retained
    /// WebView immediately; Warm->Balanced while hidden starts the
    /// retention clock now; Balanced->Warm cancels it.
    pub fn set_mode(&mut self, mode: UiMode, now_ms: u64) -> UiAction {
        self.mode = mode;
        if self.state == UiState::HiddenRetained {
            match mode {
                UiMode::Strict => {
                    self.state = UiState::Destroyed;
                    self.hidden_since_ms = None;
                    self.destroyed_count += 1;
                    return UiAction::DestroyWebView;
                }
                UiMode::Balanced => self.hidden_since_ms = Some(now_ms),
                UiMode::Warm => {}
            }
        }
        UiAction::None
    }
}

/// Escape a string as a double-quoted JS string literal. `<` is escaped so
/// the result is also safe if it ever lands inside an inline `<script>`.
fn js_string_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '<' => out.push_str("\\u003c"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// JS that applies a theme to the live page without reloading it.
///
/// Two dedicated `<style>` nodes are upserted: `#fusion-theme-vars` (the
/// generated CSS custom properties) first and `#fusion-theme-custom` (the
/// skin's custom CSS) second, so custom rules win on equal specificity.
/// Re-applying replaces `textContent` in place — node order and page state
/// are preserved, and passing empty `custom_css` clears previous custom
/// rules. `custom_css` must already be sanitized
/// (`fusion_theme::sanitize_custom_css`); use [`apply_theme_tokens_js`] to
/// get both steps done for you.
pub fn apply_theme_js(css_vars: &str, custom_css: &str) -> String {
    format!(
        "(function(){{function upsert(id,css){{var el=document.getElementById(id);\
         if(!el){{el=document.createElement('style');el.id=id;\
         document.head.appendChild(el);}}el.textContent=css;}}\
         upsert('fusion-theme-vars',{});\
         upsert('fusion-theme-custom',{});}})();",
        js_string_literal(css_vars),
        js_string_literal(custom_css),
    )
}

/// Convenience: tokens -> CSS vars, raw custom CSS -> sanitized, then
/// [`apply_theme_js`].
pub fn apply_theme_tokens_js(tokens: &ThemeTokens, custom_css: &str) -> String {
    apply_theme_js(
        &fusion_theme::tokens_to_css_vars(tokens),
        &fusion_theme::sanitize_custom_css(custom_css),
    )
}

/// Real WebView host (wry). Only compiled with the `webview` feature; the
/// window itself is created by the caller (tao/winit), which hands the
/// built `wry::WebView` to [`webview::ManagedWebView::attach`].
#[cfg(feature = "webview")]
pub mod webview {
    use super::{apply_theme_js, apply_theme_tokens_js, UiAction, UiLifecycle, UiMode};
    use fusion_proto::ThemeTokens;

    /// A live wry WebView plus the theme-injection entry points.
    pub struct WebViewHost {
        webview: wry::WebView,
    }

    impl WebViewHost {
        pub fn new(webview: wry::WebView) -> Self {
            Self { webview }
        }

        pub fn webview(&self) -> &wry::WebView {
            &self.webview
        }

        pub fn evaluate(&self, js: &str) -> Result<(), wry::Error> {
            self.webview.evaluate_script(js)
        }

        /// Swap the theme in the live page (no reload).
        pub fn apply_theme(&self, css_vars: &str, custom_css: &str) -> Result<(), wry::Error> {
            self.evaluate(&apply_theme_js(css_vars, custom_css))
        }

        pub fn apply_theme_tokens(
            &self,
            tokens: &ThemeTokens,
            custom_css: &str,
        ) -> Result<(), wry::Error> {
            self.evaluate(&apply_theme_tokens_js(tokens, custom_css))
        }
    }

    /// Lifecycle state machine wired to an optional live host: `DestroyWebView`
    /// actions drop the host, everything else is forwarded for the caller to
    /// execute on its window. On `CreateWebView` the caller builds the
    /// WebView and calls [`ManagedWebView::attach`].
    pub struct ManagedWebView {
        lifecycle: UiLifecycle,
        host: Option<WebViewHost>,
    }

    impl ManagedWebView {
        pub fn new(mode: UiMode) -> Self {
            Self {
                lifecycle: UiLifecycle::new(mode),
                host: None,
            }
        }

        pub fn lifecycle(&self) -> &UiLifecycle {
            &self.lifecycle
        }

        pub fn host(&self) -> Option<&WebViewHost> {
            self.host.as_ref()
        }

        pub fn attach(&mut self, host: WebViewHost) {
            self.host = Some(host);
        }

        pub fn on_open(&mut self, now_ms: u64) -> UiAction {
            self.lifecycle.on_open(now_ms)
        }

        pub fn on_close(&mut self, now_ms: u64) -> UiAction {
            let action = self.lifecycle.on_close(now_ms);
            if action == UiAction::DestroyWebView {
                self.host = None;
            }
            action
        }

        pub fn tick(&mut self, now_ms: u64) -> UiAction {
            let action = self.lifecycle.tick(now_ms);
            if action == UiAction::DestroyWebView {
                self.host = None;
            }
            action
        }

        pub fn set_mode(&mut self, mode: UiMode, now_ms: u64) -> UiAction {
            let action = self.lifecycle.set_mode(mode, now_ms);
            if action == UiAction::DestroyWebView {
                self.host = None;
            }
            action
        }

        /// Apply a theme if a WebView currently exists; `Ok(false)` when
        /// destroyed (caller re-applies on next create).
        pub fn apply_theme_tokens(
            &self,
            tokens: &ThemeTokens,
            custom_css: &str,
        ) -> Result<bool, wry::Error> {
            match &self.host {
                Some(host) => host.apply_theme_tokens(tokens, custom_css).map(|()| true),
                None => Ok(false),
            }
        }
    }
    #[cfg(windows)]
    fn opacity(window: &tao::window::Window, percent: u8) -> bool {
        use tao::platform::windows::WindowExtWindows;
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        let hwnd = window.hwnd() as _;
        unsafe {
            let style = GetWindowLongW(hwnd, GWL_EXSTYLE);
            if percent >= 100 {
                SetWindowLongW(hwnd, GWL_EXSTYLE, style & !(WS_EX_LAYERED as i32));
                return GetWindowLongW(hwnd, GWL_EXSTYLE) & WS_EX_LAYERED as i32 == 0;
            }
            SetWindowLongW(hwnd, GWL_EXSTYLE, style | WS_EX_LAYERED as i32);
            SetLayeredWindowAttributes(
                hwnd,
                0,
                ((percent as u16 * 255 + 50) / 100) as u8,
                LWA_ALPHA,
            ) != 0
        }
    }
    #[cfg(not(windows))]
    fn opacity(_: &tao::window::Window, percent: u8) -> bool {
        percent == 100
    }

    #[cfg(windows)]
    mod editor {
        use tao::platform::windows::WindowExtWindows;
        use windows_sys::Win32::{
            Foundation::*,
            Graphics::Gdi::*,
            UI::{
                Input::KeyboardAndMouse::{GetKeyState, SetFocus},
                Shell::{DefSubclassProc, SetWindowSubclass},
                WindowsAndMessaging::*,
            },
        };
        type Callback = Box<dyn Fn(&str, String)>;
        thread_local! {
            static SEND:std::cell::RefCell<Option<Callback>>=const{std::cell::RefCell::new(None)};
            static IME:std::cell::Cell<bool>=const{std::cell::Cell::new(false)};
        }
        unsafe fn notify(h: HWND, action: &str) {
            let mut data = vec![0u16; GetWindowTextLengthW(h) as usize + 1];
            let n = GetWindowTextW(h, data.as_mut_ptr(), data.len() as i32);
            let value = String::from_utf16_lossy(&data[..n as usize]).replace("\r\n", "\n");
            SEND.with_borrow(|f| {
                if let Some(send) = f {
                    send(action, value)
                }
            });
        }
        unsafe extern "system" fn proc(
            h: HWND,
            msg: u32,
            w: WPARAM,
            l: LPARAM,
            _id: usize,
            font: usize,
        ) -> LRESULT {
            match msg {
                WM_IME_STARTCOMPOSITION => IME.set(true),
                WM_IME_ENDCOMPOSITION => IME.set(false),
                WM_KEYDOWN if !IME.get() && w == 13 && GetKeyState(16) >= 0 => {
                    notify(h, "submit");
                    return 0;
                }
                WM_CHAR if w == 13 && GetKeyState(16) >= 0 => return 0,
                WM_KEYDOWN if !IME.get() && w == 27 => {
                    notify(h, "close");
                    return 0;
                }
                WM_KEYDOWN if w == 65 && GetKeyState(17) < 0 => {
                    SendMessageW(h, 0xb1, 0, -1);
                    return 0;
                }
                WM_KILLFOCUS => {
                    IME.set(false);
                    notify(h, "input");
                    ShowWindow(h, SW_HIDE);
                }
                WM_NCDESTROY => {
                    let rc = DefSubclassProc(h, msg, w, l);
                    DeleteObject(font as _);
                    return rc;
                }
                _ => {}
            }
            let result = DefSubclassProc(h, msg, w, l);
            if matches!(
                msg,
                WM_CHAR
                    | WM_CUT
                    | WM_PASTE
                    | WM_CLEAR
                    | WM_UNDO
                    | WM_KEYUP
                    | WM_IME_ENDCOMPOSITION
                    | WM_SETTEXT
            ) {
                notify(h, "input")
            }
            result
        }
        pub fn open(
            window: &tao::window::Window,
            old: isize,
            v: &serde_json::Value,
            send: Callback,
        ) -> isize {
            let Some(a) = v.as_array().filter(|a| a.len() >= 6) else {
                return old;
            };
            let px = |i: usize| a[i].as_f64().unwrap_or(0.).round() as i32;
            let host = window.hwnd() as HWND;
            let mut h = old as HWND;
            unsafe {
                if h.is_null() {
                    h = CreateWindowExW(
                        0,
                        "EDIT\0".encode_utf16().collect::<Vec<_>>().as_ptr(),
                        std::ptr::null(),
                        WS_CHILD
                            | WS_TABSTOP
                            | WS_VSCROLL
                            | ES_MULTILINE as u32
                            | ES_AUTOVSCROLL as u32
                            | ES_WANTRETURN as u32,
                        0,
                        0,
                        1,
                        1,
                        host,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null(),
                    );
                    if h.is_null() {
                        return 0;
                    }
                    let font = CreateFontW(
                        -px(4).clamp(12, 70),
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
                        "Microsoft YaHei UI\0"
                            .encode_utf16()
                            .collect::<Vec<_>>()
                            .as_ptr(),
                    );
                    if SetWindowSubclass(h, Some(proc), 1, font as usize) == 0 {
                        DeleteObject(font);
                        DestroyWindow(h);
                        return 0;
                    }
                    SendMessageW(h, WM_SETFONT, font as usize, 1);
                    SendMessageW(h, 0xc5, 65536, 0);
                }
                if a[5].is_string() {
                    SEND.with_borrow_mut(|f| *f = None);
                    let text = a[5]
                        .as_str()
                        .unwrap_or("")
                        .replace('\n', "\r\n")
                        .encode_utf16()
                        .chain([0])
                        .collect::<Vec<_>>();
                    SetWindowTextW(h, text.as_ptr());
                    let pos = a
                        .get(6)
                        .and_then(|v| v.as_u64())
                        .unwrap_or(text.len() as u64);
                    SendMessageW(h, 0xb1, pos as usize, pos as isize);
                    SEND.with_borrow_mut(|f| *f = Some(send));
                } else if IsWindowVisible(h) == 0 {
                    return old;
                }
                SetWindowPos(
                    h,
                    HWND_TOP,
                    px(0),
                    px(1),
                    px(2).max(1),
                    px(3).max(1),
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                if a[5].is_string() {
                    SetFocus(h);
                }
            }
            h as isize
        }
        pub fn hide(h: isize) {
            if h != 0 {
                unsafe {
                    ShowWindow(h as HWND, SW_HIDE);
                }
            }
        }
    }
    #[cfg(windows)]
    fn candidate(window: &tao::window::Window, v: &serde_json::Value) {
        use tao::platform::windows::WindowExtWindows;
        use windows_sys::Win32::{
            Foundation::{POINT, RECT},
            Graphics::Gdi::{ClientToScreen, ScreenToClient},
            UI::{
                Input::{Ime::*, KeyboardAndMouse::GetFocus},
                WindowsAndMessaging::IsChild,
            },
        };
        let Some(rect) = v.as_array().filter(|a| a.len() == 3) else {
            return;
        };
        let axis = |i: usize| {
            rect[i]
                .as_f64()
                .unwrap_or_default()
                .clamp(0., 32768.)
                .round() as i32
        };
        let mut point = POINT {
            x: axis(0),
            y: axis(1),
        };
        let height = axis(2).max(1);
        unsafe {
            let host = window.hwnd() as _;
            let child = GetFocus();
            if child.is_null() || (child != host && IsChild(host, child) == 0) {
                return;
            }
            if ClientToScreen(host, &mut point) == 0 || ScreenToClient(child, &mut point) == 0 {
                return;
            }
            let im = ImmGetContext(child);
            if im.is_null() {
                return;
            }
            let area = RECT {
                left: point.x,
                top: point.y - height,
                right: point.x + 2,
                bottom: point.y + 2,
            };
            ImmSetCandidateWindow(
                im,
                &CANDIDATEFORM {
                    dwIndex: 0,
                    dwStyle: CFS_EXCLUDE,
                    ptCurrentPos: point,
                    rcArea: area,
                },
            );
            ImmReleaseContext(child, im);
        }
    }
    #[cfg(windows)]
    fn near_cursor(window: &tao::window::Window) {
        use windows_sys::Win32::{
            Foundation::POINT, Graphics::Gdi::*, UI::WindowsAndMessaging::GetCursorPos,
        };
        unsafe {
            let mut pt = POINT { x: 0, y: 0 };
            let mut info: MONITORINFO = std::mem::zeroed();
            info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetCursorPos(&mut pt) == 0
                || GetMonitorInfoW(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST), &mut info) == 0
            {
                return;
            }
            let area = info.rcWork;
            let sz = window.outer_size();
            let fit = |p: i32, lo: i32, hi: i32, len: i32| {
                let q = if p + 16 + len <= hi {
                    p + 16
                } else {
                    p - 16 - len
                };
                q.clamp(lo, (hi - len).max(lo))
            };
            window.set_outer_position(tao::dpi::PhysicalPosition::new(
                fit(pt.x, area.left, area.right, sz.width as i32),
                fit(pt.y, area.top, area.bottom, sz.height as i32),
            ));
        }
    }

    /// Run a translate/settings window to completion (blocks). The
    /// window starts visible; closing it hides or destroys the WebView
    /// per `mode` — Balanced keeps the process alive for the retention
    /// window so a reopen is instant, then exits (memory returned).
    /// IPC messages from the page are forwarded to `on_ipc`.
    pub fn run_window(
        title: &str,
        html: String,
        mode: UiMode,
        theme: &ThemeTokens,
        on_ipc: impl Fn(String) -> Option<(String, Option<UiMode>)> + Send + 'static,
        mut next_page: impl FnMut() -> Option<(String, UiMode, ThemeTokens)> + Send + 'static,
    ) -> Result<(), String> {
        use std::time::{Duration, Instant};
        use tao::event::{Event, WindowEvent};
        use tao::event_loop::{ControlFlow, EventLoopBuilder};
        use tao::window::WindowBuilder;

        enum Update {
            Page(Option<(String, UiMode, ThemeTokens)>),
            Float(serde_json::Value),
            Reply(String, Option<UiMode>),
        }
        let event_loop = EventLoopBuilder::<Update>::with_user_event().build();
        let replies = event_loop.create_proxy();
        let proxy = event_loop.create_proxy();
        std::thread::spawn(move || loop {
            let page = next_page();
            let done = page.is_none();
            if proxy.send_event(Update::Page(page)).is_err() || done {
                break;
            }
        });
        let is_float = |html: &str| html.contains("<title>FusionDesk 翻译</title>");
        let mut floating = is_float(&html);
        let mut composing = false;
        let mut pinned = false;
        let mut alpha = 100u8;
        let size = |f: bool| {
            if f {
                tao::dpi::LogicalSize::new(362., 340.)
            } else {
                tao::dpi::LogicalSize::new(420., 520.)
            }
        };
        let window = WindowBuilder::new()
            .with_visible(false)
            .with_decorations(!floating)
            .with_min_inner_size(tao::dpi::LogicalSize::new(320., 240.))
            .with_title(title)
            .with_inner_size(size(floating))
            .build(&event_loop)
            .map_err(|e| format!("ui window: {e}"))?;
        let (queue, calls) = std::sync::mpsc::sync_channel::<String>(8);
        std::thread::spawn(move || {
            for msg in calls {
                if let Some((js, mode)) = on_ipc(msg) {
                    if replies.send_event(Update::Reply(js, mode)).is_err() {
                        break;
                    }
                }
            }
        });
        #[cfg(windows)]
        {
            use tao::platform::windows::IconExtWindows;
            window.set_window_icon(tao::window::Icon::from_resource(101, None).ok());
            if floating {
                near_cursor(&window);
            }
        }
        #[cfg(windows)]
        let edit_proxy = event_loop.create_proxy();
        #[cfg(windows)]
        let mut editor_handle = 0isize;
        let controls = event_loop.create_proxy();
        let webview = wry::WebViewBuilder::new()
            .with_html(html)
            .with_ipc_handler(move |req| {
                let body = req.into_body();
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body) {
                    if v["cmd"] == "float" {
                        let _ = controls.send_event(Update::Float(v));
                        return;
                    }
                }
                let _ = queue.try_send(body);
            })
            .build(&window)
            .map_err(|e| format!("ui webview: {e}"))?;
        let theme_js = apply_theme_tokens_js(theme, "");
        let _ = webview.evaluate_script(&theme_js);

        let started = Instant::now();
        window.set_visible(true);
        window.set_focus();
        let _ = webview.focus();
        let mut lifecycle = UiLifecycle::new(mode);
        lifecycle.on_open(0);
        let mut webview = Some(webview);
        let window_id = window.id();
        event_loop.run(move |event, _, control_flow| {
            let now_ms = started.elapsed().as_millis() as u64;
            match event {
                Event::UserEvent(Update::Float(v)) if floating => {
                    match v["action"].as_str().unwrap_or("") {
                        #[cfg(windows)]
                        "edit" => {
                            let sender = edit_proxy.clone();
                            editor_handle = editor::open(
                                &window,
                                editor_handle,
                                &v["value"],
                                Box::new(move |action, text| {
                                    let ev = if action == "close" {
                                        Update::Float(serde_json::json!({"action":"close"}))
                                    } else {
                                        Update::Reply(
                                            format!(
                                                "window.onNativeEdit?.('{}',{})",
                                                action,
                                                serde_json::json!(text)
                                            ),
                                            None,
                                        )
                                    };
                                    let _ = sender.send_event(ev);
                                }),
                            );
                            return;
                        }
                        #[cfg(windows)]
                        "end_edit" => {
                            editor::hide(editor_handle);
                            return;
                        }
                        "ime" => {
                            let active = v["value"].is_array();
                            if composing != active {
                                composing = active;
                                if pinned {
                                    window.set_always_on_top(!active)
                                }
                                if alpha < 100 {
                                    opacity(&window, if active { 100 } else { alpha });
                                }
                            }
                            #[cfg(windows)]
                            if active {
                                candidate(&window, &v["value"]);
                            }
                            return;
                        }
                        "pin" => {
                            pinned = !pinned;
                            window.set_always_on_top(pinned && !composing);
                        }
                        "opacity" => {
                            let value = v["value"].as_u64().unwrap_or(100).clamp(40, 100) as u8;
                            if composing || opacity(&window, value) {
                                alpha = value;
                            }
                        }
                        "drag" => {
                            let _ = window.drag_window();
                        }
                        "close" => {
                            if lifecycle.on_close(now_ms) == UiAction::DestroyWebView {
                                drop(webview.take());
                                *control_flow = ControlFlow::Exit;
                                return;
                            }
                            #[cfg(windows)]
                            editor::hide(editor_handle);
                            window.set_visible(false);
                        }
                        _ => {}
                    }
                    if let Some(view) = webview.as_ref() {
                        let _ = view
                            .evaluate_script(&format!("window.setFloatState?.({pinned},{alpha})"));
                    }
                }
                Event::UserEvent(Update::Reply(js, mode)) => {
                    if let Some(mode) = mode {
                        if lifecycle.set_mode(mode, now_ms) == UiAction::DestroyWebView {
                            drop(webview.take());
                            *control_flow = ControlFlow::Exit;
                            return;
                        }
                    }
                    if let Some(view) = webview.as_ref() {
                        let _ = view.evaluate_script(&js);
                    }
                }
                Event::UserEvent(Update::Page(Some((html, mode, tokens)))) => {
                    let theme_js = apply_theme_tokens_js(&tokens, "");
                    if html.is_empty() {
                        if let Some(view) = webview.as_ref() {
                            let _ = view.evaluate_script(&theme_js);
                        }
                        return;
                    }
                    if composing {
                        composing = false;
                        window.set_always_on_top(pinned);
                        opacity(&window, alpha);
                    }
                    #[cfg(windows)]
                    editor::hide(editor_handle);
                    let next = is_float(&html);
                    let was_hidden = !lifecycle.is_visible();
                    if next != floating {
                        window.set_always_on_top(next && pinned);
                        window.set_decorations(!next);
                        window.set_inner_size(size(next));
                        opacity(&window, if next { alpha } else { 100 });
                    }
                    #[cfg(windows)]
                    if next && (!floating || was_hidden || !pinned) {
                        near_cursor(&window)
                    }
                    floating = next;
                    window.set_minimized(false);
                    lifecycle.on_open(now_ms);
                    lifecycle.set_mode(mode, now_ms);
                    if let Some(view) = webview.as_ref() {
                        if let Err(e) = view.load_html(&html) {
                            eprintln!("reload UI: {e}");
                            *control_flow = ControlFlow::Exit;
                            return;
                        }
                        let _ = view.evaluate_script(&theme_js);
                    }
                    window.set_visible(true);
                    window.set_focus();
                    if let Some(view) = webview.as_ref() {
                        let _ = view.focus();
                    }
                }
                Event::UserEvent(Update::Page(None)) => {
                    drop(webview.take());
                    *control_flow = ControlFlow::Exit;
                    return;
                }
                Event::WindowEvent {
                    event: WindowEvent::CloseRequested,
                    window_id: id,
                    ..
                } if id == window_id => {
                    if lifecycle.on_close(now_ms) == UiAction::DestroyWebView {
                        drop(webview.take());
                        *control_flow = ControlFlow::Exit;
                        return;
                    }
                    #[cfg(windows)]
                    editor::hide(editor_handle);
                    window.set_visible(false);
                }
                _ => {}
            }
            if lifecycle.tick(now_ms) == UiAction::DestroyWebView {
                drop(webview.take());
                *control_flow = ControlFlow::Exit;
            } else {
                *control_flow = match lifecycle.retention_deadline_ms() {
                    Some(ms) => ControlFlow::WaitUntil(started + Duration::from_millis(ms)),
                    None => ControlFlow::Wait,
                };
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_destroys_on_close() {
        let mut ui = UiLifecycle::new(UiMode::Strict);
        assert_eq!(ui.on_open(0), UiAction::CreateWebView);
        assert!(ui.is_visible());
        assert_eq!(ui.on_close(1_000), UiAction::DestroyWebView);
        assert_eq!(ui.state(), UiState::Destroyed);
        assert!(!ui.is_alive());
        // Reopen pays full creation again.
        assert_eq!(ui.on_open(2_000), UiAction::CreateWebView);
        assert_eq!(ui.created_count(), 2);
        assert_eq!(ui.destroyed_count(), 1);
    }

    #[test]
    fn balanced_retains_45s_then_destroys() {
        let mut ui = UiLifecycle::new(UiMode::Balanced);
        assert_eq!(ui.on_open(0), UiAction::CreateWebView);
        assert_eq!(ui.on_close(10_000), UiAction::HideWebView);
        assert_eq!(ui.state(), UiState::HiddenRetained);
        assert_eq!(
            ui.retention_deadline_ms(),
            Some(10_000 + BALANCED_RETENTION_MS)
        );
        // Inside the window: tick does nothing, reopen reuses the WebView.
        assert_eq!(ui.tick(10_000 + BALANCED_RETENTION_MS - 1), UiAction::None);
        assert_eq!(ui.on_open(20_000), UiAction::ShowExisting);
        assert_eq!(ui.created_count(), 1);
        // Close again and let the full window elapse.
        assert_eq!(ui.on_close(30_000), UiAction::HideWebView);
        assert_eq!(
            ui.tick(30_000 + BALANCED_RETENTION_MS),
            UiAction::DestroyWebView
        );
        assert_eq!(ui.state(), UiState::Destroyed);
        assert_eq!(ui.tick(999_999), UiAction::None); // no double-destroy
    }

    #[test]
    fn warm_never_auto_destroys() {
        let mut ui = UiLifecycle::new(UiMode::Warm);
        assert_eq!(ui.on_open(0), UiAction::CreateWebView);
        assert_eq!(ui.on_close(1_000), UiAction::HideWebView);
        assert_eq!(ui.retention_deadline_ms(), None);
        assert_eq!(ui.tick(u64::MAX / 2), UiAction::None);
        assert!(ui.is_alive());
        assert_eq!(ui.on_open(2_000), UiAction::ShowExisting);
        assert_eq!(ui.created_count(), 1);
        assert_eq!(ui.destroyed_count(), 0);
    }

    #[test]
    fn open_close_are_idempotent() {
        let mut ui = UiLifecycle::new(UiMode::Balanced);
        assert_eq!(ui.on_close(0), UiAction::None); // never opened
        assert_eq!(ui.on_open(0), UiAction::CreateWebView);
        assert_eq!(ui.on_open(100), UiAction::None); // already visible
        assert_eq!(ui.on_close(200), UiAction::HideWebView);
        assert_eq!(ui.on_close(300), UiAction::None); // already hidden
        assert_eq!(ui.created_count(), 1);
    }

    #[test]
    fn set_mode_transitions() {
        let mut ui = UiLifecycle::new(UiMode::Warm);
        ui.on_open(0);
        ui.on_close(1_000);
        // Warm -> Balanced while hidden starts the 45s clock at switch time.
        assert_eq!(ui.set_mode(UiMode::Balanced, 5_000), UiAction::None);
        assert_eq!(
            ui.retention_deadline_ms(),
            Some(5_000 + BALANCED_RETENTION_MS)
        );
        // Balanced -> Warm cancels the clock.
        assert_eq!(ui.set_mode(UiMode::Warm, 6_000), UiAction::None);
        assert_eq!(ui.retention_deadline_ms(), None);
        assert_eq!(ui.tick(1_000_000), UiAction::None);
        // -> Strict destroys the retained WebView immediately.
        assert_eq!(ui.set_mode(UiMode::Strict, 7_000), UiAction::DestroyWebView);
        assert_eq!(ui.state(), UiState::Destroyed);
    }

    #[test]
    fn mode_str_round_trip() {
        for mode in [UiMode::Strict, UiMode::Balanced, UiMode::Warm] {
            assert_eq!(UiMode::from_str(mode.as_str()), Some(mode));
        }
        assert_eq!(UiMode::from_str("hot"), None);
        assert_eq!(UiMode::default(), UiMode::Balanced);
    }

    #[test]
    fn theme_js_upserts_two_style_nodes_vars_first() {
        let js = apply_theme_js(":root{--color-accent:#3B82F6;}", ".x{color:red}");
        let vars_at = js.find("fusion-theme-vars").unwrap();
        let custom_at = js.find("fusion-theme-custom").unwrap();
        assert!(vars_at < custom_at, "custom CSS must come after vars: {js}");
        assert!(js.contains("document.createElement('style')"));
        assert!(js.contains("el.textContent=css"));
        assert!(js.contains("--color-accent:#3B82F6"));
        assert!(js.contains(".x{color:red}"));
        // Empty custom CSS still upserts (clears previous custom rules).
        let js = apply_theme_js(":root{}", "");
        assert!(js.contains("upsert('fusion-theme-custom',\"\")"));
    }

    #[test]
    fn theme_js_escapes_dangerous_css() {
        let evil = ".a{content:\"</script><script>alert(1)</script>\"}\n.b{background:url(\\x)}";
        let js = apply_theme_js(":root{}", evil);
        assert!(!js.contains("</script>"), "{js}");
        assert!(js.contains("\\u003c/script>"));
        assert!(js.contains("\\\"")); // quotes escaped
        assert!(js.contains("\\n")); // newline escaped, single-line JS
        assert!(!js.contains('\n'));
    }

    #[test]
    fn theme_tokens_js_generates_vars_and_sanitizes_custom() {
        let tokens = fusion_theme::default_dark();
        let js = apply_theme_tokens_js(
            &tokens,
            ".ok{color:blue}\n@import url(http://evil.example/x.css);",
        );
        assert!(js.contains("--color-accent: #3B82F6;"));
        assert!(js.contains("--color-text-primary: #F4F4F5;"));
        assert!(js.contains(".ok{color:blue}"));
        assert!(!js.contains("evil.example"));
    }
}
