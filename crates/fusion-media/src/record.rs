//! Screen-recording planning (pure logic; no process is spawned here).
//!
//! - [`FrameRing`]: fixed 4–6 frame ring buffer between capture and the
//!   encoder pipe; when full the oldest frame is dropped (counted), so
//!   a slow encoder can never OOM the worker.
//! - [`FfmpegSidecarConfig`]: FFmpeg is an on-demand sidecar described
//!   by a manifest URL + per-file SHA-256 (same pattern as the PP-OCR
//!   pack in fusion-ocr). The binary is never in the repo; this crate
//!   only configures, plans and verifies — downloading lives with the
//!   caller that owns the network policy.
//! - Command builder ([`plan_recording`]): MP4 with a hardware-encoder
//!   fallback chain (`h264_nvenc` → `h264_qsv` → `h264_amf` →
//!   `libx264`), GIF via two-pass `palettegen`/`paletteuse`, animated
//!   WebP via `libwebp_anim` (fallback `libwebp`). Plans are plain
//!   argv vectors the caller executes in order until one succeeds.
//! - [`WasapiLoopback`]: audio capture placeholder. **Not implemented**
//!   — every entry point returns an explicit error, and requesting
//!   audio in a plan fails instead of silently recording silence.
//! - [`IdlePolicy`]: idle-exit decision for the worker process.

use fusion_capture::image::FrameBuffer;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

// ---------------------------------------------------------------------------
// Frame ring buffer (4-6 frames, drop-oldest)
// ---------------------------------------------------------------------------

pub const RING_MIN: usize = 4;
pub const RING_MAX: usize = 6;

#[derive(Debug)]
pub struct TimedFrame {
    pub frame: FrameBuffer,
    pub pts_ms: u64,
}

/// Bounded capture→encoder queue. Capacity is clamped to 4..=6 frames:
/// enough to absorb encoder jitter, small enough that worst-case
/// memory is known up front (`capacity × width × height × 4`).
#[derive(Debug)]
pub struct FrameRing {
    capacity: usize,
    queue: VecDeque<TimedFrame>,
    dropped: u64,
}

impl FrameRing {
    pub fn new(capacity: usize) -> Self {
        let capacity = capacity.clamp(RING_MIN, RING_MAX);
        Self {
            capacity,
            queue: VecDeque::with_capacity(capacity),
            dropped: 0,
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }
    pub fn len(&self) -> usize {
        self.queue.len()
    }
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
    pub fn is_full(&self) -> bool {
        self.queue.len() >= self.capacity
    }
    /// Frames dropped because the encoder fell behind.
    pub fn dropped_count(&self) -> u64 {
        self.dropped
    }

    /// Push a frame; when full, the oldest frame is dropped (returned)
    /// and counted — never blocks, never grows.
    pub fn push(&mut self, frame: FrameBuffer, pts_ms: u64) -> Option<TimedFrame> {
        let dropped = if self.is_full() {
            self.dropped += 1;
            self.queue.pop_front()
        } else {
            None
        };
        self.queue.push_back(TimedFrame { frame, pts_ms });
        dropped
    }

    pub fn pop_oldest(&mut self) -> Option<TimedFrame> {
        self.queue.pop_front()
    }

    pub fn clear(&mut self) {
        self.queue.clear();
    }
}

// ---------------------------------------------------------------------------
// FFmpeg sidecar config + manifest SHA-256 verification
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SidecarFile {
    pub name: String,
    pub url: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SidecarManifest {
    pub pack: String,
    pub version: String,
    pub files: Vec<SidecarFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct FfmpegSidecarConfig {
    /// Manifest URL; empty = sidecar not configured (recording off).
    pub manifest_url: String,
    /// Install directory; empty = default data dir.
    pub dir: String,
    /// Binary file name inside the pack (`ffmpeg.exe` on Windows).
    pub binary_name: String,
    /// Optional pinned SHA-256 of the binary itself; when set, the
    /// installed binary must match it before any command runs.
    pub expected_sha256: String,
}

impl Default for FfmpegSidecarConfig {
    fn default() -> Self {
        Self {
            manifest_url: String::new(),
            dir: String::new(),
            binary_name: if cfg!(windows) {
                "ffmpeg.exe".into()
            } else {
                "ffmpeg".into()
            },
            expected_sha256: String::new(),
        }
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Verify bytes against a manifest SHA-256 (same pattern as fusion-ocr).
pub fn verify_file(bytes: &[u8], expected_sha256: &str) -> Result<(), String> {
    let actual = sha256_hex(bytes);
    if actual.eq_ignore_ascii_case(expected_sha256.trim()) {
        Ok(())
    } else {
        Err(format!(
            "sha256 mismatch: expected {expected_sha256}, got {actual}"
        ))
    }
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl FfmpegSidecarConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.manifest_url.is_empty() {
            return Err(
                "FFmpeg sidecar not configured (no manifest_url); enable recording \
                 in settings to download the FFmpeg pack"
                    .into(),
            );
        }
        if !self.manifest_url.starts_with("https://") {
            return Err(format!(
                "FFmpeg manifest_url must be https:// (got {:?})",
                self.manifest_url
            ));
        }
        if self.binary_name.contains('/')
            || self.binary_name.contains('\\')
            || self.binary_name.contains("..")
        {
            return Err(format!("FFmpeg binary_name rejected: {}", self.binary_name));
        }
        if !self.expected_sha256.is_empty() && !is_sha256_hex(self.expected_sha256.trim()) {
            return Err("FFmpeg expected_sha256 must be 64 hex chars".into());
        }
        Ok(())
    }

    pub fn install_dir(&self) -> PathBuf {
        if !self.dir.is_empty() {
            return PathBuf::from(&self.dir);
        }
        let base = std::env::var("LOCALAPPDATA")
            .or_else(|_| std::env::var("XDG_DATA_HOME"))
            .unwrap_or_else(|_| ".".into());
        Path::new(&base)
            .join("FusionDesk")
            .join("sidecars")
            .join("ffmpeg")
    }

    pub fn binary_path(&self) -> PathBuf {
        self.install_dir().join(&self.binary_name)
    }

    /// Check an already-installed binary against the pinned hash (when
    /// configured). Returns the binary path ready to execute. This
    /// never downloads anything.
    pub fn verify_installed(&self) -> Result<PathBuf, String> {
        self.validate()?;
        let path = self.binary_path();
        let bytes = std::fs::read(&path)
            .map_err(|e| format!("FFmpeg binary {} unreadable: {e}", path.display()))?;
        if !self.expected_sha256.is_empty() {
            verify_file(&bytes, &self.expected_sha256)
                .map_err(|e| format!("FFmpeg binary {}: {e}", path.display()))?;
        }
        Ok(path)
    }
}

/// One planned install step derived from a manifest (pure; the caller
/// performs the actual download and must call [`verify_file`] on the
/// bytes before writing them into place).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct InstallStep {
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub dest: String,
}

/// Validate a manifest and turn it into install steps. Rejects path
/// traversal names, non-https URLs and malformed hashes; requires the
/// configured binary to be present in the pack.
pub fn plan_install(
    cfg: &FfmpegSidecarConfig,
    manifest: &SidecarManifest,
) -> Result<Vec<InstallStep>, String> {
    cfg.validate()?;
    let dir = cfg.install_dir();
    let mut steps = Vec::new();
    for file in &manifest.files {
        if file.name.contains('/') || file.name.contains('\\') || file.name.contains("..") {
            return Err(format!("sidecar file name rejected: {}", file.name));
        }
        if !file.url.starts_with("https://") {
            return Err(format!("sidecar file {} url must be https://", file.name));
        }
        if !is_sha256_hex(file.sha256.trim()) {
            return Err(format!(
                "sidecar file {} sha256 must be 64 hex chars",
                file.name
            ));
        }
        steps.push(InstallStep {
            name: file.name.clone(),
            url: file.url.clone(),
            sha256: file.sha256.clone(),
            dest: dir.join(&file.name).to_string_lossy().into_owned(),
        });
    }
    if !steps.iter().any(|s| s.name == cfg.binary_name) {
        return Err(format!(
            "FFmpeg manifest pack {:?} v{} does not contain {}",
            manifest.pack, manifest.version, cfg.binary_name
        ));
    }
    Ok(steps)
}

// ---------------------------------------------------------------------------
// Audio: WASAPI loopback placeholder (explicitly not implemented)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioConfig {
    pub enabled: bool,
    pub sample_rate: u32,
    pub channels: u16,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            sample_rate: 48_000,
            channels: 2,
        }
    }
}

/// System-audio capture source feeding the encoder alongside video.
pub trait AudioCapture {
    fn start(&mut self, cfg: &AudioConfig) -> Result<(), String>;
    fn stop(&mut self) -> Result<(), String>;
    fn is_running(&self) -> bool;
}

/// Windows WASAPI loopback capture — **placeholder, not implemented**.
/// The real implementation (IMMDeviceEnumerator loopback client) lands
/// with the native Windows layer; until then every call fails loudly
/// so no recording silently loses its audio track.
#[derive(Debug, Default)]
pub struct WasapiLoopback {
    running: bool,
}

impl AudioCapture for WasapiLoopback {
    fn start(&mut self, _cfg: &AudioConfig) -> Result<(), String> {
        Err("WASAPI loopback audio capture is not implemented yet; \
             record without audio or wait for the native Windows layer"
            .into())
    }
    fn stop(&mut self) -> Result<(), String> {
        self.running = false;
        Err("WASAPI loopback audio capture is not implemented yet".into())
    }
    fn is_running(&self) -> bool {
        self.running
    }
}

// ---------------------------------------------------------------------------
// Idle-exit policy
// ---------------------------------------------------------------------------

/// Worker idle-exit decision: exit once no command has arrived for
/// `ttl`, returning 100% of memory to the OS (architecture §6.1).
#[derive(Debug, Clone, Copy)]
pub struct IdlePolicy {
    pub ttl: Duration,
}

impl Default for IdlePolicy {
    fn default() -> Self {
        Self {
            ttl: Duration::from_secs(90),
        }
    }
}

impl IdlePolicy {
    pub fn from_secs(secs: u64) -> Self {
        Self {
            ttl: Duration::from_secs(secs.max(1)),
        }
    }
    pub fn should_exit(&self, last_activity: Instant, now: Instant) -> bool {
        now.duration_since(last_activity) >= self.ttl
    }
    /// Millisecond-clock variant (pure, for tests / non-Instant callers).
    pub fn should_exit_at_ms(&self, last_activity_ms: u64, now_ms: u64) -> bool {
        now_ms.saturating_sub(last_activity_ms) >= self.ttl.as_millis() as u64
    }
    pub fn remaining(&self, last_activity: Instant, now: Instant) -> Duration {
        self.ttl.saturating_sub(now.duration_since(last_activity))
    }
}

// ---------------------------------------------------------------------------
// FFmpeg command builder
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutputFormat {
    Mp4,
    Gif,
    AnimatedWebP,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HwEncoder {
    Nvenc,
    Qsv,
    Amf,
    Software,
}

impl HwEncoder {
    pub fn ffmpeg_name(&self) -> &'static str {
        match self {
            HwEncoder::Nvenc => "h264_nvenc",
            HwEncoder::Qsv => "h264_qsv",
            HwEncoder::Amf => "h264_amf",
            HwEncoder::Software => "libx264",
        }
    }
    pub fn from_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "nvenc" | "h264_nvenc" => Some(HwEncoder::Nvenc),
            "qsv" | "h264_qsv" => Some(HwEncoder::Qsv),
            "amf" | "h264_amf" => Some(HwEncoder::Amf),
            "software" | "libx264" | "x264" => Some(HwEncoder::Software),
            _ => None,
        }
    }
}

/// Hardware-first fallback chain, always ending in `libx264` so a plan
/// exists on every machine. `available` is what probing found (see
/// [`parse_encoders_output`]); unknown/empty probing still yields the
/// full chain for MP4 when `probe_unknown` behaviour is wanted by the
/// caller passing all encoders.
pub fn mp4_fallback_chain(available: &[HwEncoder]) -> Vec<HwEncoder> {
    let mut chain: Vec<HwEncoder> = [HwEncoder::Nvenc, HwEncoder::Qsv, HwEncoder::Amf]
        .into_iter()
        .filter(|e| available.contains(e))
        .collect();
    chain.push(HwEncoder::Software);
    chain
}

/// Parse `ffmpeg -hide_banner -encoders` output into known H.264
/// encoders present in this build.
pub fn parse_encoders_output(text: &str) -> Vec<HwEncoder> {
    let mut found = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(_flags), Some(name)) = (parts.next(), parts.next()) else {
            continue;
        };
        if let Some(enc) = HwEncoder::from_name(name) {
            if !found.contains(&enc) {
                found.push(enc);
            }
        }
    }
    found
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecordInput {
    /// Raw BGRA frames piped on stdin (matches `FrameBuffer` layout).
    RawPipe { width: u32, height: u32, fps: u32 },
    /// An existing video file (e.g. the MP4 intermediate for GIF).
    File { path: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RecordConfig {
    pub format: OutputFormat,
    pub input: RecordInput,
    pub output_path: String,
    /// Encoders probing found available; empty = software only.
    pub available_encoders: Vec<HwEncoder>,
    /// Target video bitrate for hardware encoders (kbit/s); 0 = encoder default.
    pub bitrate_kbps: u32,
    /// libx264 CRF (lower = better); ignored by hardware encoders.
    pub crf: u32,
    /// GIF/WebP frame rate cap; 0 = keep input fps.
    pub output_fps: u32,
    /// GIF/WebP max width (aspect kept); 0 = keep input width.
    pub max_width: u32,
    pub audio: AudioConfig,
    /// FFmpeg program path/name (from the verified sidecar).
    pub ffmpeg_program: String,
}

impl Default for RecordConfig {
    fn default() -> Self {
        Self {
            format: OutputFormat::Mp4,
            input: RecordInput::RawPipe {
                width: 1920,
                height: 1080,
                fps: 30,
            },
            output_path: "recording.mp4".into(),
            available_encoders: Vec::new(),
            bitrate_kbps: 8000,
            crf: 20,
            output_fps: 0,
            max_width: 0,
            audio: AudioConfig::default(),
            ffmpeg_program: "ffmpeg".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct FfmpegCommand {
    pub program: String,
    pub args: Vec<String>,
    /// Human-readable purpose, e.g. "mp4 via h264_nvenc (attempt 1/3)".
    pub purpose: String,
}

impl FfmpegCommand {
    /// Shell-ish rendering for logs (quotes args containing spaces).
    pub fn to_display_string(&self) -> String {
        let mut s = self.program.clone();
        for a in &self.args {
            s.push(' ');
            if a.is_empty() || a.chars().any(|c| c.is_whitespace() || c == '"') {
                s.push('"');
                s.push_str(&a.replace('"', "\\\""));
                s.push('"');
            } else {
                s.push_str(a);
            }
        }
        s
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct RecordPlan {
    pub format: OutputFormat,
    /// For MP4/WebP: alternative commands, try in order until one
    /// succeeds. For GIF: the two passes, run both in order.
    pub commands: Vec<FfmpegCommand>,
    /// True when commands are sequential passes (GIF), false when they
    /// are fallback alternatives (MP4/WebP encoder chain).
    pub sequential: bool,
}

fn input_args(input: &RecordInput) -> Vec<String> {
    match input {
        RecordInput::RawPipe { width, height, fps } => vec![
            "-f".into(),
            "rawvideo".into(),
            "-pix_fmt".into(),
            "bgra".into(),
            "-s".into(),
            format!("{width}x{height}"),
            "-r".into(),
            fps.to_string(),
            "-i".into(),
            "-".into(),
        ],
        RecordInput::File { path } => vec!["-i".into(), path.clone()],
    }
}

fn base_args(cfg: &RecordConfig) -> Vec<String> {
    let mut a = vec!["-hide_banner".to_string(), "-y".to_string()];
    a.extend(input_args(&cfg.input));
    a
}

/// yuv420p needs even dimensions; pad (never crop/scale) when odd.
fn even_pad_filter(input: &RecordInput) -> Option<String> {
    if let RecordInput::RawPipe { width, height, .. } = input {
        if width % 2 == 1 || height % 2 == 1 {
            return Some("pad=ceil(iw/2)*2:ceil(ih/2)*2".into());
        }
    }
    None
}

fn mp4_command(cfg: &RecordConfig, enc: HwEncoder, attempt: usize, total: usize) -> FfmpegCommand {
    let mut args = base_args(cfg);
    if let Some(pad) = even_pad_filter(&cfg.input) {
        args.extend(["-vf".into(), pad]);
    }
    args.extend(["-an".into(), "-c:v".into(), enc.ffmpeg_name().into()]);
    match enc {
        HwEncoder::Nvenc => {
            args.extend(["-preset".into(), "p5".into(), "-rc".into(), "vbr".into()]);
            if cfg.bitrate_kbps > 0 {
                args.extend(["-b:v".into(), format!("{}k", cfg.bitrate_kbps)]);
            }
        }
        HwEncoder::Qsv => {
            args.extend(["-preset".into(), "medium".into()]);
            if cfg.bitrate_kbps > 0 {
                args.extend(["-b:v".into(), format!("{}k", cfg.bitrate_kbps)]);
            }
        }
        HwEncoder::Amf => {
            args.extend(["-quality".into(), "balanced".into()]);
            if cfg.bitrate_kbps > 0 {
                args.extend(["-b:v".into(), format!("{}k", cfg.bitrate_kbps)]);
            }
        }
        HwEncoder::Software => {
            args.extend([
                "-preset".into(),
                "veryfast".into(),
                "-crf".into(),
                cfg.crf.to_string(),
            ]);
        }
    }
    args.extend([
        "-pix_fmt".into(),
        "yuv420p".into(),
        "-movflags".into(),
        "+frag_keyframe+empty_moov".into(),
        cfg.output_path.clone(),
    ]);
    FfmpegCommand {
        program: cfg.ffmpeg_program.clone(),
        args,
        purpose: format!("mp4 via {} (attempt {attempt}/{total})", enc.ffmpeg_name()),
    }
}

fn gif_filter(cfg: &RecordConfig) -> String {
    let mut parts = Vec::new();
    if cfg.output_fps > 0 {
        parts.push(format!("fps={}", cfg.output_fps));
    }
    if cfg.max_width > 0 {
        parts.push(format!("scale={}:-1:flags=lanczos", cfg.max_width));
    }
    parts.join(",")
}

fn gif_commands(cfg: &RecordConfig) -> Result<Vec<FfmpegCommand>, String> {
    if matches!(cfg.input, RecordInput::RawPipe { .. }) {
        return Err(
            "GIF two-pass palette needs a file input (record an MP4 intermediate \
             first); a stdin pipe cannot be rewound for pass 2"
                .into(),
        );
    }
    let palette_path = format!("{}.palette.png", cfg.output_path);
    let filter = gif_filter(cfg);
    let gen_vf = if filter.is_empty() {
        "palettegen=stats_mode=diff".to_string()
    } else {
        format!("{filter},palettegen=stats_mode=diff")
    };
    let mut pass1 = base_args(cfg);
    pass1.extend([
        "-vf".into(),
        gen_vf,
        "-frames:v".into(),
        "1".into(),
        palette_path.clone(),
    ]);

    let use_filter = if filter.is_empty() {
        "[0:v][1:v]paletteuse=dither=bayer:bayer_scale=5".to_string()
    } else {
        format!("[0:v]{filter}[x];[x][1:v]paletteuse=dither=bayer:bayer_scale=5")
    };
    let mut pass2 = vec!["-hide_banner".to_string(), "-y".to_string()];
    pass2.extend(input_args(&cfg.input));
    pass2.extend(["-i".into(), palette_path]);
    pass2.extend([
        "-lavfi".into(),
        use_filter,
        "-an".into(),
        cfg.output_path.clone(),
    ]);

    Ok(vec![
        FfmpegCommand {
            program: cfg.ffmpeg_program.clone(),
            args: pass1,
            purpose: "gif pass 1/2 palettegen".into(),
        },
        FfmpegCommand {
            program: cfg.ffmpeg_program.clone(),
            args: pass2,
            purpose: "gif pass 2/2 paletteuse".into(),
        },
    ])
}

fn webp_commands(cfg: &RecordConfig) -> Vec<FfmpegCommand> {
    // libwebp_anim is the dedicated animated encoder; some builds only
    // ship libwebp (which also writes animated WebP from frame input),
    // so plan both as fallback alternatives.
    ["libwebp_anim", "libwebp"]
        .iter()
        .enumerate()
        .map(|(i, enc)| {
            let mut args = base_args(cfg);
            let filter = gif_filter(cfg);
            if !filter.is_empty() {
                args.extend(["-vf".into(), filter]);
            }
            args.extend([
                "-an".into(),
                "-c:v".into(),
                enc.to_string(),
                "-lossless".into(),
                "0".into(),
                "-q:v".into(),
                "75".into(),
                "-loop".into(),
                "0".into(),
                cfg.output_path.clone(),
            ]);
            FfmpegCommand {
                program: cfg.ffmpeg_program.clone(),
                args,
                purpose: format!("animated webp via {enc} (attempt {}/2)", i + 1),
            }
        })
        .collect()
}

/// Build the full recording plan. Fails explicitly when audio is
/// requested (WASAPI placeholder) or the config is unusable — never
/// silently degrades.
pub fn plan_recording(cfg: &RecordConfig) -> Result<RecordPlan, String> {
    if cfg.output_path.is_empty() {
        return Err("output_path is empty".into());
    }
    if cfg.audio.enabled {
        // Route through the trait so the error stays the single source
        // of truth for "not implemented".
        let mut audio = WasapiLoopback::default();
        audio.start(&cfg.audio)?;
    }
    if let RecordInput::RawPipe { width, height, fps } = cfg.input {
        if width == 0 || height == 0 || fps == 0 {
            return Err(format!("invalid raw pipe input {width}x{height}@{fps}"));
        }
    }
    match cfg.format {
        OutputFormat::Mp4 => {
            let chain = mp4_fallback_chain(&cfg.available_encoders);
            let total = chain.len();
            let commands = chain
                .iter()
                .enumerate()
                .map(|(i, enc)| mp4_command(cfg, *enc, i + 1, total))
                .collect();
            Ok(RecordPlan {
                format: cfg.format,
                commands,
                sequential: false,
            })
        }
        OutputFormat::Gif => Ok(RecordPlan {
            format: cfg.format,
            commands: gif_commands(cfg)?,
            sequential: true,
        }),
        OutputFormat::AnimatedWebP => Ok(RecordPlan {
            format: cfg.format,
            commands: webp_commands(cfg),
            sequential: false,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(tag: u8) -> FrameBuffer {
        let mut f = FrameBuffer::new(2, 2);
        f.fill([tag, tag, tag, 255]);
        f
    }

    #[test]
    fn ring_clamps_capacity_and_drops_oldest() {
        assert_eq!(FrameRing::new(1).capacity(), RING_MIN);
        assert_eq!(FrameRing::new(99).capacity(), RING_MAX);
        let mut ring = FrameRing::new(4);
        for i in 0..4u8 {
            assert!(ring.push(frame(i), i as u64 * 33).is_none());
        }
        assert!(ring.is_full());
        // 5th push drops frame 0, counts it, length stays at capacity.
        let dropped = ring.push(frame(4), 132).expect("oldest dropped");
        assert_eq!(dropped.frame.pixel(0, 0), Some([0, 0, 0, 255]));
        assert_eq!(ring.len(), 4);
        assert_eq!(ring.dropped_count(), 1);
        // FIFO order preserved for the encoder.
        assert_eq!(ring.pop_oldest().unwrap().pts_ms, 33);
        assert_eq!(ring.pop_oldest().unwrap().pts_ms, 66);
        ring.clear();
        assert!(ring.is_empty());
    }

    #[test]
    fn sidecar_config_validation_and_verify() {
        let mut cfg = FfmpegSidecarConfig::default();
        assert!(cfg.validate().unwrap_err().contains("not configured"));
        cfg.manifest_url = "http://example.com/manifest.json".into();
        assert!(cfg.validate().unwrap_err().contains("https"));
        cfg.manifest_url = "https://example.com/manifest.json".into();
        cfg.expected_sha256 = "xyz".into();
        assert!(cfg.validate().is_err());
        cfg.expected_sha256 = sha256_hex(b"fake-ffmpeg");
        cfg.validate().unwrap();

        // verify_installed against a real temp file (not a real ffmpeg).
        let dir = std::env::temp_dir().join(format!("fusion-media-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        cfg.dir = dir.to_string_lossy().into_owned();
        std::fs::write(cfg.binary_path(), b"fake-ffmpeg").unwrap();
        assert_eq!(cfg.verify_installed().unwrap(), cfg.binary_path());
        std::fs::write(cfg.binary_path(), b"tampered").unwrap();
        assert!(cfg
            .verify_installed()
            .unwrap_err()
            .contains("sha256 mismatch"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plan_install_validates_manifest() {
        let cfg = FfmpegSidecarConfig {
            manifest_url: "https://example.com/ffmpeg.json".into(),
            dir: "/tmp/ff".into(),
            binary_name: "ffmpeg".into(),
            expected_sha256: String::new(),
        };
        let good = SidecarManifest {
            pack: "ffmpeg".into(),
            version: "7.1".into(),
            files: vec![SidecarFile {
                name: "ffmpeg".into(),
                url: "https://example.com/ffmpeg".into(),
                sha256: sha256_hex(b"x"),
            }],
        };
        let steps = plan_install(&cfg, &good).unwrap();
        assert_eq!(steps.len(), 1);
        assert!(steps[0].dest.ends_with("ffmpeg"));

        let mut traversal = good.clone();
        traversal.files[0].name = "../evil".into();
        assert!(plan_install(&cfg, &traversal).is_err());
        let mut http = good.clone();
        http.files[0].url = "http://example.com/ffmpeg".into();
        assert!(plan_install(&cfg, &http).is_err());
        let mut missing = good;
        missing.files[0].name = "ffprobe".into();
        assert!(plan_install(&cfg, &missing)
            .unwrap_err()
            .contains("does not contain"));
    }

    #[test]
    fn wasapi_placeholder_is_explicit() {
        let mut audio = WasapiLoopback::default();
        let err = audio
            .start(&AudioConfig {
                enabled: true,
                ..Default::default()
            })
            .unwrap_err();
        assert!(err.contains("not implemented"), "{err}");
        assert!(!audio.is_running());
        // Requesting audio in a plan fails instead of recording silence.
        let cfg = RecordConfig {
            audio: AudioConfig {
                enabled: true,
                ..Default::default()
            },
            ..Default::default()
        };
        assert!(plan_recording(&cfg)
            .unwrap_err()
            .contains("not implemented"));
    }

    #[test]
    fn idle_policy_decision() {
        let policy = IdlePolicy::from_secs(90);
        assert!(!policy.should_exit_at_ms(1_000, 1_000 + 89_999));
        assert!(policy.should_exit_at_ms(1_000, 1_000 + 90_000));
        assert!(policy.should_exit_at_ms(5_000, 1_000) == false); // clock skew: no exit
        let t0 = Instant::now();
        assert!(!policy.should_exit(t0, t0 + Duration::from_secs(10)));
        assert!(policy.should_exit(t0, t0 + Duration::from_secs(91)));
        assert_eq!(
            policy.remaining(t0, t0 + Duration::from_secs(30)),
            Duration::from_secs(60)
        );
    }

    #[test]
    fn mp4_fallback_chain_order() {
        assert_eq!(
            mp4_fallback_chain(&[HwEncoder::Amf, HwEncoder::Nvenc]),
            vec![HwEncoder::Nvenc, HwEncoder::Amf, HwEncoder::Software]
        );
        assert_eq!(mp4_fallback_chain(&[]), vec![HwEncoder::Software]);
        let parsed = parse_encoders_output(
            " V....D h264_nvenc           NVIDIA NVENC H.264\n\
             V....D libx264              libx264 H.264\n\
             A....D aac                  AAC\n",
        );
        assert_eq!(parsed, vec![HwEncoder::Nvenc, HwEncoder::Software]);
    }

    #[test]
    fn mp4_commands_hw_then_software() {
        let cfg = RecordConfig {
            available_encoders: vec![HwEncoder::Qsv, HwEncoder::Nvenc],
            output_path: "out.mp4".into(),
            ..Default::default()
        };
        let plan = plan_recording(&cfg).unwrap();
        assert!(!plan.sequential);
        assert_eq!(plan.commands.len(), 3);
        let joined: Vec<String> = plan.commands.iter().map(|c| c.args.join(" ")).collect();
        assert!(joined[0].contains("-c:v h264_nvenc"), "{}", joined[0]);
        assert!(joined[0].contains("-b:v 8000k"));
        assert!(joined[1].contains("-c:v h264_qsv"), "{}", joined[1]);
        assert!(joined[2].contains("-c:v libx264"), "{}", joined[2]);
        assert!(joined[2].contains("-crf 20"));
        for j in &joined {
            assert!(
                j.contains("-f rawvideo -pix_fmt bgra -s 1920x1080 -r 30 -i -"),
                "{j}"
            );
            assert!(j.contains("-pix_fmt yuv420p"));
            assert!(j.contains("-movflags +frag_keyframe+empty_moov"));
            assert!(j.ends_with("out.mp4"));
        }
        // Odd dimensions get a pad filter for yuv420p.
        let odd = RecordConfig {
            input: RecordInput::RawPipe {
                width: 1919,
                height: 1079,
                fps: 30,
            },
            ..Default::default()
        };
        let plan = plan_recording(&odd).unwrap();
        assert!(plan.commands[0].args.join(" ").contains("pad=ceil(iw/2)*2"));
    }

    #[test]
    fn gif_two_pass_palette() {
        let cfg = RecordConfig {
            format: OutputFormat::Gif,
            input: RecordInput::File {
                path: "in.mp4".into(),
            },
            output_path: "out.gif".into(),
            output_fps: 12,
            max_width: 640,
            ..Default::default()
        };
        let plan = plan_recording(&cfg).unwrap();
        assert!(plan.sequential);
        assert_eq!(plan.commands.len(), 2);
        let p1 = plan.commands[0].args.join(" ");
        let p2 = plan.commands[1].args.join(" ");
        assert!(
            p1.contains("fps=12,scale=640:-1:flags=lanczos,palettegen=stats_mode=diff"),
            "{p1}"
        );
        assert!(p1.ends_with("out.gif.palette.png"), "{p1}");
        assert!(p2.contains("paletteuse=dither=bayer"), "{p2}");
        assert!(p2.contains("-i out.gif.palette.png"), "{p2}");
        assert!(p2.ends_with("out.gif"), "{p2}");
        // Pipe input cannot rewind for pass 2: explicit error.
        let pipe = RecordConfig {
            format: OutputFormat::Gif,
            ..Default::default()
        };
        assert!(plan_recording(&pipe).unwrap_err().contains("file input"));
    }

    #[test]
    fn animated_webp_commands() {
        let cfg = RecordConfig {
            format: OutputFormat::AnimatedWebP,
            output_path: "out.webp".into(),
            output_fps: 15,
            ..Default::default()
        };
        let plan = plan_recording(&cfg).unwrap();
        assert_eq!(plan.commands.len(), 2);
        assert!(plan.commands[0]
            .args
            .join(" ")
            .contains("-c:v libwebp_anim"));
        assert!(plan.commands[1].args.join(" ").contains("-c:v libwebp "));
        for c in &plan.commands {
            let j = c.args.join(" ");
            assert!(j.contains("-loop 0"), "{j}");
            assert!(j.contains("fps=15"), "{j}");
            assert!(j.ends_with("out.webp"));
        }
    }

    #[test]
    fn command_display_quoting_and_bad_config() {
        let cmd = FfmpegCommand {
            program: "ffmpeg".into(),
            args: vec!["-i".into(), "my file.mp4".into()],
            purpose: "x".into(),
        };
        assert_eq!(cmd.to_display_string(), "ffmpeg -i \"my file.mp4\"");
        let bad = RecordConfig {
            output_path: String::new(),
            ..Default::default()
        };
        assert!(plan_recording(&bad).is_err());
        let bad2 = RecordConfig {
            input: RecordInput::RawPipe {
                width: 0,
                height: 10,
                fps: 30,
            },
            ..Default::default()
        };
        assert!(plan_recording(&bad2).is_err());
    }
}

pub fn verify_binary(path: &std::path::Path, expected: &str) -> Result<(), String> {
    let mut file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).map_err(|e| e.to_string())?;
    if !format!("{:x}", hash.finalize()).eq_ignore_ascii_case(expected.trim()) {
        return Err("FFmpeg integrity mismatch".into());
    }
    Ok(())
}
