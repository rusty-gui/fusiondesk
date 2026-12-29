//! Built-in WebView pages (translate window + settings skeleton).
//!
//! Vanilla JS, no framework, no external assets: the whole page is a
//! string constant, styled exclusively through the skin CSS variables
//! (`--color-*`, `--radius-window`, ...) injected by
//! [`crate::apply_theme_js`], so a skin switch restyles it live.
//! All dynamic text is inserted via `textContent`, never `innerHTML`,
//! so translated text cannot inject markup.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranslateCard {
    /// Instance id `name@uuid`.
    pub instance: String,
    pub ok: bool,
    pub text: String,
    pub error: Option<String>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranslatePageState {
    pub original: String,
    pub from: String,
    pub to: String,
    pub cards: Vec<TranslateCard>,
}

const PAGE_CSS: &str = r#"
* { box-sizing: border-box; margin: 0; }
body {
  font-family: var(--font-sans, system-ui, sans-serif);
  font-size: var(--font-size-base, 14px);
  line-height: var(--line-height, 1.6);
  background: var(--color-bg-window, #18181b);
  color: var(--color-text-primary, #f4f4f5);
  padding: 12px;
}
.original {
  background: var(--color-bg-surface, #27272a);
  border: 1px solid var(--color-border, #ffffff1f);
  border-radius: var(--radius-window, 12px);
  padding: 10px 12px;
  white-space: pre-wrap;
  word-break: break-word;
}
.langs { color: var(--color-text-secondary, #a1a1aa); font-size: 12px; margin: 6px 2px; }
.card {
  background: var(--color-bg-surface, #27272a);
  border: 1px solid var(--color-border, #ffffff1f);
  border-radius: var(--radius-window, 12px);
  padding: 10px 12px;
  margin-top: 10px;
}
.card .head { display: flex; justify-content: space-between; align-items: center; }
.card .svc { color: var(--color-accent, #3b82f6); font-size: 12px; font-weight: 600; }
.card .ms { color: var(--color-text-muted, #71717a); font-size: 11px; }
.card .text { white-space: pre-wrap; word-break: break-word; margin-top: 4px; }
.card .err { color: var(--color-danger, #ef4444); }
button {
  background: var(--color-bg-elevated, #3f3f46);
  color: var(--color-text-primary, #f4f4f5);
  border: 1px solid var(--color-border, #ffffff1f);
  border-radius: 8px;
  padding: 2px 10px;
  cursor: pointer;
  font-size: 12px;
}
button:hover { border-color: var(--color-accent, #3b82f6); }
.actions { display: flex; gap: 6px; margin-top: 8px; }
h2 { font-size: 15px; margin: 14px 0 6px; }
label { display: flex; justify-content: space-between; align-items: center;
        padding: 6px 0; color: var(--color-text-secondary, #a1a1aa); }
select, input {
  background: var(--color-bg-elevated, #3f3f46);
  color: var(--color-text-primary, #f4f4f5);
  border: 1px solid var(--color-border, #ffffff1f);
  border-radius: 8px; padding: 3px 8px;
}
"#;

fn html_page(title: &str, body: &str, script: &str) -> String {
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\">\
         <title>{title}</title><style>{PAGE_CSS}</style></head>\
         <body>{body}<script>{script}</script></body></html>"
    )
}

/// Translate window: original text + one card per engine, copy buttons,
/// TTS button placeholder (wired in M4 with translate.tts).
pub fn translate_page(state: &TranslatePageState) -> String {
    let state_json = serde_json::to_string(state).unwrap_or_else(|_| "{}".into());
    // `</script>` can never appear inside a JSON string we emit safely:
    // escape `<` so user text cannot break out of the script block.
    let state_json = state_json.replace('<', "\\u003c");
    let script = format!(
        r#"
var state = {state_json};
function el(tag, cls, text) {{
  var e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text !== undefined) e.textContent = text;
  return e;
}}
var root = document.getElementById('root');
root.appendChild(el('div', 'original', state.original));
root.appendChild(el('div', 'langs', state.from + ' → ' + state.to));
state.cards.forEach(function(card) {{
  var c = el('div', 'card');
  var head = el('div', 'head');
  head.appendChild(el('span', 'svc', card.instance));
  head.appendChild(el('span', 'ms', card.elapsed_ms + ' ms'));
  c.appendChild(head);
  if (card.ok) {{
    c.appendChild(el('div', 'text', card.text));
    var actions = el('div', 'actions');
    var copy = el('button', null, '复制');
    copy.onclick = function() {{
      if (window.ipc) window.ipc.postMessage(JSON.stringify({{cmd:'copy', text: card.text}}));
      copy.textContent = '已复制';
    }};
    var tts = el('button', null, '朗读');
    tts.onclick = function() {{
      if (window.ipc) window.ipc.postMessage(JSON.stringify({{cmd:'tts', text: card.text}}));
    }};
    actions.appendChild(copy);
    actions.appendChild(tts);
    c.appendChild(actions);
  }} else {{
    c.appendChild(el('div', 'text err', card.error || 'failed'));
  }}
  root.appendChild(c);
}});
"#
    );
    html_page("FusionDesk 翻译", "<div id=\"root\"></div>", &script)
}

/// Settings skeleton: feature toggles + UI memory mode. Values are
/// posted back over IPC; the core persists them to features.json.
pub fn settings_page(ui_mode: &str, features: &[(String, bool)]) -> String {
    let features_json = serde_json::to_string(
        &features
            .iter()
            .map(|(id, enabled)| serde_json::json!({"id": id, "enabled": enabled}))
            .collect::<Vec<_>>(),
    )
    .unwrap_or_else(|_| "[]".into())
    .replace('<', "\\u003c");
    let script = format!(
        r#"
var features = {features_json};
var root = document.getElementById('root');
function post(msg) {{ if (window.ipc) window.ipc.postMessage(JSON.stringify(msg)); }}
var modeLabel = document.createElement('label');
modeLabel.textContent = 'UI 内存模式';
var mode = document.createElement('select');
['strict','balanced','warm'].forEach(function(m) {{
  var o = document.createElement('option');
  o.value = m; o.textContent = m;
  if (m === '{ui_mode}') o.selected = true;
  mode.appendChild(o);
}});
mode.onchange = function() {{ post({{cmd:'ui_mode', mode: mode.value}}); }};
modeLabel.appendChild(mode);
root.appendChild(modeLabel);
var h = document.createElement('h2');
h.textContent = '功能开关';
root.appendChild(h);
features.forEach(function(f) {{
  var label = document.createElement('label');
  label.textContent = f.id;
  var box = document.createElement('input');
  box.type = 'checkbox';
  box.checked = f.enabled;
  box.onchange = function() {{
    post({{cmd: box.checked ? 'feature_enable' : 'feature_disable', id: f.id}});
  }};
  label.appendChild(box);
  root.appendChild(label);
}});
"#
    );
    html_page("FusionDesk 设置", "<div id=\"root\"></div>", &script)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translate_page_escapes_script_breakout() {
        let state = TranslatePageState {
            original: "</script><script>alert(1)</script>".into(),
            from: "en".into(),
            to: "zh-CN".into(),
            cards: vec![TranslateCard {
                instance: "google@default".into(),
                ok: true,
                text: "你好".into(),
                error: None,
                elapsed_ms: 42,
            }],
        };
        let html = translate_page(&state);
        // Only the page's own script tags exist.
        assert_eq!(html.matches("</script>").count(), 1);
        assert!(html.contains("google@default"));
        assert!(html.contains("textContent"));
        assert!(!html.contains("innerHTML"));
    }

    #[test]
    fn settings_page_lists_features() {
        let html = settings_page(
            "balanced",
            &[("capture.basic".into(), true), ("ocr.local".into(), false)],
        );
        assert!(html.contains("capture.basic"));
        assert!(html.contains("balanced"));
        assert!(html.contains("feature_enable"));
    }
}
