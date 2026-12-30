# FusionDesk • Windows shortcut and capture revision

The baseline is the [v1.1.0 release](https://github.com/rusty-gui/fusiondesk/releases/tag/v1.1.0), local commit `c3d386406bf0376a30e382df9fcc0d665de72566`. This review uses the source at that tag, its README, docs/m2.md through docs/m5.md, and the 19 IDs in crates/fusion-proto/src/lib.rs. The original tree remained clean. This report supersedes the earlier Windows update notes for the current executable.

## Launch and controls

Use **Start FusionDesk.cmd** or **Open Settings.cmd** under 本地目录. Both start the desktop app if needed and request Settings from the matching executable. The launchers use WebView2, port 61973 and the preserved %LOCALAPPDATA%\FusionDesk-Updated profile. Running the EXE directly uses a different profile and port 60828. Quit other evaluation instances before switching folders. The backup is in 本地路径

Open **快捷键** to change global bindings. Click a keycap and press a combination. Backspace or Delete clears it, Esc cancels, and ↺ restores its default. Clear a conflicting assignment before moving it to another action. Inactive features keep their saved key. The recovery shortcut stays fixed. Left-click the tray icon for Settings. Right-click for actions. **功能** controls dependencies and **常规** contains presets and appearance. 完整按需 enables all catalogued features.

| Action | Current key | Windows verification |
|---|---|---|
| Capture | Ctrl+Alt+A | Registered |
| Pin clipboard | Ctrl+Alt+T | Registered |
| Translate selection | Alt+D | Registered |
| Translate region | Alt+S | Registered |
| Input translation | Ctrl+Alt+I | Registered |
| Settings | Ctrl+Alt+F10 | Registered |
| Restore dark theme | Ctrl+Shift+Alt+R | Registered, fixed |

The editor exposes 16 actions. OCR, barcode, clipboard translation, live preview, scrolling, masking, full recording, region recording and skin editing start unassigned to avoid claiming more system keys.

### Screenshots

- Drag to select, Tab to snap to a window, arrows to nudge. Use 1 pen, 2 box, 3 arrow, 4 mosaic, 5 fill, 6 text. For text, click inside the selection, type and press Enter to commit or Esc to discard. Use 0 for selection, Z/Y to undo/redo, C to copy, S to save BMP, P or Enter to pin and Esc to cancel.
- The selection has a theme outline and a 14-pixel graduated outer shadow. A pinned bitmap uses a two-pixel exterior frame and requests the Windows class drop shadow. System visual-effect settings can suppress that shadow. Clipboard images and saved screenshots retain the original crop dimensions. The framing is display-only.
- Pins support arrow movement, Shift for larger steps, plus/minus or wheel zoom, Ctrl+wheel opacity, 0 to restore scale and opacity, Ctrl+S to save, Ctrl+C to copy, T to toggle OCR selection, and Esc to close. Drag to select recognized words, Ctrl+A selects all, Alt-drag moves the pin.
- Scroll capture uses F8 to append after scrolling and settling, F7 to undo, F9 to stream a PNG to Pictures\FusionDesk and Esc to cancel. Finish within five minutes.
- Choose **Record selected region…**, confirm and drag the recording rectangle. The other recording menu item captures the entire desktop. Both are silent. Stop via the tray. Outputs go to Videos\FusionDesk. The launcher uses the existing SHA-256 checked FFmpeg at 本地路径 It is external. For another machine supply FUSIONDESK_FFMPEG and FUSIONDESK_FFMPEG_SHA256. GIF and WebP are available via the authenticated record_toggle format parameter.
- Selection and screen translation ask before sending text online. Clipboard translation preloads text on explicit request. Review sensitive content before sending or sharing. Vocabulary is plain text next to the settings file.

## Source comparison

“Wired” means an implemented Windows action can reach the code. “Partial” identifies a gap versus the broader design. Evidence in the final column specifies what was exercised.

| Feature | Original v1.1.0 | Revised Windows implementation and evidence |
|---|---|---|
| core.rpc | Loopback server with several advertised routes falling through | Wired. Authenticated dispatch, body limits, profile and shortcut commands. Tested authentication and feature gates. Named-pipe transport remains open. |
| capture.basic | DXGI, virtual-screen GDI fallback and rectangular editor | Wired. Exterior shadow, border, motion, nudge, clipboard PNG/DIB. Physical HDR and mixed-display latency remain unmeasured. |
| capture.ui_snap | Catalogue entry and rectangle selection | Partial. Tab targets DWM window bounds. No child-control UI Automation tree picker. |
| capture.annotate | Rasterizer with reserved toolbar slot | Wired. Six tools including system-font text, history, crop and export. Raster tests passed. IME behavior needs manual coverage. |
| capture.scroll | Stitching and spill algorithms | Partial. Manual stepper, stability check, bounded history, streaming PNG. Spill/export tests passed. Automatic scrolling remains open. |
| pin.static | Capture-to-pin, drag, zoom, opacity | Wired. Clipboard pins, exterior frame and keyboard controls. Synthetic native window verified. |
| pin.live_window | Route without working preview | Wired. DWM live thumbnail, source tracking, frame and native shadow. Protected/minimized windows need device testing. |
| pin.ocr_select | Word-selection model | Wired. Asynchronous recognition, scaled word hit tests and copy. Synthetic OCR passed. Interactive selection still needs testing. |
| ocr.local | WinRT and optional PP-OCR code, incomplete RPC path | Partial. Region and clipboard Windows OCR, generated digits verified. No bundled PP-OCR models or ORT validation. |
| ocr.qrcode | Feature declaration | Wired. Local rxing code reader. EAN-8 fixture verified. Other symbologies need device validation. |
| privacy.auto_mosaic | Local detector and masking functions | Partial. Tray action masks matching OCR text and pins it. Review output for misses. No face detector pack. |
| privacy.inpaint | Unconnected switch | Partial. Edge interpolation with undo and synthetic regression test. No semantic model. |
| record.screen | Encoder plans and ring buffers | Partial. Desktop or selected region, signed offsets, silent FFmpeg MP4/GIF/WebP. Synthetic encoders and argument checks passed. No WASAPI, hardware fallback or camera integration. |
| translate.selection | Copy simulation and providers | Wired. Sequence-aware restore and explicit online consent. Live providers and mixed-format clipboard races remain unverified. |
| translate.clipboard | Switch without a desktop action | Wired on demand. Reads text once for review. No background watcher. |
| translate.screenshot | Incomplete command path | Wired. OCR dependency and consent gate, Alt+S registered. No live provider calls in tests. |
| translate.tts | Speech implementation and UI scaffolding | Wired. Gated speech command. Voice playback not tested. |
| translate.vocab | Unconnected UI | Wired. Sanitized TSV export, verified using synthetic values. |
| plugin.potext | QuickJS package engine | Partial. Offline hash-pinned local plugin, timeout and worker cancellation. Synthetic package passed. No unrestricted network bridge or extension marketplace. |

### Cross-cutting scope

- **Appearance and motion.** The [linked X post](https://x.com/vaneailab/status/2130228591401251178) was inaccessible directly. A [public description referencing it](https://meppp.com/entry/b9ba843e-7a40-4e43-bc43-42bfa45d8dfb/) informed the glass tab selector, spring settling, panel reveals and transient feedback. The native toolbar uses a short damped movement. WebView reduced-motion and Windows client-animation settings are respected. Exact video timing was unavailable.
- **Process and memory work.** UI reuse, job ownership, hotkey registration and cancellation improved. The shared-memory crate remains available. Full zero-copy transport, per-display sessions, existing-overlay theme broadcast and streaming translation cards remain unfinished. Use the earlier audit in docs/local-audit.md for the longer benchmark plan.
- **Other platforms.** This build targets Windows x64. No macOS or Linux implementation or certification is claimed.

## Build and verification

Unsigned Windows x64 EXE, 3,770,368 bytes (3.60 MiB). SHA-256 `8A44038A9034776F345B96C415826D7351BD0D46050908D2D86BDDDBE58DAE6A`. The earlier 2.5 MiB target is still exceeded.

- Both locked workspace configurations passed 227 tests each, zero failures. The counts overlap. The ignored documentation example was not run. Three opt-in checks ran separately for Windows OCR, FFmpeg and a generated pin.
- The generated 356×176 pin produced a 360×180 window at (138,138) with the bitmap at (140,140). Both frame colors and matching interior pixels were sampled on each horizontal edge. Right arrow moved it one pixel. Zoom enlarged it to 396×198. Reset restored 360×180. Escape closed the test worker.
- The temporary profile exercised all three settings tabs through Windows accessibility. A new binding registered, duplicate and invalid combinations were rejected, feature disable released the key, a preset restored it, and clearing unregistered it. The installed profile then reported all seven configured keys registered. Registration does not verify every physical keypress or every downstream workflow.
- Synthetic OCR, EAN-8, plugin translation and vocabulary export passed. FFmpeg encoded generated clips, decoded MP4 and GIF and checked WebP animation metadata. No private desktop footage, clipboard contents or live provider requests were used. Real screen recording, end-to-end text drawing, native shadow appearance across themes, scrolling accuracy and latency targets need further interactive testing.

### Reproduce from the source root

Use PowerShell 7, MSVC Rust, Windows build tools and WebView2. Supply the trusted FFmpeg path for the encoder test. The included Cargo.lock was used for the builds.

```powershell
cargo test --workspace --locked
cargo test --workspace --locked --features fusion-core/webview
cargo test --locked -p fusion-core --features webview --bin fusion-core -- --ignored
cargo build --locked --release -p fusion-core --features webview
pwsh -NoProfile -File scripts/verify-shortcuts.ps1
pwsh -NoProfile -File scripts/verify-pin.ps1
```

The scripts create temporary windows. The shortcut check uses port 61975 and a temporary profile. The pin test uses the debug test executable from the workspace tests. Close other pins before running it.
