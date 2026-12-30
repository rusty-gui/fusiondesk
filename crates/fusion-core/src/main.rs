//! fusion-core entry point. One binary, many roles:
//!   fusiondesk                -> resident micro-kernel (default)
//!   fusiondesk --role=capture -> capture worker (M2)
//!   fusiondesk --role=ocr     -> OCR worker (M4) ...

use fusion_core::features::{FeatureManager, FeaturesFile, CATALOGUE};
use fusion_core::rpc::{self, Request};
use fusion_proto::WorkerKind;
use std::sync::{Arc, Mutex};

fn config_path() -> std::path::PathBuf {
    if let Ok(p) = std::env::var("FUSIONDESK_CONFIG") {
        return p.into();
    }
    let base = std::env::var("APPDATA")
        .or_else(|_| std::env::var("XDG_CONFIG_HOME"))
        .unwrap_or_else(|_| ".".into());
    std::path::Path::new(&base)
        .join("FusionDesk")
        .join("features.json")
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let role = args
        .iter()
        .find_map(|a| a.strip_prefix("--role="))
        .and_then(WorkerKind::from_role_arg)
        .unwrap_or(WorkerKind::Core);

    match role {
        WorkerKind::Core => run_core(),
        WorkerKind::Capture => {
            if let Err(e) = fusion_capture::run() {
                eprintln!("fusion-capture: {e}");
                std::process::exit(1);
            }
        }
        WorkerKind::Plugin => {
            if let Err(e) = fusion_plugin::run() {
                eprintln!("fusion-plugin: {e}");
                std::process::exit(1);
            }
        }
        WorkerKind::Ui => run_ui(),
        WorkerKind::Media => {
            if let Err(e) = fusion_media::run() {
                eprintln!("fusion-media: {e}");
                std::process::exit(1);
            }
        }
        WorkerKind::Ocr => {
            if let Err(e) = fusion_ocr::worker::run() {
                eprintln!("fusion-ocr: {e}");
                std::process::exit(1);
            }
        }
    }
}

/// UI worker: reads one JSON line on stdin describing the page, then
/// shows the WebView window. Exits after close + retention (balanced),
/// returning all WebView memory to the OS.
fn run_ui() {
    use std::io::BufRead;
    let mut line = String::new();
    let _ = std::io::stdin().lock().read_line(&mut line);
    let payload: serde_json::Value =
        serde_json::from_str(&line).unwrap_or_else(|_| serde_json::json!({}));
    let page = payload
        .get("page")
        .and_then(|p| p.as_str())
        .unwrap_or("translate");
    let mode = fusion_ui::UiMode::from_str(
        payload
            .get("ui_mode")
            .and_then(|m| m.as_str())
            .unwrap_or("balanced"),
    )
    .unwrap_or_default();
    let motion = payload
        .get("motion_mode")
        .and_then(|m| m.as_str())
        .unwrap_or("full")
        .to_string();
    let html = if page == "skin_editor" {
        let tokens = serde_json::to_string(&fusion_theme::default_dark()).unwrap_or_default();
        fusion_ui::pages::skin_editor_page(&tokens, &motion)
    } else if page == "settings" {
        let cfg = FeaturesFile::load(&config_path()).unwrap_or_default();
        let motion = cfg.motion_mode.clone();
        let features: Vec<(String, bool)> = CATALOGUE
            .iter()
            .map(|spec| {
                let enabled = cfg.features.get(spec.id).map(|c| c.enabled).unwrap_or(spec.default_enabled);
                (spec.id.to_string(), enabled)
            })
            .collect();
        fusion_ui::pages::settings_page(mode.as_str(), &motion, &features)
    } else {
        let state: fusion_ui::pages::TranslatePageState = serde_json::from_value(
            payload.get("state").cloned().unwrap_or_default(),
        )
        .unwrap_or(fusion_ui::pages::TranslatePageState {
            original: String::new(),
            from: "auto".into(),
            to: "zh-CN".into(),
            cards: Vec::new(),
        });
        fusion_ui::pages::translate_page(&state, &motion)
    };
    #[cfg(feature = "webview")]
    {
        let theme = fusion_theme::default_dark();
        if let Err(e) = fusion_ui::webview::run_window("FusionDesk", html, mode, &theme, |msg| {
            handle_ui_ipc(&msg);
        }) {
            eprintln!("fusion-ui: {e}");
            std::process::exit(1);
        }
    }
    #[cfg(not(feature = "webview"))]
    {
        let _ = html;
        eprintln!("fusion-ui: built without webview feature; rebuild with --features webview");
        std::process::exit(1);
    }
}

/// UI IPC: skin export writes a .fskin beside the config; other
/// messages are logged (copy/tts handled by their workers).
fn handle_ui_ipc(msg: &str) {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(msg) else {
        eprintln!("fusion-ui ipc: {msg}");
        return;
    };
    if v.get("cmd").and_then(|c| c.as_str()) == Some("export_skin") {
        let manifest: fusion_theme::fskin::SkinManifest =
            serde_json::from_value(v.get("manifest").cloned().unwrap_or_default())
                .unwrap_or_default();
        let tokens: Result<fusion_proto::ThemeTokens, String> =
            serde_json::from_value(v.get("tokens").cloned().unwrap_or_default())
                .map_err(|e| e.to_string());
        match tokens.and_then(|t| {
            fusion_theme::fskin::export_fskin(&manifest, &t).map_err(|e| e.to_string())
        }) {
            Ok(bytes) => {
                let dir = config_path()
                    .parent()
                    .map(|p| p.join("skins"))
                    .unwrap_or_else(|| std::path::PathBuf::from("skins"));
                let _ = std::fs::create_dir_all(&dir);
                let safe: String = manifest
                    .name
                    .chars()
                    .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
                    .collect();
                let path = dir.join(format!("{}.fskin", if safe.is_empty() { "skin".into() } else { safe }));
                match std::fs::write(&path, bytes) {
                    Ok(()) => eprintln!("fusion-ui: skin exported to {}", path.display()),
                    Err(e) => eprintln!("fusion-ui: skin export write: {e}"),
                }
            }
            Err(e) => eprintln!("fusion-ui: skin export: {e}"),
        }
    } else {
        // Unified UI command path: forward to core RPC (token-authenticated)
        // so feature toggles / ui_mode persist through the same code path
        // as external callers. Copy/tts are handled by core routes below.
        let cmd = v.get("cmd").and_then(|c| c.as_str()).unwrap_or("");
        let result = match cmd {
            "feature_enable" | "feature_disable" => {
                let id = v.get("id").and_then(|i| i.as_str()).unwrap_or("");
                let action = if cmd == "feature_enable" { "enable" } else { "disable" };
                rpc_call(&format!("/feature/{action}?id={id}"), None)
            }
            "ui_mode" => {
                let mode = v.get("mode").and_then(|m| m.as_str()).unwrap_or("balanced");
                rpc_call("/ui/mode", Some(serde_json::json!({"mode": mode})))
            }
            "motion_mode" => {
                let mode = v.get("mode").and_then(|m| m.as_str()).unwrap_or("full");
                rpc_call("/ui/motion", Some(serde_json::json!({"mode": mode})))
            }
            "copy" | "tts" | "translate_retry" => {
                rpc_call("/ui/command", Some(v.clone()))
            }
            _ => Err(format!("unknown ui cmd {cmd}")),
        };
        match result {
            Ok(resp) => eprintln!("fusion-ui ipc {cmd}: {resp}"),
            Err(e) => eprintln!("fusion-ui ipc {cmd} failed: {e}"),
        }
    }
}

fn rpc_call(path: &str, body: Option<serde_json::Value>) -> Result<String, String> {
    use std::io::{Read, Write};
    let token = rpc_token();
    let mut stream = std::net::TcpStream::connect(rpc::RPC_ADDR)
        .map_err(|e| format!("core rpc unreachable: {e}"))?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
    let req = match &body {
        Some(b) => {
            let text = b.to_string();
            format!("POST {path} HTTP/1.1\r\nHost: localhost\r\nX-FusionDesk-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len())
        }
        None => format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nX-FusionDesk-Token: {token}\r\nConnection: close\r\n\r\n"),
    };
    stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    let mut resp = String::new();
    stream.read_to_string(&mut resp).map_err(|e| e.to_string())?;
    if resp.contains(" 200 ") { Ok(resp) } else { Err(resp) }
}

fn spawn_ui(mut payload: serde_json::Value) -> Result<(), String> {
    use std::io::Write;
    // Inject persisted motion (and ui) mode so every page honors the
    // user's setting without each caller threading config through.
    if payload.get("motion_mode").is_none() || payload.get("ui_mode").is_none() {
        let cfg = FeaturesFile::load(&config_path()).unwrap_or_default();
        if let Some(obj) = payload.as_object_mut() {
            obj.entry("motion_mode")
                .or_insert_with(|| serde_json::json!(cfg.motion_mode));
            obj.entry("ui_mode")
                .or_insert_with(|| serde_json::json!(cfg.memory_profile));
        }
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut child = std::process::Command::new(exe)
        .arg("--role=ui")
        .stdin(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn ui: {e}"))?;
    if let Some(stdin) = child.stdin.as_mut() {
        let _ = writeln!(stdin, "{payload}");
    }
    Ok(())
}

fn rpc_token() -> String {
    // Per-install token beside the config; external callers (Pot compat,
    // SnipDo) read it from there and send X-FusionDesk-Token.
    let dir = config_path().parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let path = dir.join("rpc-token");
    if let Ok(t) = std::fs::read_to_string(&path) {
        let t = t.trim().to_string();
        if t.len() >= 32 { return t; }
    }
    let mut buf = [0u8; 24];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| { use std::io::Read; f.read_exact(&mut buf) })
        .is_ok();
    if !filled {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0) ^ (std::process::id() as u128) << 64;
        for (i, b) in buf.iter_mut().enumerate() {
            *b = (seed >> ((i % 16) * 8)) as u8 ^ (i as u8).wrapping_mul(167);
        }
    }
    let token: String = buf.iter().map(|b| format!("{b:02x}")).collect();
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::fs::write(&path, &token);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    token
}

fn persist_features(manager: &FeatureManager, profile: Option<&str>, theme: Option<&str>) {
    let path = config_path();
    let mut cfg = FeaturesFile::load(&path).unwrap_or_default();
    for (id, entry) in &manager.entries {
        let c = cfg.features.entry(id.to_string()).or_insert_with(|| {
            fusion_core::features::FeatureConfig { enabled: false, hotkey: None, installed: false }
        });
        c.enabled = entry.state != fusion_core::features::FeatureState::Disabled;
    }
    if let Some(p) = profile { cfg.memory_profile = p.to_string(); }
    if let Some(t) = theme { cfg.theme_id = t.to_string(); }
    if let Err(e) = cfg.save(&path) {
        eprintln!("fusion-core: persist features: {e}");
    }
}

fn persist_motion(mode: &str) {
    let path = config_path();
    let mut cfg = FeaturesFile::load(&path).unwrap_or_default();
    cfg.motion_mode = mode.to_string();
    if let Err(e) = cfg.save(&path) {
        eprintln!("fusion-core: persist motion: {e}");
    }
}

fn run_core() {
    let _ = rpc::EXPECTED_TOKEN.set(rpc_token());
    let cfg = FeaturesFile::load(&config_path()).unwrap_or_default();
    let manager = Arc::new(Mutex::new(FeatureManager::from_config(&cfg)));
    let guard = std::sync::Arc::new(fusion_core::platform::WorkerGuard::new().ok());

    // Theme broadcast skeleton (M2): version bumps on /theme/set; workers
    // learn it via IPC ThemeUpdated events (proto) — transport lands with
    // the named-pipe channel, the versioning contract is fixed now.
    let theme_version = Arc::new(std::sync::atomic::AtomicU64::new(1));
    let tv = theme_version.clone();

    // Native tray + hotkeys (Windows): enabled features only.
    #[cfg(windows)]
    {
        let bindings: Vec<(String, String)> = {
            let m = manager.lock().unwrap();
            CATALOGUE
                .iter()
                .filter(|s| m.state(s.id) != Some(fusion_core::features::FeatureState::Disabled))
                .filter_map(|s| s.default_hotkey.map(|h| (s.id.to_string(), h.to_string())))
                .collect()
        };
        let mut bindings = bindings;
        bindings.push((
            "theme.reset".to_string(),
            fusion_theme::fskin::RESET_HOTKEY.to_string(),
        ));
        let rx = fusion_core::platform::win_native::start(bindings);
        let mgr_events = manager.clone();
        let guard_events = guard.clone();
        std::thread::spawn(move || {
            use fusion_core::platform::win_native::NativeEvent;
            for ev in rx {
                let start_capture = match &ev {
                    NativeEvent::Hotkey(f) => f == "capture.basic",
                    NativeEvent::TrayCapture => true,
                    NativeEvent::TrayExit => false,
                };
                if start_capture {
                    let mut m = mgr_events.lock().unwrap();
                    m.reap_dead_workers();
                    // Fresh capture every time; an existing pin process
                    // does not block a new capture (reentrant pin).
                    if m.ensure_ready("capture.basic").is_ok() {
                        match fusion_core::platform::spawn_worker(WorkerKind::Capture) {
                            Ok(child) => {
                                if let Some(g) = guard_events.as_ref() { let _ = g.adopt(&child); }
                                m.track_worker(WorkerKind::Capture, child);
                            }
                            Err(e) => eprintln!("fusion-core: spawn capture: {e}"),
                        }
                    }
                } else if let NativeEvent::Hotkey(feature) = &ev {
                    if feature == "translate.selection" {
                        // Fire-and-forget via RPC loopback so the same
                        // path serves hotkey, Pot compat and SnipDo.
                        std::thread::spawn(|| {
                            use std::io::{Read, Write};
                            if let Ok(mut s) = std::net::TcpStream::connect(rpc::RPC_ADDR) {
                                let token = rpc::EXPECTED_TOKEN.get().cloned().unwrap_or_default();
                                let _ = s.write_all(format!(
                                    "GET /selection_translate HTTP/1.1\r\nHost: localhost\r\nX-FusionDesk-Token: {token}\r\nConnection: close\r\n\r\n"
                                ).as_bytes());
                                let mut buf = String::new();
                                let _ = s.read_to_string(&mut buf);
                            }
                        });
                    } else if feature == "theme.reset" {
                        let _ = fusion_theme::fskin::reset_to_default();
                        eprintln!("fusion-core: theme reset to default (emergency hotkey)");
                    } else {
                        eprintln!("fusion-core: hotkey {feature}");
                    }
                } else if ev == NativeEvent::TrayExit {
                    mgr_events.lock().unwrap().kill_all_workers();
                    std::process::exit(0);
                }
            }
        });
    }

    let plugin = Arc::new(fusion_core::plugin_client::PluginClient::new());
    let mgr = manager.clone();
    let plugin_rpc = plugin.clone();
    let guard_rpc = guard.clone();
    let handler: Arc<rpc::Handler> = Arc::new(Box::new(move |req: &Request| {
        match req.path.as_str() {
            "/health" => (
                200,
                format!(
                    "{{\"name\":\"fusiondesk\",\"version\":\"{}\",\"milestone\":\"M5\"}}",
                    env!("CARGO_PKG_VERSION")
                ),
            ),
            "/feature/list" => {
                let m = mgr.lock().unwrap();
                let items: Vec<String> = CATALOGUE
                    .iter()
                    .map(|s| {
                        let state = format!("{:?}", m.state(s.id).unwrap());
                        format!(
                            "{{\"id\":\"{}\",\"worker\":\"{}\",\"state\":\"{}\"}}",
                            s.id,
                            s.worker.role_arg(),
                            state
                        )
                    })
                    .collect();
                (200, format!("{{\"features\":[{}]}}", items.join(",")))
            }
            "/feature/enable" | "/feature/disable" => {
                let Some(id) = rpc::query_param(&req.query, "id") else {
                    return (400, serde_json::json!({"error": "missing ?id="}).to_string());
                };
                let mut m = mgr.lock().unwrap();
                let result = if req.path.ends_with("enable") {
                    m.enable(&id).map(|_| Vec::new())
                } else {
                    m.disable(&id)
                };
                match result {
                    Ok(_) => {
                        persist_features(&m, None, None);
                        (200, serde_json::json!({"ok": true, "id": id}).to_string())
                    }
                    Err(e) => (400, serde_json::json!({"error": e.to_string()}).to_string()),
                }
            }
            "/capture" => {
                let mut m = mgr.lock().unwrap();
                m.reap_dead_workers();
                match m.ensure_ready("capture.basic") {
                    Ok(_) => match fusion_core::platform::spawn_worker(WorkerKind::Capture) {
                        Ok(child) => {
                            let pid = child.id();
                            if let Some(g) = guard_rpc.as_ref() { let _ = g.adopt(&child); }
                            m.track_worker(WorkerKind::Capture, child);
                            (200, serde_json::json!({"ok": true, "pid": pid}).to_string())
                        }
                        Err(e) => (500, serde_json::json!({"error": e.to_string()}).to_string()),
                    },
                    Err(e) => (400, serde_json::json!({"error": e.to_string()}).to_string()),
                }
            }
            "/theme/set" => {
                // M1: validate + compile tokens to CSS vars; broadcasting to
                // workers lands with capture/ui in M2/M3.
                let theme_id = rpc::query_param(&req.query, "id").unwrap_or_else(|| "default-dark".into());
                let dark = theme_id != "default-light";
                let tokens = if dark {
                    fusion_theme::default_dark()
                } else {
                    fusion_theme::default_light()
                };
                match fusion_theme::validate(&tokens) {
                    Ok(()) => {
                        persist_features(&mgr.lock().unwrap(), None, Some(&theme_id));
                        let version = tv.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                        (
                            200,
                            format!(
                                "{{\"ok\":true,\"theme_version\":{version},\"css_vars_bytes\":{}}}",
                                fusion_theme::tokens_to_css_vars(&tokens).len()
                            ),
                        )
                    }
                    Err(e) => (400, format!("{{\"error\":\"{e}\"}}")),
                }
            }
            "/translate" => {
                let body: serde_json::Value =
                    serde_json::from_str(&req.body).unwrap_or_else(|_| serde_json::json!({}));
                let payload = serde_json::json!({
                    "cmd": "translate",
                    "text": body.get("text").and_then(|t| t.as_str()).unwrap_or(""),
                    "from": body.get("from").and_then(|t| t.as_str()).unwrap_or("auto"),
                    "to": body.get("to").and_then(|t| t.as_str()).unwrap_or("zh-CN"),
                });
                match plugin_rpc.request(&payload) {
                    Ok(resp) => (200, resp.to_string()),
                    Err(e) => (500, format!("{{\"error\":\"{e}\"}}")),
                }
            }
            "/selection_translate" => {
                let payload = serde_json::json!({
                    "cmd": "selection_translate",
                    "from": rpc::query_param(&req.query, "from").unwrap_or_else(|| "auto".into()),
                    "to": rpc::query_param(&req.query, "to").unwrap_or_else(|| "zh-CN".into()),
                });
                match plugin_rpc.request_idempotent(&payload, false) {
                    Ok(resp) => {
                        // Show the translate window when we have outcomes.
                        if resp.get("outcomes").is_some() {
                            let cards: Vec<serde_json::Value> = resp["outcomes"]
                                .as_array()
                                .map(|arr| {
                                    arr.iter()
                                        .map(|o| {
                                            serde_json::json!({
                                                "instance": o["instance"],
                                                "ok": o["ok"],
                                                "text": o["text"],
                                                "error": o["error"],
                                                "elapsed_ms": o["elapsed_ms"],
                                            })
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            let _ = spawn_ui(serde_json::json!({
                                "page": "translate",
                                "ui_mode": "balanced",
                                "state": {
                                    "original": resp["original"],
                                    "from": "auto",
                                    "to": "zh-CN",
                                    "cards": cards,
                                },
                            }));
                        }
                        (200, resp.to_string())
                    }
                    Err(e) => (500, format!("{{\"error\":\"{e}\"}}")),
                }
            }
            "/input_translate" => {
                match spawn_ui(serde_json::json!({"page": "translate", "ui_mode": "balanced", "state": {"original": "", "from": "auto", "to": "zh-CN", "cards": []}})) {
                    Ok(()) => (200, "{\"ok\":true}".into()),
                    Err(e) => (500, format!("{{\"error\":\"{e}\"}}")),
                }
            }
            "/ui/mode" => {
                let body: serde_json::Value =
                    serde_json::from_str(&req.body).unwrap_or_else(|_| serde_json::json!({}));
                let mode = body.get("mode").and_then(|m| m.as_str()).unwrap_or("balanced");
                if !["strict", "balanced", "warm"].contains(&mode) {
                    return (400, serde_json::json!({"error": "invalid ui mode"}).to_string());
                }
                persist_features(&mgr.lock().unwrap(), Some(mode), None);
                (200, serde_json::json!({"ok": true, "mode": mode}).to_string())
            }
            "/ui/motion" => {
                let body: serde_json::Value =
                    serde_json::from_str(&req.body).unwrap_or_else(|_| serde_json::json!({}));
                let mode = body.get("mode").and_then(|m| m.as_str()).unwrap_or("full");
                if fusion_proto::MotionMode::from_str(mode).is_none() {
                    return (400, serde_json::json!({"error": "invalid motion mode"}).to_string());
                }
                persist_motion(mode);
                (200, serde_json::json!({"ok": true, "mode": mode}).to_string())
            }
            "/ui/command" => {
                // copy / tts / translate_retry from the WebView. Copy uses
                // the platform clipboard on Windows; elsewhere it is an
                // explicit error (never a fake success). TTS forwards to
                // the OCR worker's tts command via a one-shot role spawn
                // is deferred; report honestly.
                let body: serde_json::Value =
                    serde_json::from_str(&req.body).unwrap_or_else(|_| serde_json::json!({}));
                let cmd = body.get("cmd").and_then(|c| c.as_str()).unwrap_or("");
                match cmd {
                    "copy" => {
                        let text = body.get("text").and_then(|t| t.as_str()).unwrap_or("");
                        match copy_text_to_clipboard(text) {
                            Ok(()) => (200, serde_json::json!({"ok": true}).to_string()),
                            Err(e) => (500, serde_json::json!({"ok": false, "error": e}).to_string()),
                        }
                    }
                    "tts" => {
                        let text = body.get("text").and_then(|t| t.as_str()).unwrap_or("");
                        match fusion_ocr::tts::speak(text, &fusion_ocr::tts::TtsConfig::default()) {
                            Ok(()) => (200, serde_json::json!({"ok": true}).to_string()),
                            Err(e) => (500, serde_json::json!({"ok": false, "error": e}).to_string()),
                        }
                    }
                    _ => (501, serde_json::json!({"ok": false, "error": "not_implemented", "cmd": cmd}).to_string()),
                }
            }
            _ => (
                501,
                serde_json::json!({"error": "not_implemented", "route": req.path}).to_string(),
            ),
        }
    }));

    match std::net::TcpListener::bind(rpc::RPC_ADDR) {
        Ok(listener) => {
            eprintln!("fusion-core listening on http://{}", rpc::RPC_ADDR);
            rpc::serve(listener, handler);
        }
        Err(e) => {
            eprintln!("fusion-core: cannot bind {}: {e}", rpc::RPC_ADDR);
            std::process::exit(1);
        }
    }
}

fn copy_text_to_clipboard(text: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        // CF_UNICODETEXT via Win32; allocate first, only then empty the
        // clipboard so a failure never destroys the user's content.
        use windows_sys::Win32::Foundation::{GlobalFree, HGLOBAL};
        use windows_sys::Win32::System::DataExchange::{
            CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
        };
        use windows_sys::Win32::System::Memory::{
            GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE,
        };
        const CF_UNICODETEXT: u32 = 13;
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let h: HGLOBAL = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2);
            if h.is_null() { return Err("GlobalAlloc failed".into()); }
            let ptr = GlobalLock(h) as *mut u16;
            if ptr.is_null() { GlobalFree(h); return Err("GlobalLock failed".into()); }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
            GlobalUnlock(h);
            if OpenClipboard(std::ptr::null_mut()) == 0 {
                GlobalFree(h);
                return Err("OpenClipboard failed".into());
            }
            EmptyClipboard();
            let ok = SetClipboardData(CF_UNICODETEXT, h as *mut core::ffi::c_void);
            CloseClipboard();
            if ok.is_null() {
                GlobalFree(h);
                return Err("SetClipboardData failed".into());
            }
            Ok(())
        }
    }
    #[cfg(not(windows))]
    {
        let _ = text;
        Err("clipboard copy is Windows-only in this build".into())
    }
}
