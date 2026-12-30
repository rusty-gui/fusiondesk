# FusionDesk · Windows x64

Launch FusionDesk.exe directly. The blue F icon appears in the notification area. Windows can place it in the overflow menu. The loading card respects the Windows animation preference. Microsoft Edge WebView2 is required for the two panels.

| Action | Default |
| --- | --- |
| Settings | Ctrl+Alt+F10 |
| Select a region | Ctrl+Alt+A |
| Pin clipboard | Ctrl+Alt+T |
| Translate selected text | Alt+D |
| Translate a screen region | Alt+S |
| Type to translate | Ctrl+Alt+I |

## Translation

Select text in a document and press Alt+D. For an image, press Alt+S and drag around the words. OCR runs locally. Both shortcuts automatically send the text to the configured translation services unless you clear 划词 / 截图自动在线翻译. Avoid selecting confidential text when this option is on. Protected fields and some applications restrict selection access. If safe clipboard restoration is unavailable, try Alt+S.

Press 原文 to hide or show the source. Use the pin and opacity slider at the top to keep the translator over other windows. Settings opens independently. In the input window, press Enter to translate and Shift+Enter for a new line.

## Capture and appearance

- Open 快捷键 and choose a function key from 选择 F 键, or click the existing binding and press the new combination. Backspace clears a binding. Windows can reject keys already registered by another app. A failed change keeps your previous shortcut.
- Open 截图 to set a full existing save directory, the hint font and size, the magnifier, hints and both shadow colors. Save with 保存截图设置. Changes apply to new captures and pins. A blank folder uses Pictures/FusionDesk. Normal captures save as BMP and scrolling captures as PNG.
- During selection, Shift switches HEX and RGB. C copies the color. With window snapping enabled, Tab selects a window and Shift+Tab selects the native child control under the pointer. Custom-rendered controls may expose only the enclosing window.
- After selection, the toolbar appears 5 pixels below the left edge, shifting inward or flipping above where needed. Click 标注 to choose a drawing tool or undo and redo. The Fill tool requires the corresponding feature. P pins, C copies the image, S saves, arrow keys nudge and Esc cancels.
- Click a pin to activate its blue shadow. Switching away changes the shadow to black by default. Wheel zooms, Ctrl+wheel changes opacity, Ctrl+S saves, and Esc closes the pin.
- The skin editor shows a live sample. Window and pin corner sliders affect different parts of that sample. Newly created pins use the saved radius.

## Local build

Build with cargo build --release --locked -p fusion-core --features webview. Keep the distributed executable named FusionDesk.exe so it uses %LOCALAPPDATA%\FusionDesk-Updated. Recording requires the separately configured FFmpeg installation. This local build is unsigned.
