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
    let html = if page == "skin_editor" {
        let tokens = serde_json::to_string(&fusion_theme::default_dark()).unwrap_or_default();
        fusion_ui::pages::skin_editor_page(&tokens)
    } else if page == "settings" {
        let features: Vec<(String, bool)> = CATALOGUE
            .iter()
            .map(|spec| (spec.id.to_string(), spec.default_enabled))
            .collect();
        fusion_ui::pages::settings_page(mode.as_str(), &features)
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
        fusion_ui::pages::translate_page(&state)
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
        eprintln!("fusion-ui ipc: {msg}");
    }
}

fn spawn_ui(payload: serde_json::Value) -> Result<(), String> {
    use std::io::Write;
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

fn run_core() {
    let cfg = FeaturesFile::load(&config_path()).unwrap_or_default();
    let manager = Arc::new(Mutex::new(FeatureManager::from_config(&cfg)));
    let _guard = fusion_core::platform::WorkerGuard::new().ok();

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
                    if m.ensure_ready("capture.basic").is_ok()
                        && !m.worker_pids.contains_key(&WorkerKind::Capture)
                    {
                        match fusion_core::platform::spawn_worker(WorkerKind::Capture) {
                            Ok(child) => {
                                m.worker_pids.insert(WorkerKind::Capture, child.id());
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
                                let _ = s.write_all(
                                    b"GET /selection_translate HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
                                );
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
                    std::process::exit(0);
                }
            }
        });
    }

    let plugin = Arc::new(fusion_core::plugin_client::PluginClient::new());
    let mgr = manager.clone();
    let plugin_rpc = plugin.clone();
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
                    return (400, "{\"error\":\"missing ?id=\"}".into());
                };
                let mut m = mgr.lock().unwrap();
                let result = if req.path.ends_with("enable") {
                    m.enable(id).map(|_| Vec::new())
                } else {
                    m.disable(id)
                };
                match result {
                    Ok(_) => (200, format!("{{\"ok\":true,\"id\":\"{id}\"}}")),
                    Err(e) => (400, format!("{{\"error\":\"{e}\"}}")),
                }
            }
            "/capture" => {
                let mut m = mgr.lock().unwrap();
                match m.ensure_ready("capture.basic") {
                    Ok(_) => {
                        if m.worker_pids.contains_key(&WorkerKind::Capture) {
                            (200, "{\"ok\":true,\"already_running\":true}".into())
                        } else {
                            match fusion_core::platform::spawn_worker(WorkerKind::Capture) {
                                Ok(child) => {
                                    let pid = child.id();
                                    m.worker_pids.insert(WorkerKind::Capture, pid);
                                    (200, format!("{{\"ok\":true,\"pid\":{pid}}}"))
                                }
                                Err(e) => (500, format!("{{\"error\":\"{e}\"}}")),
                            }
                        }
                    }
                    Err(e) => (400, format!("{{\"error\":\"{e}\"}}")),
                }
            }
            "/theme/set" => {
                // M1: validate + compile tokens to CSS vars; broadcasting to
                // workers lands with capture/ui in M2/M3.
                let dark = rpc::query_param(&req.query, "id") != Some("default-light");
                let tokens = if dark {
                    fusion_theme::default_dark()
                } else {
                    fusion_theme::default_light()
                };
                match fusion_theme::validate(&tokens) {
                    Ok(()) => {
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
                    "from": rpc::query_param(&req.query, "from").unwrap_or("auto"),
                    "to": rpc::query_param(&req.query, "to").unwrap_or("zh-CN"),
                });
                match plugin_rpc.request(&payload) {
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
                match spawn_ui(serde_json::json!({"page": "settings", "ui_mode": "balanced"})) {
                    Ok(()) => (200, "{\"ok\":true}".into()),
                    Err(e) => (500, format!("{{\"error\":\"{e}\"}}")),
                }
            }
            _ => (
                501,
                "{\"error\":\"unknown route\"}".into(),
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
