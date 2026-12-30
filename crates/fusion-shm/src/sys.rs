//! Platform mapping primitives. Everything above this module is portable.
//!
//! Linux/macOS: `shm_open`/`ftruncate`/`mmap`/`munmap`/`shm_unlink` declared
//! directly as `extern "C"` — no `libc` crate. On glibc >= 2.34 and musl the
//! `shm_*` functions live in libc itself; older glibc would also need `-lrt`.
//!
//! Windows: `CreateFileMappingW`/`OpenFileMappingW`/`MapViewOfFile` via
//! windows-sys. The mapping name lives in the session-local namespace
//! (`Local\...`) so it works without admin rights and never collides across
//! user sessions.

use crate::ShmError;
use std::ffi::c_void;

/// One live mapping of a shared-memory object.
pub(crate) struct Mapping {
    pub ptr: *mut u8,
    pub len: usize,
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
}

// The mapping is process-wide memory; sharing the handle across threads is
// the whole point. Synchronization of the *contents* is the caller's job
// (atomic ref_count / sequence fields in the header).
unsafe impl Send for Mapping {}
unsafe impl Sync for Mapping {}

impl Drop for Mapping {
    fn drop(&mut self) {
        #[cfg(unix)]
        unsafe {
            posix::unmap(self.ptr as *mut c_void, self.len);
        }
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::Memory::UnmapViewOfFile;
            UnmapViewOfFile(
                windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: self.ptr as *mut c_void,
                },
            );
            CloseHandle(self.handle);
        }
    }
}

/// Create a brand-new named object of `len` bytes. Fails if the name is
/// already taken, so two producers can never silently share a slot.
pub(crate) fn create_mapping(logical_name: &str, len: usize) -> Result<Mapping, ShmError> {
    #[cfg(unix)]
    {
        posix::create(logical_name, len)
    }
    #[cfg(windows)]
    {
        win::create(logical_name, len)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (logical_name, len);
        Err(ShmError::UnsupportedPlatform)
    }
}

/// Map `len` bytes of an existing named object.
pub(crate) fn open_mapping(logical_name: &str, len: usize) -> Result<Mapping, ShmError> {
    #[cfg(unix)]
    {
        posix::open(logical_name, len)
    }
    #[cfg(windows)]
    {
        win::open(logical_name, len)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (logical_name, len);
        Err(ShmError::UnsupportedPlatform)
    }
}

/// Remove the name so no new process can open the slot. Existing mappings
/// stay valid until unmapped (POSIX semantics). On Windows there is no
/// unlink: the name dies when the last handle closes, so this is a no-op
/// and the caller just drops every handle.
pub(crate) fn unlink_name(logical_name: &str) -> Result<(), ShmError> {
    #[cfg(unix)]
    {
        posix::unlink(logical_name)
    }
    #[cfg(windows)]
    {
        let _ = logical_name;
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = logical_name;
        Err(ShmError::UnsupportedPlatform)
    }
}

#[cfg(unix)]
mod posix {
    use super::Mapping;
    use crate::ShmError;
    use std::ffi::{c_char, c_int, c_void, CString};

    // <fcntl.h> / <sys/mman.h> values, identical on Linux and macOS.
    const O_CREAT: c_int = 0o100;
    const O_EXCL: c_int = 0o200;
    const O_RDWR: c_int = 2;
    const PROT_READ: c_int = 1;
    const PROT_WRITE: c_int = 2;
    const MAP_SHARED: c_int = 1;
    const EEXIST: c_int = 17;
    const ENOENT: c_int = 2;

    extern "C" {
        fn shm_open(name: *const c_char, oflag: c_int, ...) -> c_int;
        fn shm_unlink(name: *const c_char) -> c_int;
        fn ftruncate(fd: c_int, length: i64) -> c_int;
        fn mmap(
            addr: *mut c_void,
            length: usize,
            prot: c_int,
            flags: c_int,
            fd: c_int,
            offset: i64,
        ) -> *mut c_void;
        fn munmap(addr: *mut c_void, length: usize) -> c_int;
        fn close(fd: c_int) -> c_int;
        #[cfg(target_os = "macos")]
        fn __error() -> *mut c_int;
        #[cfg(not(target_os = "macos"))]
        fn __errno_location() -> *mut c_int;
    }

    pub(super) unsafe fn unmap(addr: *mut c_void, length: usize) {
        // Best-effort in Drop; nothing useful to do with a failure there.
        munmap(addr, length);
    }

    fn errno() -> i32 {
        #[cfg(target_os = "macos")]
        unsafe {
            *__error()
        }
        #[cfg(not(target_os = "macos"))]
        unsafe {
            *__errno_location()
        }
    }

    fn posix_name(logical: &str) -> Result<CString, ShmError> {
        // POSIX shm names: one leading slash, no other slashes.
        CString::new(format!("/{logical}")).map_err(|_| ShmError::InvalidName(logical.to_string()))
    }

    fn map_fd(fd: c_int, len: usize) -> Result<*mut u8, ShmError> {
        let ptr = unsafe {
            mmap(
                std::ptr::null_mut(),
                len,
                PROT_READ | PROT_WRITE,
                MAP_SHARED,
                fd,
                0,
            )
        };
        if ptr as isize == -1 {
            // MAP_FAILED
            return Err(ShmError::Os {
                op: "mmap",
                code: errno(),
            });
        }
        Ok(ptr as *mut u8)
    }

    pub fn create(logical: &str, len: usize) -> Result<Mapping, ShmError> {
        let name = posix_name(logical)?;
        let fd = unsafe { shm_open(name.as_ptr(), O_CREAT | O_EXCL | O_RDWR, 0o600 as c_int) };
        if fd < 0 {
            let code = errno();
            return Err(if code == EEXIST {
                ShmError::AlreadyExists(logical.to_string())
            } else {
                ShmError::Os {
                    op: "shm_open(create)",
                    code,
                }
            });
        }
        let result = (|| {
            if unsafe { ftruncate(fd, len as i64) } != 0 {
                return Err(ShmError::Os {
                    op: "ftruncate",
                    code: errno(),
                });
            }
            map_fd(fd, len)
        })();
        unsafe { close(fd) };
        match result {
            Ok(ptr) => Ok(Mapping { ptr, len }),
            Err(e) => {
                // Don't leave a half-initialized named object behind.
                unsafe { shm_unlink(name.as_ptr()) };
                Err(e)
            }
        }
    }

    pub fn open(logical: &str, len: usize) -> Result<Mapping, ShmError> {
        let name = posix_name(logical)?;
        let fd = unsafe { shm_open(name.as_ptr(), O_RDWR) };
        if fd < 0 {
            let code = errno();
            return Err(if code == ENOENT {
                ShmError::NotFound(logical.to_string())
            } else {
                ShmError::Os {
                    op: "shm_open(open)",
                    code,
                }
            });
        }
        let result = map_fd(fd, len);
        unsafe { close(fd) };
        result.map(|ptr| Mapping { ptr, len })
    }

    pub fn unlink(logical: &str) -> Result<(), ShmError> {
        let name = posix_name(logical)?;
        if unsafe { shm_unlink(name.as_ptr()) } != 0 {
            let code = errno();
            if code == ENOENT {
                return Err(ShmError::NotFound(logical.to_string()));
            }
            return Err(ShmError::Os {
                op: "shm_unlink",
                code,
            });
        }
        Ok(())
    }
}

#[cfg(windows)]
mod win {
    use super::Mapping;
    use crate::ShmError;
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, HANDLE,
        INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, MapViewOfFile, OpenFileMappingW, FILE_MAP_ALL_ACCESS, PAGE_READWRITE,
    };

    fn wide_name(logical: &str) -> Vec<u16> {
        format!("Local\\{logical}")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect()
    }

    fn map_handle(handle: HANDLE, len: usize) -> Result<Mapping, ShmError> {
        let view = unsafe { MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, len) };
        if view.Value.is_null() {
            let code = unsafe { GetLastError() } as i32;
            unsafe { CloseHandle(handle) };
            return Err(ShmError::Os {
                op: "MapViewOfFile",
                code,
            });
        }
        Ok(Mapping {
            ptr: view.Value as *mut u8,
            len,
            handle,
        })
    }

    pub fn create(logical: &str, len: usize) -> Result<Mapping, ShmError> {
        let name = wide_name(logical);
        let handle = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                (len >> 32) as u32,
                (len & 0xFFFF_FFFF) as u32,
                name.as_ptr(),
            )
        };
        if handle.is_null() {
            return Err(ShmError::Os {
                op: "CreateFileMappingW",
                code: unsafe { GetLastError() } as i32,
            });
        }
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            // Someone else's slot with possibly a different size: refuse
            // rather than silently share it.
            unsafe { CloseHandle(handle) };
            return Err(ShmError::AlreadyExists(logical.to_string()));
        }
        map_handle(handle, len)
    }

    pub fn open(logical: &str, len: usize) -> Result<Mapping, ShmError> {
        let name = wide_name(logical);
        let handle = unsafe { OpenFileMappingW(FILE_MAP_ALL_ACCESS, 0, name.as_ptr()) };
        if handle.is_null() {
            let code = unsafe { GetLastError() };
            return Err(if code == ERROR_FILE_NOT_FOUND {
                ShmError::NotFound(logical.to_string())
            } else {
                ShmError::Os {
                    op: "OpenFileMappingW",
                    code: code as i32,
                }
            });
        }
        map_handle(handle, len)
    }
}
