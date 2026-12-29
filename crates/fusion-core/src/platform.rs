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
        self.bindings.insert(feature_id.to_string(), chord.to_string());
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
