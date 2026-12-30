//! Lazy client for the plugin worker subprocess.
//!
//! The resident core must not link ureq/QuickJS; translation lives in
//! the `--role=plugin` child, spawned on first use and kept warm while
//! translate features are enabled. Protocol: JSON lines (see
//! fusion-plugin lib docs). If the child dies, the next request
//! respawns it once.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

pub struct PluginClient {
    generation: AtomicU64,
    inner: Mutex<Option<PluginProcess>>,
}

struct PluginProcess {
    last_used: std::time::Instant,
    _guard: crate::platform::WorkerGuard,
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Default for PluginClient {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginClient {
    pub fn new() -> Self {
        Self {
            generation: AtomicU64::new(0),
            inner: Mutex::new(None),
        }
    }

    fn spawn() -> Result<PluginProcess, String> {
        let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
        let guard = crate::platform::WorkerGuard::new().map_err(|e| e.to_string())?;
        let mut child = Command::new(exe)
            .arg("--role=plugin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("spawn plugin worker: {e}"))?;
        if let Err(e) = guard.adopt(&child) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e.to_string());
        }
        let stdin = child.stdin.take().ok_or("plugin stdin unavailable")?;
        let stdout = BufReader::new(child.stdout.take().ok_or("plugin stdout unavailable")?);
        Ok(PluginProcess {
            _guard: guard,
            last_used: std::time::Instant::now(),
            child,
            stdin,
            stdout,
        })
    }

    pub fn request(&self, payload: &serde_json::Value) -> Result<serde_json::Value, String> {
        self.request_idempotent(payload, false)
    }

    /// Send one JSON request, read one JSON response line with a hard
    /// timeout. Non-idempotent requests (selection capture, paid
    /// translation) are never retried after a write succeeded.
    pub fn request_idempotent(
        &self,
        payload: &serde_json::Value,
        idempotent: bool,
    ) -> Result<serde_json::Value, String> {
        let generation = self.generation.load(Ordering::SeqCst);
        let restoring = payload["cmd"] == "selection_only";
        let mut guard = self
            .inner
            .try_lock()
            .map_err(|_| "Translation worker is busy")?;
        for attempt in 0..2 {
            if guard.is_none() {
                *guard = Some(Self::spawn()?);
            }
            let proc = guard.as_mut().unwrap();
            let line = payload.to_string();
            let io_result = std::thread::scope(|scope| -> std::io::Result<String> {
                let (tx, rx) = std::sync::mpsc::channel();
                let child = &mut proc.child;
                scope.spawn(move || {
                    let start = std::time::Instant::now();
                    while matches!(
                        rx.recv_timeout(std::time::Duration::from_millis(100)),
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                    ) {
                        if start.elapsed() >= std::time::Duration::from_secs(25)
                            || (!restoring && self.generation.load(Ordering::SeqCst) != generation)
                        {
                            let _ = child.kill();
                            break;
                        }
                    }
                });
                writeln!(proc.stdin, "{line}")?;
                proc.stdin.flush()?;
                let mut resp = String::new();
                let n = proc
                    .stdout
                    .by_ref()
                    .take((8 << 20) + 1)
                    .read_line(&mut resp)?;
                let _ = tx.send(());
                if n > 8 << 20 || !resp.ends_with('\n') {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "incomplete or oversized plugin response",
                    ));
                }
                Ok(resp)
            });
            proc.last_used = std::time::Instant::now();
            if self.generation.load(Ordering::SeqCst) != generation {
                if let Some(mut dead) = guard.take() {
                    let _ = dead.child.kill();
                    let _ = dead.child.wait();
                }
                return Err("Translation cancelled".into());
            }
            match io_result {
                Ok(resp) => {
                    return serde_json::from_str(&resp)
                        .map_err(|e| format!("plugin response json: {e}"));
                }
                Err(e) => {
                    // Dead child: drop it and retry once with a fresh one.
                    if let Some(mut dead) = guard.take() {
                        let _ = dead.child.kill();
                        let _ = dead.child.wait();
                    }
                    if attempt == 1 || !idempotent {
                        return Err(format!("plugin worker io: {e}"));
                    }
                }
            }
        }
        unreachable!()
    }

    pub fn cancel(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.reap_idle(std::time::Duration::ZERO);
    }

    pub fn reap_idle(&self, ttl: std::time::Duration) {
        // An active request owns the lock, so maintenance never interrupts it.
        if let Ok(mut slot) = self.inner.try_lock() {
            if slot.as_ref().is_some_and(|p| p.last_used.elapsed() >= ttl) {
                if let Some(mut p) = slot.take() {
                    let _ = p.child.kill();
                    let _ = p.child.wait();
                }
            }
        }
    }

    pub fn shutdown(&self) {
        if let Some(mut p) = self.inner.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = p.child.kill();
            let _ = p.child.wait();
        }
    }
}
