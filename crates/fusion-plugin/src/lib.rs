//! FusionDesk plugin worker (`--role=plugin`).
//!
//! Owns everything translation-shaped so the resident core stays tiny:
//! selection capture, parallel translation services, QuickJS `.potext`
//! plugins, and the screenshot-translate pipeline. The worker speaks
//! JSON-lines on stdin/stdout to the core; when stdin closes (core died)
//! it exits immediately — the third orphan guard beside Job Object /
//! PDEATHSIG.
//!
//! Protocol (one JSON object per line):
//!   {"cmd":"translate","text":"hello","from":"en","to":"zh-CN"}
//!   {"cmd":"selection_translate","from":"auto","to":"zh-CN"}
//!   {"cmd":"services"}
//!   {"cmd":"shutdown"}
//! Responses are one JSON object per line with the same `cmd`.

pub mod js;
pub mod pipeline;
pub mod selection;
pub mod services;
#[cfg(windows)]
pub mod windows_selection;

use selection::{capture_selection, SelectionConfig, SelfTriggerGuard};
use services::{default_registry, CancelToken, TranslateRequest};
use std::io::{BufRead, Write};
use std::time::Duration;

pub fn run() -> Result<(), String> {
    let registry = default_registry();
    let guard = SelfTriggerGuard::new();
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    use std::io::Read;
    let mut input = stdin.lock();
    loop {
        let mut line = String::new();
        let n = input
            .by_ref()
            .take((2 << 20) + 1)
            .read_line(&mut line)
            .map_err(|e| format!("plugin stdin: {e}"))?;
        if n == 0 {
            break;
        }
        if n > 2 << 20 {
            return Err("plugin request exceeds 2 MiB".into());
        }
        if line.trim().is_empty() {
            continue;
        }
        let req: serde_json::Value =
            serde_json::from_str(&line).unwrap_or_else(|_| serde_json::json!({}));
        let cmd = req.get("cmd").and_then(|c| c.as_str()).unwrap_or("");
        let response = match cmd {
            "shutdown" => break,
            "services" => serde_json::json!({
                "cmd": "services",
                "instances": registry.instance_ids(),
            }),
            "local_plugin" => {
                let before = std::time::Instant::now();
                let result = js::local_translation(
                    req["text"].as_str().unwrap_or(""),
                    req["from"].as_str().unwrap_or("auto"),
                    req["to"].as_str().unwrap_or("zh-CN"),
                );
                serde_json::json!({"cmd":"translate","outcomes":[{
                    "instance":"potext@local","ok":result.is_ok(),"text":result.as_deref().unwrap_or(""),
                    "error":result.as_ref().err(),"elapsed_ms":before.elapsed().as_millis()
                }]})
            }
            "selection_only" => match capture_current_selection(&guard) {
                Ok(text) => serde_json::json!({"original":text}),
                Err(e) => serde_json::json!({"error":e}),
            },
            "translate" => {
                let text = req.get("text").and_then(|t| t.as_str()).unwrap_or("");
                let from = req.get("from").and_then(|t| t.as_str()).unwrap_or("auto");
                let to = req.get("to").and_then(|t| t.as_str()).unwrap_or("zh-CN");
                let selected;
                let providers = if let Some(id) = req.get("instance").and_then(|v| v.as_str()) {
                    selected = registry
                        .only(id)
                        .or_else(|| services::explicit_service(id))
                        .unwrap_or_default();
                    &selected
                } else {
                    &registry
                };
                let outcomes = providers.translate_all(
                    &TranslateRequest::new(text, from, to),
                    &CancelToken::new(),
                    Duration::from_secs(20),
                );
                serde_json::json!({"cmd": "translate", "outcomes": outcomes})
            }
            "selection_translate" => {
                let from = req.get("from").and_then(|t| t.as_str()).unwrap_or("auto");
                let to = req.get("to").and_then(|t| t.as_str()).unwrap_or("zh-CN");
                match capture_current_selection(&guard) {
                    Ok(text) => {
                        let outcomes = registry.translate_all(
                            &TranslateRequest::new(text.clone(), from, to),
                            &CancelToken::new(),
                            Duration::from_secs(20),
                        );
                        serde_json::json!({
                            "cmd": "selection_translate",
                            "original": text,
                            "outcomes": outcomes,
                        })
                    }
                    Err(e) => serde_json::json!({
                        "cmd": "selection_translate",
                        "error": e,
                    }),
                }
            }
            other => serde_json::json!({"cmd": other, "error": "unknown cmd"}),
        };
        writeln!(stdout, "{response}").map_err(|e| format!("plugin stdout: {e}"))?;
        stdout.flush().ok();
    }
    Ok(())
}

fn capture_current_selection(guard: &SelfTriggerGuard) -> Result<String, String> {
    #[cfg(windows)]
    {
        capture_selection(
            &windows_selection::WindowsClipboard,
            &SelectionConfig::default(),
            guard,
        )
        .map_err(|e| e.to_string())
    }
    #[cfg(not(windows))]
    {
        let _ = guard;
        Err("selection capture is Windows-only in M3 (X11 PRIMARY / Wayland portal later)".into())
    }
}
