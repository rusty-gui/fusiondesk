//! FusionDesk media worker (`--role=media`).
//!
//! Two pure-logic halves, driven by the JSON-lines protocol in
//! [`worker`]:
//!
//! - [`stitch`] — scrolling long screenshots: fixed header/footer
//!   detection, row-signature coarse screening + ZNCC offset
//!   verification, a 2048-row [`stitch::TileCanvas`] that spills tiles
//!   past 8 resident to mmap-backed temp files, and per-frame rollback.
//! - [`record`] — screen-recording planning: 4–6 frame drop-oldest
//!   ring buffer, FFmpeg sidecar config with manifest SHA-256
//!   verification (binary never in the repo), MP4 hardware-encoder
//!   fallback chain / GIF two-pass palette / animated WebP command
//!   builder, an explicitly-unimplemented WASAPI audio placeholder,
//!   and the idle-exit policy.
//!
//! No keys or credentials live in this crate; the FFmpeg manifest URL
//! and hashes arrive via config from the caller.

pub mod record;
pub mod stitch;
pub mod worker;

pub use record::{
    plan_recording, AudioCapture, AudioConfig, FfmpegCommand, FfmpegSidecarConfig, FrameRing,
    HwEncoder, IdlePolicy, OutputFormat, RecordConfig, RecordInput, RecordPlan, WasapiLoopback,
};
pub use stitch::{
    detect_fixed_bands, find_offset, OffsetMatch, PushOutcome, StitchConfig, StitchSession,
    TileCanvas, MAX_MEM_TILES, TILE_ROWS,
};
pub use worker::{run, MediaWorker};
