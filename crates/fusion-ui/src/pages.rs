//! Built-in WebView pages (translate window + settings skeleton).
//!
//! Vanilla JS, no framework, no external assets: the whole page is a
//! string constant, styled exclusively through the skin CSS variables
//! (`--color-*`, `--radius-window`, ...) injected by
//! [`crate::apply_theme_js`], so a skin switch restyles it live.
//! All dynamic text is inserted via `textContent`, never `innerHTML`,
//! so translated text cannot inject markup.
//!
//! ## IPC ack convention (core wiring)
//!
//! Actions that must not fake success (copy, settings toggles,
//! translate retry) post `{cmd, ack_id, ...}` over `window.ipc` and
//! stay in a pending/disabled state until the core answers by
//! evaluating `window.__fusionAck(ack_id, ok, error)` in the page
//! (`ok` boolean, `error` optional string). On `ok=false`, on a
//! missing IPC bridge, or after a 5 s timeout the page shows the
//! failure and rolls the control back to its previous value — it
//! never displays "已复制" / a flipped switch optimistically.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranslateCard {
    /// Instance id `name@uuid`.
    pub instance: String,
    pub ok: bool,
    pub text: String,
    pub error: Option<String>,
    pub elapsed_ms: u64,
    /// Engine still running: render a loading placeholder with
    /// disabled actions instead of an empty/failed card.
    #[serde(default)]
    pub loading: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranslatePageState {
    pub original: String,
    pub from: String,
    pub to: String,
    pub cards: Vec<TranslateCard>,
}

const PAGE_CSS: &str = r#"
/* Design tokens: one spacing scale, one minimum target size, radii
   bridged to the skin variables so a skin switch restyles controls
   too. Every rule below consumes tokens, never raw one-off values. */
:root {
  --space-1: 4px;
  --space-2: 8px;
  --space-3: 12px;
  --space-4: 16px;
  --target-min-height: 36px;
  --radius-card: var(--radius-window, 12px);
  --radius-control: var(--radius-pin, 8px);
  --focus-ring: 2px solid var(--color-accent, #3b82f6);
  /* Motion tokens (skin-overridable via fusion-theme CSS vars).
     Apple-style: spring overshoot, tiered durations, transform +
     opacity only so the compositor never reflows. */
  --motion-spring: cubic-bezier(.34,1.56,.64,1);
  --motion-micro: 120ms;
  --motion-state: 250ms;
  --motion-page: 450ms;
  --motion-press-scale: .96;
  --motion-stagger: 40ms;
  --motion-rise: 8px;
  --glass-blur: 24px;
  --glass-saturate: 1.8;
  --glass-shadow: 0 1px 2px rgba(0,0,0,.18), 0 8px 24px rgba(0,0,0,.22),
                  0 24px 64px rgba(0,0,0,.28);
  --glass-shadow-lift: 0 2px 4px rgba(0,0,0,.20), 0 14px 36px rgba(0,0,0,.26),
                       0 32px 80px rgba(0,0,0,.32);
}
* { box-sizing: border-box; margin: 0; }
body {
  font-family: var(--font-sans, system-ui, sans-serif);
  font-size: var(--font-size-base, 14px);
  line-height: var(--line-height, 1.6);
  background: var(--color-bg-window, #18181b);
  color: var(--color-text-primary, #f4f4f5);
  padding: var(--space-3);
  /* Liquid Glass window surface + popup entrance (scale from .96). */
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  animation: fusion-popup var(--motion-page) var(--motion-spring) both;
  transform-origin: 50% 40%;
}
@keyframes fusion-popup {
  from { opacity: 0; transform: scale(.96) translateY(var(--motion-rise)); }
  to { opacity: 1; transform: scale(1) translateY(0); }
}
@keyframes fusion-rise {
  from { opacity: 0; transform: translateY(var(--motion-rise)); }
  to { opacity: 1; transform: translateY(0); }
}
/* Staggered fade-rise entrance; JS sets --i per item. */
.rise {
  animation: fusion-rise var(--motion-page) var(--motion-spring) both;
  animation-delay: calc(var(--i, 0) * var(--motion-stagger));
  will-change: transform, opacity;
}
.original {
  background: var(--color-bg-surface, #27272a);
  border: 1px solid var(--color-border, #ffffff1f);
  border-radius: var(--radius-card);
  padding: var(--space-2) var(--space-3);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  box-shadow: var(--glass-shadow);
  white-space: pre-wrap;
  word-break: break-word;
}
.langs { color: var(--color-text-secondary, #a1a1aa); font-size: 12px;
         margin: var(--space-1) var(--space-1); }
.card {
  background: var(--color-bg-surface, #27272a);
  border: 1px solid var(--color-border, #ffffff1f);
  border-radius: var(--radius-card);
  padding: var(--space-2) var(--space-3);
  margin-top: var(--space-2);
  backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  -webkit-backdrop-filter: blur(var(--glass-blur)) saturate(var(--glass-saturate));
  box-shadow: var(--glass-shadow);
  transition: transform var(--motion-state) var(--motion-spring),
              opacity var(--motion-state) ease;
}
.card:hover { transform: translateY(-2px); box-shadow: var(--glass-shadow-lift); }
.card .head { display: flex; justify-content: space-between; align-items: center;
              gap: var(--space-2); min-height: var(--target-min-height); }
.card .svc { color: var(--color-accent, #3b82f6); font-size: 12px; font-weight: 600; }
.card .ms { color: var(--color-text-muted, #71717a); font-size: 11px; }
.card .text { white-space: pre-wrap; word-break: break-word; margin-top: var(--space-1); }
.card .err { color: var(--color-danger, #ef4444); }
.loading { color: var(--color-text-secondary, #a1a1aa);
           padding: var(--space-2) 0; animation: fusion-pulse 1.2s ease-in-out infinite; }
@keyframes fusion-pulse { 0%, 100% { opacity: 1; } 50% { opacity: 0.45; } }
/* Skeleton shimmer while an engine runs: a light band sweeps via
   transform only (no background-position repaint). */
.skeleton { display: grid; gap: var(--space-2); padding: var(--space-2) 0; }
.skeleton .bar { height: 12px; border-radius: 6px; overflow: hidden; position: relative;
  background: var(--color-bg-elevated, #3f3f46); }
.skeleton .bar.short { width: 55%; }
.skeleton .bar::after { content: ""; position: absolute; inset: 0;
  background: linear-gradient(100deg, transparent 20%,
    rgba(255,255,255,.18) 50%, transparent 80%);
  transform: translateX(-100%);
  animation: fusion-shimmer 1.3s ease-in-out infinite; will-change: transform; }
@keyframes fusion-shimmer { to { transform: translateX(100%); } }
/* Sliding segmented pill (settings): indicator glides with spring. */
.segmented { position: relative; display: inline-flex; padding: 3px; gap: 0;
  background: var(--color-bg-surface, #27272a);
  border: 1px solid var(--color-border, #ffffff1f);
  border-radius: 999px; box-shadow: var(--glass-shadow); }
.segmented .pill { position: absolute; top: 3px; bottom: 3px; left: 3px;
  width: calc((100% - 6px) / var(--n, 3)); border-radius: 999px;
  background: var(--color-accent, #3b82f6);
  transform: translateX(calc(var(--sel, 0) * 100%));
  transition: transform var(--motion-state) var(--motion-spring);
  will-change: transform; }
.segmented button { position: relative; z-index: 1; flex: 1; border: none;
  background: transparent; border-radius: 999px; white-space: nowrap; }
.segmented button[aria-pressed="true"] { color: #fff; }
.segmented button:hover:not(:disabled) { transform: none; border-color: transparent; }
.segmented button:active:not(:disabled) { transform: scale(var(--motion-press-scale)); }
/* Reduced / off: user setting (data-motion) and OS preference both
   collapse motion to short fades or nothing. */
@media (prefers-reduced-motion: reduce) {
  *, *::before, *::after {
    animation-duration: 1ms !important; animation-delay: 0ms !important;
    transition-duration: 1ms !important;
  }
  .skeleton .bar::after { animation: none; }
}
html[data-motion="reduced"] *, html[data-motion="reduced"] *::before,
html[data-motion="reduced"] *::after {
  animation-duration: 80ms !important; animation-delay: 0ms !important;
  transition-duration: 80ms !important;
}
html[data-motion="reduced"] body, html[data-motion="reduced"] .rise {
  animation-name: fusion-fade;
}
html[data-motion="reduced"] .skeleton .bar::after { animation: none; }
@keyframes fusion-fade { from { opacity: 0; } to { opacity: 1; } }
html[data-motion="off"] *, html[data-motion="off"] *::before,
html[data-motion="off"] *::after {
  animation: none !important; transition: none !important;
}
button {
  background: var(--color-bg-elevated, #3f3f46);
  color: var(--color-text-primary, #f4f4f5);
  border: 1px solid var(--color-border, #ffffff1f);
  border-radius: var(--radius-control);
  min-height: var(--target-min-height);
  padding: var(--space-1) var(--space-3);
  cursor: pointer;
  font-size: 12px;
  box-shadow: 0 1px 2px rgba(0,0,0,.16), 0 4px 14px rgba(0,0,0,.14);
  transition: transform var(--motion-micro) var(--motion-spring),
              opacity var(--motion-micro) ease;
  will-change: transform;
}
button:hover:not(:disabled) { border-color: var(--color-accent, #3b82f6);
  transform: translateY(-1px); box-shadow: var(--glass-shadow-lift); }
/* Press squash: shrink to --motion-press-scale, spring back overshoot. */
button:active:not(:disabled) { background: var(--color-bg-surface, #27272a);
  transform: scale(var(--motion-press-scale)); }
button:disabled { opacity: 0.55; cursor: not-allowed; }
button:focus-visible, select:focus-visible, input:focus-visible {
  outline: var(--focus-ring);
  outline-offset: 2px;
}
.actions { display: flex; gap: var(--space-2); margin-top: var(--space-2); flex-wrap: wrap; }
h2 { font-size: 15px; margin: var(--space-4) 0 var(--space-1); }
label { display: flex; justify-content: space-between; align-items: center;
        gap: var(--space-3); min-height: var(--target-min-height);
        padding: var(--space-1) 0; color: var(--color-text-secondary, #a1a1aa); }
select, input {
  background: var(--color-bg-elevated, #3f3f46);
  color: var(--color-text-primary, #f4f4f5);
  border: 1px solid var(--color-border, #ffffff1f);
  border-radius: var(--radius-control);
  min-height: var(--target-min-height);
  padding: var(--space-1) var(--space-2);
}
select, input { transition: transform var(--motion-micro) var(--motion-spring),
  opacity var(--motion-micro) ease; }
select:hover:not(:disabled), input:hover:not(:disabled) {
  border-color: var(--color-accent, #3b82f6);
}
input[type=checkbox] { transition: transform var(--motion-micro) var(--motion-spring); }
input[type=checkbox]:active { transform: scale(var(--motion-press-scale)); }
select:disabled, input:disabled { opacity: 0.55; cursor: not-allowed; }
input[type=checkbox] { width: 18px; height: 18px; min-height: 18px; padding: 0;
                       accent-color: var(--color-accent, #3b82f6); cursor: pointer; }
.status { color: var(--color-danger, #ef4444); font-size: 12px;
          min-height: 18px; margin-top: var(--space-2); }
"#;

/// Validate a user motion setting for the `data-motion` attribute;
/// anything unknown falls back to full motion.
pub fn motion_attr(motion: &str) -> &'static str {
    match motion {
        "reduced" => "reduced",
        "off" => "off",
        _ => "full",
    }
}

fn html_page(title: &str, motion: &str, body: &str, script: &str) -> String {
    html_page_with_css(title, motion, "", body, script)
}

fn html_page_with_css(
    title: &str,
    motion: &str,
    extra_css: &str,
    body: &str,
    script: &str,
) -> String {
    let motion = motion_attr(motion);
    format!(
        "<!DOCTYPE html><html data-motion=\"{motion}\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <title>{title}</title><style>{PAGE_CSS}{extra_css}</style></head>\
         <body>{body}<script>{script}</script></body></html>"
    )
}

/// Shared ack plumbing (see module docs): posts carry an `ack_id`,
/// the core answers via `window.__fusionAck(ack_id, ok, error)`.
/// `postAck(msg, cb)` invokes `cb(ok, error)` exactly once — on ack,
/// on missing IPC, or after the 5 s timeout — so a control can never
/// sit in its pending state (or fake success) forever.
const ACK_JS: &str = r#"
var __fusionPending = {};
var __fusionAckSeq = 0;
window.__fusionAck = function(id, ok, error) {
  var cb = __fusionPending[id];
  if (!cb) return;
  delete __fusionPending[id];
  cb(!!ok, error || null);
};
function postAck(msg, cb) {
  if (!window.ipc) { cb(false, 'no IPC bridge'); return; }
  var id = ++__fusionAckSeq;
  msg.ack_id = id;
  __fusionPending[id] = cb;
  setTimeout(function() {
    if (__fusionPending[id]) {
      delete __fusionPending[id];
      cb(false, 'timeout waiting for core ack');
    }
  }, 5000);
  window.ipc.postMessage(JSON.stringify(msg));
}
"#;

/// Translate window: original text + one card per engine, copy buttons
/// (ack-gated, see module docs), TTS button, loading placeholders for
/// engines still running and an ack-gated retry on failed cards
/// (`{cmd:'translate_retry', instance, ack_id}`; core re-runs that
/// engine and re-renders the page with fresh state).
pub fn translate_page(state: &TranslatePageState, motion: &str) -> String {
    let state_json = serde_json::to_string(state).unwrap_or_else(|_| "{}".into());
    // `</script>` can never appear inside a JSON string we emit safely:
    // escape `<` so user text cannot break out of the script block.
    let state_json = state_json.replace('<', "\\u003c");
    let ack_js = ACK_JS;
    let script = format!(
        r#"
{ack_js}
var state = {state_json};
function el(tag, cls, text) {{
  var e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text !== undefined) e.textContent = text;
  return e;
}}
var root = document.getElementById('root');
var motionOff = document.documentElement.getAttribute('data-motion') !== 'full'
  || (window.matchMedia && matchMedia('(prefers-reduced-motion: reduce)').matches);
function rise(node, i) {{
  node.className += ' rise';
  node.style.setProperty('--i', String(i));
  return node;
}}
function skeleton() {{
  var box = el('div', 'skeleton');
  box.setAttribute('aria-label', '翻译中');
  box.appendChild(el('div', 'bar'));
  box.appendChild(el('div', 'bar'));
  box.appendChild(el('div', 'bar short'));
  return box;
}}
function countUp(node, target) {{
  // Rolling number for elapsed ms; instant when motion is reduced/off.
  if (motionOff || !window.requestAnimationFrame || target <= 0) {{
    node.textContent = target + ' ms';
    return;
  }}
  var start = null;
  function frame(ts) {{
    if (start === null) start = ts;
    var t = Math.min(1, (ts - start) / 450);
    node.textContent = Math.round(target * (1 - Math.pow(1 - t, 3))) + ' ms';
    if (t < 1) requestAnimationFrame(frame);
  }}
  requestAnimationFrame(frame);
}}
root.appendChild(rise(el('div', 'original', state.original), 0));
root.appendChild(el('div', 'langs', state.from + ' → ' + state.to));
if (!state.cards || state.cards.length === 0) {{
  var ph = rise(el('div', 'card'), 1);
  ph.appendChild(skeleton());
  ph.appendChild(el('div', 'loading', '翻译中…'));
  root.appendChild(ph);
}}
(state.cards || []).forEach(function(card, idx) {{
  var c = rise(el('div', 'card'), idx + 1);
  var head = el('div', 'head');
  head.appendChild(el('span', 'svc', card.instance));
  var msNode = el('span', 'ms', card.loading ? '…' : '0 ms');
  head.appendChild(msNode);
  if (!card.loading) countUp(msNode, card.elapsed_ms);
  c.appendChild(head);
  if (card.loading) {{
    c.appendChild(skeleton());
    c.appendChild(el('div', 'loading', '翻译中…'));
    var pendingActions = el('div', 'actions');
    var pendingCopy = el('button', null, '复制');
    pendingCopy.disabled = true;
    var pendingTts = el('button', null, '朗读');
    pendingTts.disabled = true;
    pendingActions.appendChild(pendingCopy);
    pendingActions.appendChild(pendingTts);
    c.appendChild(pendingActions);
  }} else if (card.ok) {{
    c.appendChild(el('div', 'text', card.text));
    var actions = el('div', 'actions');
    var copy = el('button', null, '复制');
    copy.onclick = function() {{
      copy.disabled = true;
      copy.textContent = '复制中…';
      postAck({{cmd:'copy', text: card.text}}, function(ok, error) {{
        copy.textContent = ok ? '已复制' : '复制失败';
        copy.title = ok ? '' : (error || '');
        copy.disabled = false;
        setTimeout(function() {{ copy.textContent = '复制'; }}, 1600);
      }});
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
    var errActions = el('div', 'actions');
    var retry = el('button', null, '重试');
    retry.onclick = function() {{
      retry.disabled = true;
      retry.textContent = '重试中…';
      postAck({{cmd:'translate_retry', instance: card.instance}}, function(ok, error) {{
        if (ok) {{
          // Accepted: core re-renders with a loading/fresh card.
          retry.textContent = '已发送重试';
        }} else {{
          retry.textContent = '重试';
          retry.title = error || '';
          retry.disabled = false;
        }}
      }});
    }};
    errActions.appendChild(retry);
    c.appendChild(errActions);
  }}
  root.appendChild(c);
}});
"#
    );
    html_page("FusionDesk 翻译", motion, "<div id=\"root\"></div>", &script)
}

/// Settings skeleton: feature toggles + UI memory mode. Changes are
/// ack-gated (see module docs): the control disables while pending
/// and rolls back to its previous value if the core does not confirm,
/// so the page never shows a setting the core did not persist.
pub fn settings_page(ui_mode: &str, motion_mode: &str, features: &[(String, bool)]) -> String {
    let features_json = serde_json::to_string(
        &features
            .iter()
            .map(|(id, enabled)| serde_json::json!({"id": id, "enabled": enabled}))
            .collect::<Vec<_>>(),
    )
    .unwrap_or_else(|_| "[]".into())
    .replace('<', "\\u003c");
    // JSON-escaped, never interpolated raw into a JS string literal:
    // a ui_mode containing quotes/markup cannot inject script.
    let ui_mode_json = serde_json::to_string(ui_mode)
        .unwrap_or_else(|_| "\"balanced\"".into())
        .replace('<', "\\u003c");
    let motion_json = serde_json::to_string(motion_attr(motion_mode))
        .unwrap_or_else(|_| "\"full\"".into());
    let ack_js = ACK_JS;
    let script = format!(
        r#"
{ack_js}
var features = {features_json};
var uiMode = {ui_mode_json};
var motionMode = {motion_json};
var root = document.getElementById('root');
var status = document.createElement('div');
status.className = 'status';
status.setAttribute('aria-live', 'polite');
function showError(error) {{
  status.textContent = error ? '保存失败：' + error : '';
}}
var riseIdx = 0;
function rise(node) {{
  node.className += ' rise';
  node.style.setProperty('--i', String(riseIdx++));
  return node;
}}
// Sliding segmented pill: the indicator glides (spring transform)
// to the chosen option; ack-gated like every settings control, so a
// failed save glides it back instead of faking success.
function segmented(labelText, options, confirmed, onPick) {{
  var wrap = document.createElement('label');
  wrap.textContent = labelText;
  var seg = document.createElement('div');
  seg.className = 'segmented';
  seg.setAttribute('role', 'group');
  seg.setAttribute('aria-label', labelText);
  seg.style.setProperty('--n', String(options.length));
  var pill = document.createElement('div');
  pill.className = 'pill';
  seg.appendChild(pill);
  var buttons = [];
  function paint(sel) {{
    seg.style.setProperty('--sel', String(sel));
    buttons.forEach(function(b, i) {{
      b.setAttribute('aria-pressed', i === sel ? 'true' : 'false');
    }});
  }}
  options.forEach(function(opt, i) {{
    var b = document.createElement('button');
    b.type = 'button';
    b.textContent = opt.label;
    b.onclick = function() {{
      if (i === confirmed.index) return;
      var previous = confirmed.index;
      paint(i);
      buttons.forEach(function(x) {{ x.disabled = true; }});
      showError(null);
      onPick(opt.value, function(ok, error) {{
        buttons.forEach(function(x) {{ x.disabled = false; }});
        if (ok) {{
          confirmed.index = i;
        }} else {{
          paint(previous);
          showError(error || 'core did not confirm');
        }}
      }});
    }};
    buttons.push(b);
    seg.appendChild(b);
  }});
  paint(confirmed.index);
  wrap.appendChild(seg);
  root.appendChild(rise(wrap));
  return seg;
}}
var modeOptions = ['strict','balanced','warm'].map(function(m) {{
  return {{ value: m, label: m }};
}});
var modeIndex = ['strict','balanced','warm'].indexOf(uiMode);
segmented('UI 内存模式', modeOptions,
  {{ index: modeIndex >= 0 ? modeIndex : 1 }},
  function(next, done) {{
    postAck({{cmd:'ui_mode', mode: next}}, done);
  }});
var motionOptions = [
  {{ value: 'full', label: '全开' }},
  {{ value: 'reduced', label: '减弱' }},
  {{ value: 'off', label: '关' }}
];
var motionIndex = ['full','reduced','off'].indexOf(motionMode);
segmented('动效', motionOptions,
  {{ index: motionIndex >= 0 ? motionIndex : 0 }},
  function(next, done) {{
    postAck({{cmd:'motion_mode', mode: next}}, function(ok, error) {{
      if (ok) document.documentElement.setAttribute('data-motion', next);
      done(ok, error);
    }});
  }});
var h = document.createElement('h2');
h.textContent = '功能开关';
root.appendChild(h);
features.forEach(function(f) {{
  var label = document.createElement('label');
  rise(label);
  label.textContent = f.id;
  var box = document.createElement('input');
  box.type = 'checkbox';
  box.checked = f.enabled;
  box.onchange = function() {{
    var previous = !box.checked;
    var next = box.checked;
    box.disabled = true;
    showError(null);
    postAck({{cmd: next ? 'feature_enable' : 'feature_disable', id: f.id}},
      function(ok, error) {{
        box.disabled = false;
        if (ok) {{
          f.enabled = next;
        }} else {{
          box.checked = previous;
          showError(error || 'core did not confirm');
        }}
      }});
  }};
  label.appendChild(box);
  root.appendChild(label);
}});
root.appendChild(status);
"#
    );
    html_page("FusionDesk 设置", motion_mode, "<div id=\"root\"></div>", &script)
}

const SKIN_EDITOR_CSS: &str = r#"
.skin-preview { position: sticky; top: 0; z-index: 2; padding-bottom: var(--space-1);
  background: var(--color-bg-window, #18181b); }
.pv-stage {
  background: linear-gradient(135deg, var(--color-accent, #3b82f6),
    var(--color-success, #22c55e) 55%, var(--color-warning, #f59e0b));
  border-radius: var(--radius-card); padding: var(--space-4);
}
.pv-window {
  background: var(--color-bg-window, #18181be6);
  border: 1px solid var(--color-border, #ffffff1f);
  border-radius: var(--radius-card); padding: var(--space-2) var(--space-3);
  backdrop-filter: blur(var(--glass-blur, 24px)) saturate(var(--glass-saturate, 1.8));
  -webkit-backdrop-filter: blur(var(--glass-blur, 24px)) saturate(var(--glass-saturate, 1.8));
  box-shadow: var(--glass-shadow);
}
.pv-toolbar {
  display: flex; gap: var(--space-2); align-items: center;
  background: var(--color-bg-elevated, #3f3f46);
  border-radius: var(--radius-control); padding: var(--space-1) var(--space-2); margin-bottom: var(--space-2);
}
.pv-tool {
  background: var(--color-bg-surface, #27272a);
  color: var(--color-text-primary, #f4f4f5);
  border: 1px solid var(--color-border, #ffffff1f);
  border-radius: var(--radius-control); min-height: var(--target-min-height); display: inline-flex; align-items: center; padding: var(--space-1) var(--space-3); font-size: 12px;
}
.pv-tool.primary { background: var(--color-accent, #3b82f6); color: #fff; border-color: transparent; }
.pv-original { color: var(--color-text-secondary, #a1a1aa); font-size: 12px; padding: 0 var(--space-1); }
.pv-card {
  background: var(--color-bg-surface, #27272a);
  border: 1px solid var(--color-border, #ffffff1f);
  border-radius: var(--radius-card); padding: var(--space-2) var(--space-3); margin-top: var(--space-2);
  backdrop-filter: blur(var(--glass-blur, 24px)) saturate(var(--glass-saturate, 1.8));
  -webkit-backdrop-filter: blur(var(--glass-blur, 24px)) saturate(var(--glass-saturate, 1.8));
  box-shadow: var(--glass-shadow);
  transition: transform var(--motion-state) var(--motion-spring), opacity var(--motion-state) ease; }
.pv-card:hover { transform: translateY(-2px); box-shadow: var(--glass-shadow-lift); }
.pv-card .head { display: flex; justify-content: space-between; align-items: center; }
.pv-svc { color: var(--color-accent, #3b82f6); font-size: 12px; font-weight: 600; }
.pv-ms { color: var(--color-text-muted, #71717a); font-size: 11px; }
.pv-text { color: var(--color-text-primary, #f4f4f5); margin-top: var(--space-1); }
.contrast { margin: var(--space-2) var(--space-1) var(--space-1); font-size: 12px; }
.contrast.warn { color: var(--color-danger, #ef4444); font-weight: 600; }
.contrast.ok { color: var(--color-success, #22c55e); }
.skin-row { display: flex; align-items: center; gap: var(--space-2); padding: var(--space-1) 0; min-height: var(--target-min-height); }
.skin-row .name { flex: 1; color: var(--color-text-secondary, #a1a1aa); }
.skin-row .key { color: var(--color-text-muted, #71717a); font-size: 11px; margin-left: var(--space-2); }
input[type=color] { width: 44px; height: var(--target-min-height); padding: var(--space-1); cursor: pointer; }
.hex-input { width: 112px; font-family: ui-monospace, monospace; text-transform: uppercase; }
.hex-input.invalid { border-color: var(--color-danger, #ef4444); }
.slider-row { display: flex; align-items: center; gap: var(--space-2); padding: var(--space-1) 0; min-height: var(--target-min-height); }
.slider-row .name { width: 96px; color: var(--color-text-secondary, #a1a1aa); }
.slider-row input[type=range] { flex: 1; padding: 0; }
.slider-val { width: 48px; text-align: right; color: var(--color-text-secondary, #a1a1aa); }
.manifest-row { display: flex; align-items: center; gap: var(--space-2); padding: var(--space-1) 0; min-height: var(--target-min-height); }
.manifest-row .name { width: 64px; color: var(--color-text-secondary, #a1a1aa); }
.manifest-row input { flex: 1; }
.skin-actions { display: flex; gap: var(--space-2); margin: var(--space-4) 0 var(--space-2); }
button.primary { background: var(--color-accent, #3b82f6); color: #fff;
  border-color: transparent; padding: var(--space-1) var(--space-4); }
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
  if (!t.motion || typeof t.motion !== 'object') t.motion = {};
  function mnum(field, def, min, max) {
    var v = t.motion[field];
    if (typeof v !== 'number' || isNaN(v)) v = def;
    t.motion[field] = Math.min(max, Math.max(min, v));
  }
  mnum('micro_ms', 120, 0, 1000);
  mnum('state_ms', 250, 0, 2000);
  mnum('page_ms', 450, 0, 3000);
  mnum('stagger_ms', 40, 0, 500);
  mnum('press_scale', 0.96, 0.8, 1);
  mnum('glass_blur_px', 24, 0, 64);
  mnum('glass_saturate', 1.8, 0, 4);
  if (!Array.isArray(t.motion.spring) || t.motion.spring.length !== 4)
    t.motion.spring = [0.34, 1.56, 0.64, 1];
  t.motion.reduced_motion = !!t.motion.reduced_motion;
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
  preview.style.setProperty('--glass-blur', tokens.motion.glass_blur_px + 'px');
  preview.style.setProperty('--glass-saturate', String(tokens.motion.glass_saturate));
  preview.style.setProperty('--motion-state', tokens.motion.state_ms + 'ms');
  preview.style.setProperty('--motion-press-scale', String(tokens.motion.press_scale));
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

root.appendChild(el('h2', null, '动效'));
var motionSliders = {};
[
  ['micro_ms', '微交互 ms', 0, 400, 10, 'ms'],
  ['state_ms', '状态 ms', 0, 600, 10, 'ms'],
  ['page_ms', '弹窗 ms', 0, 900, 10, 'ms'],
  ['stagger_ms', '入场间隔 ms', 0, 200, 5, 'ms'],
  ['glass_blur_px', '毛玻璃模糊', 0, 64, 1, 'px']
].forEach(function(spec) {
  var field = spec[0];
  var row = el('div', 'slider-row rise');
  row.appendChild(el('span', 'name', spec[1]));
  var range = document.createElement('input');
  range.type = 'range';
  range.min = String(spec[2]); range.max = String(spec[3]);
  range.step = String(spec[4]);
  range.value = String(tokens.motion[field]);
  range.setAttribute('aria-label', spec[1]);
  var val = el('span', 'slider-val', tokens.motion[field] + spec[5]);
  range.oninput = function() {
    tokens.motion[field] = parseInt(range.value, 10);
    val.textContent = range.value + spec[5];
    applyPreview();
  };
  motionSliders[field] = { range: range, val: val, unit: spec[5] };
  row.appendChild(range); row.appendChild(val);
  root.appendChild(row);
});
var reducedRow = el('label', 'rise');
reducedRow.textContent = '皮肤默认减弱动效';
var reducedBox = document.createElement('input');
reducedBox.type = 'checkbox';
reducedBox.checked = tokens.motion.reduced_motion;
reducedBox.onchange = function() { tokens.motion.reduced_motion = reducedBox.checked; };
reducedRow.appendChild(reducedBox);
root.appendChild(reducedRow);
function syncMotion() {
  Object.keys(motionSliders).forEach(function(field) {
    motionSliders[field].range.value = String(tokens.motion[field]);
    motionSliders[field].val.textContent = tokens.motion[field] + motionSliders[field].unit;
  });
  reducedBox.checked = tokens.motion.reduced_motion;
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
  syncMotion();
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
pub fn skin_editor_page(tokens_json: &str, motion: &str) -> String {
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
        motion,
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
                loading: false,
            }],
        };
        let html = translate_page(&state, "full");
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
            "full",
            &[("capture.basic".into(), true), ("ocr.local".into(), false)],
        );
        assert!(html.contains("capture.basic"));
        assert!(html.contains("balanced"));
        assert!(html.contains("feature_enable"));
    }

    fn card(ok: bool, loading: bool) -> TranslateCard {
        TranslateCard {
            instance: "google@default".into(),
            ok,
            text: "你好".into(),
            error: if ok { None } else { Some("boom".into()) },
            elapsed_ms: 42,
            loading,
        }
    }

    #[test]
    fn copy_waits_for_ack_no_optimistic_feedback() {
        let state = TranslatePageState {
            original: "hello".into(),
            from: "en".into(),
            to: "zh-CN".into(),
            cards: vec![card(true, false)],
        };
        let html = translate_page(&state, "full");
        // Pending state first, success only inside the ack callback.
        assert!(html.contains("window.__fusionAck"), "{html}");
        assert!(html.contains("ack_id"));
        let pending = html.find("复制中…").unwrap();
        let acked = html.find("已复制").unwrap();
        assert!(pending < acked, "success text must follow pending state");
        assert!(html.contains("copy.disabled = true"));
        assert!(html.contains("复制失败"));
        assert!(!html.contains("innerHTML"));
    }

    #[test]
    fn translate_loading_and_error_retry_placeholders() {
        let state = TranslatePageState {
            original: "hello".into(),
            from: "en".into(),
            to: "zh-CN".into(),
            cards: vec![card(false, true), card(false, false)],
        };
        let html = translate_page(&state, "full");
        assert!(html.contains("翻译中…"));
        assert!(html.contains("pendingCopy.disabled = true"));
        assert!(html.contains("translate_retry"));
        assert!(html.contains("重试中…"));
        // No cards yet: whole-page loading placeholder, not a blank.
        let empty = TranslatePageState { cards: Vec::new(), ..state };
        assert!(translate_page(&empty, "full").contains("翻译中…"));
        // Old card JSON without `loading` still parses.
        let parsed: TranslateCard = serde_json::from_str(
            r#"{"instance":"g@d","ok":true,"text":"x","error":null,"elapsed_ms":1}"#,
        )
        .unwrap();
        assert!(!parsed.loading);
    }

    #[test]
    fn settings_toggles_roll_back_without_ack() {
        let html = settings_page("warm", "reduced", &[("ocr.local".into(), false)]);
        assert!(html.contains("window.__fusionAck"));
        assert!(html.contains("box.disabled = true"));
        assert!(html.contains("box.checked = previous"), "toggle rollback");
        assert!(html.contains("paint(previous)"), "pill rollback");
        assert!(html.contains("保存失败"));
        assert!(!html.contains("innerHTML"));
    }

    #[test]
    fn settings_ui_mode_is_json_escaped() {
        let html = settings_page("';alert(1);//</script><script>alert(2)", "full", &[]);
        assert_eq!(html.matches("</script>").count(), 1);
        // Embedded as a JSON string (double-quoted, `<` escaped), never
        // interpolated into a single-quoted JS literal.
        assert!(html.contains("var uiMode = \"';alert(1);//\\u003c/script>"), "{html}");
        assert!(!html.contains("m === '"), "{html}");
    }

    #[test]
    fn design_tokens_viewport_and_focus_states() {
        let html = settings_page("balanced", "off", &[]);
        // High-DPI viewport.
        assert!(html.contains(
            "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">"
        ));
        // Tokens + 36px target + focus/hover/disabled states.
        assert!(html.contains("--target-min-height: 36px"));
        assert!(html.contains("min-height: var(--target-min-height)"));
        assert!(html.contains("--space-3: 12px"));
        assert!(html.contains("border-radius: var(--radius-control)"));
        assert!(html.contains("button:focus-visible"));
        assert!(html.contains("button:hover:not(:disabled)"));
        assert!(html.contains("button:disabled"));
        assert!(html.contains("prefers-reduced-motion"));
    }

    #[test]
    fn apple_motion_css_and_modes() {
        let state = TranslatePageState {
            original: "hello".into(),
            from: "en".into(),
            to: "zh-CN".into(),
            cards: vec![card(false, true), card(true, false)],
        };
        let html = translate_page(&state, "full");
        assert!(html.contains("data-motion=\"full\""));
        // Spring + tiers + press squash + glass, transform/opacity only.
        assert!(html.contains("cubic-bezier(.34,1.56,.64,1)"));
        assert!(html.contains("--motion-micro: 120ms"));
        assert!(html.contains("--motion-page: 450ms"));
        assert!(html.contains("scale(var(--motion-press-scale))"));
        assert!(html.contains("saturate(var(--glass-saturate))"));
        assert!(html.contains("will-change: transform"));
        // Stagger, skeleton shimmer, rolling number, popup scale.
        assert!(html.contains("animation-delay: calc(var(--i, 0) * var(--motion-stagger))"));
        assert!(html.contains("fusion-shimmer"));
        assert!(html.contains("skeleton()"));
        assert!(html.contains("countUp(msNode, card.elapsed_ms)"));
        assert!(html.contains("fusion-popup"));
        assert!(html.contains("prefers-reduced-motion"));
        // Reduced/off collapse via data-motion; unknown falls back.
        assert!(translate_page(&state, "reduced").contains("data-motion=\"reduced\""));
        assert!(translate_page(&state, "off").contains("data-motion=\"off\""));
        assert!(translate_page(&state, "wild").contains("data-motion=\"full\""));
        assert_eq!(motion_attr("reduced"), "reduced");
    }

    #[test]
    fn settings_motion_pill_ack_gated() {
        let html = settings_page("balanced", "reduced", &[]);
        assert!(html.contains("data-motion=\"reduced\""));
        assert!(html.contains("segmented"));
        assert!(html.contains("全开") && html.contains("减弱") && html.contains("关"));
        assert!(html.contains("cmd:'motion_mode'"));
        assert!(html.contains("cmd:'ui_mode'"));
        // Pill glides via spring transform; failure glides back.
        assert!(html.contains("translateX(calc(var(--sel, 0) * 100%))"));
        assert!(html.contains("paint(previous)"));
        assert!(!html.contains("innerHTML"));
    }

    #[test]
    fn skin_editor_has_palette_sliders_preview_and_export() {
        let tokens = serde_json::to_string(&fusion_theme::default_dark()).unwrap();
        let html = skin_editor_page(&tokens, "full");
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
            skin_editor_page(r##"{"palette":{"accent":"</script><script>alert(1)</script>"}}"##, "full");
        assert_eq!(html.matches("</script>").count(), 1);
        assert!(html.contains("\\u003c/script>"));
        // Invalid JSON falls back to defaults instead of panicking.
        let html = skin_editor_page("not json {", "full");
        assert!(html.contains("export_skin"));
        assert!(html.contains("KNOWN_PALETTE"));
    }
}
