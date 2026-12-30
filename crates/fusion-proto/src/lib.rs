//! FusionDesk shared protocol types.
//!
//! Control plane: fixed 32-byte IPC frame header + JSON/MessagePack payload
//! over Named Pipe (Windows) / Unix Domain Socket (macOS, Linux).
//! Data plane: images travel through shared memory, never through the
//! control channel (no Base64, no temp files, no whole-image copies).

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// IPC frame magic: "FUSN".
pub const IPC_MAGIC: u32 = 0x4655_534E;
pub const IPC_VERSION: u16 = 1;
pub const IPC_HEADER_LEN: usize = 32;

pub mod msg_type {
    pub const CMD: u16 = 1;
    pub const EVENT: u16 = 2;
    pub const RESP: u16 = 3;
    pub const HEARTBEAT: u16 = 4;
    pub const CANCEL: u16 = 5;
}

pub mod flags {
    pub const MSGPACK: u32 = 1 << 0;
    pub const COMPRESSED: u32 = 1 << 1;
    pub const STREAMING_CHUNK: u32 = 1 << 2;
}

/// Fixed-size IPC frame header (32 bytes, little-endian on the wire).
///
/// Layout is written field-by-field in `to_bytes`/`from_bytes` instead of
/// transmuting the struct, so alignment/padding can never corrupt the wire
/// format and the same bytes work across processes built by different
/// compiler versions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IpcHeader {
    pub magic: u32,
    pub version: u16,
    pub msg_type: u16,
    pub req_id: u64,
    pub payload_len: u32,
    /// Shared-memory slot id carrying a large image/audio payload; 0 = none.
    pub shm_id: u64,
    pub flags: u32,
}

impl IpcHeader {
    pub fn new(msg_type: u16, req_id: u64, payload_len: u32) -> Self {
        Self {
            magic: IPC_MAGIC,
            version: IPC_VERSION,
            msg_type,
            req_id,
            payload_len,
            shm_id: 0,
            flags: 0,
        }
    }

    pub fn to_bytes(&self) -> [u8; IPC_HEADER_LEN] {
        let mut b = [0u8; IPC_HEADER_LEN];
        b[0..4].copy_from_slice(&self.magic.to_le_bytes());
        b[4..6].copy_from_slice(&self.version.to_le_bytes());
        b[6..8].copy_from_slice(&self.msg_type.to_le_bytes());
        b[8..16].copy_from_slice(&self.req_id.to_le_bytes());
        b[16..20].copy_from_slice(&self.payload_len.to_le_bytes());
        b[20..28].copy_from_slice(&self.shm_id.to_le_bytes());
        b[28..32].copy_from_slice(&self.flags.to_le_bytes());
        b
    }

    pub fn from_bytes(b: &[u8]) -> Result<Self, ProtoError> {
        if b.len() < IPC_HEADER_LEN {
            return Err(ProtoError::ShortFrame(b.len()));
        }
        let magic = u32::from_le_bytes(b[0..4].try_into().unwrap());
        if magic != IPC_MAGIC {
            return Err(ProtoError::BadMagic(magic));
        }
        let version = u16::from_le_bytes(b[4..6].try_into().unwrap());
        if version != IPC_VERSION {
            return Err(ProtoError::UnsupportedVersion(version));
        }
        Ok(Self {
            magic,
            version,
            msg_type: u16::from_le_bytes(b[6..8].try_into().unwrap()),
            req_id: u64::from_le_bytes(b[8..16].try_into().unwrap()),
            payload_len: u32::from_le_bytes(b[16..20].try_into().unwrap()),
            shm_id: u64::from_le_bytes(b[20..28].try_into().unwrap()),
            flags: u32::from_le_bytes(b[28..32].try_into().unwrap()),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtoError {
    ShortFrame(usize),
    BadMagic(u32),
    UnsupportedVersion(u16),
}

impl std::fmt::Display for ProtoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ProtoError::ShortFrame(n) => write!(f, "short IPC frame: {n} bytes"),
            ProtoError::BadMagic(m) => write!(f, "bad IPC magic: {m:#010x}"),
            ProtoError::UnsupportedVersion(v) => write!(f, "unsupported IPC version: {v}"),
        }
    }
}
impl std::error::Error for ProtoError {}

/// Pixel formats carried in shared memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u32)]
pub enum PixelFormat {
    Bgra8 = 1,
    Rgba8 = 2,
    Nv12 = 3,
    Rgb24 = 4,
}

impl PixelFormat {
    pub fn bytes_per_pixel(self) -> u32 {
        match self {
            PixelFormat::Bgra8 | PixelFormat::Rgba8 => 4,
            PixelFormat::Rgb24 => 3,
            PixelFormat::Nv12 => 1, // planar; stride math handled by media worker
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u32)]
pub enum ColorSpace {
    Srgb = 0,
    DisplayP3 = 1,
    ScRgbHdr = 2,
}

/// Header at the start of every shared-memory image slot. Pixel bytes follow
/// immediately after this header. `ref_count` is manipulated atomically by
/// producer/consumer processes; the slot is destroyed when it reaches zero.
///
/// `sequence` is a seqlock-style frame counter: the writer bumps it to an odd
/// value before touching pixels and back to even when the frame is complete,
/// so a reader that observes an odd value (or a changed value across its
/// copy) knows the frame was torn and must retry. `lease_expiry_unix_ms` is
/// the wall-clock deadline of the current consumer lease; once it passes
/// without renewal the slot may be reclaimed even if a consumer crashed
/// without decrementing `ref_count`. 0 = no lease.
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(C)]
pub struct ShmImageHeader {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub pixel_format: u32,
    pub dpi_scale_x: f32,
    pub dpi_scale_y: f32,
    pub ref_count: u32,
    pub color_space: u32,
    /// Seqlock frame counter: odd = write in progress, even = stable frame.
    pub sequence: u64,
    /// Unix epoch milliseconds after which the current lease expires; 0 = none.
    pub lease_expiry_unix_ms: u64,
}

impl ShmImageHeader {
    pub fn new(width: u32, height: u32, format: PixelFormat) -> Self {
        Self {
            width,
            height,
            stride: width * format.bytes_per_pixel(),
            pixel_format: format as u32,
            dpi_scale_x: 1.0,
            dpi_scale_y: 1.0,
            ref_count: 1,
            color_space: ColorSpace::Srgb as u32,
            sequence: 0,
            lease_expiry_unix_ms: 0,
        }
    }

    /// Total slot size: header + pixel bytes.
    pub fn slot_len(&self) -> usize {
        std::mem::size_of::<Self>() + (self.stride as usize) * (self.height as usize)
    }
}

/// Worker processes. One multi-role binary, dispatched by `--role=<name>`,
/// so code pages are shared and antivirus heuristics see a single exe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkerKind {
    Core,
    Capture,
    Ocr,
    Media,
    Plugin,
    Ui,
}

impl WorkerKind {
    pub fn role_arg(self) -> &'static str {
        match self {
            WorkerKind::Core => "core",
            WorkerKind::Capture => "capture",
            WorkerKind::Ocr => "ocr",
            WorkerKind::Media => "media",
            WorkerKind::Plugin => "plugin",
            WorkerKind::Ui => "ui",
        }
    }
    pub fn from_role_arg(s: &str) -> Option<Self> {
        Some(match s {
            "core" => WorkerKind::Core,
            "capture" => WorkerKind::Capture,
            "ocr" => WorkerKind::Ocr,
            "media" => WorkerKind::Media,
            "plugin" => WorkerKind::Plugin,
            "ui" => WorkerKind::Ui,
            _ => return None,
        })
    }
}

/// Every user-toggleable capability. Disabled features register no hotkey,
/// install no hook and spawn no process — they cost exactly zero memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FeatureId(pub &'static str);

pub mod feature {
    use super::FeatureId;
    pub const CORE_RPC: FeatureId = FeatureId("core.rpc");
    pub const CAPTURE_BASIC: FeatureId = FeatureId("capture.basic");
    pub const CAPTURE_UI_SNAP: FeatureId = FeatureId("capture.ui_snap");
    pub const CAPTURE_ANNOTATE: FeatureId = FeatureId("capture.annotate");
    pub const CAPTURE_SCROLL: FeatureId = FeatureId("capture.scroll");
    pub const PIN_STATIC: FeatureId = FeatureId("pin.static");
    pub const PIN_LIVE_WINDOW: FeatureId = FeatureId("pin.live_window");
    pub const PIN_OCR_SELECT: FeatureId = FeatureId("pin.ocr_select");
    pub const OCR_LOCAL: FeatureId = FeatureId("ocr.local");
    pub const OCR_QRCODE: FeatureId = FeatureId("ocr.qrcode");
    pub const PRIVACY_AUTO_MOSAIC: FeatureId = FeatureId("privacy.auto_mosaic");
    pub const PRIVACY_INPAINT: FeatureId = FeatureId("privacy.inpaint");
    pub const RECORD_SCREEN: FeatureId = FeatureId("record.screen");
    pub const TRANSLATE_SELECTION: FeatureId = FeatureId("translate.selection");
    pub const TRANSLATE_CLIPBOARD: FeatureId = FeatureId("translate.clipboard");
    pub const TRANSLATE_SCREENSHOT: FeatureId = FeatureId("translate.screenshot");
    pub const TRANSLATE_TTS: FeatureId = FeatureId("translate.tts");
    pub const TRANSLATE_VOCAB: FeatureId = FeatureId("translate.vocab");
    pub const PLUGIN_POTEXT: FeatureId = FeatureId("plugin.potext");
}

/// Design tokens: the single source of truth consumed by both the native
/// capture overlay and the WebView UI (see fusion-theme).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ThemeTokens {
    #[serde(default)]
    pub palette: BTreeMap<String, String>,
    #[serde(default)]
    pub material: MaterialSpec,
    #[serde(default)]
    pub capture: CaptureStyle,
    #[serde(default)]
    pub typography: TypographySpec,
    #[serde(default)]
    pub motion: MotionSpec,
}

/// Apple-style motion tokens (v1.2): one spring curve, three duration
/// tiers, press squash, staggered entrance and Liquid-Glass surface
/// parameters. Skins may override any field; `reduced_motion` is the
/// skin-level opt-out (the user's full/reduced/off setting in
/// features.json wins over it at runtime).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MotionSpec {
    /// cubic-bezier control points (x1, y1, x2, y2); y1 > 1 overshoots.
    #[serde(default = "default_spring")]
    pub spring: [f32; 4],
    /// Micro-interactions (hover, press): ~120 ms.
    #[serde(default = "default_micro_ms")]
    pub micro_ms: u32,
    /// State changes (pill slide, toolbar in): 200-300 ms.
    #[serde(default = "default_state_ms")]
    pub state_ms: u32,
    /// Page / popup entrances: 400-500 ms.
    #[serde(default = "default_page_ms")]
    pub page_ms: u32,
    /// Press squash scale (0.96 = shrink 4%, spring back with overshoot).
    #[serde(default = "default_press_scale")]
    pub press_scale: f32,
    /// Per-item delay of the staggered fade-rise entrance.
    #[serde(default = "default_stagger_ms")]
    pub stagger_ms: u32,
    /// Entrance rise distance in px.
    #[serde(default = "default_rise_px")]
    pub rise_px: f32,
    /// Liquid-Glass backdrop blur radius in px.
    #[serde(default = "default_glass_blur")]
    pub glass_blur_px: u32,
    /// Liquid-Glass backdrop saturation multiplier.
    #[serde(default = "default_glass_saturate")]
    pub glass_saturate: f32,
    /// Skin-level reduced-motion opt-out.
    #[serde(default)]
    pub reduced_motion: bool,
}
fn default_spring() -> [f32; 4] { [0.34, 1.56, 0.64, 1.0] }
fn default_micro_ms() -> u32 { 120 }
fn default_state_ms() -> u32 { 250 }
fn default_page_ms() -> u32 { 450 }
fn default_press_scale() -> f32 { 0.96 }
fn default_stagger_ms() -> u32 { 40 }
fn default_rise_px() -> f32 { 8.0 }
fn default_glass_blur() -> u32 { 24 }
fn default_glass_saturate() -> f32 { 1.8 }
impl Default for MotionSpec {
    fn default() -> Self {
        Self {
            spring: default_spring(),
            micro_ms: default_micro_ms(),
            state_ms: default_state_ms(),
            page_ms: default_page_ms(),
            press_scale: default_press_scale(),
            stagger_ms: default_stagger_ms(),
            rise_px: default_rise_px(),
            glass_blur_px: default_glass_blur(),
            glass_saturate: default_glass_saturate(),
            reduced_motion: false,
        }
    }
}

/// User motion setting (features.json `motion_mode`): full Apple-style
/// motion, reduced (short fades only, no scale/rise), or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MotionMode {
    #[default]
    Full,
    Reduced,
    Off,
}
impl MotionMode {
    pub fn as_str(self) -> &'static str {
        match self {
            MotionMode::Full => "full",
            MotionMode::Reduced => "reduced",
            MotionMode::Off => "off",
        }
    }
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "full" => Some(MotionMode::Full),
            "reduced" => Some(MotionMode::Reduced),
            "off" => Some(MotionMode::Off),
            _ => None,
        }
    }
    /// Effective duration for a token duration under this mode.
    pub fn scale_ms(self, ms: u32) -> u32 {
        match self {
            MotionMode::Full => ms,
            MotionMode::Reduced => ms.min(80),
            MotionMode::Off => 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MaterialSpec {
    /// "none" | "acrylic" | "mica" | "vibrancy"
    #[serde(default = "default_material_mode")]
    pub mode: String,
    #[serde(default = "default_blur")]
    pub blur_radius: u32,
    #[serde(default = "default_corner")]
    pub corner_radius: u32,
    #[serde(default = "default_pin_corner")]
    pub pin_corner_radius: u32,
}
fn default_material_mode() -> String {
    "acrylic".into()
}
fn default_blur() -> u32 {
    24
}
fn default_corner() -> u32 {
    12
}
fn default_pin_corner() -> u32 {
    8
}
impl Default for MaterialSpec {
    fn default() -> Self {
        Self {
            mode: default_material_mode(),
            blur_radius: default_blur(),
            corner_radius: default_corner(),
            pin_corner_radius: default_pin_corner(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptureStyle {
    #[serde(default = "default_mask")]
    pub mask_color: String,
    #[serde(default = "default_sel_border")]
    pub selection_border_color: String,
    #[serde(default = "default_sel_width")]
    pub selection_border_width: f32,
    #[serde(default = "default_handle_fill")]
    pub handle_fill: String,
    #[serde(default = "default_toolbar_bg")]
    pub toolbar_bg: String,
}
fn default_mask() -> String {
    "#00000080".into()
}
fn default_sel_border() -> String {
    "#3B82F6".into()
}
fn default_sel_width() -> f32 {
    2.0
}
fn default_handle_fill() -> String {
    "#FFFFFF".into()
}
fn default_toolbar_bg() -> String {
    "#18181BE8".into()
}
impl Default for CaptureStyle {
    fn default() -> Self {
        Self {
            mask_color: default_mask(),
            selection_border_color: default_sel_border(),
            selection_border_width: default_sel_width(),
            handle_fill: default_handle_fill(),
            toolbar_bg: default_toolbar_bg(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TypographySpec {
    #[serde(default = "default_font")]
    pub font_family: String,
    #[serde(default = "default_font_size")]
    pub base_font_size: u32,
    #[serde(default = "default_line_height")]
    pub line_height: f32,
}
fn default_font() -> String {
    "Inter, \"PingFang SC\", \"Microsoft YaHei UI\", sans-serif".into()
}
fn default_font_size() -> u32 {
    14
}
fn default_line_height() -> f32 {
    1.6
}
impl Default for TypographySpec {
    fn default() -> Self {
        Self {
            font_family: default_font(),
            base_font_size: default_font_size(),
            line_height: default_line_height(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_header_round_trip_is_32_bytes() {
        let mut h = IpcHeader::new(msg_type::CMD, 42, 128);
        h.shm_id = 7;
        h.flags = flags::STREAMING_CHUNK;
        let bytes = h.to_bytes();
        assert_eq!(bytes.len(), 32);
        assert_eq!(IpcHeader::from_bytes(&bytes).unwrap(), h);
    }

    #[test]
    fn ipc_header_rejects_garbage() {
        assert!(matches!(
            IpcHeader::from_bytes(&[0u8; 10]),
            Err(ProtoError::ShortFrame(10))
        ));
        assert!(matches!(
            IpcHeader::from_bytes(&[0u8; 32]),
            Err(ProtoError::BadMagic(0))
        ));
    }

    #[test]
    fn shm_slot_len_4k_bgra() {
        let h = ShmImageHeader::new(3840, 2160, PixelFormat::Bgra8);
        assert_eq!(h.stride, 3840 * 4);
        assert_eq!(
            h.slot_len(),
            std::mem::size_of::<ShmImageHeader>() + 3840 * 4 * 2160
        );
    }

    #[test]
    fn shm_header_defaults_sequence_and_lease() {
        let h = ShmImageHeader::new(64, 64, PixelFormat::Rgba8);
        // Even sequence = stable (no write in progress); 0 lease = none held.
        assert_eq!(h.sequence, 0);
        assert_eq!(h.lease_expiry_unix_ms, 0);
        assert_eq!(h.ref_count, 1);
        // repr(C) layout: 8 x 4-byte fields + 2 x u64, 8-byte aligned, no padding.
        assert_eq!(std::mem::size_of::<ShmImageHeader>(), 48);
        assert_eq!(std::mem::align_of::<ShmImageHeader>(), 8);
        assert_eq!(std::mem::offset_of!(ShmImageHeader, sequence), 32);
        assert_eq!(
            std::mem::offset_of!(ShmImageHeader, lease_expiry_unix_ms),
            40
        );
    }

    #[test]
    fn motion_defaults_are_apple_style() {
        let m = MotionSpec::default();
        assert_eq!(m.spring, [0.34, 1.56, 0.64, 1.0]);
        assert_eq!((m.micro_ms, m.state_ms, m.page_ms), (120, 250, 450));
        assert_eq!(m.press_scale, 0.96);
        assert!(!m.reduced_motion);
        // Old skins without a motion section still parse.
        let t: ThemeTokens = serde_json::from_str(r#"{"palette":{}}"#).unwrap();
        assert_eq!(t.motion, m);
        // Partial motion override keeps other defaults.
        let t: ThemeTokens =
            serde_json::from_str(r#"{"motion":{"micro_ms":90,"reduced_motion":true}}"#).unwrap();
        assert_eq!(t.motion.micro_ms, 90);
        assert_eq!(t.motion.state_ms, 250);
        assert!(t.motion.reduced_motion);
    }

    #[test]
    fn motion_mode_round_trip_and_scaling() {
        for mode in [MotionMode::Full, MotionMode::Reduced, MotionMode::Off] {
            assert_eq!(MotionMode::from_str(mode.as_str()), Some(mode));
        }
        assert_eq!(MotionMode::from_str("wild"), None);
        assert_eq!(MotionMode::Full.scale_ms(450), 450);
        assert_eq!(MotionMode::Reduced.scale_ms(450), 80);
        assert_eq!(MotionMode::Off.scale_ms(450), 0);
    }

    #[test]
    fn worker_role_round_trip() {
        for w in [
            WorkerKind::Core,
            WorkerKind::Capture,
            WorkerKind::Ocr,
            WorkerKind::Media,
            WorkerKind::Plugin,
            WorkerKind::Ui,
        ] {
            assert_eq!(WorkerKind::from_role_arg(w.role_arg()), Some(w));
        }
        assert_eq!(WorkerKind::from_role_arg("nope"), None);
    }
}
