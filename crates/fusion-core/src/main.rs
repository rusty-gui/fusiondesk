#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
//! fusion-core entry point. One binary, many roles:
//!   fusiondesk                -> resident micro-kernel (default)
//!   fusiondesk --role=capture -> capture worker (M2)
//!   fusiondesk --role=ocr     -> OCR worker (M4) ...

#[cfg(windows)]
mod recording;
#[cfg(windows)]
mod shortcuts;
#[cfg(windows)]
mod windows_actions;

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

fn skin(id: &str) -> Result<fusion_proto::ThemeTokens, String> {
    use std::io::Read;
    match id {
        "default-dark" => Ok(fusion_theme::default_dark()),
        "default-light" => Ok(fusion_theme::default_light()),
        "pure-flat" => {
            let mut theme = fusion_theme::default_dark();
            theme.material.blur_radius = 0;
            theme.material.mode = "flat".into();
            theme.palette.insert("bgWindow".into(), "#18181B".into());
            theme.palette.insert("bgSurface".into(), "#27272A".into());
            Ok(theme)
        }
        _ => {
            if id.is_empty()
                || id.len() > 100
                || !id
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
            {
                return Err("Invalid skin id".into());
            }
            let file = config_path()
                .parent()
                .ok_or("No settings directory")?
                .join("skins")
                .join(format!("{id}.fskin"));
            let metadata = std::fs::symlink_metadata(&file).map_err(|_| "Skin unavailable")?;
            if !metadata.is_file() || metadata.len() > fusion_theme::MAX_SKIN_BYTES as u64 {
                return Err("Invalid skin file".into());
            }
            let mut data = Vec::new();
            std::fs::File::open(file)
                .map_err(|e| e.to_string())?
                .take(fusion_theme::MAX_SKIN_BYTES as u64 + 1)
                .read_to_end(&mut data)
                .map_err(|e| e.to_string())?;
            fusion_theme::fskin::import_fskin(&data)
                .map(|s| s.tokens)
                .map_err(|e| e.to_string())
        }
    }
}

fn current_skin() -> fusion_proto::ThemeTokens {
    FeaturesFile::load(&config_path())
        .ok()
        .and_then(|cfg| skin(&cfg.theme_id).ok())
        .unwrap_or_else(fusion_theme::default_dark)
}

fn capture_options() -> serde_json::Value {
    std::fs::read(config_path().with_file_name("capture-options.json"))
        .ok()
        .and_then(|s| serde_json::from_slice(&s).ok())
        .unwrap_or(serde_json::json!({}))
}
#[cfg(feature = "webview")]
fn store_options(v: &serde_json::Value) -> Result<(), String> {
    for key in ["folder", "library"] {
        let folder = v[key].as_str().unwrap_or("").trim();
        if !folder.is_empty() {
            let path = std::path::Path::new(folder);
            if !path.is_absolute() || !path.is_dir() {
                return Err("请选择已存在的绝对目录".into());
            }
        }
    }
    for k in ["active", "idle"] {
        let c = v[k].as_str().unwrap_or("");
        if c.len() != 7 || !c.starts_with('#') || !c[1..].bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("颜色无效".into());
        }
    }
    if capture_options()["folder"]!=v["folder"]{
        let _=std::fs::remove_file(config_path().with_file_name("last-save-dir.txt"));
    }
    let path = config_path().with_file_name("capture-options.json");
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, v.to_string())
        .and_then(|_| std::fs::rename(tmp, path))
        .map_err(|e| e.to_string())
}

fn translation_provider()->Option<String>{
    match std::fs::read_to_string(config_path().with_file_name("online-provider")){
        Ok(id) if id.is_empty()=>None,
        Ok(id) if matches!(id.as_str(),"baidu@default"|"youdao@default"|"transmart@default"|"mymemory@default"|"google@default")=>Some(id),
        _=>Some("offline@local".into())
    }
}
fn target_mode() -> String {
    let saved = std::fs::read_to_string(config_path().with_file_name("target-mode"))
        .unwrap_or_else(|_| {
            let old = preferred_target();
            if matches!(old.as_str(), "zh-CN" | "en") {
                "pair".into()
            } else {
                old
            }
        });
    if saved.is_empty()
        || saved.len() > 24
        || !saved
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        "pair".to_owned()
    } else {
        saved
    }
}
fn preferred_target() -> String {
    std::fs::read_to_string(config_path().with_file_name("target-language"))
        .ok()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 24
                && s.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
        .unwrap_or_else(|| "zh-CN".into())
}
#[cfg(windows)]
fn setup_portable() {
    if !std::env::current_exe()
        .ok()
        .and_then(|p| {
            p.file_name()
                .map(|v| v.to_string_lossy().eq_ignore_ascii_case("FusionDesk.exe"))
        })
        .unwrap_or(false)
    {
        return;
    }
    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        let dir = std::path::PathBuf::from(base).join("FusionDesk-Updated");
        for (k, v) in [
            ("FUSIONDESK_CONFIG", dir.join("features.json")),
            ("WEBVIEW2_USER_DATA_FOLDER", dir.join("WebView2")),
        ] {
            if std::env::var_os(k).is_none() {
                std::env::set_var(k, v);
            }
        }
    }
    if std::env::var_os("FUSIONDESK_RPC_PORT").is_none() {
        std::env::set_var("FUSIONDESK_RPC_PORT", "61973");
    }
    let exe = std::path::Path::new(r"E:\Programming\ffmpeg-8.0-full_build\bin\ffmpeg.exe");
    if std::env::var_os("FUSIONDESK_FFMPEG").is_none() && exe.is_file() {
        std::env::set_var("FUSIONDESK_FFMPEG", exe);
        std::env::set_var(
            "FUSIONDESK_FFMPEG_SHA256",
            "81B5832F6C548D64FEBA0EC7D643397E2351D9F3460A65C6C296956045EEBAEA",
        );
    }
}
fn main() {
    #[cfg(windows)]
    setup_portable();
    let args: Vec<String> = std::env::args().collect();
    let role = args
        .iter()
        .find_map(|a| a.strip_prefix("--role="))
        .and_then(WorkerKind::from_role_arg)
        .unwrap_or(WorkerKind::Core);

    match role {
        WorkerKind::Core => run_core(),
        WorkerKind::Capture => {
            #[cfg(windows)]
            let result = windows_actions::capture(&args);
            #[cfg(not(windows))]
            let result = fusion_capture::run();
            if let Err(e) = result {
                #[cfg(windows)]
                if e != "Selection cancelled" {
                    windows_actions::message(&e, false);
                }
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
            #[cfg(windows)]
            if args.iter().any(|a| a == "--record-region") {
                fusion_capture::windows::init_dpi_awareness();
                if let Ok((r, _)) = fusion_capture::windows::scroll_region() {
                    println!("{} {} {} {}", r.x, r.y, r.width, r.height);
                }
                return;
            }
            #[cfg(windows)]
            if args.iter().any(|a| a == "--scroll") {
                if let Err(e) = windows_actions::scroll() {
                    if e != "Selection cancelled" {
                        windows_actions::message(&e, false);
                    }
                }
                return;
            }
            if let Err(e) = fusion_media::run() {
                eprintln!("fusion-media: {e}");
                std::process::exit(1);
            }
        }
        WorkerKind::Ocr => {
            #[cfg(windows)]
            if args.iter().any(|a| {
                matches!(
                    a.as_str(),
                    "--region" | "--clipboard-image" | "--code" | "--code-clipboard"
                )
            }) {
                let value = windows_actions::vision(&args)
                    .unwrap_or_else(|e| serde_json::json!({"error":e}));
                println!("{value}");
                return;
            }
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
fn read_page() -> Option<(String, fusion_ui::UiMode)> {
    use std::io::{BufRead, Read};
    let mut line = String::new();
    let n = std::io::stdin()
        .lock()
        .take((12 << 20) + 1)
        .read_line(&mut line)
        .ok()?;
    if n == 0 || n > 12 << 20 {
        return None;
    }
    let payload: serde_json::Value = serde_json::from_str(&line).ok()?;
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
    let html = if page == "theme_update" {
        String::new()
    } else if page == "skin_editor" {
        let tokens = serde_json::to_string(&current_skin()).unwrap_or_default();
        fusion_ui::pages::skin_editor_page(&tokens)
    } else if page == "settings" {
        let cfg = FeaturesFile::load(&config_path()).unwrap_or_default();
        let effective = FeatureManager::from_config(&cfg);
        let features: Vec<(String, bool)> = CATALOGUE
            .iter()
            .map(|spec| {
                let enabled =
                    effective.state(spec.id) != Some(fusion_core::features::FeatureState::Disabled);
                (spec.id.to_string(), enabled)
            })
            .collect();
        fusion_ui::pages::settings_page(mode.as_str(), &features).replacen(
            "var options={};/* capture defaults */",
            &format!(
                "var options={};",
                capture_options().to_string().replace('<', "\\u003c")
            ),
            1,
        )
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
        let mut m =
            FeatureManager::from_config(&FeaturesFile::load(&config_path()).unwrap_or_default());
        let capabilities = serde_json::json!({
            "provider":translation_provider(),
            "youdaoCloud":std::env::var_os("FUSIONDESK_YOUDAO_APP_KEY").is_some()&&std::env::var_os("FUSIONDESK_YOUDAO_SECRET").is_some(),
            "mode":target_mode(), "quick":payload["quick"]==true,
            "auto_send":!config_path().with_file_name("manual-translate").is_file(),
            "hidden":config_path().with_file_name("hide-source").is_file(),
            "tts":m.ensure_ready("translate.tts").is_ok(),
            "vocab":m.ensure_ready("translate.vocab").is_ok(),
            "local":m.ensure_ready("plugin.potext").is_ok()&&std::env::var_os("FUSIONDESK_POTEXT").is_some()
        });
        fusion_ui::pages::translate_page(&state).replacen(
            "var capabilities = {};",
            &format!("var capabilities = {capabilities};"),
            1,
        )
    };
    Some((html, mode))
}

fn run_ui() {
    let Some((html, mode)) = read_page() else {
        return;
    };
    #[cfg(feature = "webview")]
    {
        let theme = current_skin();
        if let Err(e) = fusion_ui::webview::run_window(
            "FusionDesk",
            html,
            mode,
            &theme,
            |msg| handle_ui_ipc(&msg),
            || read_page().map(|(html, mode)| (html, mode, current_skin())),
        ) {
            eprintln!("fusion-ui: {e}");
            std::process::exit(1);
        }
    }
    #[cfg(not(feature = "webview"))]
    {
        let _ = (html, mode);
        eprintln!("fusion-ui: built without webview feature; rebuild with --features webview");
        std::process::exit(1);
    }
}

/// UI IPC: skin export writes a .fskin beside the config; other
/// messages are logged (copy/tts handled by their workers).
#[cfg(feature = "webview")]
fn handle_ui_ipc(msg: &str) -> Option<(String, Option<fusion_ui::UiMode>)> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(msg) else {
        return None;
    };
    if v["cmd"] == "capture_options" {
        let id = v["ack_id"].as_u64()?;
        let result = store_options(&v["options"]);
        let ok = result.is_ok();
        let error = serde_json::json!(result.err());
        return Some((format!("window.__fusionAck?.({id},{ok},{error})"), None));
    }
    if v["cmd"] == "hide_source" {
        let path = config_path().with_file_name("hide-source");
        if v["hidden"] == true {
            let _ = std::fs::write(path, "1");
        } else {
            let _ = std::fs::remove_file(path);
        }
        return None;
    }
    if v["cmd"] == "auto_send" {
        let path = config_path().with_file_name("manual-translate");
        let ok = if v["active"] != true {
            std::fs::write(path, "enabled").is_ok()
        } else {
            !path.exists() || std::fs::remove_file(path).is_ok()
        };
        let id = v["ack_id"].as_u64()?;
        return Some((format!("window.__fusionAck?.({id},{ok})"), None));
    }
    if v["cmd"] == "target_mode" {
        if let Some(mode) = v["mode"].as_str().filter(|s| {
            !s.is_empty()
                && s.len() < 25
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        }) {
            let _ = std::fs::write(config_path().with_file_name("target-mode"), mode);
        }
        return None;
    }
    if v["cmd"]=="set_online" {
        let id=v["instance"].as_str().unwrap_or("");
        if matches!(id,""|"offline@local"|"baidu@default"|"youdao@default"|"transmart@default"|"mymemory@default"|"google@default"){
            let _=std::fs::write(config_path().with_file_name("online-provider"),id);
        }
        return None;
    }
    if v["cmd"] == "translate_input" {
        if let Some(to) = v["to"].as_str().filter(|s| {
            !s.is_empty()
                && s.len() < 25
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        }) {
            let _ = std::fs::write(config_path().with_file_name("target-language"), to);
        }
    }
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
                let safe = if safe.is_empty()
                    || matches!(
                        safe.as_str(),
                        "default-light" | "default-dark" | "pure-flat"
                    ) {
                    "skin".to_string()
                } else {
                    safe.chars().take(70).collect()
                };
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis();
                let name = format!("{safe}-{stamp}");
                let path = dir.join(format!("{name}.fskin"));
                match std::fs::write(&path, bytes) {
                    Ok(()) => {
                        let id: String = name
                            .as_bytes()
                            .iter()
                            .map(|b| format!("%{b:02X}"))
                            .collect();
                        let message = if rpc_call(&format!("/theme/set?id={id}"), None).is_ok() {
                            format!("Saved and applied {name}.fskin")
                        } else {
                            format!("Saved {name}.fskin but apply failed")
                        };
                        return Some((
                            format!("window.skinSaved?.({})", serde_json::json!(message)),
                            None,
                        ));
                    }
                    Err(e) => eprintln!("fusion-ui: skin export write: {e}"),
                }
            }
            Err(e) => eprintln!("fusion-ui: skin export: {e}"),
        }
        return Some(("window.skinSaved?.('Skin export failed')".into(), None));
    } else {
        // Unified UI command path: forward to core RPC (token-authenticated)
        // so feature toggles / ui_mode persist through the same code path
        // as external callers. Copy/tts are handled by core routes below.
        let cmd = v.get("cmd").and_then(|c| c.as_str()).unwrap_or("");
        let result = match cmd {
            "preset" | "theme_set" => {
                let id = v.get("id")?.as_str()?;
                if id.len() > 100
                    || !id
                        .chars()
                        .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
                {
                    return None;
                }
                let path = if cmd == "preset" {
                    "/feature/preset"
                } else {
                    "/theme/set"
                };
                let encoded: String = id.as_bytes().iter().map(|b| format!("%{b:02X}")).collect();
                rpc_call(&format!("{path}?id={encoded}"), None)
            }
            "feature_enable" | "feature_disable" => {
                let id = v.get("id").and_then(|i| i.as_str()).unwrap_or("");
                if !CATALOGUE.iter().any(|s| s.id == id) {
                    return None;
                }
                let action = if cmd == "feature_enable" {
                    "enable"
                } else {
                    "disable"
                };
                rpc_call(&format!("/feature/{action}?id={id}"), None)
            }
            "ui_mode" => {
                let mode = v.get("mode").and_then(|m| m.as_str()).unwrap_or("balanced");
                rpc_call("/ui/mode", Some(serde_json::json!({"mode": mode})))
            }
            "translate_input" | "translate_retry" => {
                let id = v.get("ack_id")?.as_u64()?;
                let data = rpc_call("/translate", Some(v.clone()))
                    .ok()
                    .and_then(|resp| {
                        resp.split_once("\r\n\r\n").and_then(|(_, body)| {
                            serde_json::from_str::<serde_json::Value>(body).ok()
                        })
                    })
                    .and_then(|mut obj| obj.get_mut("outcomes").map(|value| value.take()))
                    .filter(|a| a.as_array().is_some_and(|rows| !rows.is_empty()));
                let ok = data.is_some();
                let cards = data.unwrap_or_default();
                return Some((
                    format!("window.__fusionAck?.({id},{ok},null,{cards})"),
                    None,
                ));
            }
            "shortcuts" | "set_shortcut" | "copy" | "tts" | "vocab" => {
                rpc_call("/ui/command", Some(v.clone()))
            }
            _ => Err(format!("unknown ui cmd {cmd}")),
        };
        let id = v.get("ack_id")?.as_u64()?;
        let ok = result.is_ok();
        let states = result
            .as_ref()
            .ok()
            .and_then(|raw| raw.split_once("\r\n\r\n"))
            .and_then(|(_, body)| serde_json::from_str::<serde_json::Value>(body).ok())
            .map(|v| v["enabled"].clone())
            .unwrap_or_default();
        let error = serde_json::json!(result.err().map(|raw| raw
            .split_once("\r\n\r\n")
            .and_then(|(_, b)| serde_json::from_str::<serde_json::Value>(b).ok())
            .and_then(|v| v["error"].as_str().map(String::from))
            .unwrap_or_else(|| "Command failed".into())));
        let mode = if ok && cmd == "ui_mode" {
            v.get("mode")
                .and_then(|m| m.as_str())
                .and_then(fusion_ui::UiMode::from_str)
        } else {
            None
        };
        return Some((
            format!("window.__fusionAck?.({id},{ok},{error},{states})"),
            mode,
        ));
    }
}

fn rpc_call(path: &str, body: Option<serde_json::Value>) -> Result<String, String> {
    use std::io::{Read, Write};
    let token = rpc::EXPECTED_TOKEN.get().cloned().unwrap_or_else(rpc_token);
    let mut stream = std::net::TcpStream::connect(rpc::address())
        .map_err(|e| format!("core rpc unreachable: {e}"))?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(
        if path.starts_with("/ocr_") || path.starts_with("/record_toggle") {
            150
        } else {
            30
        },
    )));
    let req = match &body {
        Some(b) => {
            let text = b.to_string();
            format!("POST {path} HTTP/1.1\r\nHost: localhost\r\nX-FusionDesk-Token: {token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len())
        }
        None => format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nX-FusionDesk-Token: {token}\r\nConnection: close\r\n\r\n"),
    };
    stream
        .write_all(req.as_bytes())
        .map_err(|e| e.to_string())?;
    let mut resp = String::new();
    stream
        .read_to_string(&mut resp)
        .map_err(|e| e.to_string())?;
    if resp.starts_with("HTTP/1.1 200 ") {
        Ok(resp)
    } else {
        Err(resp)
    }
}

#[derive(Default)]
struct Popup(Mutex<Option<std::process::Child>>);

impl Popup {
    fn show(
        &self,
        mut payload: serde_json::Value,
        guard: Option<&fusion_core::platform::WorkerGuard>,
    ) -> Result<(), String> {
        use std::io::Write;
        if !cfg!(feature = "webview") {
            return Err("build with --features webview".into());
        }
        payload["ui_mode"] = FeaturesFile::load(&config_path())
            .map_err(|e| e.to_string())?
            .memory_profile
            .into();
        let mut slot = self.0.lock().unwrap();
        if let Some(child) = slot.as_mut() {
            if matches!(child.try_wait(), Ok(None))
                && writeln!(child.stdin.as_mut().unwrap(), "{payload}").is_ok()
            {
                return Ok(());
            }
            let _ = child.kill();
            let _ = child.wait();
            *slot = None;
        }
        let mut child =
            std::process::Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
                .arg("--role=ui")
                .arg(if payload["page"] == "translate" {
                    "--translator"
                } else {
                    "--preferences"
                })
                .stdin(std::process::Stdio::piped())
                .spawn()
                .map_err(|e| e.to_string())?;
        if let Some(g) = guard {
            if let Err(e) = g.adopt(&child) {
                eprintln!("UI job: {e}");
            }
        }
        if let Err(e) = writeln!(child.stdin.as_mut().unwrap(), "{payload}") {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e.to_string());
        }
        *slot = Some(child);
        Ok(())
    }

    fn theme_changed(&self) {
        use std::io::Write;
        if let Some(stdin) = self
            .0
            .lock()
            .unwrap()
            .as_mut()
            .and_then(|p| p.stdin.as_mut())
        {
            let _ = writeln!(stdin, "{}", serde_json::json!({"page":"theme_update"}));
        }
    }

    fn reap(&self) {
        if let Ok(mut slot) = self.0.try_lock() {
            if slot
                .as_mut()
                .is_some_and(|c| matches!(c.try_wait(), Ok(Some(_))))
            {
                *slot = None;
            }
        }
    }
}

#[cfg(windows)]
fn bindings(m: &FeatureManager, cfg: &FeaturesFile) -> Vec<(String, String)> {
    fusion_core::platform::win_native::CAPTURE_ENABLED.store(
        m.state("capture.basic") != Some(fusion_core::features::FeatureState::Disabled),
        std::sync::atomic::Ordering::Relaxed,
    );
    fusion_core::platform::win_native::TRANSLATE_ENABLED.store(
        m.state("translate.selection") != Some(fusion_core::features::FeatureState::Disabled),
        std::sync::atomic::Ordering::Relaxed,
    );
    let enabled = |id: &str| {
        m.state(id)
            .is_some_and(|s| s != fusion_core::features::FeatureState::Disabled)
    };
    let items = [
        enabled("pin.static"),
        enabled("pin.live_window"),
        enabled("ocr.local") && enabled("capture.basic"),
        enabled("translate.screenshot")
            && enabled("ocr.local")
            && enabled("capture.basic")
            && enabled("translate.selection"),
        enabled("record.screen"),
        enabled("privacy.auto_mosaic") && enabled("pin.static"),
        true,
        enabled("ocr.qrcode") && enabled("capture.basic"),
        enabled("capture.scroll"),
        enabled("translate.clipboard"),
        enabled("record.screen"),
    ];
    let mask = items
        .iter()
        .enumerate()
        .fold(0u32, |n, (i, b)| n | ((*b as u32) << i));
    fusion_core::platform::win_native::ACTIONS.store(mask, std::sync::atomic::Ordering::SeqCst);
    shortcuts::keys(m, cfg)
}

fn rpc_token() -> String {
    // Per-install token beside the config; external callers (Compat,
    // SnipDo) read it from there and send X-FusionDesk-Token.
    let dir = config_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_default();
    let path = dir.join("rpc-token");
    if let Ok(t) = std::fs::read_to_string(&path) {
        let t = t.trim().to_string();
        if t.len() >= 32 && t.bytes().all(|b| b.is_ascii_graphic()) {
            return t;
        }
    }
    let mut buf = [0u8; 24];
    getrandom::getrandom(&mut buf).expect("OS random generator unavailable");
    let token: String = buf.iter().map(|b| format!("{b:02x}")).collect();
    std::fs::create_dir_all(&dir).expect("create configuration directory");
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    use std::io::Write;
    let mut file = options
        .open(&path)
        .expect("cannot create rpc-token (check for invalid existing token)");
    file.write_all(token.as_bytes()).expect("write rpc-token");
    token
}

fn persist_features(
    manager: &FeatureManager,
    profile: Option<&str>,
    theme: Option<&str>,
    preset: Option<&str>,
) -> std::io::Result<()> {
    let path = config_path();
    let mut cfg = FeaturesFile::load(&path)?;
    for (id, entry) in &manager.entries {
        let c = cfg.features.entry(id.to_string()).or_insert_with(|| {
            fusion_core::features::FeatureConfig {
                enabled: false,
                hotkey: entry.spec.default_hotkey.map(String::from),
                installed: false,
            }
        });
        c.enabled = entry.state != fusion_core::features::FeatureState::Disabled;
    }
    if let Some(p) = profile {
        cfg.memory_profile = p.to_string();
    }
    if let Some(t) = theme {
        cfg.theme_id = t.to_string();
    }
    if let Some(name) = preset {
        cfg.active_preset = name.into();
    }
    cfg.save(&path)
}

fn run_core() {
    #[cfg(windows)]
    std::thread::spawn(|| loop {
        let p = capture_options();
        if let Some(root) = p["library"].as_str() {
            fusion_capture::windows::cleanup_library(
                std::path::Path::new(root),
                p["days"].as_u64().unwrap_or(0),
            );
        }
        std::thread::sleep(std::time::Duration::from_secs(3600));
    });
    let listener = std::net::TcpListener::bind(rpc::address()).unwrap_or_else(|e| {
        if e.kind() == std::io::ErrorKind::AddrInUse
            && std::env::args().any(|a| a == "--settings")
            && config_path().with_file_name("rpc-token").is_file()
        {
            if rpc_call("/config", None).is_ok() {
                std::process::exit(0)
            }
        }
        eprintln!("fusion-core: cannot bind {}: {e}", rpc::address());
        std::process::exit(1);
    });
    let _ = rpc::EXPECTED_TOKEN.set(rpc_token());
    let first_run = std::env::args().any(|a| a == "--settings");
    let cfg = FeaturesFile::load(&config_path()).unwrap_or_else(|e| {
        eprintln!("Cannot load settings: {e}");
        #[cfg(windows)]
        windows_actions::message(
            "Settings are unreadable or unsupported. The original file was preserved.",
            false,
        );
        std::process::exit(1);
    });
    #[cfg(windows)]
    if cfg!(feature = "webview") {
        std::thread::spawn(windows_actions::splash);
    }
    let manager = Arc::new(Mutex::new(FeatureManager::from_config(&cfg)));
    let guard = std::sync::Arc::new(fusion_core::platform::WorkerGuard::new().ok());

    // Theme broadcast skeleton (M2): version bumps on /theme/set; workers
    // learn it via IPC ThemeUpdated events (proto) — transport lands with
    // the named-pipe channel, the versioning contract is fixed now.
    let theme_version = Arc::new(std::sync::atomic::AtomicU64::new(1));
    let tv = theme_version.clone();

    #[cfg(windows)]
    let recorder = Arc::new(Mutex::new(None::<recording::Session>));
    #[cfg(windows)]
    let scan = Mutex::new(());
    let popup = Arc::new(Popup::default());
    let settings = Arc::new(Popup::default());
    // Native tray + hotkeys (Windows): enabled features only.
    #[cfg(windows)]
    {
        let bindings = bindings(&manager.lock().unwrap(), &cfg);
        let rx = fusion_core::platform::win_native::start(bindings);
        let rec_exit = recorder.clone();
        let clip_ui = popup.clone();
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
                            Ok(mut child) => {
                                if !guard_events
                                    .as_ref()
                                    .as_ref()
                                    .is_some_and(|g| g.adopt(&child).is_ok())
                                {
                                    let _ = child.kill();
                                    let _ = child.wait();
                                    continue;
                                }
                                m.track_worker(WorkerKind::Capture, child);
                            }
                            Err(e) => eprintln!("fusion-core: spawn capture: {e}"),
                        }
                    }
                } else if let NativeEvent::Hotkey(feature) = &ev {
                    if feature == "translate.clipboard" {
                        use fusion_plugin::selection::ClipboardBackend;
                        if mgr_events
                            .lock()
                            .unwrap()
                            .ensure_ready("translate.clipboard")
                            .is_err()
                        {
                            continue;
                        }
                        let text = fusion_plugin::windows_selection::WindowsClipboard.read_text();
                        let result=match text {
                            Ok(Some(text)) if !text.trim().is_empty() && text.len()<=16384=>clip_ui.show(serde_json::json!({"page":"translate","state":{"original":text,"from":"auto","to":preferred_target(),"cards":[]}}),guard_events.as_ref().as_ref()),
                            Err(e)=>Err(e),
                            _=>Err("Copy some text first (up to 16 KiB).".into())
                        };
                        if let Err(e) = result {
                            std::thread::spawn(move || {
                                windows_actions::message(&e, false);
                            });
                        }
                        continue;
                    }
                    let route = match feature.as_str() {
                        "translate.selection" => "/selection_translate?popup=1",
                        "theme.reset" => "/theme/set?id=default-dark",
                        "pin.static" => "/pin_clipboard",
                        "pin.live_window" => "/pin_window?tray=1",
                        "ocr.local" => "/ocr_recognize",
                        "translate.screenshot" => "/ocr_translate?popup=1",
                        "record.screen" => "/record_toggle",
                        "record.region" => "/record_toggle?region=1",
                        "privacy.auto_mosaic" => "/mosaic",
                        "skin" => "/skin_editor",
                        "ocr.qrcode" => "/barcode",
                        "capture.scroll" => "/scroll",
                        "config" => "/config",
                        "input" => "/input_translate",
                        _ => continue,
                    };
                    std::thread::spawn(move || match rpc_call(route, None) {
                        Err(e) => {
                            let body = e.split_once("\r\n\r\n").and_then(|(_, s)| {
                                serde_json::from_str::<serde_json::Value>(s).ok()
                            });
                            let reason = body
                                .as_ref()
                                .and_then(|v| v["error"].as_str())
                                .unwrap_or("Command failed");
                            if reason != "Selection cancelled" {
                                windows_actions::message(reason, false);
                            }
                        }
                        Ok(resp) if route.starts_with("/record_toggle") => {
                            if let Some((_, s)) = resp.split_once("\r\n\r\n") {
                                if let Ok(v) = serde_json::from_str::<serde_json::Value>(s) {
                                    if v["recording"] == false {
                                        windows_actions::message(
                                            &format!("Saved {}", v["path"]),
                                            false,
                                        );
                                    }
                                }
                            }
                        }
                        _ => {}
                    });
                } else if ev == NativeEvent::TrayExit {
                    let _ = recording::stop(&mut rec_exit.lock().unwrap());
                    mgr_events.lock().unwrap().kill_all_workers();
                    std::process::exit(0);
                }
            }
        });
    }

    let plugin = Arc::new(fusion_core::plugin_client::PluginClient::new());

    if first_run && cfg!(feature = "webview") {
        let _ = settings.show(
            serde_json::json!({"page":"settings"}),
            guard.as_ref().as_ref(),
        );
    }
    #[cfg(windows)]
    let rec_check = recorder.clone();
    let admin = settings.clone();
    let maintenance = (manager.clone(), plugin.clone(), popup.clone());
    std::thread::spawn(move || {
        let (manager, plugin, popup) = maintenance;
        loop {
            std::thread::sleep(std::time::Duration::from_secs(2));
            let disabled = {
                let mut m = manager.lock().unwrap();
                m.reap_dead_workers();
                m.ensure_ready("translate.selection").is_err()
            };
            plugin.reap_idle(std::time::Duration::from_secs(if disabled {
                0
            } else {
                45
            }));
            popup.reap();
            admin.reap();
            #[cfg(windows)]
            if let Ok(mut slot) = rec_check.try_lock() {
                recording::poll(&mut slot);
                fusion_core::platform::win_native::RECORDING
                    .store(slot.is_some(), std::sync::atomic::Ordering::SeqCst);
            }
        }
    });
    let mgr = manager.clone();
    let plugin_rpc = plugin.clone();
    let guard_rpc = guard.clone();
    let export_lock = Mutex::new(());
    let handler: Arc<rpc::Handler> = Arc::new(Box::new(move |req: &Request| {
        let gate = match req.path.as_str() {
            "/scroll" => Some("capture.scroll"),
            "/barcode" => Some("ocr.qrcode"),
            "/ocr_recognize" => Some("ocr.local"),
            "/ocr_translate" => Some("translate.screenshot"),
            "/pin_clipboard" => Some("pin.static"),
            "/pin_window" => Some("pin.live_window"),
            "/record_toggle" => Some("record.screen"),
            "/mosaic" => Some("privacy.auto_mosaic"),
            "/selection_translate" | "/input_translate" | "/translate" => {
                Some("translate.selection")
            }
            "/ui/command"
                if serde_json::from_str::<serde_json::Value>(&req.body)
                    .is_ok_and(|v| v["cmd"] == "tts") =>
            {
                Some("translate.tts")
            }
            _ => None,
        };
        if let Some(id) = gate {
            if let Err(e) = mgr.lock().unwrap().ensure_ready(id) {
                return (403, serde_json::json!({"error": e.to_string()}).to_string());
            }
        }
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
            "/feature/enable" | "/feature/disable" | "/feature/preset" => {
                let Some(id) = rpc::query_param(&req.query, "id") else {
                    return (400, serde_json::json!({"error": "missing ?id="}).to_string());
                };
                let mut m = mgr.lock().unwrap();
                let before = m.entries.clone();
                if id=="core.rpc" {return (400,serde_json::json!({"error":"Core RPC is required"}).to_string());}
                let result = if req.path.ends_with("preset"){m.preset(&id)}else if req.path.ends_with("enable") {
                    m.enable(&id).map(|_| Vec::new())
                } else {
                    m.disable(&id)
                };
                match result {
                    Ok(_) => {
                        if let Err(e) = persist_features(&m,None,None,Some(if req.path.ends_with("preset"){&id}else{"custom"})) {
                            m.entries = before;
                            return (500, serde_json::json!({"error":e.to_string()}).to_string());
                        }
                        if ["translate.selection","translate.screenshot","plugin.potext"].iter().any(|&key|before[key].state!=fusion_core::features::FeatureState::Disabled && m.state(key)==Some(fusion_core::features::FeatureState::Disabled)){plugin_rpc.cancel();}
                                                #[cfg(windows)]
                        {
                            if let Ok(latest)=FeaturesFile::load(&config_path()){fusion_core::platform::win_native::refresh(bindings(&m, &latest));}
                            if m.ensure_ready("record.screen").is_err(){
                                let _=recording::stop(&mut recorder.lock().unwrap());
                                fusion_core::platform::win_native::RECORDING.store(false,std::sync::atomic::Ordering::SeqCst);
                            }
                        }
                        let enabled:Vec<_>=CATALOGUE.iter().filter(|s|m.state(s.id)!=Some(fusion_core::features::FeatureState::Disabled)).map(|s|s.id).collect();
                        (200, serde_json::json!({"ok":true,"id":id,"enabled":enabled}).to_string())
                    }
                    Err(e) => (400, serde_json::json!({"error": e.to_string()}).to_string()),
                }
            }
            #[cfg(windows)]
            "/scroll"=>windows_actions::reply((||{
                windows_actions::start_scroll(&mut mgr.lock().unwrap(),guard_rpc.as_ref().as_ref().ok_or("Worker guard unavailable")?)
            })()),
            #[cfg(windows)]
            "/pin_clipboard"|"/pin_window"|"/mosaic"=>windows_actions::reply((||{
                let mut m=mgr.lock().unwrap();
                m.ensure_ready("pin.static").map_err(|e|e.to_string())?;
                let arg=match req.path.as_str(){
                    "/pin_window"=>{
                        let source=if rpc::query_param(&req.query,"tray").as_deref()==Some("1"){
                            fusion_core::platform::win_native::SOURCE.load(std::sync::atomic::Ordering::SeqCst)
                        }else{unsafe{windows_sys::Win32::UI::WindowsAndMessaging::GetForegroundWindow() as isize}};
                        format!("--preview={source}")
                    }
                    "/mosaic"=>"--mask".to_owned(),
                    _=>"--clipboard-pin".to_owned()
                };
                windows_actions::start_pin(&mut m,guard_rpc.as_ref().as_ref().ok_or("Worker guard unavailable")?,&arg)
            })()),
            #[cfg(windows)]
            "/record_status"=>(200,serde_json::json!({"recording":recorder.lock().unwrap().is_some()}).to_string()),
            #[cfg(windows)]
            "/record_toggle"=>windows_actions::reply((||{
                let format=rpc::query_param(&req.query,"format").unwrap_or_else(||"mp4".into());
                let starting=recorder.lock().unwrap().is_none();
                let regional=rpc::query_param(&req.query,"region").as_deref()==Some("1");
                let guard=guard_rpc.as_ref().as_ref().ok_or("Worker guard unavailable")?;
                let mut region=None;
                if starting{
                    let prompt=if regional{"Select a region to record without audio? Recording begins after selection. Use the tray to stop."}else{"Record the entire desktop without audio? Use the FusionDesk tray menu to stop. Files are saved in Videos/FusionDesk."};
                    if !windows_actions::message(prompt,true){return Err("Selection cancelled".into())}
                    if regional{region=Some(windows_actions::record_region(guard)?);}
                }
                let mut m=mgr.lock().unwrap();
                m.ensure_ready("record.screen").map_err(|e|e.to_string())?;
                let mut slot=recorder.lock().unwrap();
                drop(m);
                if starting!=slot.is_none(){return Err("Recording state changed".into());}
                let result=recording::toggle(&mut slot,&format,guard,region);
                fusion_core::platform::win_native::RECORDING.store(slot.is_some(),std::sync::atomic::Ordering::SeqCst);
                result
            })()),
            #[cfg(windows)]
            "/barcode"|"/ocr_recognize"|"/ocr_translate"=>windows_actions::reply((||{
                use serde_json::json;
                let _busy=scan.try_lock().map_err(|_|"OCR already in progress")?;
                let clip=rpc::query_param(&req.query,"screenshot").as_deref()==Some("false");
                let code=req.path=="/barcode";
                let translate=req.path=="/ocr_translate";
                {
                    let mut m=mgr.lock().unwrap();
                    m.ensure_ready(if code{"ocr.qrcode"}else{"ocr.local"}).map_err(|e|e.to_string())?;
                    if !clip {m.ensure_ready("capture.basic").map_err(|e|e.to_string())?;}
                }
                let guard=guard_rpc.as_ref().as_ref().ok_or("Worker guard unavailable")?;
                let mut result=windows_actions::recognize(guard,clip,code,&mgr)?;
                let to=rpc::query_param(&req.query,"to").unwrap_or_else(||"zh-CN".into());
                let from=rpc::query_param(&req.query,"from").unwrap_or_else(||"auto".into());
                let mut cards=json!([]);
                if translate&&rpc::query_param(&req.query,"popup").as_deref()==Some("1"){popup.show(json!({"page":"translate","quick":true,"state":{"original":result["text"],"from":"auto","to":preferred_target(),"cards":[]}}),Some(guard))?; return Ok(result);}
                if translate {
                    if translation_provider().as_deref()!=Some("offline@local") && !windows_actions::message("Send recognized text to configured online translation providers? The image stays local.",true){
                        return Err("Selection cancelled".into());
                    }
                    {
                        let mut m=mgr.lock().unwrap();
                        for id in ["translate.screenshot","translate.selection","ocr.local"] {m.ensure_ready(id).map_err(|e|e.to_string())?;}
                    }
                    let reply=plugin_rpc.request(&json!({"cmd":"translate","instance":translation_provider(),"text":result["text"],"from":from,"to":to}))?;
                    cards=reply["outcomes"].clone();
                    result["outcomes"]=cards.clone();
                }
                if cfg!(feature="webview") {
                    popup.show(json!({"page":"translate","state":{"original":result["text"],"from":from,"to":to,"cards":cards}}),Some(guard))?;
                }
                Ok(result)
            })()),
            "/skin_editor"=>match settings.show(serde_json::json!({"page":"skin_editor"}),guard_rpc.as_ref().as_ref()){
                Ok(())=>(200,"{}".into()),
                Err(e)=>(500,serde_json::json!({"error":e}).to_string())
            },
            "/capture" => {
                let mut m = mgr.lock().unwrap();
                m.reap_dead_workers();
                match m.ensure_ready("capture.basic") {
                    Ok(_) => match fusion_core::platform::spawn_worker(WorkerKind::Capture) {
                        Ok(mut child) => {
                            let pid=child.id();
                            if !guard_rpc.as_ref().as_ref().is_some_and(|g|g.adopt(&child).is_ok()){let _=child.kill();let _=child.wait();return (500,serde_json::json!({"error":"Capture guard unavailable"}).to_string());}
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
                let tokens=match skin(&theme_id){Ok(t)=>t,Err(e)=>return (400,serde_json::json!({"error":e}).to_string())};
                match fusion_theme::validate(&tokens) {
                    Ok(()) => {
                        if let Err(e) = persist_features(&mgr.lock().unwrap(), None, Some(&theme_id),None) { return (500, serde_json::json!({"error":e.to_string()}).to_string()); }
                        popup.theme_changed();settings.theme_changed();
                        let version = tv.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                        (
                            200,
                            format!(
                                "{{\"ok\":true,\"theme_version\":{version},\"css_vars_bytes\":{}}}",
                                fusion_theme::tokens_to_css_vars(&tokens).len()
                            ),
                        )
                    }
                    Err(e) => (400, serde_json::json!({"error":e.to_string()}).to_string()),
                }
            }
            "/translate" => {
                let body: serde_json::Value =
                    serde_json::from_str(&req.body).unwrap_or_else(|_| serde_json::json!({}));
                if body.get("text").and_then(|v| v.as_str()).unwrap_or("").trim().is_empty() {
                    return (400, serde_json::json!({"error":"missing translation text"}).to_string());
                }
                let local=body["instance"]=="potext@local";
                if local && mgr.lock().unwrap().ensure_ready("plugin.potext").is_err(){return (403,serde_json::json!({"error":"Plugin disabled"}).to_string());}
                let payload = serde_json::json!({
                    "cmd": if local {"local_plugin"}else{"translate"},
                    "instance": body["instance"].as_str().map(str::to_owned).or_else(translation_provider),
                    "text": body.get("text").and_then(|t| t.as_str()).unwrap_or(""),
                    "from": body.get("from").and_then(|t| t.as_str()).unwrap_or("auto"),
                    "to": body.get("to").and_then(|t| t.as_str()).unwrap_or("zh-CN"),
                });
                match plugin_rpc.request(&payload) {
                    Ok(resp) => (200, resp.to_string()),
                    Err(e) => (500, serde_json::json!({"error":e}).to_string()),
                }
            }
            "/selection_translate" => {
                let original=match plugin_rpc.request(&serde_json::json!({"cmd":"selection_only"})){
                    Ok(reply)=>match reply["original"].as_str(){
                        Some(s)=>s.to_string(),
                        None=>return (422,reply.to_string())
                    },
                    Err(e)=>return (500,serde_json::json!({"error":e}).to_string())
                };
                if rpc::query_param(&req.query,"popup").as_deref()==Some("1"){
                    return match popup.show(serde_json::json!({"page":"translate","quick":true,"state":{"original":original,"from":"auto","to":preferred_target(),"cards":[]}}),guard_rpc.as_ref().as_ref()){
                        Ok(())=>(200,"{}".into()),Err(e)=>(500,serde_json::json!({"error":e}).to_string())
                    }
                }
                #[cfg(windows)]
                if translation_provider().as_deref()!=Some("offline@local") && !windows_actions::message("Send selected text to configured online translation providers?",true){
                    return (409,serde_json::json!({"error":"Selection cancelled"}).to_string());
                }
                if mgr.lock().unwrap().ensure_ready("translate.selection").is_err(){return (403,"{}".into());}
                let payload = serde_json::json!({
                    "cmd": "translate",
                    "instance":translation_provider(),"text":original,
                    "from": rpc::query_param(&req.query, "from").unwrap_or_else(|| "auto".into()),
                    "to": rpc::query_param(&req.query, "to").unwrap_or_else(|| "zh-CN".into()),
                });
                match plugin_rpc.request_idempotent(&payload, false) {
                    Ok(mut resp) => {
                        resp["original"]=serde_json::json!(original);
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
                            if let Err(e) = popup.show(serde_json::json!({
                                "page": "translate",

                                "state": {
                                    "original": resp["original"],
                                    "from": payload["from"],
                                    "to": payload["to"],
                                    "cards": cards,
                                },
                            }), guard_rpc.as_ref().as_ref()) { eprintln!("popup: {e}"); }
                        }
                        (200, resp.to_string())
                    }
                    Err(e) => (500, serde_json::json!({"error":e}).to_string()),
                }
            }
            "/config" => match settings.show(serde_json::json!({"page":"settings"}), guard_rpc.as_ref().as_ref()) {
                Ok(()) => (200, serde_json::json!({"ok":true}).to_string()),
                Err(e) => (500, serde_json::json!({"error":e}).to_string()),
            },
            "/input_translate" => {
                match popup.show(serde_json::json!({"page": "translate", "state": {"original": "", "from": "auto", "to": preferred_target(), "cards": []}}), guard_rpc.as_ref().as_ref()) {
                    Ok(()) => (200, "{\"ok\":true}".into()),
                    Err(e) => (500, serde_json::json!({"error":e}).to_string()),
                }
            }
            "/ui/mode" => {
                let body: serde_json::Value =
                    serde_json::from_str(&req.body).unwrap_or_else(|_| serde_json::json!({}));
                let mode = body.get("mode").and_then(|m| m.as_str()).unwrap_or("balanced");
                if !["strict", "balanced", "warm"].contains(&mode) {
                    return (400, serde_json::json!({"error": "invalid ui mode"}).to_string());
                }
                if let Err(e) = persist_features(&mgr.lock().unwrap(), Some(mode), None,None) { return (500, serde_json::json!({"error":e.to_string()}).to_string()); }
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
                    #[cfg(windows)]
                    "shortcuts"|"set_shortcut"=>match shortcuts::command(&mgr.lock().unwrap(),&body){Ok(v)=>(200,v.to_string()),Err(e)=>(400,serde_json::json!({"error":e}).to_string())},
                    "copy" => {
                        let text = body.get("text").and_then(|t| t.as_str()).unwrap_or("");
                        match copy_text_to_clipboard(text) {
                            Ok(()) => (200, serde_json::json!({"ok": true}).to_string()),
                            Err(e) => (500, serde_json::json!({"ok": false, "error": e}).to_string()),
                        }
                    }
                    "vocab"=>{
                        if mgr.lock().unwrap().ensure_ready("translate.vocab").is_err(){return (403,"{}".into())}
                        let _lock=export_lock.lock().unwrap();
                        let result=(||->Result<(),String>{
                            use std::io::Write;
                            let row=vocabulary_row(body["original"].as_str().unwrap_or(""),body["text"].as_str().unwrap_or(""))?;
                            let dir=config_path().parent().ok_or("No data path")?.to_path_buf();
                            std::fs::create_dir_all(&dir).map_err(|e|e.to_string())?;
                            let mut file=std::fs::OpenOptions::new().create(true).append(true).open(dir.join("vocabulary.tsv")).map_err(|e|e.to_string())?;
                            file.write_all(row.as_bytes()).map_err(|e|e.to_string())
                        })();
                        match result{Ok(())=>(200,"{}".into()),Err(e)=>(400,serde_json::json!({"error":e}).to_string())}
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

    eprintln!("fusion-core listening on http://{}", rpc::address());
    rpc::serve(listener, handler);
}

fn copy_text_to_clipboard(text: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        fusion_capture::desktop::copy_text(text)
    }
    #[cfg(not(windows))]
    {
        let _ = text;
        Err("clipboard copy is Windows-only in this build".into())
    }
}

fn vocabulary_row(source: &str, target: &str) -> Result<String, String> {
    fn field(text: &str) -> Result<String, String> {
        let value = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if value.is_empty() || value.len() > 16384 || value.contains('\0') {
            return Err("Invalid vocabulary field".into());
        }
        if value.starts_with(['=', '+', '-', '@']) {
            Ok(format!("'{value}"))
        } else {
            Ok(value)
        }
    }
    Ok(format!("{}\t{}\n", field(source)?, field(target)?))
}

#[test]
fn vocabulary_export_is_two_fields() {
    assert_eq!(
        vocabulary_row(" =test", "a\tb\nc").unwrap(),
        "'=test\ta b c\n"
    );
    assert!(vocabulary_row("", "").is_err());
}
