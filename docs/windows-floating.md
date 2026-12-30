# FusionDesk for Windows • floating translator

## Start

Run **FusionDesk.exe**. It stays in the notification area. Click its blue F icon to open Settings or right-click for actions. Ctrl+Alt+F10 opens Settings. Windows may place the tray icon in the overflow menu. There is no need to start a command prompt. Use **FusionDesk.exe --settings** to open Settings on launch. WebView2 is required to display the translator and settings.

The local installation is in 本地路径 with a Windows shortcut named Open Settings. The older CMD entry points are compatibility wrappers. For a completely console-free launch, use the EXE. The standalone ZIP has no CMD dependency. Keep the name FusionDesk.exe to select the updated profile in %LOCALAPPDATA%\FusionDesk-Updated and loopback port 61973. Quit a running copy through the tray before starting another copy. Previous binaries and launchers are backed up under 本地路径

## Translate

- **Ctrl+Alt+I** opens the compact input window. Enter text, choose one of 15 target languages and press Enter or click 翻译. Shift+Enter inserts a line break. The target is remembered when you submit. Esc or × closes the window.
- **Alt+D** opens selected text in the translator. **Alt+S** opens a region selector and sends the recognized text to the popup. The full feature profile includes Windows OCR. Enable it via Settings → 常规 → 完整按需, or adjust individual features under 功能.
- **置顶** (the pin) toggles always-on-top. Drag the title area to move the window. The opacity slider runs from 40% to 100%. The floating window uses 362 × 340 logical pixels before OS frame and display scaling. Settings retains normal window behavior. The shared UI host can reuse the window for another page. Pin and opacity last for that host's lifetime.
- The normal online Translate action sends text to configured providers. To automatically submit selected or recognized text when you use Alt+D or Alt+S, explicitly enable **划词 / 截图自动在线翻译** and confirm. It is off by default. This opt-in persists. No automatic submission is required for manual input. A configured offline .potext plugin appears in the service list.
- Remap shortcuts under 快捷键. **Ctrl+Alt+A** starts a screenshot. **Ctrl+Alt+T** pins clipboard content. **Ctrl+Shift+Alt+R** restores the dark theme.

## Capture

After dragging a selection, quick actions start five physical pixels below its lower-left corner. The toolbar stays within the monitor at that corner. It shifts horizontally near the right edge and flips above when it cannot fit below. Full-screen selections may require it to overlap the edge. P pins, C copies, S saves and Esc cancels. The outline and shadow do not change the exported image.

## Build and checks

The code in 本地路径 is based on v1.1.0. 
From the source root on Windows x64 with MSVC Rust, Windows SDK resource compiler and WebView2 installed, use the following commands. To run the UI test, exit other test instances first. It creates a temporary profile and synthetic offline provider.

```powershell
cargo test --locked --workspace
cargo test --locked --workspace --features fusion-core/webview
cargo build --locked --release -p fusion-core --features webview
pwsh -NoProfile -File scripts/verify-floating.ps1
Copy-Item target/release/fusion-core.exe FusionDesk.exe
```

The unsigned EXE's SHA-256 is 8F92B498BD01C317936F9916D5723BCC5CCF2F876E80F061AF4A4880404F3BDB. The native GUI subsystem and embedded icon were checked. The Windows test dispatched a registered hotkey message to the test app, verified pin and unpin, measured alpha 191 at 75%, selected English and an offline plugin, verified the synthetic result and switched to Settings and back. Real online providers, physical keypresses and every monitor arrangement were not tested. The toolbar test used a negative virtual desktop origin and checked the Pin hit target. No private screen content was needed.
