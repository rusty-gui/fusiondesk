# Capture tools

Press S or click Save to choose a directory and filename. PNG is the default and BMP is available for regular captures and pins. Ctrl+S saves a pin. The last successful folder is remembered. Changing the save directory in Settings resets this preference.

Drag an edge or corner to resize. Hold Shift before dragging to invert the aspect lock in Settings. Choose light, standard, dark, or border-only emphasis. Screen shading is display-only.

Open 标注 to choose a typeface and size. Click a point, type below it and press Enter to commit. Finish any active IME composition first. Esc cancels. Auto uses Times New Roman for ASCII and Microsoft YaHei for other text. The default size is 36 px. The renderer reduces text to fit the space at the right edge.

# Translation

Keep the offline directory next to FusionDesk.exe. Select 离线翻译 · 中英全文 in F5 for English ↔ Simplified Chinese. F2 translates selected text, F4 translates text from a screen region and F5 accepts typed text. This engine processes text locally on the CPU. No API key or network connection is required. It preserves paragraph breaks. Very long inputs can exceed the 19 second processing limit and should be split. Other language pairs require a separate provider. Selecting an online service sends text to that provider. See offline/NOTICE.md for model attribution and licenses.

Baidu and Youdao dictionary modes require no API key and suit English and Chinese words or short phrases. Tencent TranSmart supports longer text when reachable. These web endpoints can change or be unavailable. MyMemory is also offered as a standalone option. Optional Youdao Cloud full-text support reads FUSIONDESK_YOUDAO_APP_KEY and FUSIONDESK_YOUDAO_SECRET at launch. Only configure these if you have a provider account and have checked its fees.

# Capture and library

Drag any edge or corner before confirming an F1 screenshot. Annotations stay relative to the new top left.
F3 pins the clipboard image. Local OCR starts automatically when enabled. Drag across letters or rows to highlight them in blue. Use Shift+Left or Shift+Right to refine the selection one character at a time, then press Ctrl+C. OCR uses visible letter gaps and falls back to estimated widths for touching characters. Alt-drag moves the pin. Double-click closes it.
In capture settings, enter an existing absolute folder under 截图库目录. Leave empty to stop archiving. FusionDesk Library contains Pinned, Copied, Pasted and Saved BMPs. Files can be large. Automatic cleanup checks the active path at startup and hourly. Enter a whole number of days or 0 for permanent storage. Manual saves outside this library are independent.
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

## Chinese input

Press F5 and use Microsoft Pinyin in the input field. Space selects a candidate. Enter submits the committed text. Shift+Enter inserts a line break.

## Translate in either direction

The default 中英互译 · 自动 translates Chinese to English and English to Simplified Chinese. Text containing Chinese characters selects English. Choose an explicit destination in the dropdown for mixed text or another language. The dropdown remembers your choice and changing it retranslates the current result. Select 中英互译 · 自动 again to restore the automatic pair.

Selection translation first checks the focused control and the accessible document that contains it. Some apps only support copying. FusionDesk tries to preserve the clipboard. If an image cannot be backed up, selection translation stops to protect the image. For other unsupported data, the app asks before replacing clipboard data for that one translation. Choose No to cancel and retain the contents. The screen translation shortcut is another option for non-selectable text.

## Text on screenshots

Right-click a pinned screenshot or clipboard image.

- **选择文字 (OCR)** recognizes locally and outlines words. Drag over words and press Ctrl+C to copy the selection. Ctrl+A selects all. Press T to leave selection mode. Alt-drag moves the pin in selection mode.
- **整图在线翻译 · 中英互译** translates recognized lines and draws the results over the text in the pin. The other two commands force English or Simplified Chinese. Only recognized text is sent to Google. The image remains local. Avoid translating confidential material.
- **还原原图** restores the in-memory original. Ctrl+S saves the current image. The source file is unchanged. Esc closes the pin.
- Use Settings → 截图 to set the save location and shadow colors. OCR requires Windows OCR language support. Full-image translation uses the dominant background color of each detected line. Small, rotated, or decorative text and complex backgrounds can reduce accuracy.

The application runs in the tray and requires WebView2. Build the Windows release with cargo build --release --locked -p fusion-core --features webview. Keep the name FusionDesk.exe to use the updated profile. The binary is unsigned.

