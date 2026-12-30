# FusionDesk · Translation and OCR

Launch FusionDesk.exe directly. Use Ctrl+Alt+F10 or the tray icon to open Settings. Your saved profile determines the shortcuts. Use 快捷键 to change them.

## Your current keyboard layout

| Key | Action |
| --- | --- |
| F1 | Capture a region. Choose 在线翻译 for a translated pin, or 贴图 for an unchanged pin. |
| F2 | Translate the current text selection. |
| F3 | Pin an image from the clipboard. |
| F4 | Translate recognized screen text in the floating text window. |
| F5 | Type to translate. Enter submits. Shift+Enter starts a new line. |

## Translate in either direction

The default 中英互译 · 自动 translates Chinese to English and English to Simplified Chinese. Text containing Chinese characters selects English. Choose an explicit destination in the dropdown for mixed text or another language. The dropdown remembers your choice and changing it retranslates the current result. Select 中英互译 · 自动 again to restore the automatic pair.

Selection translation first checks the focused control and the accessible document that contains it. Some apps only support copying. FusionDesk tries to preserve the clipboard. If a format cannot be backed up, the app asks before replacing clipboard data for that one translation. Choose No to cancel and retain the contents. The screen translation shortcut is another option for non-selectable text.

## Text on screenshots

Right-click a pinned screenshot or clipboard image.

- **选择文字 (OCR)** recognizes locally and outlines words. Drag over words and press Ctrl+C to copy the selection. Ctrl+A selects all. Press T to leave selection mode. Alt-drag moves the pin in selection mode.
- **整图在线翻译 · 中英互译** translates recognized lines and draws the results over the text in the pin. The other two commands force English or Simplified Chinese. Only recognized text is sent to Google. The image remains local. Avoid translating confidential material.
- **还原原图** restores the in-memory original. Ctrl+S saves the current image. The source file is unchanged. Esc closes the pin.
- Use Settings → 截图 to set the save location and shadow colors. OCR requires Windows OCR language support. Full-image translation uses the dominant background color of each detected line. Small, rotated, or decorative text and complex backgrounds can reduce accuracy.

The application runs in the tray and requires WebView2. Build the Windows release with cargo build --release --locked -p fusion-core --features webview. Keep the name FusionDesk.exe to use the updated profile. The binary is unsigned.
