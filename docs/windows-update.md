# FusionDesk for Windows x64 · updated evaluation build

This update supersedes the implementation status and timings in the earlier audit. It uses the separate checkout at 本地目录 based on v1.1.0, commit `c3d386406bf0376a30e382df9fcc0d665de72566`. The version string is unchanged. The executable is unsigned.

## Start here

1. Exit the previous evaluation app via its tray menu if running. Both launchers use loopback port 61973. Extract the Windows ZIP or use 本地目录.
2. Run **Start FusionDesk.cmd** with Windows WebView2 installed. Settings open on first launch. The launcher keeps settings and browser data under `%LOCALAPPDATA%\FusionDesk-Updated`. Opening the EXE directly uses the regular settings and port 60828 instead.
3. In Settings choose **完整按需** for all tools, **截图与贴图** for capture and pins, or **精简翻译** for translation. A preset replaces feature choices. Disabling recording during a session asks the encoder to finish the file. Right-click the tray icon for actions. If another app holds a shortcut, use the menu.
4. To roll back, exit this instance through its tray and start the earlier build. The earlier evaluation folder and original checkout have separate data.

## Using the tools

| Action | Controls and behavior |
|---|---|
| Screenshot | Ctrl+Alt+A then drag. Tab selects the window under the pointer using DWM bounds. Arrows nudge. C copies PNG and DIB, S saves BMP in Pictures\\FusionDesk, P or Enter pins, Esc cancels. |
| Markup | Select a region first. Use 1 pen, 2 rectangle, 3 arrow, 4 mosaic, 5 local fill, 0 selection, Z undo and Y redo. Fill estimates background from adjacent pixels, best for flat areas. A mask covering the whole image fills black. |
| Pins | Ctrl+Alt+T pins a clipboard bitmap or short text. On an image pin press T for Windows OCR, drag across words, Ctrl+A selects all and Ctrl+C copies. Alt-drag moves while selecting. Live preview uses a topmost DWM thumbnail of the active window. Right-click to close it. |
| Text and codes | Tray actions recognize a region locally or decode a QR/barcode. Windows OCR needs a suitable installed language. Automatic mosaic uses recognized text patterns and can miss private content. Inspect every result before sharing. |
| Translation | Alt+D for selection or Alt+S for screenshot translation. Both prompt before sending text online. The clipboard tray action reads text once, up to 16 KiB, and opens it for review. Submitting via the online option sends the text to configured providers. Vocabulary entries are plain text in vocabulary.tsv beside the settings file. |
| Scrolling | Choose Scrolling screenshot and select the first area. Scroll down about half a viewport, wait for movement to settle, press F8 and repeat. F7 undoes an append. F9 streams a PNG to Pictures\\FusionDesk. Esc cancels. Finish within five minutes. Tall captures use temporary spill storage. |
| Recording | Choose Record desktop and confirm. The entire desktop and pointer are recorded without audio. Stop via the tray to finalize the MP4 in %USERPROFILE%\\Videos\\FusionDesk. Authenticated /record_toggle?format=gif or webp selects other output formats. /record_status reports activity. Failed recordings may leave a partial file. |
| Appearance | Choose a bundled theme or export and apply a token-based .fskin in the skin editor. Ctrl+Shift+Alt+R restores the dark theme. Open a new capture to see changed native colors. |

### Optional local dependencies

The launcher detects the existing 本地目录 and checks its SHA-256 before recording. FFmpeg is external. For another installation set FUSIONDESK_FFMPEG to a trusted absolute path and FUSIONDESK_FFMPEG_SHA256 to the matching digest before launching. Use a build with gdigrab, libx264 and the chosen encoders.

For a trusted offline translation package set FUSIONDESK_POTEXT to its absolute .potext path and FUSIONDESK_POTEXT_SHA256 to its SHA-256. Enable plugin.potext and select 本机插件. The worker restricts package size and disables plugin HTTP. Do not treat this as a sandbox for arbitrary untrusted software. Keep the rpc-token file private.

## Engineering changes

- Windows actions now connect the tray, RPC, worker processes and WebView. The settings page reflects feature dependencies. Disabling OCR also disables screenshot translation. Disabling translation or local plugins invalidates outstanding plugin requests. Selection cleanup can finish before a result is discarded.
- Capture stages clipboard memory before publication and checks the clipboard sequence while restoring. Bitmap decoding validates size and masks. Pins share image buffers. OCR and barcode workers return text or geometry for native region flows. Streaming PNG export avoids allocating an entire stitched image at export time.
- The recording worker uses a Windows job, a distinct partial filename, encoder status checks and a shutdown timeout. WebView windows share a host. Plugin idle reaping, I/O deadlines, feature checks and worker ownership reduce lingering processes.

## Verification on this PC

- Both default and WebView-enabled workspaces passed **224 tests each** with zero failures. These suites overlap. The two device-dependent tests were run separately and passed. One documentation example remains ignored.
- A generated image exercised Windows.Media.Ocr and returned the expected digits. A generated EAN-8 tested barcode recognition. FFmpeg encoded synthetic one-second 320×180 clips. MP4 and GIF decoded successfully. The WebP check inspected the animation header. These fixtures used no real desktop or clipboard contents.
- The release smoke run checked loopback authentication, rejection of disabled commands, persisted theme and profile settings, feature dependencies, vocabulary output and a temporary offline plugin returning `hi!`. Disabling the plugin blocked the same request. Settings, skin editor and input shared one UI process. Strict close exited within the four-second check. Balanced closed after 45.112 seconds. Warm stayed alive for 48 seconds and reused the same UI process.
- One core process used 11,960,320 bytes of working set at two seconds and 13,504,512 bytes after balanced close. These samples exclude child processes and GPU memory. The EXE measures **3,741,696 bytes** (3.57 MiB), above the proposed 2.5 MiB target for the earlier build. SHA-256 is `EC334A56436DC0A63BB3CFFA219C6A2DC4EEB60036AD91B681D1F6536863AC71`.

### Reproduce from the source root

Use a recent stable MSVC Rust toolchain, Windows build tools, WebView2 and PowerShell 7. The source archive includes the tested Cargo.lock. The local toolchain is under 本地路径 Set FUSIONDESK_FFMPEG to the absolute encoder path for the device tests.

```powershell
cargo test --locked --workspace
cargo test --locked --workspace --features fusion-core/webview
cargo test --locked -p fusion-core --features webview --bin fusion-core -- --ignored --nocapture
cargo build --locked --release -p fusion-core --features webview
pwsh -NoProfile -File scripts/smoke-windows.ps1
```

The smoke script requires a free port 61973, briefly opens windows and keeps temporary settings under the Windows temporary directory for diagnosis.

## Remaining acceptance work

1. **Interactive Windows checks.** Use a disposable desktop with known text and images. Verify mixed-format clipboard restoration during concurrent copy, pin dragging, keyboard navigation, rendered WebView controls, every annotation, live preview and hotkey conflicts. Test a long page with repeated headers, inspect seams and compare PNG rows. Record the test desktop, stop via tray, decode the last frame and repeat after interruption. Test providers only with approved sample text. These interactions and live network responses remain unverified.
2. **Process and memory targets.** Exercise rapid toggles, delayed replies, interrupted writes, low disk space and forced worker exits. Existing overlays can retain launch-time options. Complete per-job cancellation, unify child supervision and use read-only shared-memory leases for remaining image transfers. Measure process trees, GPU usage, handles and p95 latency over 30 cold and 100 warm runs. Consider packaging barcode and media functionality separately, measuring startup cost and EXE size before accepting that change.
3. **Advanced capabilities.** Per-output mixed-DPI/HDR capture, UI Automation element snapping, automatic scroll driving, audio and camera capture, hardware encoding, streaming translation cards, bundled PP-OCR and neural inpainting remain open. The current fill tool uses edge interpolation. Clipboard translation is user-triggered. Installed Windows OCR languages determine recognition coverage.
4. **Distribution.** Test Windows versions and accessibility, review plugin and skin isolation, sign the binary and validate dependencies before production distribution. macOS and Linux parity and testing remain outstanding. See docs/local-audit.md in the source package for the original baseline and proposed acceptance gates.
