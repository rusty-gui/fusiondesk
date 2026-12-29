//! Lazy client for the plugin worker subprocess.
//!
//! The resident core must not link ureq/QuickJS; translation lives in
//! the `--role=plugin` child, spawned on first use and kept warm while
//! translate features are enabled. Protocol: JSON lines (see
//! fusion-plugin lib docs). If the child dies, the next request
//! respawns it once.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Mutex;

pub struct PluginClient {
    inner: Mutex<Option<PluginProcess>>,
}

struct PluginProcess {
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
            inner: Mutex::new(None),
        }
    }

    fn spawn() -> Result<PluginProcess, String> {
        let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
        let mut child = Command::new(exe)
            .arg("--role=plugin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|e| format!("spawn plugin worker: {e}"))?;
        let stdin = child.stdin.take().ok_or("plugin stdin unavailable")?;
        let stdout = BufReader::new(child.stdout.take().ok_or("plugin stdout unavailable")?);
        Ok(PluginProcess {
            child,
            stdin,
            stdout,
        })
    }

    /// Send one JSON request, read one JSON response line.
    pub fn request(&self, payload: &serde_json::Value) -> Result<serde_json::Value, String> {
        let mut guard = self.inner.lock().unwrap();
        for attempt in 0..2 {
            if guard.is_none() {
                *guard = Some(Self::spawn()?);
            }
            let proc = guard.as_mut().unwrap();
            let line = payload.to_string();
            let io_result = (|| -> std::io::Result<String> {
                writeln!(proc.stdin, "{line}")?;
                proc.stdin.flush()?;
                let mut resp = String::new();
                if proc.stdout.read_line(&mut resp)? == 0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::UnexpectedEof,
                        "plugin worker exited",
                    ));
                }
                Ok(resp)
            })();
            match io_result {
                Ok(resp) => {
                    return serde_json::from_str(&resp)
                        .map_err(|e| format!("plugin response json: {e}"));
                }
                Err(e) => {
                    // Dead child: drop it and retry once with a fresh one.
                    if let Some(mut dead) = guard.take() {
                        let _ = dead.child.kill();
                    }
                    if attempt == 1 {
                        return Err(format!("plugin worker io: {e}"));
                    }
                }
            }
        }
        unreachable!()
    }

    pub fn shutdown(&self) {
        if let Some(mut proc) = self.inner.lock().unwrap().take() {
            let _ = writeln!(proc.stdin, "{{\"cmd\":\"shutdown\"}}");
            let _ = proc.child.kill();
        }
    }
}
