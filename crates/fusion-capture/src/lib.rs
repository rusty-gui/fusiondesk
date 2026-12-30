//! FusionDesk screenshot capture.
//!
//! This crate is split in two layers:
//!
//! - **Pure logic** (this file's modules, platform-independent, fully
//!   unit-tested): [`image`] BGRA frame buffer + BMP encoding,
//!   [`selection`] drag-selection geometry/state machine + DPI math,
//!   [`toolbar`] post-selection editing phase + completion toolbar
//!   (贴图/复制/保存/标注-reserved/取消) layout, hit-testing, keys,
//!   [`annotate`] annotation model/undo/rasterizer, [`pin`]
//!   pinned-window drag/zoom/opacity/double-click state.
//! - **Native layer** (`windows.rs`, written separately): Win32 overlay
//!   window, screen capture, clipboard, pin windows. It drives the
//!   state machines above and paints with the rasterizer; it contains
//!   no geometry or editing logic of its own.
//!
//! ```ignore
//! // Native layer entry point (windows.rs, not part of the pure-logic
//! // milestone — the main agent adds the file, then uncomments this):
//! #[cfg(windows)]
//! pub mod windows;
//! ```

#[cfg(windows)]
pub mod windows;

pub mod annotate;
pub mod image;
pub mod motion;
pub mod pin;
pub mod selection;
pub mod toolbar;

pub use annotate::{AnnotationDoc, AnnotationItem, Color};
pub use image::FrameBuffer;
pub use motion::{Anim, MotionMode};
pub use pin::{PinAction, PinState};
pub use selection::{FPoint, Monitor, MouseButton, Point, Rect, SelectionState};
pub use toolbar::{EditorState, ToolbarAction};

/// Placeholder entry point for the capture worker.
///
/// The real implementation lives in the native layer (`windows.rs`:
/// overlay window + GDI/DXGI capture + clipboard), which is added by
/// the main agent. Until then this returns an error rather than
/// pretending to capture anything.
pub fn run() -> Result<(), String> {
    #[cfg(windows)]
    {
        windows::run_capture_flow().map(|_| ())
    }
    #[cfg(not(windows))]
    {
        Err("fusion-capture: native capture is Windows-only in M2              (Wayland portal / ScreenCaptureKit land later);              pure-logic modules image/selection/annotate/pin are available"
            .to_string())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn run_is_an_explicit_placeholder() {
        #[cfg(not(windows))]
        {
            let err = super::run().unwrap_err();
            assert!(err.contains("Windows-only"), "unexpected error: {err}");
        }
    }
}
