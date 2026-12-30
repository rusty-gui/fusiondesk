//! Bindings shared by the settings editor and Windows message loop.
use super::{config_path, FeatureManager, FeaturesFile, CATALOGUE};
use fusion_core::{
    features::{FeatureConfig, FeatureState},
    hotkey::parse_chord,
    platform::win_native,
};
use serde_json::{json, Value};

const ACTIONS: &[(&str, &str)] = &[
    ("capture.basic", "截图"),
    ("pin.static", "贴图"),
    ("translate.selection", "划词翻译"),
    ("translate.screenshot", "截图翻译"),
    ("input", "输入翻译"),
    ("config", "设置"),
    ("ocr.local", "识别屏幕文字"),
    ("ocr.qrcode", "识别条码"),
    ("translate.clipboard", "剪贴板翻译"),
    ("pin.live_window", "窗口预览"),
    ("capture.scroll", "滚动截图"),
    ("privacy.auto_mosaic", "自动打码"),
    ("record.screen", "开始 / 停止录屏"),
    ("record.region", "区域录屏"),
    ("skin", "皮肤编辑器"),
    ("theme.reset", "恢复深色主题"),
];
fn default_key(id: &str) -> &'static str {
    match id {
        "theme.reset" => fusion_theme::fskin::RESET_HOTKEY,
        "config" => "Ctrl+Alt+F10",
        "input" => "Ctrl+Alt+I",
        _ => CATALOGUE
            .iter()
            .find(|s| s.id == id)
            .and_then(|s| s.default_hotkey)
            .unwrap_or(""),
    }
}
fn key<'a>(cfg: &'a FeaturesFile, id: &str) -> &'a str {
    if id == "theme.reset" {
        return default_key(id);
    }
    cfg.features
        .get(id)
        .map(|e| e.hotkey.as_deref().unwrap_or(""))
        .unwrap_or_else(|| default_key(id))
}
fn active(m: &FeatureManager, id: &str) -> bool {
    let on = |s| m.state(s).is_some_and(|v| v != FeatureState::Disabled);
    match id {
        "config" | "skin" | "theme.reset" => true,
        "input" => on("translate.selection"),
        "record.region" => on("record.screen"),
        "ocr.local" => on(id) && on("capture.basic"),
        _ => on(id),
    }
}
pub fn keys(m: &FeatureManager, cfg: &FeaturesFile) -> Vec<(String, String)> {
    ACTIONS
        .iter()
        .filter(|(id, _)| active(m, id) && !key(cfg, id).is_empty())
        .map(|(id, _)| (id.to_string(), key(cfg, id).to_string()))
        .collect()
}
fn validate(cfg: &FeaturesFile, id: &str, k: &str) -> Result<(), String> {
    if id == "theme.reset" || !ACTIONS.iter().any(|a| a.0 == id) {
        return Err("不可更改此快捷键".into());
    }
    if k.is_empty() {
        return Ok(());
    }
    if k.len() > 48 || !k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+') {
        return Err("快捷键格式无效".into());
    }
    let chord = parse_chord(k).map_err(|_| "请按组合键，例如 Ctrl+Alt+A")?;
    for &(other, name) in ACTIONS {
        if other != id && parse_chord(key(cfg, other)).ok() == Some(chord) {
            return Err(format!("已分配给「{name}」"));
        }
    }
    Ok(())
}
pub fn command(m: &FeatureManager, v: &Value) -> Result<Value, String> {
    let path = config_path();
    let mut cfg = FeaturesFile::load(&path).map_err(|e| e.to_string())?;
    if v["cmd"] == "set_shortcut" {
        let id = v["id"].as_str().ok_or("Missing action")?;
        let k = if v["reset"] == true {
            default_key(id)
        } else {
            v["key"].as_str().ok_or("Missing key")?
        };
        validate(&cfg, id, k)?;
        let mut next = cfg.clone();
        next.features
            .entry(id.to_string())
            .or_insert(FeatureConfig {
                enabled: active(m, id),
                hotkey: None,
                installed: false,
            })
            .hotkey = (!k.is_empty()).then(|| k.to_string());
        win_native::refresh(super::bindings(m, &next));
        if active(m, id) && !k.is_empty() && !win_native::registered(id, k) {
            win_native::refresh(super::bindings(m, &cfg));
            return Err("系统或其他程序已占用此快捷键，请换一组".into());
        }
        if let Err(e) = next.save(&path) {
            win_native::refresh(super::bindings(m, &cfg));
            return Err(e.to_string());
        }
        cfg = next;
    }
    let rows=ACTIONS.iter().map(|&(id,name)|{
 let k=key(&cfg,id);
 json!({"id":id,"name":name,"key":k,"active":active(m,id),"registered":win_native::registered(id,k),"fixed":id=="theme.reset"})
 }).collect::<Vec<_>>();
    Ok(json!({"enabled":rows}))
}
#[test]
fn chord_conflicts_use_virtual_key_and_modifiers() {
    let cfg = FeaturesFile::default();
    assert!(validate(&cfg, "config", "aLt+CONTROL+a").is_err());
    assert!(validate(&cfg, "config", "Ctrl+Shift+Alt+R").is_err());
    assert!(validate(&cfg, "config", "X").is_err());
    assert!(validate(&cfg, "config", "").is_ok());
    assert!(validate(&cfg, "capture.scroll", "Ctrl+F8").is_ok());
    assert!(validate(&cfg, "theme.reset", "").is_err());
    assert!(validate(&cfg, "fake", "").is_err());
}
