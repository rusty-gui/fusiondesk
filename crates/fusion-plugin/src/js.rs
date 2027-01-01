//! QuickJS plugin engine for `.potext`-style JS translation plugins.
//!
//! Security posture (plugins are untrusted third-party code):
//! - hard memory cap (16 MiB) and stack cap on the runtime;
//! - interrupt handler enforces a wall-clock deadline per call, so an
//!   infinite loop is killed instead of hanging the worker;
//! - no filesystem / process / environment globals are exposed — the
//!   only host surface is `host.fetch` (size-capped, timed out),
//!   `host.base64Encode/Decode`, `host.sha256`, `host.kvGet/kvSet`;
//! - `utils.tauriFetch` shim maps the plugin API onto `host.fetch`.
//!
//! Supported plugin shape (documented subset of .potext):
//! `async function translate(text, from, to, options) { return "..."; }`
//! or a synchronous return. Promise results are pumped to completion.

use rquickjs::{Context, Function, Object, Runtime, Value};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Read;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const PLUGIN_MEMORY_LIMIT_BYTES: usize = 16 * 1024 * 1024;
pub const PLUGIN_STACK_LIMIT_BYTES: usize = 512 * 1024;
pub const PLUGIN_CALL_DEADLINE: Duration = Duration::from_secs(15);
const FETCH_CAP_BYTES: usize = 1 << 20;

#[derive(Debug, Clone, Deserialize)]
pub struct PotextManifest {
    pub id: String,
    #[serde(default)]
    pub display: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub plugin_type: String,
}

pub struct PluginEngine {
    runtime: Runtime,
    context: Context,
    deadline_ms: Arc<AtomicU64>,
    pub manifest: Option<PotextManifest>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

const PRELUDE: &str = r#"
// Compatibility shim: plugins call
// `await utils.tauriFetch(url, {method, headers, body})` and read `.data`.
var utils = {
  tauriFetch: async function (url, options) {
    options = options || {};
    var method = (options.method || 'GET').toUpperCase();
    var body = options.body ? JSON.stringify(options.body) : '';
    var headers = options.headers ? JSON.stringify(options.headers) : '{}';
    var r = host.fetch(url, method, body, headers);
    var data = r.body;
    try { data = JSON.parse(r.body); } catch (e) {}
    return { ok: r.ok, status: r.status, data: data };
  }
};
"#;

impl PluginEngine {
    pub fn new() -> Result<Self, String> {
        Self::with_network(true)
    }

    pub fn offline() -> Result<Self, String> {
        Self::with_network(false)
    }

    fn with_network(allow: bool) -> Result<Self, String> {
        let runtime = Runtime::new().map_err(|e| format!("quickjs runtime: {e}"))?;
        runtime.set_memory_limit(PLUGIN_MEMORY_LIMIT_BYTES);
        runtime.set_max_stack_size(PLUGIN_STACK_LIMIT_BYTES);
        let deadline_ms = Arc::new(AtomicU64::new(u64::MAX));
        let dl = deadline_ms.clone();
        runtime.set_interrupt_handler(Some(Box::new(move || now_ms() > dl.load(Ordering::SeqCst))));
        let context = Context::full(&runtime).map_err(|e| format!("quickjs context: {e}"))?;
        let engine = Self {
            runtime,
            context,
            deadline_ms,
            manifest: None,
        };
        engine.install_host(allow)?;
        engine.eval(PRELUDE)?;
        Ok(engine)
    }

    fn install_host(&self, allow: bool) -> Result<(), String> {
        let kv: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
        self.context.with(|ctx| {
            let host = Object::new(ctx.clone()).map_err(|e| e.to_string())?;

            let fetch = Function::new(
                ctx.clone(),
                move |url: String, method: String, body: String, headers_json: String| {
                    if !allow {
                        return Ok(FetchResult {
                            status: 0,
                            ok: false,
                            body: "Networking disabled".into(),
                        });
                    }
                    host_fetch(&url, &method, &body, &headers_json)
                },
            )
            .map_err(|e| e.to_string())?;
            host.set("fetch", fetch).map_err(|e| e.to_string())?;

            let b64e = Function::new(ctx.clone(), |s: String| base64_encode(s.as_bytes()))
                .map_err(|e| e.to_string())?;
            host.set("base64Encode", b64e).map_err(|e| e.to_string())?;
            let b64d = Function::new(ctx.clone(), |s: String| {
                base64_decode(&s)
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_default()
            })
            .map_err(|e| e.to_string())?;
            host.set("base64Decode", b64d).map_err(|e| e.to_string())?;

            let sha = Function::new(ctx.clone(), |s: String| {
                let digest = Sha256::digest(s.as_bytes());
                digest
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            })
            .map_err(|e| e.to_string())?;
            host.set("sha256", sha).map_err(|e| e.to_string())?;

            let kv_get = kv.clone();
            let get = Function::new(ctx.clone(), move |k: String| {
                kv_get.lock().unwrap().get(&k).cloned().unwrap_or_default()
            })
            .map_err(|e| e.to_string())?;
            host.set("kvGet", get).map_err(|e| e.to_string())?;
            let kv_set = kv.clone();
            let set = Function::new(ctx.clone(), move |k: String, v: String| {
                let mut store = kv_set.lock().unwrap();
                if k.len() <= 128
                    && v.len() <= 4096
                    && (store.len() < 128 || store.contains_key(&k))
                {
                    store.insert(k, v);
                }
            })
            .map_err(|e| e.to_string())?;
            host.set("kvSet", set).map_err(|e| e.to_string())?;

            ctx.globals().set("host", host).map_err(|e| e.to_string())?;
            Ok::<(), String>(())
        })
    }

    fn arm_deadline(&self, deadline: Duration) {
        self.deadline_ms
            .store(now_ms() + deadline.as_millis() as u64, Ordering::SeqCst);
    }
    fn disarm_deadline(&self) {
        self.deadline_ms.store(u64::MAX, Ordering::SeqCst);
    }

    /// Evaluate a script (plugin source). Deadline-guarded.
    pub fn eval(&self, code: &str) -> Result<(), String> {
        self.arm_deadline(PLUGIN_CALL_DEADLINE);
        let result = self.context.with(|ctx| {
            ctx.eval::<(), _>(code)
                .map_err(|e| format!("plugin eval: {e}"))
        });
        self.disarm_deadline();
        result
    }

    /// Evaluate an expression and return it as a string (tests/diagnostics).
    pub fn eval_string(&self, code: &str) -> Result<String, String> {
        self.arm_deadline(PLUGIN_CALL_DEADLINE);
        let result = self.context.with(|ctx| {
            let v: Value = ctx.eval(code).map_err(|e| format!("plugin eval: {e}"))?;
            value_to_string(&ctx, v)
        });
        self.disarm_deadline();
        result
    }

    /// Load a `.potext` package (zip with info.json + main.js).
    pub fn load_potext(&mut self, bytes: &[u8]) -> Result<PotextManifest, String> {
        if bytes.len() > 8 << 20 {
            return Err("potext archive exceeds 8 MiB".into());
        }
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
            .map_err(|e| format!("potext zip: {e}"))?;
        let mut manifest_json = String::new();
        let mut main_js = String::new();
        for i in 0..archive.len() {
            let file = archive
                .by_index(i)
                .map_err(|e| format!("potext entry: {e}"))?;
            let (target, limit) = match file.name().rsplit('/').next() {
                Some("info.json") => (&mut manifest_json, 64 * 1024),
                Some("main.js" | "index.js") => (&mut main_js, 2 * 1024 * 1024),
                _ => continue,
            };
            if !target.is_empty() || file.size() > limit || file.size() == 0 {
                return Err("potext: duplicate, empty or oversized entry".into());
            }
            file.take(limit + 1)
                .read_to_string(target)
                .map_err(|e| e.to_string())?;
            if target.len() as u64 > limit {
                return Err("potext entry too large".into());
            }
        }
        if main_js.is_empty() {
            return Err("potext: no main.js/index.js in package".into());
        }
        let manifest: PotextManifest = if manifest_json.is_empty() {
            PotextManifest {
                id: "unknown".into(),
                display: String::new(),
                version: String::new(),
                plugin_type: "translate".into(),
            }
        } else {
            serde_json::from_str(&manifest_json).map_err(|e| format!("potext info.json: {e}"))?
        };
        self.eval(&main_js)?;
        self.manifest = Some(manifest.clone());
        Ok(manifest)
    }

    /// Call the plugin's `translate(text, from, to, {})`.
    ///
    /// Async handling: the call is wrapped in JS so a returned Promise
    /// writes its settlement into globals; Rust then pumps the job queue
    /// *outside* `context.with` (rquickjs borrows the runtime inside).
    pub fn call_translate(&self, text: &str, from: &str, to: &str) -> Result<String, String> {
        let script = format!(
            "globalThis.__fusion_done=false; globalThis.__fusion_result=null; \
             globalThis.__fusion_error=null; \
             try {{ \
               var __r = translate({}, {}, {}, {{}}); \
               if (__r && typeof __r.then === 'function') {{ \
                 __r.then(function(v){{ globalThis.__fusion_result=v; globalThis.__fusion_done=true; }}, \
                          function(e){{ globalThis.__fusion_error=String(e); globalThis.__fusion_done=true; }}); \
               }} else {{ globalThis.__fusion_result=__r; globalThis.__fusion_done=true; }} \
             }} catch (e) {{ globalThis.__fusion_error=String(e); globalThis.__fusion_done=true; }}",
            serde_json::to_string(text).unwrap(),
            serde_json::to_string(from).unwrap(),
            serde_json::to_string(to).unwrap(),
        );
        // Verify translate exists first for a clear error.
        if self.eval_string("typeof translate")? != "function" {
            return Err("plugin: no global translate() function".into());
        }
        self.eval(&script)?;
        let started = Instant::now();
        loop {
            let done = self.eval_string("String(globalThis.__fusion_done)")?;
            if done == "true" {
                break;
            }
            if started.elapsed() > PLUGIN_CALL_DEADLINE {
                return Err("plugin: deadline exceeded".into());
            }
            self.arm_deadline(PLUGIN_CALL_DEADLINE.saturating_sub(started.elapsed()));
            let status = self.runtime.execute_pending_job();
            self.disarm_deadline();
            match status {
                Ok(true) => continue,
                Ok(false) => {
                    std::thread::sleep(Duration::from_millis(5));
                    if started.elapsed() > Duration::from_millis(500)
                        && self.eval_string("String(globalThis.__fusion_done)")? != "true"
                    {
                        // No jobs left and not settled: e.g. awaiting a
                        // fetch that already returned synchronously would
                        // have queued a job; anything else never settles.
                        return Err("plugin: promise never settles".into());
                    }
                }
                Err(e) => return Err(format!("plugin job: {e}")),
            }
        }
        let error = self.eval_string(
            "globalThis.__fusion_error === null ? '' : String(globalThis.__fusion_error)",
        )?;
        if !error.is_empty() {
            return Err(format!("plugin translate: {error}"));
        }
        self.eval_string(
            "typeof globalThis.__fusion_result === 'string' \
             ? globalThis.__fusion_result \
             : JSON.stringify(globalThis.__fusion_result)",
        )
    }
}

fn value_to_string<'js>(ctx: &rquickjs::Ctx<'js>, value: Value<'js>) -> Result<String, String> {
    if let Some(s) = value.as_string() {
        return s.to_string().map_err(|e| e.to_string());
    }
    if value.is_null() || value.is_undefined() {
        return Err("plugin returned null/undefined".into());
    }
    // Objects: JSON.stringify for a useful representation.
    let json: Object = ctx.globals().get("JSON").map_err(|e| e.to_string())?;
    let stringify: Function = json.get("stringify").map_err(|e| e.to_string())?;
    let s: String = stringify.call((value,)).map_err(|e| e.to_string())?;
    Ok(s)
}

/// host.fetch: synchronous, https/http only, size-capped, timed out.
/// Returns a JS object {status, ok, body} via a JSON string the prelude
/// could parse — instead we return a small struct through serde-like
/// manual object construction in the closure wrapper below.
fn host_fetch(
    url: &str,
    method: &str,
    body: &str,
    headers_json: &str,
) -> rquickjs::Result<FetchResult> {
    let result = do_fetch(url, method, body, headers_json).unwrap_or_else(|e| FetchResult {
        status: 0,
        ok: false,
        body: e,
    });
    Ok(result)
}

#[derive(Debug)]
pub struct FetchResult {
    pub status: u16,
    pub ok: bool,
    pub body: String,
}

impl<'js> rquickjs::IntoJs<'js> for FetchResult {
    fn into_js(self, ctx: &rquickjs::Ctx<'js>) -> rquickjs::Result<Value<'js>> {
        let obj = Object::new(ctx.clone())?;
        obj.set("status", self.status)?;
        obj.set("ok", self.ok)?;
        obj.set("body", self.body)?;
        Ok(obj.into_value())
    }
}

/// SSRF guard: plugins must not reach localhost / LAN / link-local
/// services (including FusionDesk's own RPC on 127.0.0.1:60828).
pub fn is_private_host(url: &str) -> bool {
    let authority = url
        .split("://")
        .nth(1)
        .unwrap_or("")
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or("");
    let host = match host.strip_prefix('[').and_then(|h| h.split(']').next()) {
        Some(v6) => v6.to_ascii_lowercase(),
        None => host.split(':').next().unwrap_or("").to_ascii_lowercase(),
    };
    if host == "localhost" || host.ends_with(".local") || host == "::1" {
        return true;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => {
                v4.is_private() || v4.is_loopback() || v4.is_link_local() || v4.is_unspecified()
            }
            std::net::IpAddr::V6(v6) => {
                v6.is_loopback() || v6.is_unspecified() || (v6.segments()[0] & 0xfe00) == 0xfc00
            }
        };
    }
    false
}

fn do_fetch(
    url: &str,
    method: &str,
    body: &str,
    headers_json: &str,
) -> Result<FetchResult, String> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err("host.fetch: only http(s) URLs allowed".into());
    }
    if is_private_host(url) {
        return Err("host.fetch: private/localhost hosts blocked (SSRF guard)".into());
    }
    let mut builder = ureq::AgentBuilder::new()
        .redirects(0)
        .timeout_connect(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .user_agent("FusionDesk-Plugin/0.3");
    if let Ok(proxy) = std::env::var("HTTPS_PROXY").or_else(|_| std::env::var("https_proxy")) {
        if let Ok(p) = ureq::Proxy::new(&proxy) {
            builder = builder.proxy(p);
        }
    }
    let agent = builder.build();
    let mut req = agent.request(method, url);
    if let Ok(headers) = serde_json::from_str::<HashMap<String, String>>(headers_json) {
        for (k, v) in headers {
            // Never let plugins set credentials for our own RPC or hosts.
            if k.eq_ignore_ascii_case("host") {
                continue;
            }
            req = req.set(&k, &v);
        }
    }
    let resp = if body.is_empty() {
        req.call()
    } else {
        req.set("Content-Type", "application/json")
            .send_string(body)
    };
    match resp {
        Ok(r) => {
            let status = r.status();
            let mut buf = Vec::new();
            r.into_reader()
                .take(FETCH_CAP_BYTES as u64 + 1)
                .read_to_end(&mut buf)
                .map_err(|e| format!("host.fetch read: {e}"))?;
            if buf.len() > FETCH_CAP_BYTES {
                return Err("host.fetch: response exceeds 1 MiB cap".into());
            }
            Ok(FetchResult {
                status,
                ok: (200..300).contains(&status),
                body: String::from_utf8_lossy(&buf).into_owned(),
            })
        }
        Err(ureq::Error::Status(code, r)) => {
            let mut buf = Vec::new();
            let _ = r.into_reader().take(64 * 1024).read_to_end(&mut buf);
            Ok(FetchResult {
                status: code,
                ok: false,
                body: String::from_utf8_lossy(&buf).into_owned(),
            })
        }
        Err(e) => Err(format!("host.fetch: {e}")),
    }
}

// ---------- base64 (no extra dependency) ----------

const B64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        out.push(B64[(b[0] >> 2) as usize] as char);
        out.push(B64[(((b[0] & 3) << 4) | (b[1] >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            B64[(((b[1] & 0xF) << 2) | (b[2] >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            B64[(b[2] & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

pub fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut table = [255u8; 256];
    for (i, &c) in B64.iter().enumerate() {
        table[c as usize] = i as u8;
    }
    let bytes: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if bytes.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks(4) {
        let mut vals = [0u8; 4];
        let mut pad = 0;
        for (i, &c) in chunk.iter().enumerate() {
            if c == b'=' {
                pad += 1;
            } else {
                if table[c as usize] == 255 {
                    return None;
                }
                vals[i] = table[c as usize];
            }
        }
        out.push((vals[0] << 2) | (vals[1] >> 4));
        if pad < 2 {
            out.push(((vals[1] & 0xF) << 4) | (vals[2] >> 2));
        }
        if pad < 1 {
            out.push(((vals[2] & 3) << 6) | vals[3]);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_and_async_translate() {
        let engine = PluginEngine::new().unwrap();
        engine
            .eval("function translate(text, from, to) { return '[' + to + '] ' + text; }")
            .unwrap();
        assert_eq!(
            engine.call_translate("hello", "en", "zh").unwrap(),
            "[zh] hello"
        );

        let engine = PluginEngine::new().unwrap();
        engine
            .eval("async function translate(text) { const r = await Promise.resolve(text); return r.toUpperCase(); }")
            .unwrap();
        assert_eq!(engine.call_translate("hello", "en", "zh").unwrap(), "HELLO");
    }

    #[test]
    fn host_surface_and_no_dangerous_globals() {
        let engine = PluginEngine::new().unwrap();
        assert_eq!(engine.eval_string("typeof process").unwrap(), "undefined");
        assert_eq!(engine.eval_string("typeof require").unwrap(), "undefined");
        assert_eq!(
            engine.eval_string("host.base64Encode('hello')").unwrap(),
            "aGVsbG8="
        );
        assert_eq!(
            engine.eval_string("host.base64Decode('aGVsbG8=')").unwrap(),
            "hello"
        );
        assert_eq!(
            engine.eval_string("host.sha256('abc')").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        engine.eval("host.kvSet('k','v')").unwrap();
        assert_eq!(engine.eval_string("host.kvGet('k')").unwrap(), "v");
        assert_eq!(
            engine.eval_string("typeof utils.tauriFetch").unwrap(),
            "function"
        );
    }

    #[test]
    fn infinite_loop_interrupted() {
        let engine = PluginEngine::new().unwrap();
        engine.arm_deadline(Duration::from_millis(300));
        let started = Instant::now();
        let result = engine
            .context
            .with(|ctx| ctx.eval::<(), _>("while (true) {}"));
        engine.disarm_deadline();
        assert!(result.is_err(), "infinite loop must be interrupted");
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn memory_bomb_capped() {
        let engine = PluginEngine::new().unwrap();
        engine.arm_deadline(Duration::from_secs(10));
        let result = engine.context.with(|ctx| {
            ctx.eval::<(), _>(
                "var a=[]; while(true){ a.push(new Array(100000).fill('xxxxxxxxxx')); }",
            )
        });
        engine.disarm_deadline();
        assert!(result.is_err(), "memory bomb must hit the 16 MiB cap");
    }

    #[test]
    fn potext_package_loads() {
        use std::io::Write;
        let mut buf = Vec::new();
        {
            let mut zip = zip::ZipWriter::new(std::io::Cursor::new(&mut buf));
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("info.json", opts).unwrap();
            zip.write_all(
                br#"{"id":"demo","display":"Demo","version":"1.0","plugin_type":"translate"}"#,
            )
            .unwrap();
            zip.start_file("main.js", opts).unwrap();
            zip.write_all(b"async function translate(text, from, to) { return text + '!'; }")
                .unwrap();
            zip.finish().unwrap();
        }
        let mut engine = PluginEngine::new().unwrap();
        let manifest = engine.load_potext(&buf).unwrap();
        assert_eq!(manifest.id, "demo");
        assert_eq!(engine.call_translate("hi", "en", "zh").unwrap(), "hi!");
    }

    #[test]
    fn fetch_ssrf_guard() {
        assert!(is_private_host(
            "http://127.0.0.1:60828/selection_translate"
        ));
        assert!(is_private_host("http://localhost/admin"));
        assert!(is_private_host("https://192.168.1.1/"));
        assert!(is_private_host("http://10.0.0.5/"));
        assert!(is_private_host("http://[::1]/"));
        assert!(!is_private_host("https://api.deepseek.com/v1"));
        assert!(!is_private_host("https://translate.googleapis.com/x"));
    }

    #[test]
    fn base64_round_trip() {
        for s in ["", "f", "fo", "foo", "hello world", "你好世界"] {
            assert_eq!(
                base64_decode(&base64_encode(s.as_bytes())).unwrap(),
                s.as_bytes()
            );
        }
        assert!(base64_decode("!!!").is_none());
    }
}

/// Only a deployment-configured, hash-pinned plugin may run. No network is
/// exposed to this runtime and no user-supplied path comes from the RPC.
pub fn local_translation(text: &str, from: &str, to: &str) -> Result<String, String> {
    let path = std::path::PathBuf::from(
        std::env::var_os("FUSIONDESK_POTEXT").ok_or("No local plugin configured")?,
    );
    if !path.is_absolute()
        || path.extension().and_then(|v| v.to_str()) != Some("potext")
        || !std::fs::symlink_metadata(&path).is_ok_and(|s| s.is_file())
    {
        return Err("Invalid local plugin".into());
    }
    let hash = std::env::var("FUSIONDESK_POTEXT_SHA256").map_err(|_| "Missing plugin hash")?;
    let mut data = Vec::new();
    std::fs::File::open(path)
        .map_err(|e| e.to_string())?
        .take((8 << 20) + 1)
        .read_to_end(&mut data)
        .map_err(|e| e.to_string())?;
    if !format!("{:x}", Sha256::digest(&data)).eq_ignore_ascii_case(&hash) {
        return Err("Local plugin integrity mismatch".into());
    }
    let mut engine = PluginEngine::offline()?;
    let manifest = engine.load_potext(&data)?;
    if manifest.id.is_empty()
        || manifest.id == "unknown"
        || !matches!(manifest.plugin_type.as_str(), "translate" | "")
    {
        return Err("Invalid translation plugin manifest".into());
    }
    engine.call_translate(text, from, to)
}
