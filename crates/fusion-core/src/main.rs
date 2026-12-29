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
    std::path::Path::new(&base).join("FusionDesk").join("features.json")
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
        other => {
            // Remaining workers land in M3-M5. Exit cleanly so the reaper
            // logic and spawn path can already be exercised end to end.
            eprintln!("fusiondesk worker role={} not implemented yet (see roadmap)", other.role_arg());
        }
    }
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
                    eprintln!("fusion-core: hotkey {feature} (worker lands in M3+)");
                } else if ev == NativeEvent::TrayExit {
                    std::process::exit(0);
                }
            }
        });
    }

    let mgr = manager.clone();
    let handler: Arc<rpc::Handler> = Arc::new(Box::new(move |req: &Request| {
        match req.path.as_str() {
            "/health" => (200, format!(
                "{{\"name\":\"fusiondesk\",\"version\":\"{}\",\"milestone\":\"M1\"}}",
                env!("CARGO_PKG_VERSION")
            )),
            "/feature/list" => {
                let m = mgr.lock().unwrap();
                let items: Vec<String> = CATALOGUE
                    .iter()
                    .map(|s| {
                        let state = format!("{:?}", m.state(s.id).unwrap());
                        format!("{{\"id\":\"{}\",\"worker\":\"{}\",\"state\":\"{}\"}}",
                                s.id, s.worker.role_arg(), state)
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
                        let version =
                            tv.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                        (200, format!(
                            "{{\"ok\":true,\"theme_version\":{version},\"css_vars_bytes\":{}}}",
                            fusion_theme::tokens_to_css_vars(&tokens).len()
                        ))
                    }
                    Err(e) => (400, format!("{{\"error\":\"{e}\"}}")),
                }
            }
            _ => (501, "{\"error\":\"worker not implemented yet (roadmap M2-M5)\"}".into()),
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
