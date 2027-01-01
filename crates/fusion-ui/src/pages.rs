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
}
* { box-sizing: border-box; margin: 0; }
body {
  font-family: var(--font-sans, system-ui, sans-serif);
  font-size: var(--font-size-base, 14px);
  line-height: var(--line-height, 1.6);
  background: var(--color-bg-window, #18181b);
  color: var(--color-text-primary, #f4f4f5);
  padding: var(--space-3);
}
.original {
  background: var(--color-bg-surface, #27272a);
  border: 1px solid var(--color-border, #ffffff1f);
  border-radius: var(--radius-card);
  padding: var(--space-2) var(--space-3);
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
}
.card .head { display: flex; justify-content: space-between; align-items: center;
              gap: var(--space-2); min-height: var(--target-min-height); }
.card .svc { color: var(--color-accent, #3b82f6); font-size: 12px; font-weight: 600; }
.card .ms { color: var(--color-text-muted, #71717a); font-size: 11px; }
.card .text { white-space: pre-wrap; word-break: break-word; margin-top: var(--space-1); }
.card .err { color: var(--color-danger, #ef4444); }
.loading { color: var(--color-text-secondary, #a1a1aa);
           padding: var(--space-2) 0; animation: fusion-pulse 1.2s ease-in-out infinite; }
@keyframes fusion-pulse { 0%, 100% { opacity: 1; } 50% { opacity: 0.45; } }
@media (prefers-reduced-motion: reduce) {
  .loading { animation: none; }
  button, select, input { transition: none; }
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
  transition: border-color 120ms ease, background 120ms ease, opacity 120ms ease;
}
button:hover:not(:disabled) { border-color: var(--color-accent, #3b82f6); }
button:active:not(:disabled) { background: var(--color-bg-surface, #27272a); }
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
select:hover:not(:disabled), input:hover:not(:disabled) {
  border-color: var(--color-accent, #3b82f6);
}
select:disabled, input:disabled { opacity: 0.55; cursor: not-allowed; }
input[type=checkbox] { width: 18px; height: 18px; min-height: 18px; padding: 0;
                       accent-color: var(--color-accent, #3b82f6); cursor: pointer; }
body{font-family:"Segoe UI Variable","Microsoft YaHei UI",system-ui,sans-serif;background-image:radial-gradient(ellipse at 8% -20%,color-mix(in srgb,var(--color-accent,#397af7) 18%,transparent),transparent 70%);background-attachment:fixed}
.settings{max-width:560px;margin:auto;padding:2px 4px 48px}
.switcher{position:sticky;top:6px;z-index:3;isolation:isolate;display:grid;grid-template-columns:repeat(3,1fr);padding:4px;border-radius:15px;background:color-mix(in srgb,var(--color-bg-surface,#27272a) 78%,transparent);backdrop-filter:blur(18px) saturate(145%);border:1px solid var(--color-border,#ffffff21);box-shadow:inset 0 1px #ffffff12,0 5px 16px #0001}
.switcher button,.reset{background:none;border:none;box-shadow:none;font-size:13px}
.switcher button[aria-pressed=true]{font-weight:650}
.glass{position:absolute;inset:4px auto 4px 4px;width:calc((100% - 8px)/3);transform:translateX(calc(var(--index,0)*100%));background:var(--color-bg-elevated,#44444b);box-shadow:inset 0 1px 1px #ffffff26,0 2px 6px #0002;border-radius:11px;z-index:-1}
.settings h2{font-size:16px;margin:19px 0 9px;letter-spacing:.025em}
.settings p,.keyrow small{color:var(--color-text-secondary,#a1a1aa);font-size:12px;line-height:1.65;margin:9px 0}
.settings label,.keyrow{color:inherit;border-bottom:1px solid var(--color-border,#ffffff16);padding:9px 0;font-size:13px}
.settings .actions button{flex:1;padding:5px 7px}
.settings label input{flex-shrink:0}
.sheet,.card{border-radius:16px;border:1px solid var(--color-border,#ffffff20);padding:0 13px;background:color-mix(in srgb,var(--color-bg-surface,#27272a) 85%,transparent);box-shadow:inset 0 1px #ffffff0a,0 5px 14px #0001}
.card{padding:13px}
.keyrow{display:grid;align-items:center;grid-template-columns:minmax(74px,1fr) auto 30px;gap:6px}
.keyrow:last-child{border:0}
.keyrow small{display:block;font-size:11px;margin:0}
.keyrow .conflict{color:var(--color-danger,#ff6868)}
.keycap{font:600 12px Consolas,monospace;min-width:98px;box-shadow:0 2px 0 #0003,inset 0 1px #ffffff14}
.keycap.listening{outline:2px solid var(--color-accent,#397af7)}
.reset{font-size:18px;padding:0}
.settings details{padding:12px;margin-top:12px}
summary{cursor:pointer;font-weight:600}
.notice{position:fixed;left:50%;bottom:14px;z-index:5;max-width:88%;width:max-content;transform:translate(-50%,16px) scale(.96);opacity:0;background:#173748eb;color:white;border:1px solid #ffffff30;backdrop-filter:blur(18px);padding:10px 16px;border-radius:17px;box-shadow:0 8px 25px #0003;font-size:13px;pointer-events:none}
.notice.bad{background:#862f42f2}
.notice.shown{opacity:1;transform:translate(-50%,0)}
@media(prefers-reduced-motion:no-preference){
.glass,.notice{transition:transform .43s cubic-bezier(.2,1.38,.38,1),opacity .15s}
.panel:not([hidden]),details[open] p,.card{animation:reveal .32s cubic-bezier(.17,1.2,.35,1) both}
button{transition:transform .21s cubic-bezier(.28,1.6,.45,1),background .18s,border-color .18s}
button:active:not(:disabled){transform:scale(.95)}
@keyframes reveal{from{opacity:0;transform:translateY(7px) scale(.985)}to{opacity:1;transform:none}}
}
.settings{max-width:680px;overflow-wrap:anywhere}
.settings .switcher{grid-template-columns:repeat(4,minmax(0,1fr));top:0}
.settings .glass{width:calc((100% - 8px)/4)}
.settings .switcher button{min-width:0;padding:4px 2px}
.settings label,.settings .actions,.skin-actions,.manifest-row,.slider-row,.palette-row{flex-wrap:wrap;gap:7px}
.settings input,.settings select,.manifest-row input,.slider-row input,.palette-row input,.keyrow>*{max-width:100%;min-width:0}
.settings .actions button{flex:1 1 84px;white-space:normal}
.folder input{flex:1 1 220px}
.settings .keyrow{grid-template-columns:minmax(70px,1fr) minmax(86px,auto) 28px}
.keycap{overflow-wrap:anywhere;white-space:normal}
.ask{margin:auto;max-width:min(340px,90vw);padding:16px 20px;border:1px solid #8885;color:inherit;background:var(--color-bg-surface,#252831);border-radius:var(--radius-window,14px);box-shadow:0 14px 48px #0004}
.ask h2{margin:0}.ask p{margin:12px 0}.ask::backdrop{background:#10152766;backdrop-filter:blur(3px)}
.primary{background:var(--color-accent,#2875de);color:white}
.shadowSample{padding:15px;margin:18px 8px;text-align:center;background:var(--color-bg-surface,#303344);border-radius:var(--radius-window,12px);transition:box-shadow .18s}
.settings .sheet,.settings .switcher,.floating .card{border-radius:var(--radius-window,14px)}
.settings .glass,.settings .keycap{border-radius:var(--radius-pin,9px)}
@media(max-width:380px){.settings{padding-inline:0}.switcher button{font-size:12px}.settings .keycap{padding:4px}.settings .sheet{padding-inline:8px}.translateRow{flex-wrap:wrap}.settings .reset{width:26px}}
@media(max-height:510px){.skin-preview{position:static!important}}
.status { color: var(--color-danger, #ef4444); font-size: 12px;
          min-height: 18px; margin-top: var(--space-2); }
"#;

fn html_page(title: &str, body: &str, script: &str) -> String {
    html_page_with_css(title, "", body, script)
}

fn html_page_with_css(title: &str, extra_css: &str, body: &str, script: &str) -> String {
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <title>{title}</title><style>{PAGE_CSS}{extra_css}</style></head>\
         <body>{body}<script>(function() {{\n{script}\n}})();</script></body></html>"
    )
}

/// Shared ack plumbing (see module docs): posts carry an `ack_id`,
/// the core answers via `window.__fusionAck(ack_id, ok, error)`.
/// `postAck(msg, cb)` invokes `cb(ok, error)` exactly once — on ack,
/// on missing IPC, or after the 5 s timeout — so a control can never
/// sit in its pending state (or fake success) forever.
const ACK_JS: &str = r#"
var __fusionPending = {};
var __fusionAckSeq = Math.floor(Math.random() * 1e12);
window.__fusionAck = function(id, ok, error, data) {
  var cb = __fusionPending[id];
  if (!cb) return;
  delete __fusionPending[id];
  cb(!!ok, error || null, data);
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
  }, msg.cmd.indexOf("translate_") === 0 ? 32000 : 5000);
  window.ipc.postMessage(JSON.stringify(msg));
}
"#;

/// Translate window: original text + one card per engine, copy buttons
/// (ack-gated, see module docs), TTS button, loading placeholders for
/// engines still running and an ack-gated retry on failed cards
/// (`{cmd:'translate_retry', instance, ack_id}`; core re-runs that
/// engine and re-renders the page with fresh state).
pub fn translate_page(state: &TranslatePageState) -> String {
    let state_json = serde_json::to_string(state).unwrap_or_else(|_| "{}".into());
    // `</script>` can never appear inside a JSON string we emit safely:
    // escape `<` so user text cannot break out of the script block.
    let state_json = state_json.replace('<', "\\u003c");
    let ack_js = ACK_JS;
    let script = format!(
        r#"
{ack_js}
var capabilities = {{}};
var state = {state_json};
var selectedService = capabilities.provider||"";
function el(tag, cls, text) {{
  var e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text !== undefined) e.textContent = text;
  return e;
}}
document.body.classList.add('floating');
var host=document.getElementById('root');
var bar=el('div','floatbar');
var pin=el('button','pin');
pin.title='置顶';pin.setAttribute('aria-label','置顶');
var svg=document.createElementNS('http://www.w3.org/2000/svg','svg');
svg.setAttribute('viewBox','0 0 24 24');svg.setAttribute('width','18');svg.setAttribute('height','18');
var path=document.createElementNS(svg.namespaceURI,'path');
path.setAttribute('fill','currentColor');path.setAttribute('d','M5 3h14v2h-2v6l3 3v2h-7v5l-1 2-1-2v-5H4v-2l3-3V5H5Z');
svg.appendChild(path);pin.appendChild(svg);
var grip=el('div','grip','翻译');
var slider=el('input','alpha');slider.type='range';slider.min=40;slider.max=100;slider.step=5;slider.value=100;slider.setAttribute('aria-label','不透明度');
var pct=el('span','pct','100%');
var closeBtn=el('button','floatclose','×');closeBtn.setAttribute('aria-label','关闭');
bar.append(pin,grip,slider,pct,closeBtn);
function send(action,value){{if(window.ipc)window.ipc.postMessage(JSON.stringify({{cmd:'float',action:action,value:value}}))}}
pin.onclick=function(){{send('pin')}};
slider.oninput=function(){{pct.textContent=slider.value+'%';send('opacity',Number(slider.value))}};
grip.onmousedown=function(e){{if(e.button===0)send('drag')}};
closeBtn.onclick=function(){{send('close')}};
window.setFloatState=function(stay,alpha){{
 pin.setAttribute('aria-pressed',String(stay));pin.title=stay?'取消置顶':'置顶';
 if(!slider.matches(':active')){{slider.value=alpha;pct.textContent=alpha+'%'}}
}};
document.addEventListener('keydown',function(e){{if(e.key==='Escape'&&!e.isComposing)send('close')}});
var showSource=el('button','sourceSwitch','原文');showSource.setAttribute('aria-label','显示或隐藏原文');bar.insertBefore(showSource,slider);
var root=el('main','floatbody');host.append(bar,root);
send('sync');
var targetMode=capabilities.mode||'pair';
function destination(text){{return targetMode==='pair'?(/[\u3400-\u9fff\uf900-\ufaff]/u.test(text)?'en':'zh-CN'):targetMode}}
var first=true;
function render() {{
root.replaceChildren();
var source = el('textarea', 'original');
source.setAttribute('aria-label','输入要翻译的文字');
source.placeholder = '输入文字，Enter 翻译，Shift + Enter 换行';
source.value = state.original;if(!state.original)capabilities.hidden=false;
function applySource(){{source.hidden=!!capabilities.hidden&&!!state.original;showSource.setAttribute('aria-pressed',String(!source.hidden));showSource.title=source.hidden?'显示原文':'隐藏原文';}}
showSource.onclick=function(){{capabilities.hidden=!source.hidden;applySource();window.ipc?.postMessage(JSON.stringify({{cmd:'hide_source',hidden:capabilities.hidden}}))}};
applySource();root.appendChild(source);
var submit = el('button', null, '翻译');
var service=el('select');
service.setAttribute('aria-label','翻译引擎');
service.appendChild(new Option('离线翻译 · 中英全文','offline@local'));
service.appendChild(new Option('默认在线组合',''));
service.appendChild(new Option('百度词典 · 中英短语','baidu@default'));
service.appendChild(new Option('腾讯交互翻译','transmart@default'));
service.appendChild(new Option(capabilities.youdaoCloud?'有道智云':'有道词典 · 中英短语','youdao@default'));
service.appendChild(new Option('MyMemory','mymemory@default'));
service.appendChild(new Option('Google','google@default'));
service.value=selectedService;
if (capabilities.local) {{
  service.appendChild(new Option('本机插件','potext@local'));
  service.value=selectedService;
}}
var statusNode = el('div', 'langs', state.from + ' → ' + state.to + ' · 发送至已配置的在线翻译服务');
function updateService() {{
 selectedService=service.value;
 statusNode.textContent=(targetMode==='pair'?(state.to==='en'?'中文':'English'):state.from)+' → '+state.to+(selectedService==='potext@local'?' · 仅使用本机插件':selectedService?' · '+service.selectedOptions[0].text:' · 发送至已配置的在线翻译服务');
}}
service.onchange=function(){{updateService();if(selectedService!=='potext@local')window.ipc?.postMessage(JSON.stringify({{cmd:'set_online',instance:selectedService}}));}};
updateService();
submit.onclick = function() {{
  resolveTarget();var text = source.value.trim();
  if (!text) {{ source.focus(); return; }}
  send('end_edit');
  submit.disabled = target.disabled = service.disabled = source.disabled = true;
  submit.textContent = '翻译中…';
  postAck({{cmd:'translate_input', instance:service.value || null, text:text, from:state.from, to:state.to}}, function(ok, error, cards) {{
    if (ok) {{ state.original = text; state.cards = cards; render(); }}
    else {{
      submit.disabled = target.disabled = service.disabled = source.disabled = false;
      submit.textContent = '翻译';
      statusNode.textContent = error || '翻译失败，请重试';
    }}
  }});
}};
var langs=[['pair','中英互译 · 自动'],['zh-CN','简体中文'],['zh-TW','繁體中文'],['en','English'],['ja','日本語'],['ko','한국어'],['fr','Français'],['de','Deutsch'],['es','Español'],['it','Italiano'],['pt','Português'],['ru','Русский'],['ar','العربية'],['vi','Tiếng Việt'],['th','ไทย'],['hi','हिन्दी']];
var target=el('select','target');target.setAttribute('aria-label','目标语言');
langs.forEach(function(pair){{target.appendChild(new Option(pair[1],pair[0]))}});
if(!langs.some(function(pair){{return pair[0]===state.to}}))target.appendChild(new Option(state.to,state.to));
target.value=targetMode;
function resolveTarget(){{state.to=destination(source.value);updateService();}}
source.addEventListener('input',resolveTarget);resolveTarget();
var row=el('div','translateRow');
row.append(el('span','from',state.from==='auto'?'自动检测 →':state.from+' →'),target,submit);
root.appendChild(row);
target.onchange=function(){{
 targetMode=target.value;resolveTarget();
 window.ipc?.postMessage(JSON.stringify({{cmd:'target_mode',mode:targetMode}}));
 if(state.cards.length&&source.value.trim())submit.click();
}};
// Native Windows EDIT provides a TSF context for Microsoft Pinyin.
function placeEditor(open){{
 if(!source.isConnected||source.hidden||source.disabled)return;
 if(open)source.placeholder='';
 const r=source.getBoundingClientRect(),s=window.devicePixelRatio;
 send('edit',[(r.x+5)*s,(r.y+5)*s,(r.width-10)*s,(r.height-10)*s,14*s,open?source.value:null,source.selectionStart]);
}}
window.onNativeEdit=function(action,value){{
 if(!source.isConnected||source.disabled)return;
 source.value=value;resolveTarget();
 if(action==='submit')submit.click();
}};
source.addEventListener('pointerup',()=>placeEditor(true));
source.addEventListener('focus',()=>{{if(!state.original)setTimeout(()=>placeEditor(true),10)}});
window.onresize=()=>placeEditor(false);
root.onscroll=()=>placeEditor(false);
let composing=false;
function caretPosition(){{
 if(!composing||!source.isConnected)return;
 const rect=source.getBoundingClientRect(), cs=getComputedStyle(source);
 const mirror=document.createElement('div'),caret=document.createElement('span');
 Object.assign(mirror.style,{{position:'fixed',visibility:'hidden',top:'0',left:'0',boxSizing:'border-box',width:source.clientWidth+'px',padding:cs.padding,font:cs.font,lineHeight:cs.lineHeight,letterSpacing:cs.letterSpacing,whiteSpace:'pre-wrap',overflowWrap:'break-word',tabSize:cs.tabSize}});
 mirror.textContent=source.value.slice(0,source.selectionEnd);
 caret.textContent='\u200b';mirror.append(caret);document.body.append(mirror);
 const c=caret.getBoundingClientRect(),d=window.devicePixelRatio;
 send('ime',[(rect.left+source.clientLeft+c.left-source.scrollLeft)*d,(rect.top+source.clientTop+c.bottom-source.scrollTop)*d,c.height*d]);
 mirror.remove();
}}
function finishIme(){{if(composing){{composing=false;send('ime',null)}}}}
source.addEventListener('compositionstart',()=>{{composing=true;caretPosition()}});
source.addEventListener('compositionupdate',()=>requestAnimationFrame(caretPosition));
source.addEventListener('compositionend',finishIme);
source.addEventListener('blur',finishIme);
source.addEventListener('scroll',caretPosition);
source.onkeydown=function(e){{if(e.key==='Enter'&&!composing&&!e.shiftKey&&!e.isComposing&&e.keyCode!==229){{e.preventDefault();submit.click()}}}};
if(first){{
 first=false;
 setTimeout(function(){{source.focus();source.setSelectionRange(source.value.length,source.value.length)}},70);
 if(capabilities.quick&&capabilities.auto_send&&state.original.trim())setTimeout(function(){{submit.click()}},100);
}}

var copyOriginal=el('button',null,'复制原文');
copyOriginal.onclick=function() {{
  postAck({{cmd:'copy',text:source.value}}, function(ok) {{
    copyOriginal.textContent=ok?'复制成功':'复制原文失败';
    setTimeout(function(){{copyOriginal.textContent='复制原文';}},1600);
  }});
}};
var opts=el('div','floatoptions');
opts.appendChild(copyOriginal);
opts.appendChild(service);
var auto=el('input');auto.type='checkbox';auto.checked=capabilities.auto_send===true;
var label=el('label');label.append(auto,'划词 / 截图自动翻译');opts.appendChild(label);
auto.onchange=function(){{
 var b=auto.checked;

 auto.disabled=true;postAck({{cmd:'auto_send',active:b}},function(ok){{auto.disabled=false;if(ok)capabilities.auto_send=b;else auto.checked=!b}});
}};
root.appendChild(opts);
root.appendChild(statusNode);
(state.cards || []).forEach(function(card) {{
  var c = el('div', 'card');
  var head = el('div', 'head');
  head.appendChild(el('span', 'svc', card.instance==='offline@local'?'离线翻译 · OPUS-MT':card.instance));
  head.appendChild(el('span', 'ms', card.loading ? '…' : card.elapsed_ms + ' ms'));
  c.appendChild(head);
  if (card.loading) {{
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
    if (capabilities.tts) actions.appendChild(tts);
    if (capabilities.vocab) {{
      var save=el('button',null,'生词本');
      save.onclick=function(){{
        save.disabled=true;
        postAck({{cmd:'vocab',original:state.original,text:card.text}},function(ok){{
          save.textContent=ok?'已保存':'保存失败'; save.disabled=ok;
        }});
      }};
      actions.appendChild(save);
    }}
    c.appendChild(actions);
  }} else {{
    c.appendChild(el('div', 'text err', card.error || 'failed'));
    var errActions = el('div', 'actions');
    var retry = el('button', null, '重试');
    retry.onclick = function() {{
      retry.disabled = true;
      retry.textContent = '重试中…';
      postAck({{cmd:'translate_retry', instance: card.instance, text:state.original, from:state.from, to:state.to}}, function(ok, error, cards) {{
        if (ok) {{
          Object.assign(card, cards[0]);
          render();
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
}}
render();
"#
    );
    html_page_with_css(
        "FusionDesk 翻译",
        FLOAT_CSS,
        "<div id=\"root\"></div>",
        &script,
    )
}

/// Settings skeleton: feature toggles + UI memory mode. Changes are
/// ack-gated (see module docs): the control disables while pending
/// and rolls back to its previous value if the core does not confirm,
/// so the page never shows a setting the core did not persist.
pub fn settings_page(ui_mode: &str, features: &[(String, bool)]) -> String {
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
    let ack_js = ACK_JS;
    let script = format!(
        r#"
{ack_js}
var features = {features_json};
var uiMode = {ui_mode_json};
var root = document.getElementById('root');
var statusNode = document.createElement('div');
statusNode.className = 'status';
statusNode.setAttribute('aria-live', 'polite');
function showError(error) {{
  if(error)notify('保存失败 · '+error,true);
}}
function node(tag,cls,text){{
 var n=document.createElement(tag); if(cls)n.className=cls; if(text)n.textContent=text; return n;
}}
var shell=root;
shell.className='settings';
var nav=node('nav','switcher'), overview=node('section','panel'), keyboard=node('section','panel'), tools=node('section','panel');
var capture=node('section','panel');var sections=[overview,keyboard,tools,capture];
shell.append(nav,overview,keyboard,tools,capture);
nav.appendChild(node('span','glass'));
var tabs=['常规','快捷键','功能','截图'];
function selectTab(i){{
 sections.forEach(function(p,j){{p.hidden=i!==j;nav.children[j+1].setAttribute('aria-pressed',String(i===j));}});
 nav.style.setProperty('--index',i);
 window.scrollTo(0,0);
 if(i===1)loadKeys();
}}
tabs.forEach(function(t,i){{var b=node('button','',t);b.onclick=function(){{selectTab(i)}};nav.appendChild(b)}});
var msg=node('div','notice');msg.setAttribute('role','status');shell.appendChild(msg);
var hideNotice;
function notify(text,bad){{
 clearTimeout(hideNotice);msg.className='notice'+(bad?' bad':'');msg.textContent=text;
 requestAnimationFrame(function(){{msg.classList.add('shown')}});
 hideNotice=setTimeout(function(){{msg.classList.remove('shown')}},bad?5200:2100);
}}
var keyRows=node('div','sheet');
keyboard.append(node('h2','','全局快捷键'),node('p','hint','点击右侧按键，再按 F1–F10 或组合键。退格清除，Esc 取消。'),keyRows);
var tips=node('details','sheet');
tips.append(node('summary','','截图与贴图操作'),node('p','hint','截图 · Tab 选窗口，Shift+Tab 选控件，方向键微调，1–5 标注，6 点击输入文字，Enter 确认，Z / Y 撤销与重做，C 复制，S 保存，P 贴图。'),node('p','hint','贴图 · 滚轮缩放，Ctrl + 滚轮调透明度，T 选字，Ctrl + C 复制，Ctrl + S 保存，方向键移动，0 复位，Esc 关闭。'),node('p','hint','滚动截图 · F8 追加，F7 撤销，F9 保存，Esc 取消。'));
keyboard.appendChild(tips);
var busy=false;
function loadKeys(){{
 if(busy)return;
 busy=true;postAck({{cmd:'shortcuts'}},function(ok,error,data){{busy=false;if(ok&&Array.isArray(data))renderKeys(data);else notify(error||'无法读取快捷键',true)}});
}}
function renderKeys(data){{
 keyRows.replaceChildren();
 data.forEach(function(row){{
 var line=node('div','keyrow'), info=node('div'), label=node('span','',row.name);
 var conflict=row.active&&row.key&&!row.registered;
 info.append(label,node('small',conflict?'conflict':'',!row.active?'功能未开启':conflict?'已被占用':row.key?'已启用':'未设置'));
 var btn=node('button','keycap',row.key||'设置'), reset=node('button','reset','↺');
 btn.setAttribute('aria-label',row.name+' '+(row.key||'设置快捷键'));reset.title='恢复默认 · '+row.name;
 reset.setAttribute('aria-label',reset.title);
 btn.disabled=reset.disabled=row.fixed;
 var listening=false;
 function end(){{listening=false;btn.classList.remove('listening');btn.textContent=row.key||'设置'}}
 function save(k,restore){{
 if(busy)return;
 busy=true;end();btn.disabled=true;
 postAck({{cmd:'set_shortcut',id:row.id,key:k,reset:restore}},function(ok,err,list){{
 busy=false;btn.disabled=false;
 if(!ok||!Array.isArray(list)){{notify(err||'保存失败',true);return}}
 renderKeys(list);notify(row.name+(row.active?' · 已保存':' · 已保存，开启功能后生效'),false);
 }});
 }}
 reset.onclick=function(){{save('',true)}};
 btn.onclick=function(){{if(listening){{end();return}}btn.focus();listening=true;btn.classList.add('listening');btn.textContent='按 F1–F10 或组合键'}};
 btn.onblur=end;
 btn.onkeydown=function(e){{
 if(!listening||e.key==='Tab')return;
 e.preventDefault();if(e.repeat)return;
 if(e.key==='Escape'){{end();return}}
 if(e.key==='Backspace'||e.key==='Delete'){{save('',false);return}}
 if(['Control','Shift','Meta','Alt'].includes(e.key))return;
 var mods=[e.ctrlKey&&'Ctrl',e.altKey&&'Alt',e.shiftKey&&'Shift',e.metaKey&&'Win'].filter(Boolean);
 if(!mods.length&&!/^F([1-9]|10)$/.test(e.code)){{notify('请使用 F1–F10 或组合键',true);return}}
 var code=e.code.replace(/^Key|^Digit|^Arrow/,'');
 save(mods.concat(code).join('+'),false);
 }};
 line.append(info,btn,reset);keyRows.appendChild(line);
 if(!row.fixed){{
 var picker=node('select');picker.style.cssText='width:100%;max-width:10em;margin-top:5px;padding:3px 6px;font-size:12px';picker.setAttribute('aria-label',row.name+' · 功能键');
 picker.appendChild(new Option('选择 F 键',''));
 for(var j=1;j<=10;j++)picker.appendChild(new Option('F'+j,'F'+j));
 picker.onchange=function(){{var k=picker.value;picker.value='';if(k)save(k,false)}};
 info.appendChild(picker);
 }}
 }});
}}
function ask(text){{
 return new Promise(function(resolve){{
  var d=node('dialog','ask');d.appendChild(node('h2','','确认更改'));d.appendChild(node('p','',text));
  var line=node('div','actions'),cancel=node('button','','取消'),yes=node('button','primary','确定');
  cancel.onclick=function(){{d.close('cancel')}};yes.onclick=function(){{d.close('ok')}};
  d.onclose=function(){{resolve(d.returnValue==='ok');d.remove()}};line.append(cancel,yes);d.appendChild(line);document.body.appendChild(d);d.showModal();
 }});
}}
var options={{}};/* capture defaults */
capture.append(node('h2','','截图与贴图'),node('p','hint','更改将在下一次截图或贴图时生效。'));
var form=node('div','sheet');
function field(key,title,type,def,items){{
 var row=node('label','',title),input=node(items?'select':'input');
 if(items)items.forEach(function(s){{input.appendChild(new Option(s,s))}});else input.type=type;
 input.setAttribute('aria-label',title);
 if(type==='checkbox')input.checked=options[key]!==false;else input.value=options[key]||def;
 row.appendChild(input);form.appendChild(row);return input
}}
var folder=field('folder','保存目录','text','');folder.placeholder='默认 · 图片 / FusionDesk';folder.parentElement.classList.add('folder');
var library=field('library','截图库目录','text','');library.placeholder='留空关闭 · 选择已有目录后自动分类';library.parentElement.classList.add('folder');
var days=field('days','自动清理（天） · 0 永久保留','number','0');days.min=0;days.max=36500;
var emphasis=field('emphasis','选区外观','select','标准变暗',['标准变暗','轻度变暗','深度变暗','仅边框']);
var ratio=field('ratio','锁定宽高比 · Shift 临时切换','checkbox');ratio.checked=options.ratio===true;
var annotationFont=field('annotationFont','标注字体 · Auto 中英自动','select','Auto',['Auto','Microsoft YaHei','Times New Roman','Segoe UI','SimSun','Consolas']);
var annotationSize=field('annotationSize','标注字号 (px)','select','36',['16','20','24','28','32','36','42','48','64']);
var font=field('font','提示字体','select','Microsoft YaHei UI',['Microsoft YaHei UI','Segoe UI','Microsoft YaHei','DengXian','SimSun','KaiTi','Consolas']);
var size=field('size','提示字号','select','18',['15','16','18','20','22','24','28']);
var mag=field('mag','放大镜与颜色','checkbox'),hints=field('hints','左下角快捷提示','checkbox');
var shadows=field('shadows','边框阴影','checkbox'),active=field('active','选中阴影','color','#207aff'),idle=field('idle','未选中阴影','color','#000000');
var sample=node('div','shadowSample','Ctrl + Alt + A   ·   截图');sample.tabIndex=0;
function preview(){{sample.style.fontFamily=font.value;sample.style.fontSize=size.value+'px';sample.style.boxShadow=shadows.checked?'0 4px 14px '+(sample.matches(':hover,:focus')?active.value:idle.value)+'88':'none'}}
[font,size,shadows,active,idle].forEach(function(n){{n.oninput=preview}});sample.onmouseenter=sample.onmouseleave=sample.onfocus=sample.onblur=preview;
var save=node('button','primary','保存截图设置');save.onclick=function(){{
 var v={{emphasis:emphasis.value,ratio:ratio.checked,annotationFont:annotationFont.value,annotationSize:annotationSize.value,library:library.value.trim(),days:Number(days.value),folder:folder.value.trim(),font:font.value,size:size.value,mag:mag.checked,hints:hints.checked,shadows:shadows.checked,active:active.value,idle:idle.value}};
 save.disabled=true;postAck({{cmd:'capture_options',options:v}},function(ok,err){{save.disabled=false;notify(ok?'截图设置已保存':err||'保存失败',!ok)}});
}};
capture.append(form,sample,save);preview();
selectTab(0);
root=overview;
var controls = Object.create(null);
function syncChecks(list) {{
  if (!Array.isArray(list)) return;
  features.forEach(function(f) {{
    f.enabled = list.includes(f.id);
    if (controls[f.id]) controls[f.id].checked = f.enabled;
  }});
}}
function choices(title,cmd,items) {{
  var label=document.createElement('h2'); label.textContent=title; root.appendChild(label);
  var actions=document.createElement('div'); actions.className='actions';
  items.forEach(function(item) {{
    var btn=document.createElement('button'); btn.textContent=item[1];
    btn.onclick=async function() {{
      if (cmd==='preset' && !await ask('应用预设将更改功能和快捷键，并停止已禁用的录制。继续？')) return;
      btn.disabled=true;
      postAck({{cmd:cmd,id:item[0]}},function(ok,err,list) {{
        btn.disabled=false; if (ok) {{ syncChecks(list); notify(item[1]+' · 已应用',false); }} showError(ok?null:err);
      }});
    }};
    actions.appendChild(btn);
  }});
  root.appendChild(actions);
}}
choices('功能预设','preset',[['minimal','精简翻译'],['capture','截图与贴图'],['full','完整按需']]);
var note=document.createElement('p');
note.textContent='可在下方自定义。在线翻译会向已配置的服务商发送文字，OCR 和扫码在本机处理。';
root.appendChild(note);
choices('外观','theme_set',[['default-dark','深色'],['default-light','浅色'],['pure-flat','纯色']]);
var modeLabel = document.createElement('label');
modeLabel.textContent = 'UI 内存模式';
var mode = document.createElement('select');
['strict','balanced','warm'].forEach(function(m) {{
  var o = document.createElement('option');
  o.value = m; o.textContent = m;
  if (m === uiMode) o.selected = true;
  mode.appendChild(o);
}});
var confirmedMode = (['strict','balanced','warm'].indexOf(uiMode) >= 0)
  ? uiMode : 'balanced';
mode.value = confirmedMode;
mode.onchange = function() {{
  var previous = confirmedMode;
  var next = mode.value;
  mode.disabled = true;
  showError(null);
  postAck({{cmd:'ui_mode', mode: next}}, function(ok, error) {{
    mode.disabled = false;
    if (ok) {{
      confirmedMode = next;
    }} else {{
      mode.value = previous;
      showError(error || 'core did not confirm');
    }}
  }});
}};
modeLabel.appendChild(mode);
root.appendChild(modeLabel);
root=tools;
var h = document.createElement('h2');
h.textContent = '功能开关';
root.appendChild(h);
features.forEach(function(f) {{
  var label = document.createElement('label');
  var words={{'core.rpc':'本地接口','capture.basic':'截图','capture.annotate':'截图标注','capture.ui_snap':'窗口吸附','capture.scroll':'滚动截图','pin.static':'静态贴图','pin.live_window':'实时窗口预览','pin.ocr_select':'贴图选字','ocr.local':'本机文字识别','ocr.qrcode':'二维码与条码','privacy.auto_mosaic':'自动打码','privacy.inpaint':'背景填充','record.screen':'屏幕录制','translate.selection':'划词与输入翻译','translate.clipboard':'剪贴板翻译','translate.screenshot':'截图翻译','translate.tts':'朗读','translate.vocab':'生词本','plugin.potext':'本机翻译插件'}};
  label.textContent=words[f.id]||f.id;label.title=f.id;
  var box = document.createElement('input');
  box.type = 'checkbox';
  controls[f.id]=box;
  box.checked = f.enabled;
  if (f.id==='core.rpc') box.disabled=true;
  box.onchange = async function() {{
    var previous = !box.checked;
    var next = box.checked;
    if (!next && !await ask('同时停用依赖此功能的项目？')) {{ box.checked = previous; return; }}
    box.disabled = true;
    showError(null);
    postAck({{cmd: next ? 'feature_enable' : 'feature_disable', id: f.id}},
      function(ok, error, list) {{
        box.disabled = false;
        if (ok) {{
          f.enabled = next; syncChecks(list);
        }} else {{
          box.checked = previous;
          showError(error || 'core did not confirm');
        }}
      }});
  }};
  label.appendChild(box);
  root.appendChild(label);
}});
shell.appendChild(statusNode);
"#
    );
    html_page("FusionDesk 设置", "<div id=\"root\"></div>", &script)
}

const FLOAT_CSS: &str = r#".floating{margin:0;padding:0;overflow:hidden;font:14px/1.5 "Segoe UI","Microsoft YaHei UI",sans-serif}
.floating #root{height:100vh;display:flex;flex-direction:column;border:1px solid var(--color-border,#8886);border-radius:9px;overflow:hidden}
.floatbar,.translateRow,.floatoptions{display:flex;align-items:center;gap:7px}
.floatbar{padding:3px 7px;user-select:none;border-bottom:1px solid var(--color-border,#8883)}
.floatbar button{display:grid;place-items:center;min-height:27px;width:27px;padding:0;border:0;background:none}
.floatbar .pin{color:var(--color-text-secondary,#999)}
.floatbar .pin[aria-pressed=true]{color:var(--color-accent,#3686e9);background:color-mix(in srgb,currentColor 13%,transparent)}
.floatbody textarea[hidden]{display:none!important}.floatbar .sourceSwitch{width:auto;padding:0 6px}.floatbar .sourceSwitch[aria-pressed=true]{color:var(--color-accent,#418cff)}.floatbar .floatclose{font-size:21px;line-height:1}
.floatbar button:hover{background:#8882}
.floatbar .grip{cursor:move;flex:1;font-weight:600;font-size:12px}
.floatbar .alpha{width:81px;min-height:20px;padding:0;accent-color:var(--color-accent,#3686e9)}
.floatbar .pct{width:33px;font:11px Consolas,monospace}
.floatbody{padding:9px 11px;overflow:auto;flex:1;scrollbar-width:thin}
.floatbody textarea.original{display:block;resize:vertical;width:100%;min-height:55px;height:70px;font:inherit;color:inherit;padding:7px 9px}
.floatbody textarea:focus{outline:1px solid var(--color-accent,#3686e9)}
.floatbody button,.floatbody select{min-height:28px;padding:3px 8px;font-size:12px}
.translateRow{margin:7px 0;font-size:12px}
.translateRow select{flex:1;min-width:72px}
.translateRow button{background:var(--color-accent,#3686e9);color:white;min-width:65px;font-weight:600}
.floatoptions{justify-content:space-between;flex-wrap:wrap;margin-bottom:4px}
.floatoptions label{font-size:11px;gap:4px;min-height:24px;padding:0}
.floatoptions input[type=checkbox]{width:14px;height:14px;min-height:14px}
.floatbody .card{border-radius:9px;margin-top:6px;padding:6px 10px}
.floatbody .card .head{min-height:22px}
.floatbody .card .text{margin-top:3px;font-size:15px}
.floatbody .actions{margin-top:6px}
.floatbody .langs{font-size:11px;margin:0 0 4px}
"#;
const SKIN_EDITOR_CSS: &str = r#"
.skin-preview { max-height:49vh; overflow:auto; position: sticky; top: 0; z-index: 2; padding-bottom: var(--space-1);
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
  backdrop-filter: blur(var(--blur-radius, 24px));
  -webkit-backdrop-filter: blur(var(--blur-radius, 24px));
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
  backdrop-filter: blur(var(--blur-radius, 24px));
  -webkit-backdrop-filter: blur(var(--blur-radius, 24px));
}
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
  preview.style.setProperty('--radius-card', tokens.material.corner_radius + 'px');
  preview.style.setProperty('--radius-control', tokens.material.pin_corner_radius + 'px');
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
var statusNode = el('div', 'skin-status');
root.appendChild(statusNode);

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
    statusNode.textContent = '已发送导出请求：' + manifest.name + '.fskin';
  } else {
    statusNode.textContent = '当前环境无 IPC，无法导出';
  }
};
resetBtn.onclick = function() {
  tokens = clone(initial);
  renderPalette();
  syncSliders();
  applyPreview();
  statusNode.textContent = '已重置为初始值';
};

window.skinSaved = function(message) { statusNode.textContent=message; };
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
                loading: false,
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
    fn floating_input_controls() {
        let html = translate_page(&TranslatePageState {
            original: String::new(),
            from: "auto".into(),
            to: "en".into(),
            cards: vec![],
        });
        for key in [
            "floatbar",
            "不透明度",
            "目标语言",
            "!e.shiftKey",
            "!e.isComposing",
            "capabilities.quick&&capabilities.auto_send",
            "source.focus()",
        ] {
            assert!(html.contains(key), "{key}");
        }
    }
    #[test]
    fn settings_page_lists_features() {
        let page = settings_page("balanced", &[]);
        assert!(page.contains("statusNode.setAttribute"));
        assert!(page.contains("<script>(function()"));
        assert!(!page.contains("var status ="));
        let html = settings_page(
            "balanced",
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
        let html = translate_page(&state);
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
        let html = translate_page(&state);
        assert!(html.contains("翻译中…"));
        assert!(html.contains("pendingCopy.disabled = true"));
        assert!(html.contains("translate_retry"));
        assert!(html.contains("重试中…"));
        // No cards yet: whole-page loading placeholder, not a blank.
        let empty = TranslatePageState {
            cards: Vec::new(),
            ..state
        };
        assert!(translate_page(&empty).contains("翻译中…"));
        // Old card JSON without `loading` still parses.
        let parsed: TranslateCard = serde_json::from_str(
            r#"{"instance":"g@d","ok":true,"text":"x","error":null,"elapsed_ms":1}"#,
        )
        .unwrap();
        assert!(!parsed.loading);
    }

    #[test]
    fn settings_toggles_roll_back_without_ack() {
        let html = settings_page("warm", &[("ocr.local".into(), false)]);
        assert!(html.contains("window.__fusionAck"));
        assert!(html.contains("box.disabled = true"));
        assert!(html.contains("box.checked = previous"), "toggle rollback");
        assert!(html.contains("mode.value = previous"), "ui_mode rollback");
        assert!(html.contains("保存失败"));
        assert!(!html.contains("innerHTML"));
    }

    #[test]
    fn settings_ui_mode_is_json_escaped() {
        let html = settings_page("';alert(1);//</script><script>alert(2)", &[]);
        assert_eq!(html.matches("</script>").count(), 1);
        // Embedded as a JSON string (double-quoted, `<` escaped), never
        // interpolated into a single-quoted JS literal.
        assert!(
            html.contains("var uiMode = \"';alert(1);//\\u003c/script>"),
            "{html}"
        );
        assert!(!html.contains("m === '"), "{html}");
    }

    #[test]
    fn design_tokens_viewport_and_focus_states() {
        let html = settings_page("balanced", &[]);
        // High-DPI viewport.
        assert!(html
            .contains("<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">"));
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
