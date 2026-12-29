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
        other => {
            // Workers land in M2-M5. Exit cleanly so the reaper logic and
            // spawn path can already be exercised end to end.
            eprintln!("fusiondesk worker role={} not implemented yet (see roadmap)", other.role_arg());
        }
    }
}

fn run_core() {
    let cfg = FeaturesFile::load(&config_path()).unwrap_or_default();
    let manager = Arc::new(Mutex::new(FeatureManager::from_config(&cfg)));
    let _guard = fusion_core::platform::WorkerGuard::new().ok();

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
                    Ok(()) => (200, format!(
                        "{{\"ok\":true,\"css_vars_bytes\":{}}}",
                        fusion_theme::tokens_to_css_vars(&tokens).len()
                    )),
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
