//! Platform glue: orphan-process protection, tray, global hotkeys.
//!
//! M1 ships the guard that matters for the memory promise — if the core
//! dies, every worker dies with it — plus trait skeletons for tray/hotkey
//! whose native implementations land with the capture worker in M2.

/// Keeps spawned workers from outliving the core process.
pub struct WorkerGuard {
    #[cfg(windows)]
    job: isize, // HANDLE
}

impl WorkerGuard {
    pub fn new() -> std::io::Result<Self> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::JobObjects::{
                CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
                JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            };
            unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if job.is_null() {
                    return Err(std::io::Error::last_os_error());
                }
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const core::ffi::c_void,
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if ok == 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(Self { job: job as isize })
            }
        }
        #[cfg(not(windows))]
        {
            // Linux: children get PR_SET_PDEATHSIG via pre_exec at spawn time
            // (see spawn_worker); macOS relies on the IPC-pipe EOF check.
            Ok(Self {})
        }
    }

    /// Attach a freshly spawned worker so the OS kills it with the core.
    pub fn adopt(&self, child: &std::process::Child) -> std::io::Result<()> {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
            let ok = unsafe {
                AssignProcessToJobObject(
                    self.job as *mut core::ffi::c_void,
                    child.as_raw_handle() as *mut core::ffi::c_void,
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = child;
            Ok(())
        }
    }
}

#[cfg(windows)]
impl Drop for WorkerGuard {
    fn drop(&mut self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        unsafe {
            CloseHandle(self.job as *mut core::ffi::c_void);
        }
    }
}

/// Spawn a worker role of this same binary (`--role=ocr` etc.).
pub fn spawn_worker(role: fusion_proto::WorkerKind) -> std::io::Result<std::process::Child> {
    let exe = std::env::current_exe()?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg(format!("--role={}", role.role_arg()));
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            cmd.pre_exec(|| {
                // Die with the parent instead of leaking as an orphan.
                libc_prctl_pdeathsig();
                Ok(())
            });
        }
    }
    cmd.spawn()
}

#[cfg(target_os = "linux")]
fn libc_prctl_pdeathsig() {
    // PR_SET_PDEATHSIG = 1, SIGTERM = 15. Declared directly to avoid a
    // libc dependency in the resident core.
    extern "C" {
        fn prctl(option: i32, arg2: usize, arg3: usize, arg4: usize, arg5: usize) -> i32;
    }
    unsafe {
        prctl(1, 15, 0, 0, 0);
    }
}

/// Tray icon skeleton (native impl in M2 alongside capture overlay).
pub trait Tray {
    fn set_tooltip(&mut self, text: &str);
    fn rebuild_menu(&mut self, enabled_features: &[&str]);
}

/// Global hotkey skeleton. Registration must be torn down the moment a
/// feature is disabled — a disabled feature grabs no keys.
pub trait Hotkeys {
    fn register(&mut self, feature_id: &str, chord: &str) -> Result<(), String>;
    fn unregister(&mut self, feature_id: &str);
}

/// In-memory hotkey registry used until the native hook lands; also the
/// test double for feature enable/disable teardown logic.
#[derive(Default)]
pub struct HotkeyRegistry {
    pub bindings: std::collections::HashMap<String, String>,
}

impl Hotkeys for HotkeyRegistry {
    fn register(&mut self, feature_id: &str, chord: &str) -> Result<(), String> {
        if self.bindings.values().any(|c| c == chord)
            && self.bindings.get(feature_id).map(|c| c.as_str()) != Some(chord)
        {
            return Err(format!("hotkey {chord} already bound"));
        }
        self.bindings
            .insert(feature_id.to_string(), chord.to_string());
        Ok(())
    }
    fn unregister(&mut self, feature_id: &str) {
        self.bindings.remove(feature_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_conflict_detected_and_released() {
        let mut h = HotkeyRegistry::default();
        h.register("capture.basic", "Ctrl+Alt+A").unwrap();
        assert!(h.register("pin.static", "Ctrl+Alt+A").is_err());
        h.unregister("capture.basic");
        h.register("pin.static", "Ctrl+Alt+A").unwrap();
    }
}

/// Native Windows tray + global hotkeys (M2).
///
/// One hidden message window on a dedicated thread owns both: RegisterHotKey
/// ids map back to feature ids, WM_HOTKEY and tray clicks are forwarded to
/// the core over an mpsc channel. The thread is the only place Win32 message
/// pumping happens in the resident core; everything else stays std-only.
#[cfg(windows)]
pub mod win_native {
    use std::collections::HashMap;
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::Mutex;

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum NativeEvent {
        Hotkey(String),
        TrayCapture,
        TrayExit,
    }

    static SENDER: Mutex<Option<Sender<NativeEvent>>> = Mutex::new(None);
    static ID_TO_FEATURE: Mutex<Option<HashMap<i32, String>>> = Mutex::new(None);

    pub static ACTIONS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    pub static RECORDING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    pub static SOURCE: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
    const MENU: [(&str, &str); 11] = [
        ("pin.static", "Pin clipboard"),
        ("pin.live_window", "Live preview of active window"),
        ("ocr.local", "Recognize screen text"),
        ("translate.screenshot", "Translate screen text (online)"),
        ("record.screen", "Record desktop (silent MP4)"),
        ("privacy.auto_mosaic", "Mask sensitive text and pin"),
        ("skin", "Skin editor"),
        ("ocr.qrcode", "Scan QR or barcode"),
        ("capture.scroll", "Scrolling screenshot"),
        ("translate.clipboard", "Translate clipboard text…"),
        ("record.region", "Record selected region…"),
    ];
    const WM_TRAY: u32 = 0x8001; // WM_APP + 1
    const IDM_CAPTURE: usize = 1001;
    const IDM_CONFIG: usize = 1003;
    const IDM_INPUT: usize = 1004;
    pub static TRANSLATE_ENABLED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    const IDM_EXIT: usize = 1002;

    fn send(ev: NativeEvent) {
        if let Ok(guard) = SENDER.lock() {
            if let Some(tx) = guard.as_ref() {
                let _ = tx.send(ev);
            }
        }
    }

    /// Start the native thread. `bindings` = (feature_id, chord) pairs for
    /// enabled features only — disabled features register nothing.
    pub fn start(bindings: Vec<(String, String)>) -> Receiver<NativeEvent> {
        let (tx, rx) = channel();
        *SENDER.lock().unwrap() = Some(tx);
        std::thread::spawn(move || unsafe { run(bindings) });
        rx
    }

    type Bindings = Vec<(String, String)>;
    pub static CAPTURE_ENABLED: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);
    static REGISTERED: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());
    pub fn registered(id: &str, k: &str) -> bool {
        REGISTERED
            .lock()
            .unwrap()
            .iter()
            .any(|(a, b)| a == id && b == k)
    }
    static PENDING: Mutex<Option<Bindings>> = Mutex::new(None);
    static WINDOW: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
    const WM_REBIND: u32 = 0x8002;

    pub fn refresh(bindings: Bindings) {
        *PENDING.lock().unwrap() = Some(bindings);
        let hwnd = WINDOW.load(std::sync::atomic::Ordering::SeqCst);
        if hwnd != 0 {
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::SendMessageTimeoutW(
                    hwnd as _,
                    WM_REBIND,
                    0,
                    0,
                    2,
                    1500,
                    std::ptr::null_mut(),
                );
            }
        }
    }

    unsafe fn apply_pending(hwnd: windows_sys::Win32::Foundation::HWND) {
        if let Some(bindings) = PENDING.lock().unwrap().take() {
            install(hwnd, bindings);
        }
    }

    unsafe fn install(hwnd: windows_sys::Win32::Foundation::HWND, bindings: Bindings) {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
        if let Some(old) = ID_TO_FEATURE.lock().unwrap().take() {
            for id in old.keys() {
                UnregisterHotKey(hwnd, *id);
            }
        }
        // Global hotkeys for enabled features.
        let mut id_map: HashMap<i32, String> = HashMap::new();
        for (i, (feature, chord_str)) in bindings.iter().enumerate() {
            match crate::hotkey::parse_chord(chord_str) {
                Ok(chord) => {
                    let id = 0x1000 + i as i32;
                    let ok = RegisterHotKey(
                        hwnd,
                        id,
                        chord.modifiers | crate::hotkey::MOD_NOREPEAT,
                        chord.vk,
                    );
                    if ok != 0 {
                        id_map.insert(id, feature.clone());
                    } else {
                        eprintln!(
                            "fusion-core: RegisterHotKey failed for {feature} ({chord_str}), \
                             another app may own it"
                        );
                    }
                }
                Err(e) => eprintln!("fusion-core: bad hotkey for {feature}: {e}"),
            }
        }
        *REGISTERED.lock().unwrap() = bindings
            .into_iter()
            .enumerate()
            .filter(|(i, _)| id_map.contains_key(&(0x1000 + *i as i32)))
            .map(|(_, pair)| pair)
            .collect();
        *ID_TO_FEATURE.lock().unwrap() = Some(id_map);
    }

    unsafe fn run(bindings: Vec<(String, String)>) {
        use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
        use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

        use windows_sys::Win32::UI::Shell::{
            Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, LoadIconW,
            RegisterClassW, TranslateMessage, IDI_APPLICATION, MSG, WNDCLASSW,
        };

        extern "system" fn wnd_proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            use windows_sys::Win32::Foundation::POINT;
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, PostQuitMessage,
                SetForegroundWindow, TrackPopupMenu, MF_STRING, TPM_RIGHTBUTTON, WM_COMMAND,
                WM_DESTROY, WM_HOTKEY, WM_RBUTTONUP,
            };
            match msg {
                WM_REBIND => {
                    unsafe {
                        apply_pending(hwnd);
                    }
                    0
                }
                WM_HOTKEY => {
                    if let Ok(guard) = ID_TO_FEATURE.lock() {
                        if let Some(map) = guard.as_ref() {
                            if let Some(feature) = map.get(&(wparam as i32)) {
                                if feature == "pin.live_window" {
                                    SOURCE.store(unsafe{windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow()} as isize,std::sync::atomic::Ordering::SeqCst);
                                }
                                send(NativeEvent::Hotkey(feature.clone()));
                            }
                        }
                    }
                    0
                }
                WM_TRAY => {
                    if lparam as u32 == 0x202 {
                        send(NativeEvent::Hotkey("config".into()));
                    }
                    if lparam as u32 == WM_RBUTTONUP {
                        unsafe {
                            SOURCE.store(
                                windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow()
                                    as isize,
                                std::sync::atomic::Ordering::SeqCst,
                            );
                            let menu = CreatePopupMenu();
                            let capture: Vec<u16> = "Capture\0".encode_utf16().collect();
                            let exit: Vec<u16> = "Exit FusionDesk\0".encode_utf16().collect();
                            if CAPTURE_ENABLED.load(std::sync::atomic::Ordering::Relaxed) {
                                AppendMenuW(menu, MF_STRING, IDM_CAPTURE, capture.as_ptr());
                            }
                            if TRANSLATE_ENABLED.load(std::sync::atomic::Ordering::Relaxed) {
                                let input: Vec<u16> = "Translate text\0".encode_utf16().collect();
                                AppendMenuW(menu, MF_STRING, IDM_INPUT, input.as_ptr());
                            }
                            let flags = ACTIONS.load(std::sync::atomic::Ordering::SeqCst);
                            for (index, (_, name)) in MENU.iter().enumerate() {
                                if flags & (1 << index) == 0 {
                                    continue;
                                }
                                if index == 10
                                    && RECORDING.load(std::sync::atomic::Ordering::SeqCst)
                                {
                                    continue;
                                }
                                let label = if index == 4
                                    && RECORDING.load(std::sync::atomic::Ordering::SeqCst)
                                {
                                    "Stop recording"
                                } else {
                                    *name
                                };
                                let wide: Vec<_> = label.encode_utf16().chain([0]).collect();
                                AppendMenuW(menu, MF_STRING, 1100 + index, wide.as_ptr());
                            }
                            let config: Vec<u16> = "Settings\0".encode_utf16().collect();
                            AppendMenuW(menu, MF_STRING, IDM_CONFIG, config.as_ptr());
                            AppendMenuW(menu, MF_STRING, IDM_EXIT, exit.as_ptr());
                            let mut pt: POINT = std::mem::zeroed();
                            GetCursorPos(&mut pt);
                            SetForegroundWindow(hwnd);
                            TrackPopupMenu(
                                menu,
                                TPM_RIGHTBUTTON,
                                pt.x,
                                pt.y,
                                0,
                                hwnd,
                                std::ptr::null(),
                            );
                            DestroyMenu(menu);
                        }
                    }
                    0
                }
                WM_COMMAND => {
                    match wparam {
                        1100..=1110 => send(NativeEvent::Hotkey(MENU[wparam - 1100].0.to_owned())),
                        IDM_CONFIG => send(NativeEvent::Hotkey("config".into())),
                        IDM_INPUT => send(NativeEvent::Hotkey("input".into())),
                        IDM_CAPTURE => send(NativeEvent::TrayCapture),
                        IDM_EXIT => {
                            send(NativeEvent::TrayExit);
                            unsafe { PostQuitMessage(0) };
                        }
                        _ => {}
                    }
                    0
                }
                WM_DESTROY => {
                    unsafe { PostQuitMessage(0) };
                    0
                }
                _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
            }
        }

        let hinstance: HINSTANCE = GetModuleHandleW(std::ptr::null());
        let class_name: Vec<u16> = "FusionDeskCore\0".encode_utf16().collect();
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
        // Message-only window: HWND_MESSAGE parent = -3.
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            -3isize as HWND,
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            eprintln!("fusion-core: native window creation failed");
            return;
        }

        WINDOW.store(hwnd as isize, std::sync::atomic::Ordering::SeqCst);
        install(hwnd, bindings);
        apply_pending(hwnd);

        // Tray icon.
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = LoadIconW(hinstance, 101usize as _);
        if nid.hIcon.is_null() {
            nid.hIcon = LoadIconW(std::ptr::null_mut(), IDI_APPLICATION);
        }
        let tip: Vec<u16> = "FusionDesk\0".encode_utf16().collect();
        nid.szTip[..tip.len().min(128)].copy_from_slice(&tip[..tip.len().min(128)]);
        Shell_NotifyIconW(NIM_ADD, &nid);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}
