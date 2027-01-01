//! Built-in translation services + parallel dispatch.
//!
//! Services are addressed as `name@uuid` instances , so the
//! same provider can be configured twice with different keys/models and
//! run concurrently. API keys are read from environment variables by the
//! caller and held only in memory — never written to disk or the repo.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranslateRequest {
    pub text: String,
    /// Source language code, "auto" to detect.
    pub from: String,
    pub to: String,
}

impl TranslateRequest {
    pub fn new(text: impl Into<String>, from: &str, to: &str) -> Self {
        Self {
            text: text.into(),
            from: from.into(),
            to: to.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranslateOutcome {
    /// Instance id `name@uuid`.
    pub instance: String,
    pub ok: bool,
    pub text: String,
    pub error: Option<String>,
    pub elapsed_ms: u64,
    /// True when the result arrived via streaming (SSE) chunks.
    pub streamed: bool,
}

/// Cooperative cancellation shared by all in-flight services.
#[derive(Debug, Default)]
pub struct CancelToken(AtomicBool);

impl CancelToken {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Parse `name@uuid`; a bare `name` gets the default instance id.
pub fn parse_instance_id(id: &str) -> (String, String) {
    match id.rsplit_once('@') {
        Some((name, uuid)) if !name.is_empty() && !uuid.is_empty() => {
            (name.to_string(), uuid.to_string())
        }
        _ => (id.to_string(), "default".to_string()),
    }
}

pub fn instance_id(name: &str, uuid: &str) -> String {
    format!("{name}@{uuid}")
}

pub trait TranslateService: Send + Sync {
    fn name(&self) -> &str;
    fn translate(&self, req: &TranslateRequest, cancel: &CancelToken) -> Result<String, String>;
    fn streamed(&self) -> bool {
        false
    }
}

/// Registry of configured instances, dispatched in parallel.
#[derive(Default)]
pub struct ServiceRegistry {
    instances: HashMap<String, Arc<dyn TranslateService>>,
    order: Vec<String>,
}

impl ServiceRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, uuid: &str, service: Arc<dyn TranslateService>) -> String {
        let id = instance_id(service.name(), uuid);
        if !self.instances.contains_key(&id) {
            self.order.push(id.clone());
        }
        self.instances.insert(id.clone(), service);
        id
    }

    pub fn only(&self, id: &str) -> Option<Self> {
        let service = self.instances.get(id)?.clone();
        Some(Self {
            instances: HashMap::from([(id.to_owned(), service)]),
            order: vec![id.to_owned()],
        })
    }

    pub fn instance_ids(&self) -> &[String] {
        &self.order
    }

    /// Run every registered instance concurrently; results come back in
    /// registration order. `timeout` bounds the whole batch — stragglers
    /// are reported as timed out (their threads finish in background and
    /// are discarded). Cancelling `cancel` short-circuits waiting.
    pub fn translate_all(
        &self,
        req: &TranslateRequest,
        cancel: &Arc<CancelToken>,
        timeout: Duration,
    ) -> Vec<TranslateOutcome> {
        let (tx, rx) = mpsc::channel::<(usize, TranslateOutcome)>();
        for (idx, id) in self.order.iter().enumerate() {
            let service = self.instances[id].clone();
            let req = req.clone();
            let cancel = cancel.clone();
            let tx = tx.clone();
            let id = id.clone();
            std::thread::spawn(move || {
                let started = Instant::now();
                let result = if cancel.is_cancelled() {
                    Err("cancelled".to_string())
                } else {
                    service.translate(&req, &cancel)
                };
                let outcome = match result {
                    Ok(text) => TranslateOutcome {
                        instance: id,
                        ok: true,
                        text,
                        error: None,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        streamed: service.streamed(),
                    },
                    Err(e) => TranslateOutcome {
                        instance: id,
                        ok: false,
                        text: String::new(),
                        error: Some(e),
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        streamed: service.streamed(),
                    },
                };
                let _ = tx.send((idx, outcome));
            });
        }
        drop(tx);
        let deadline = Instant::now() + timeout;
        let mut slots: Vec<Option<TranslateOutcome>> =
            (0..self.order.len()).map(|_| None).collect();
        let mut remaining = self.order.len();
        while remaining > 0 {
            if cancel.is_cancelled() {
                break;
            }
            let wait = deadline.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                break;
            }
            match rx.recv_timeout(wait.min(Duration::from_millis(50))) {
                Ok((idx, outcome)) => {
                    slots[idx] = Some(outcome);
                    remaining -= 1;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        self.order
            .iter()
            .enumerate()
            .map(|(idx, id)| {
                slots[idx].take().unwrap_or_else(|| TranslateOutcome {
                    instance: id.clone(),
                    ok: false,
                    text: String::new(),
                    error: Some(if cancel.is_cancelled() {
                        "cancelled".into()
                    } else {
                        "timeout".into()
                    }),
                    elapsed_ms: timeout.as_millis() as u64,
                    streamed: false,
                })
            })
            .collect()
    }
}

// ---------- HTTP helpers ----------

pub fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn agent(timeout: Duration) -> ureq::Agent {
    let mut builder = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout(timeout)
        .user_agent("FusionDesk/0.3");
    // Respect the user's proxy environment (corporate/VM egress);
    // direct connections are unaffected when unset.
    if let Ok(proxy) = std::env::var("HTTPS_PROXY").or_else(|_| std::env::var("https_proxy")) {
        if let Ok(p) = ureq::Proxy::new(&proxy) {
            builder = builder.proxy(p);
        }
    }
    builder.build()
}

fn read_capped(resp: ureq::Response, cap: usize) -> Result<String, String> {
    use std::io::Read;
    let mut buf = Vec::new();
    resp.into_reader()
        .take(cap as u64 + 1)
        .read_to_end(&mut buf)
        .map_err(|e| format!("read body: {e}"))?;
    if buf.len() > cap {
        return Err(format!("response exceeds {cap} bytes"));
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

// ---------- Google free endpoint ----------

pub struct GoogleFree {
    pub timeout: Duration,
}

impl Default for GoogleFree {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(10),
        }
    }
}

/// Parse `[[["译文","原文",...],...],null,"en",...]`.
pub fn parse_google_response(body: &str) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("google json: {e}"))?;
    let segments = v
        .get(0)
        .and_then(|s| s.as_array())
        .ok_or("google: no segments (blocked or empty)")?;
    let mut out = String::new();
    for seg in segments {
        if let Some(t) = seg.get(0).and_then(|t| t.as_str()) {
            out.push_str(t);
        }
    }
    if out.is_empty() {
        return Err("google: empty translation".into());
    }
    Ok(out)
}

impl TranslateService for GoogleFree {
    fn name(&self) -> &str {
        "google"
    }
    fn translate(&self, req: &TranslateRequest, cancel: &CancelToken) -> Result<String, String> {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        let sl = if req.from == "auto" {
            "auto"
        } else {
            &req.from
        };
        let url = format!(
            "https://translate.googleapis.com/translate_a/single?client=gtx&sl={}&tl={}&dt=t&q={}",
            url_encode(sl),
            url_encode(&req.to),
            url_encode(&req.text)
        );
        let resp = agent(self.timeout)
            .get(&url)
            .call()
            .map_err(|e| format!("google http: {e}"))?;
        parse_google_response(&read_capped(resp, 1 << 20)?)
    }
}

// Opt-in services. Never add them to the default broadcast set.
pub fn explicit_service(id: &str) -> Option<ServiceRegistry> {
    if id == "offline@local" {
        let mut registry = ServiceRegistry::new();
        registry.register("local", Arc::new(Offline));
        return Some(registry);
    }
    let provider = match id {
        "baidu@default" => ChinaService::Baidu,
        "transmart@default" => ChinaService::Tencent,
        "youdao@default" => ChinaService::Youdao,
        _ => return None,
    };
    let mut registry = ServiceRegistry::new();
    registry.register("default", Arc::new(provider));
    Some(registry)
}
struct Offline;
impl TranslateService for Offline {
    fn name(&self) -> &str {
        "offline"
    }
    fn translate(&self, req: &TranslateRequest, cancel: &CancelToken) -> Result<String, String> {
        use std::io::{Read, Write};
        use std::process::{Command, Stdio};
        if !matches!(req.to.as_str(), "zh-CN" | "zh" | "en") {
            return Err("离线翻译支持英语与简体中文，请切换目标语言或服务".into());
        }
        let exe = std::env::current_exe()
            .map_err(|e| e.to_string())?
            .with_file_name("offline")
            .join("python.exe");
        if !exe.is_file() {
            return Err("缺少 offline 模型目录，请完整解压安装包。文本未发送到网络。".into());
        }
        let mut cmd = Command::new(&exe);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let mut child = cmd
            .current_dir(exe.parent().unwrap())
            .args(["-I", "-B", "-X", "utf8", "-c", include_str!("offline.py")])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("无法启动离线翻译：{e}"))?;
        let input = serde_json::to_vec(req).unwrap();
        let mut stdin = child.stdin.take().unwrap();
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
        let mut stdout = child.stdout.take().unwrap();
        let response = std::thread::spawn(move || {
            let mut output = String::new();
            stdout.read_to_string(&mut output).map(|_| output)
        });
        let start = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break,
                Ok(Some(_)) => return Err("离线模型无法翻译，请检查模型文件或缩短文本".into()),
                Ok(None) if !cancel.is_cancelled() && start.elapsed() < Duration::from_secs(19) => {
                    std::thread::sleep(Duration::from_millis(25))
                }
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("离线翻译超时或已取消，请分段翻译".into());
                }
            }
        }
        response
            .join()
            .ok()
            .and_then(Result::ok)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "离线翻译结果为空".into())
    }
}
#[test]
fn offline_is_isolated() {
    let r = explicit_service("offline@local").unwrap();
    assert_eq!(r.instance_ids(), &["offline@local"]);
    assert!(Offline
        .translate(
            &TranslateRequest::new("example", "auto", "fr"),
            &CancelToken::new()
        )
        .is_err());
}
enum ChinaService {
    Baidu,
    Tencent,
    Youdao,
}
fn response_json(resp: ureq::Response) -> Result<serde_json::Value, String> {
    serde_json::from_str(&read_capped(resp, 2 << 20)?).map_err(|_| "服务未返回有效译文".into())
}
fn dictionary(v: &serde_json::Value, to: &str) -> Result<String, String> {
    let key = match to {
        "en" => "ce",
        "zh-CN" | "zh" => "ec",
        _ => return Err("免费词典仅支持中英互译".into()),
    };
    let mut entries = Vec::new();
    for item in v[key]["word"][0]["trs"]
        .as_array()
        .into_iter()
        .flatten()
        .take(5)
    {
        let text = item["tr"][0]["l"]["i"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|part| part.as_str().or_else(|| part["#text"].as_str()))
            .collect::<String>();
        if !text.trim().is_empty() {
            entries.push(text)
        }
    }
    if entries.is_empty() {
        return Err("未找到词条，请选择全文翻译引擎".into());
    }
    Ok(entries.join("；"))
}
fn tencent_result(v: &serde_json::Value) -> Result<String, String> {
    let result = v["auto_translation"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| p.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if result.trim().is_empty() {
        Err("腾讯交互翻译暂不可用".into())
    } else {
        Ok(result)
    }
}
impl TranslateService for ChinaService {
    fn name(&self) -> &str {
        match self {
            Self::Baidu => "baidu",
            Self::Tencent => "transmart",
            Self::Youdao => "youdao",
        }
    }
    fn translate(&self, req: &TranslateRequest, cancel: &CancelToken) -> Result<String, String> {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        let http = agent(Duration::from_secs(9));
        let network = |_: ureq::Error| format!("{} 暂不可用，请切换服务", self.name());
        match self {
            Self::Baidu => {
                let q = req.text.trim();
                let has_han = q.chars().any(|c| matches!(c, '\u{3400}'..='\u{9fff}'));
                if q.contains('\n')
                    || q.chars().count() > 60
                    || !(has_han && req.to == "en" || !has_han && req.to == "zh-CN")
                {
                    return Err("百度词典仅支持中英短语互译".into());
                }
                let response = http
                    .post("https://fanyi.baidu.com/sug")
                    .send_form(&[("kw", q)])
                    .map_err(network)?;
                let data = response_json(response)?;
                data["data"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|row| row["k"].as_str().is_some_and(|k| k.eq_ignore_ascii_case(q)))
                    .and_then(|row| row["v"].as_str())
                    .filter(|v| !v.is_empty())
                    .map(str::to_owned)
                    .ok_or_else(|| "未找到匹配词条，请切换全文翻译引擎".into())
            }
            Self::Tencent => {
                let code = |s: &str| {
                    if s == "zh-CN" {
                        "zh".to_string()
                    } else {
                        s.to_owned()
                    }
                };
                let body = serde_json::json!({"header":{"fn":"auto_translation"},"type":"plain","source":{"lang":code(&req.from),"text_list":req.text.split('\n').collect::<Vec<_>>()},"target":{"lang":code(&req.to)}});
                let response = http
                    .post("https://transmart.qq.com/api/imt")
                    .send_json(body)
                    .map_err(network)?;
                tencent_result(&response_json(response)?)
            }
            Self::Youdao => {
                if let (Ok(app), Ok(secret)) = (
                    std::env::var("FUSIONDESK_YOUDAO_APP_KEY"),
                    std::env::var("FUSIONDESK_YOUDAO_SECRET"),
                ) {
                    use sha2::{Digest, Sha256};
                    let now = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default();
                    let ts = now.as_secs().to_string();
                    let salt = now.as_nanos().to_string();
                    let q = &req.text;
                    let chars: Vec<_> = q.chars().collect();
                    let n = chars.len();
                    let input = if n > 20 {
                        format!(
                            "{}{}{}",
                            chars[..10].iter().collect::<String>(),
                            n,
                            chars[n - 10..].iter().collect::<String>()
                        )
                    } else {
                        q.clone()
                    };
                    let sign = format!(
                        "{:x}",
                        Sha256::digest(format!("{app}{input}{salt}{ts}{secret}"))
                    );
                    let code = |s: &str| match s {
                        "zh-CN" => "zh-CHS".into(),
                        "zh-TW" => "zh-CHT".into(),
                        _ => s.to_string(),
                    };
                    let response = http
                        .post("https://openapi.youdao.com/api")
                        .send_form(&[
                            ("q", q.as_str()),
                            ("appKey", &app),
                            ("from", &code(&req.from)),
                            ("to", &code(&req.to)),
                            ("curtime", &ts),
                            ("salt", &salt),
                            ("signType", "v3"),
                            ("sign", &sign),
                        ])
                        .map_err(network)?;
                    let v = response_json(response)?;
                    return v["translation"][0]
                        .as_str()
                        .filter(|t| !t.is_empty())
                        .map(str::to_string)
                        .ok_or_else(|| format!("有道智云错误 {}", v["errorCode"]));
                }
                if req.text.chars().count() > 60 || req.text.contains('\n') {
                    return Err("有道词典仅支持短语，长文本请选择其他服务".into());
                }
                let resp = http
                    .get("https://dict.youdao.com/jsonapi")
                    .query("q", req.text.trim())
                    .call()
                    .map_err(network)?;
                dictionary(&response_json(resp)?, &req.to)
            }
        }
    }
}
#[test]
fn mainland_services_are_opt_in() {
    assert!(explicit_service("baidu@default").is_some());
    assert!(default_registry().only("youdao@default").is_none());
    assert_eq!(
        tencent_result(&serde_json::json!({"auto_translation":["你好","世界"]})).unwrap(),
        "你好\n世界"
    );
    assert_eq!(dictionary(&serde_json::json!({"ce":{"word":[{"trs":[{"tr":[{"l":{"i":["",{"#text":"hello"}]}}]}]}]}}),"en").unwrap(),"hello");
    assert!(dictionary(&serde_json::json!({}), "zh-CN").is_err());
}
// ---------- MyMemory ----------

pub struct MyMemory {
    pub timeout: Duration,
    /// Optional contact email raises the free quota (user-configured).
    pub email: Option<String>,
}

impl Default for MyMemory {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(10),
            email: None,
        }
    }
}

pub fn parse_mymemory_response(body: &str) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("mymemory json: {e}"))?;
    let text = v
        .pointer("/responseData/translatedText")
        .and_then(|t| t.as_str())
        .ok_or("mymemory: no translatedText")?;
    if text.contains("MYMEMORY WARNING") || text.contains("USED ALL AVAILABLE") {
        return Err("mymemory: free quota exhausted".into());
    }
    if text.is_empty() {
        return Err("mymemory: empty translation".into());
    }
    Ok(text.to_string())
}

impl TranslateService for MyMemory {
    fn name(&self) -> &str {
        "mymemory"
    }
    fn translate(&self, req: &TranslateRequest, cancel: &CancelToken) -> Result<String, String> {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        // MyMemory has no auto-detect; default source en unless given.
        let from = if req.from != "auto" {
            &req.from
        } else if req
            .text
            .chars()
            .any(|c| matches!(c,'\u{3400}'..='\u{9fff}'|'\u{f900}'..='\u{faff}'))
        {
            "zh-CN"
        } else {
            "en"
        };
        let mut url = format!(
            "https://api.mymemory.translated.net/get?q={}&langpair={}|{}",
            url_encode(&req.text),
            url_encode(from),
            url_encode(&req.to)
        );
        if let Some(email) = &self.email {
            url.push_str(&format!("&de={}", url_encode(email)));
        }
        let resp = agent(self.timeout)
            .get(&url)
            .call()
            .map_err(|e| format!("mymemory http: {e}"))?;
        parse_mymemory_response(&read_capped(resp, 1 << 20)?)
    }
}

// ---------- OpenAI-compatible (user's own key, SSE streaming) ----------

pub struct OpenAiCompat {
    /// e.g. https://api.deepseek.com/v1 — user configured.
    pub base_url: String,
    pub model: String,
    /// Held in memory only; sourced from env by the caller.
    pub api_key: String,
    pub timeout: Duration,
    pub stream: bool,
}

/// Incremental SSE parser for chat-completion streams. Feed lines, get
/// content deltas; `data: [DONE]` ends the stream.
#[derive(Default)]
pub struct SseParser {
    pub done: bool,
}

impl SseParser {
    pub fn feed_line(&mut self, line: &str) -> Option<String> {
        let data = line.trim().strip_prefix("data:")?.trim();
        if data == "[DONE]" {
            self.done = true;
            return None;
        }
        let v: serde_json::Value = serde_json::from_str(data).ok()?;
        v.pointer("/choices/0/delta/content")
            .and_then(|c| c.as_str())
            .map(|s| s.to_string())
    }
}

pub fn parse_openai_response(body: &str) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("openai json: {e}"))?;
    if let Some(err) = v.pointer("/error/message").and_then(|m| m.as_str()) {
        return Err(format!("openai: {err}"));
    }
    v.pointer("/choices/0/message/content")
        .and_then(|c| c.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "openai: empty content".into())
}

impl OpenAiCompat {
    fn prompt(req: &TranslateRequest) -> String {
        format!(
            "Translate the following text to {} (source: {}). Output only the translation, no explanation.\n\n{}",
            req.to, req.from, req.text
        )
    }
}

impl TranslateService for OpenAiCompat {
    fn name(&self) -> &str {
        "openai"
    }
    fn streamed(&self) -> bool {
        self.stream
    }
    fn translate(&self, req: &TranslateRequest, cancel: &CancelToken) -> Result<String, String> {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        if self.api_key.is_empty() {
            return Err("openai: no API key configured (set env, never commit keys)".into());
        }
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let payload = serde_json::json!({
            "model": self.model,
            "stream": self.stream,
            "messages": [{"role": "user", "content": Self::prompt(req)}],
        });
        let resp = agent(self.timeout)
            .post(&url)
            .set("Authorization", &format!("Bearer {}", self.api_key))
            .send_json(payload)
            .map_err(|e| match e {
                ureq::Error::Status(code, r) => {
                    let body = read_capped(r, 4096).unwrap_or_default();
                    format!(
                        "openai http {code}: {}",
                        body.chars().take(200).collect::<String>()
                    )
                }
                other => format!("openai http: {other}"),
            })?;
        if !self.stream {
            return parse_openai_response(&read_capped(resp, 1 << 20)?);
        }
        use std::io::BufRead;
        let mut parser = SseParser::default();
        let mut out = String::new();
        use std::io::Read;
        let mut stream = std::io::BufReader::new(resp.into_reader()).take((1 << 20) + 1);
        for line in stream.by_ref().lines() {
            if cancel.is_cancelled() {
                return Err("cancelled".into());
            }
            let line = line.map_err(|e| format!("openai stream: {e}"))?;
            if let Some(delta) = parser.feed_line(&line) {
                out.push_str(&delta);
            }
            if parser.done {
                break;
            }
        }
        if stream.limit() == 0 {
            return Err("openai stream exceeds 1 MiB".into());
        }
        let out = out.trim().to_string();
        if out.is_empty() {
            Err("openai: empty streamed content".into())
        } else {
            Ok(out)
        }
    }
}

// ---------- DeepL (optional, user's own key) ----------

pub struct DeepL {
    pub api_key: String,
    /// true = api-free.deepl.com, false = api.deepl.com
    pub free_tier: bool,
    pub timeout: Duration,
}

pub fn parse_deepl_response(body: &str) -> Result<String, String> {
    let v: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("deepl json: {e}"))?;
    v.pointer("/translations/0/text")
        .and_then(|t| t.as_str())
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "deepl: empty translation".into())
}

impl TranslateService for DeepL {
    fn name(&self) -> &str {
        "deepl"
    }
    fn translate(&self, req: &TranslateRequest, cancel: &CancelToken) -> Result<String, String> {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        if self.api_key.is_empty() {
            return Err("deepl: no API key configured".into());
        }
        let host = if self.free_tier {
            "api-free.deepl.com"
        } else {
            "api.deepl.com"
        };
        let mut form: Vec<(&str, &str)> = vec![("text", &req.text), ("target_lang", &req.to)];
        if req.from != "auto" {
            form.push(("source_lang", &req.from));
        }
        let resp = agent(self.timeout)
            .post(&format!("https://{host}/v2/translate"))
            .set("Authorization", &format!("DeepL-Auth-Key {}", self.api_key))
            .send_form(&form)
            .map_err(|e| format!("deepl http: {e}"))?;
        parse_deepl_response(&read_capped(resp, 1 << 20)?)
    }
}

/// Default registry: Google + MyMemory free tiers; OpenAI/DeepL only when
/// the user supplied keys via environment (never from the repo).
pub fn default_registry() -> ServiceRegistry {
    let mut reg = ServiceRegistry::new();
    reg.register("default", Arc::new(GoogleFree::default()));
    reg.register("default", Arc::new(MyMemory::default()));
    if let Ok(key) = std::env::var("FUSIONDESK_OPENAI_API_KEY") {
        if !key.is_empty() {
            reg.register(
                "env",
                Arc::new(OpenAiCompat {
                    base_url: std::env::var("FUSIONDESK_OPENAI_BASE_URL")
                        .unwrap_or_else(|_| "https://api.openai.com/v1".into()),
                    model: std::env::var("FUSIONDESK_OPENAI_MODEL")
                        .unwrap_or_else(|_| "gpt-4o-mini".into()),
                    api_key: key,
                    timeout: Duration::from_secs(30),
                    stream: true,
                }),
            );
        }
    }
    if let Ok(key) = std::env::var("FUSIONDESK_DEEPL_API_KEY") {
        if !key.is_empty() {
            reg.register(
                "env",
                Arc::new(DeepL {
                    free_tier: key.ends_with(":fx"),
                    api_key: key,
                    timeout: Duration::from_secs(15),
                }),
            );
        }
    }
    reg
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(&'static str, Result<String, String>, Duration);
    impl TranslateService for Fake {
        fn name(&self) -> &str {
            self.0
        }
        fn translate(&self, _r: &TranslateRequest, _c: &CancelToken) -> Result<String, String> {
            std::thread::sleep(self.2);
            self.1.clone()
        }
    }

    #[test]
    fn instance_id_parse() {
        assert_eq!(
            parse_instance_id("google@abc-123"),
            ("google".into(), "abc-123".into())
        );
        assert_eq!(
            parse_instance_id("google"),
            ("google".into(), "default".into())
        );
        assert_eq!(parse_instance_id("@x"), ("@x".into(), "default".into()));
    }

    #[test]
    fn parallel_dispatch_order_and_partial_failure() {
        let mut reg = ServiceRegistry::new();
        reg.register(
            "1",
            Arc::new(Fake("slow", Ok("慢".into()), Duration::from_millis(120))),
        );
        reg.register(
            "1",
            Arc::new(Fake("fast", Ok("快".into()), Duration::from_millis(10))),
        );
        reg.register(
            "1",
            Arc::new(Fake("bad", Err("boom".into()), Duration::from_millis(10))),
        );
        // Same provider twice with different uuids coexists.
        reg.register(
            "2",
            Arc::new(Fake("fast", Ok("快2".into()), Duration::from_millis(10))),
        );
        let started = Instant::now();
        let out = reg.translate_all(
            &TranslateRequest::new("hello", "en", "zh-CN"),
            &CancelToken::new(),
            Duration::from_secs(5),
        );
        assert!(
            started.elapsed() < Duration::from_millis(300),
            "must run in parallel"
        );
        assert_eq!(out.len(), 4);
        assert_eq!(out[0].instance, "slow@1");
        assert_eq!(out[0].text, "慢");
        assert_eq!(out[1].text, "快");
        assert!(!out[2].ok && out[2].error.as_deref() == Some("boom"));
        assert_eq!(out[3].instance, "fast@2");
    }

    #[test]
    fn timeout_and_cancel() {
        let mut reg = ServiceRegistry::new();
        reg.register(
            "1",
            Arc::new(Fake("hang", Ok("x".into()), Duration::from_secs(3))),
        );
        let out = reg.translate_all(
            &TranslateRequest::new("hi", "en", "zh"),
            &CancelToken::new(),
            Duration::from_millis(100),
        );
        assert!(!out[0].ok && out[0].error.as_deref() == Some("timeout"));

        let cancel = CancelToken::new();
        cancel.cancel();
        let out = reg.translate_all(
            &TranslateRequest::new("hi", "en", "zh"),
            &cancel,
            Duration::from_secs(5),
        );
        assert!(!out[0].ok && out[0].error.as_deref() == Some("cancelled"));
    }

    #[test]
    fn parsers() {
        assert_eq!(
            parse_google_response(r#"[[["你好世界","hello world",null,null,10]],null,"en"]"#)
                .unwrap(),
            "你好世界"
        );
        assert!(parse_google_response("<html>blocked</html>").is_err());
        assert_eq!(
            parse_mymemory_response(r#"{"responseData":{"translatedText":"你好"}}"#).unwrap(),
            "你好"
        );
        assert!(parse_mymemory_response(
            r#"{"responseData":{"translatedText":"MYMEMORY WARNING: YOU USED ALL AVAILABLE FREE TRANSLATIONS"}}"#
        )
        .is_err());
        assert_eq!(
            parse_openai_response(r#"{"choices":[{"message":{"content":" 你好 "}}]}"#).unwrap(),
            "你好"
        );
        assert!(parse_openai_response(r#"{"error":{"message":"bad key"}}"#).is_err());
        assert_eq!(
            parse_deepl_response(r#"{"translations":[{"text":"Hallo"}]}"#).unwrap(),
            "Hallo"
        );
    }

    #[test]
    fn sse_incremental() {
        let mut p = SseParser::default();
        assert_eq!(
            p.feed_line(r#"data: {"choices":[{"delta":{"content":"你"}}]}"#)
                .unwrap(),
            "你"
        );
        assert_eq!(
            p.feed_line(r#"data: {"choices":[{"delta":{"content":"好"}}]}"#)
                .unwrap(),
            "好"
        );
        assert_eq!(p.feed_line(": keep-alive"), None);
        assert_eq!(p.feed_line("data: [DONE]"), None);
        assert!(p.done);
    }

    #[test]
    fn url_encode_utf8() {
        assert_eq!(url_encode("a b&c"), "a%20b%26c");
        assert_eq!(url_encode("你好"), "%E4%BD%A0%E5%A5%BD");
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;
    #[test]
    fn retry_never_falls_back_to_all_providers() {
        let reg = default_registry();
        let id = &reg.instance_ids()[0];
        assert_eq!(
            reg.only(id).unwrap().instance_ids(),
            std::slice::from_ref(id)
        );
        assert!(reg.only("unknown@missing").is_none());
    }
}
