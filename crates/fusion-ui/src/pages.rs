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
    html_page_with_css(title, "", body, script)
}

fn html_page_with_css(title: &str, extra_css: &str, body: &str, script: &str) -> String {
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\">\
         <title>{title}</title><style>{PAGE_CSS}{extra_css}</style></head>\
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

const SKIN_EDITOR_CSS: &str = r#"
.skin-preview { position: sticky; top: 0; z-index: 2; padding-bottom: 4px;
  background: var(--color-bg-window, #18181b); }
.pv-stage {
  background: linear-gradient(135deg, var(--color-accent, #3b82f6),
    var(--color-success, #22c55e) 55%, var(--color-warning, #f59e0b));
  border-radius: var(--radius-window, 12px); padding: 16px;
}
.pv-window {
  background: var(--color-bg-window, #18181be6);
  border: 1px solid var(--color-border, #ffffff1f);
  border-radius: var(--radius-window, 12px); padding: 10px;
  backdrop-filter: blur(var(--blur-radius, 24px));
  -webkit-backdrop-filter: blur(var(--blur-radius, 24px));
}
.pv-toolbar {
  display: flex; gap: 6px; align-items: center;
  background: var(--color-bg-elevated, #3f3f46);
  border-radius: var(--radius-pin, 8px); padding: 6px 8px; margin-bottom: 10px;
}
.pv-tool {
  background: var(--color-bg-surface, #27272a);
  color: var(--color-text-primary, #f4f4f5);
  border: 1px solid var(--color-border, #ffffff1f);
  border-radius: var(--radius-pin, 8px); padding: 2px 10px; font-size: 12px;
}
.pv-tool.primary { background: var(--color-accent, #3b82f6); color: #fff; border-color: transparent; }
.pv-original { color: var(--color-text-secondary, #a1a1aa); font-size: 12px; padding: 0 2px; }
.pv-card {
  background: var(--color-bg-surface, #27272a);
  border: 1px solid var(--color-border, #ffffff1f);
  border-radius: var(--radius-window, 12px); padding: 10px 12px; margin-top: 6px;
  backdrop-filter: blur(var(--blur-radius, 24px));
  -webkit-backdrop-filter: blur(var(--blur-radius, 24px));
}
.pv-card .head { display: flex; justify-content: space-between; align-items: center; }
.pv-svc { color: var(--color-accent, #3b82f6); font-size: 12px; font-weight: 600; }
.pv-ms { color: var(--color-text-muted, #71717a); font-size: 11px; }
.pv-text { color: var(--color-text-primary, #f4f4f5); margin-top: 4px; }
.contrast { margin: 8px 2px 2px; font-size: 12px; }
.contrast.warn { color: var(--color-danger, #ef4444); font-weight: 600; }
.contrast.ok { color: var(--color-success, #22c55e); }
.skin-row { display: flex; align-items: center; gap: 8px; padding: 4px 0; }
.skin-row .name { flex: 1; color: var(--color-text-secondary, #a1a1aa); }
.skin-row .key { color: var(--color-text-muted, #71717a); font-size: 11px; margin-left: 6px; }
input[type=color] { width: 44px; height: 28px; padding: 2px; cursor: pointer; }
.hex-input { width: 112px; font-family: ui-monospace, monospace; text-transform: uppercase; }
.hex-input.invalid { border-color: var(--color-danger, #ef4444); }
.slider-row { display: flex; align-items: center; gap: 8px; padding: 4px 0; }
.slider-row .name { width: 96px; color: var(--color-text-secondary, #a1a1aa); }
.slider-row input[type=range] { flex: 1; padding: 0; }
.slider-val { width: 48px; text-align: right; color: var(--color-text-secondary, #a1a1aa); }
.manifest-row { display: flex; align-items: center; gap: 8px; padding: 4px 0; }
.manifest-row .name { width: 64px; color: var(--color-text-secondary, #a1a1aa); }
.manifest-row input { flex: 1; }
.skin-actions { display: flex; gap: 8px; margin: 14px 0 6px; }
button.primary { background: var(--color-accent, #3b82f6); color: #fff;
  border-color: transparent; padding: 6px 16px; }
.skin-status { color: var(--color-text-secondary, #a1a1aa); font-size: 12px; min-height: 18px; }
"#;

// Vanilla JS, no external assets. `__TOKENS_JSON__` is replaced with the
// escaped tokens JSON by `skin_editor_page`. All dynamic text goes
// through textContent / input .value, never markup injection.
const SKIN_EDITOR_SCRIPT: &str = r#"
var initialTokens = __TOKENS_JSON__;
var KNOWN_PALETTE = [
  ['accent', '强调色', '#3B82F6'],
  ['accentHover', '强调色（悬停）', '#2563EB'],
  ['bgWindow', '窗口背景', '#18181BE6'],
  ['bgSurface', '卡片背景', '#27272ACC'],
  ['bgElevated', '浮层背景', '#3F3F46FF'],
  ['border', '边框', '#FFFFFF1F'],
  ['textPrimary', '主文本', '#F4F4F5'],
  ['textSecondary', '次文本', '#A1A1AA'],
  ['textMuted', '弱文本', '#71717A'],
  ['success', '成功', '#22C55E'],
  ['warning', '警告', '#F59E0B'],
  ['danger', '危险', '#EF4444']
];
var HEX_RE = /^#[0-9a-fA-F]{6}([0-9a-fA-F]{2})?$/;
function clone(o) { return JSON.parse(JSON.stringify(o)); }
function el(tag, cls, text) {
  var e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text !== undefined) e.textContent = text;
  return e;
}
function post(msg) { if (window.ipc) window.ipc.postMessage(JSON.stringify(msg)); }
function kebab(s) {
  return s.replace(/[A-Z]/g, function(c) { return '-' + c.toLowerCase(); });
}
function normalize(raw) {
  var t = (raw && typeof raw === 'object') ? clone(raw) : {};
  if (!t.palette || typeof t.palette !== 'object') t.palette = {};
  KNOWN_PALETTE.forEach(function(item) {
    if (!HEX_RE.test(t.palette[item[0]] || '')) t.palette[item[0]] = item[2];
  });
  Object.keys(t.palette).forEach(function(k) {
    if (!HEX_RE.test(t.palette[k])) delete t.palette[k];
  });
  if (!t.material || typeof t.material !== 'object') t.material = {};
  function num(snake, camel, def, min, max) {
    var v = t.material[snake];
    if (typeof v !== 'number') v = t.material[camel];
    if (typeof v !== 'number' || isNaN(v)) v = def;
    t.material[snake] = Math.round(Math.min(max, Math.max(min, v)));
    delete t.material[camel];
  }
  num('corner_radius', 'cornerRadius', 12, 0, 32);
  num('pin_corner_radius', 'pinCornerRadius', 8, 0, 32);
  num('blur_radius', 'blurRadius', 24, 0, 64);
  if (typeof t.material.mode !== 'string') t.material.mode = 'acrylic';
  return t;
}
var initial = normalize(initialTokens);
var tokens = clone(initial);

var root = document.getElementById('root');
root.appendChild(el('h2', null, '实时预览'));
// Preview mock: capture toolbar + translate card over a colourful
// backdrop so translucency and backdrop blur are actually visible.
// CSS variables are set on this container only, so editing can never
// make the editor itself unreadable.
var preview = el('div', 'skin-preview');
var stage = el('div', 'pv-stage');
var pvWindow = el('div', 'pv-window');
var toolbar = el('div', 'pv-toolbar');
['截图', '翻译', '钉住', '标注'].forEach(function(label, i) {
  toolbar.appendChild(el('span', i === 0 ? 'pv-tool primary' : 'pv-tool', label));
});
pvWindow.appendChild(toolbar);
pvWindow.appendChild(el('div', 'pv-original',
  'The quick brown fox jumps over the lazy dog.'));
var pvCard = el('div', 'pv-card');
var pvHead = el('div', 'head');
pvHead.appendChild(el('span', 'pv-svc', 'google@default'));
pvHead.appendChild(el('span', 'pv-ms', '42 ms'));
pvCard.appendChild(pvHead);
pvCard.appendChild(el('div', 'pv-text', '敏捷的棕色狐狸跳过懒狗。'));
pvWindow.appendChild(pvCard);
stage.appendChild(pvWindow);
preview.appendChild(stage);
var contrastBox = el('div', 'contrast');
contrastBox.setAttribute('role', 'alert');
preview.appendChild(contrastBox);
root.appendChild(preview);

function luminance(hex) {
  function channel(i) {
    var v = parseInt(hex.substr(i, 2), 16) / 255;
    return v <= 0.03928 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4);
  }
  return 0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5);
}
function contrastRatio(a, b) {
  var la = luminance(a), lb = luminance(b);
  var hi = Math.max(la, lb), lo = Math.min(la, lb);
  return (hi + 0.05) / (lo + 0.05);
}
function updateContrast() {
  var ratio = contrastRatio(tokens.palette.textPrimary, tokens.palette.bgWindow);
  var text = '主文本 / 窗口背景对比度 ' + ratio.toFixed(2) + ':1';
  if (ratio < 4.5) {
    contrastBox.className = 'contrast warn';
    contrastBox.textContent = '⚠ ' + text + '，低于 WCAG 4.5:1，正文可能难以阅读';
  } else {
    contrastBox.className = 'contrast ok';
    contrastBox.textContent = text + ' ✓ 达到 WCAG 4.5:1';
  }
}
function applyPreview() {
  Object.keys(tokens.palette).forEach(function(k) {
    preview.style.setProperty('--color-' + kebab(k), tokens.palette[k]);
  });
  preview.style.setProperty('--radius-window', tokens.material.corner_radius + 'px');
  preview.style.setProperty('--radius-pin', tokens.material.pin_corner_radius + 'px');
  preview.style.setProperty('--blur-radius', tokens.material.blur_radius + 'px');
  updateContrast();
}

root.appendChild(el('h2', null, '主题色板'));
var paletteBox = el('div');
root.appendChild(paletteBox);
function paletteKeys() {
  var known = KNOWN_PALETTE.map(function(item) { return item[0]; });
  var extra = Object.keys(tokens.palette).filter(function(k) {
    return known.indexOf(k) < 0;
  }).sort();
  return KNOWN_PALETTE.map(function(item) {
    return { key: item[0], label: item[1] };
  }).concat(extra.map(function(k) { return { key: k, label: k }; }));
}
function renderPalette() {
  paletteBox.textContent = '';
  paletteKeys().forEach(function(item) {
    var key = item.key;
    var row = el('div', 'skin-row');
    var name = el('span', 'name', item.label);
    name.appendChild(el('span', 'key', key));
    row.appendChild(name);
    var color = document.createElement('input');
    color.type = 'color';
    color.value = tokens.palette[key].substr(0, 7).toLowerCase();
    color.setAttribute('aria-label', item.label);
    var hex = document.createElement('input');
    hex.type = 'text';
    hex.className = 'hex-input';
    hex.value = tokens.palette[key].toUpperCase();
    hex.spellcheck = false;
    hex.setAttribute('aria-label', item.label + ' hex');
    // The native color picker has no alpha channel: keep the existing
    // alpha byte (if any) when the RGB part changes.
    color.oninput = function() {
      var alpha = tokens.palette[key].length === 9
        ? tokens.palette[key].substr(7) : '';
      tokens.palette[key] = (color.value + alpha).toUpperCase();
      hex.value = tokens.palette[key];
      hex.className = 'hex-input';
      applyPreview();
    };
    hex.oninput = function() {
      var v = hex.value.trim();
      if (HEX_RE.test(v)) {
        tokens.palette[key] = v.toUpperCase();
        color.value = v.substr(0, 7).toLowerCase();
        hex.className = 'hex-input';
        applyPreview();
      } else {
        hex.className = 'hex-input invalid';
      }
    };
    hex.onchange = function() {
      if (!HEX_RE.test(hex.value.trim())) {
        hex.value = tokens.palette[key].toUpperCase();
        hex.className = 'hex-input';
      }
    };
    row.appendChild(color);
    row.appendChild(hex);
    paletteBox.appendChild(row);
  });
}

root.appendChild(el('h2', null, '材质'));
var sliders = {};
[
  ['corner_radius', '窗口圆角', 0, 32],
  ['pin_corner_radius', '钉图圆角', 0, 32],
  ['blur_radius', '背景模糊', 0, 64]
].forEach(function(spec) {
  var field = spec[0];
  var row = el('div', 'slider-row');
  row.appendChild(el('span', 'name', spec[1]));
  var range = document.createElement('input');
  range.type = 'range';
  range.min = String(spec[2]);
  range.max = String(spec[3]);
  range.step = '1';
  range.value = String(tokens.material[field]);
  range.setAttribute('aria-label', spec[1]);
  var val = el('span', 'slider-val', tokens.material[field] + 'px');
  range.oninput = function() {
    tokens.material[field] = parseInt(range.value, 10);
    val.textContent = range.value + 'px';
    applyPreview();
  };
  sliders[field] = { range: range, val: val };
  row.appendChild(range);
  row.appendChild(val);
  root.appendChild(row);
});
function syncSliders() {
  Object.keys(sliders).forEach(function(field) {
    sliders[field].range.value = String(tokens.material[field]);
    sliders[field].val.textContent = tokens.material[field] + 'px';
  });
}

root.appendChild(el('h2', null, '皮肤信息'));
var manifestInputs = {};
[
  ['name', '名称', '我的皮肤'],
  ['author', '作者', ''],
  ['version', '版本', '1.0.0'],
  ['description', '描述', '']
].forEach(function(spec) {
  var row = el('div', 'manifest-row');
  row.appendChild(el('span', 'name', spec[1]));
  var input = document.createElement('input');
  input.type = 'text';
  input.value = spec[2];
  input.setAttribute('aria-label', spec[1]);
  manifestInputs[spec[0]] = input;
  row.appendChild(input);
  root.appendChild(row);
});

var actions = el('div', 'skin-actions');
var exportBtn = el('button', 'primary', '导出 .fskin');
var resetBtn = el('button', null, '重置为初始值');
actions.appendChild(exportBtn);
actions.appendChild(resetBtn);
root.appendChild(actions);
var status = el('div', 'skin-status');
root.appendChild(status);

exportBtn.onclick = function() {
  var manifest = {
    name: manifestInputs.name.value.trim() || '我的皮肤',
    version: manifestInputs.version.value.trim() || '1.0.0',
    author: manifestInputs.author.value.trim(),
    description: manifestInputs.description.value.trim(),
    dark: luminance(tokens.palette.bgWindow) < 0.2
  };
  if (window.ipc) {
    post({ cmd: 'export_skin', manifest: manifest, tokens: tokens });
    status.textContent = '已发送导出请求：' + manifest.name + '.fskin';
  } else {
    status.textContent = '当前环境无 IPC，无法导出';
  }
};
resetBtn.onclick = function() {
  tokens = clone(initial);
  renderPalette();
  syncSliders();
  applyPreview();
  status.textContent = '已重置为初始值';
};

renderPalette();
applyPreview();
"#;

/// Visual skin editor (settings page section): one color picker + hex
/// field per palette entry, corner-radius / blur sliders, a live
/// preview (capture toolbar + translate card mock) driven by CSS
/// variables, a WCAG contrast warning for textPrimary on bgWindow,
/// and export/reset actions. Export posts
/// `{cmd:'export_skin', manifest, tokens}` over IPC; core packages it
/// with `fusion_theme::fskin::export_fskin`. Reset is local (back to
/// the tokens the page was opened with).
///
/// `tokens_json` is the current skin's tokens as JSON (the
/// `ThemeTokens` serde shape); invalid JSON falls back to defaults
/// instead of breaking the settings page.
pub fn skin_editor_page(tokens_json: &str) -> String {
    let parsed: serde_json::Value =
        serde_json::from_str(tokens_json).unwrap_or_else(|_| serde_json::json!({}));
    // Same script-breakout guard as the translate page, plus the two
    // JS line separators JSON allows raw inside strings.
    let embedded = serde_json::to_string(&parsed)
        .unwrap_or_else(|_| "{}".into())
        .replace('<', "\\u003c")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    let script = SKIN_EDITOR_SCRIPT.replace("__TOKENS_JSON__", &embedded);
    html_page_with_css(
        "FusionDesk 皮肤编辑器",
        SKIN_EDITOR_CSS,
        "<div id=\"root\"></div>",
        &script,
    )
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

    #[test]
    fn skin_editor_has_palette_sliders_preview_and_export() {
        let tokens = serde_json::to_string(&fusion_theme::default_dark()).unwrap();
        let html = skin_editor_page(&tokens);
        // Current tokens embedded; one color picker + hex field per
        // palette entry is built from them in JS.
        assert!(html.contains("#3B82F6"));
        assert!(html.contains("textPrimary"));
        assert!(html.contains("color.type = 'color'"));
        assert!(html.contains("hex-input"));
        // Corner-radius / blur sliders over the material tokens.
        assert!(html.contains("range.type = 'range'"));
        assert!(html.contains("corner_radius"));
        assert!(html.contains("blur_radius"));
        // Live preview mock + CSS variables + WCAG warning.
        assert!(html.contains("pv-toolbar"));
        assert!(html.contains("pv-card"));
        assert!(html.contains("setProperty('--color-'"));
        assert!(html.contains("contrastRatio"));
        assert!(html.contains("4.5"));
        // Export / reset actions.
        assert!(html.contains("export_skin"));
        assert!(html.contains("manifest"));
        assert!(html.contains("重置为初始值"));
        // No external assets, no markup injection sink.
        assert!(!html.contains("innerHTML"));
        assert!(!html.contains("http://"));
        assert!(!html.contains("https://"));
        assert!(!html.contains("src="));
    }

    #[test]
    fn skin_editor_escapes_script_breakout_and_bad_json() {
        let html =
            skin_editor_page(r##"{"palette":{"accent":"</script><script>alert(1)</script>"}}"##);
        assert_eq!(html.matches("</script>").count(), 1);
        assert!(html.contains("\\u003c/script>"));
        // Invalid JSON falls back to defaults instead of panicking.
        let html = skin_editor_page("not json {");
        assert!(html.contains("export_skin"));
        assert!(html.contains("KNOWN_PALETTE"));
    }
}
