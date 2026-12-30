//! System OCR tier: Windows.Media.Ocr via the `windows` crate
//! (compile-time WinRT, the ShareX route). Language is chosen from
//! AvailableRecognizerLanguages — if the requested language pack is
//! not installed we say so explicitly instead of failing silently.

use crate::{OcrLine, OcrWord, RectSer};
use fusion_capture::image::FrameBuffer;
use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;

pub fn available_languages() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(langs) = OcrEngine::AvailableRecognizerLanguages() {
        if let Ok(size) = langs.Size() {
            for i in 0..size {
                if let Ok(lang) = langs.GetAt(i) {
                    if let Ok(tag) = lang.LanguageTag() {
                        out.push(tag.to_string());
                    }
                }
            }
        }
    }
    out
}

fn pick_language(requested: &str) -> Result<Option<Language>, String> {
    let available = available_languages();
    if available.is_empty() {
        return Err("Windows OCR: no recognizer languages installed \
             (Settings > Time & Language > Language > add OCR language pack)"
            .into());
    }
    if requested.is_empty() {
        return Ok(None); // user profile languages
    }
    // Exact tag, then prefix match (zh-Hans -> zh-Hans-CN).
    let found = available
        .iter()
        .find(|t| t.eq_ignore_ascii_case(requested))
        .or_else(|| {
            available.iter().find(|t| {
                t.to_ascii_lowercase()
                    .starts_with(&requested.to_ascii_lowercase())
            })
        });
    match found {
        Some(tag) => Language::CreateLanguage(&HSTRING::from(tag.as_str()))
            .map(Some)
            .map_err(|e| format!("Windows OCR language {tag}: {e}")),
        None => Err(format!(
            "Windows OCR: language {requested} not installed (available: {}); \
             install it in Settings > Time & Language",
            available.join(", ")
        )),
    }
}

pub fn recognize(frame: &FrameBuffer, requested_language: &str) -> Result<Vec<OcrLine>, String> {
    let engine = match pick_language(requested_language)? {
        Some(lang) => {
            if !OcrEngine::IsLanguageSupported(&lang).unwrap_or(false) {
                return Err(format!(
                    "Windows OCR: language {} not supported on this system",
                    lang.LanguageTag()
                        .map(|t| t.to_string())
                        .unwrap_or_default()
                ));
            }
            OcrEngine::TryCreateFromLanguage(&lang)
                .map_err(|e| format!("Windows OCR TryCreateFromLanguage: {e}"))?
        }
        None => OcrEngine::TryCreateFromUserProfileLanguages()
            .map_err(|e| format!("Windows OCR TryCreateFromUserProfileLanguages: {e}"))?,
    };

    // WinRT can consume packed BGRA directly. Skip BMP encoding and decoding.
    let bitmap = {
        let writer = DataWriter::new().map_err(|e| e.to_string())?;
        let row = frame.width as usize * 4;
        if row == 0
            || frame.height == 0
            || frame.stride < row
            || frame
                .stride
                .checked_mul(frame.height as usize)
                .is_none_or(|n| n > frame.pixels.len())
        {
            return Err("Invalid OCR frame geometry".into());
        }
        for bytes in frame
            .pixels
            .chunks_exact(frame.stride)
            .take(frame.height as usize)
        {
            writer
                .WriteBytes(&bytes[..row])
                .map_err(|e| e.to_string())?;
        }
        let buffer = writer.DetachBuffer().map_err(|e| e.to_string())?;
        SoftwareBitmap::CreateCopyFromBuffer(
            &buffer,
            BitmapPixelFormat::Bgra8,
            frame.width as i32,
            frame.height as i32,
        )
        .map_err(|e| format!("OCR bitmap: {e}"))?
    };

    let result = engine
        .RecognizeAsync(&bitmap)
        .and_then(|op| op.get())
        .map_err(|e| format!("Windows OCR recognize: {e}"))?;

    let mut lines = Vec::new();
    let ocr_lines = result
        .Lines()
        .map_err(|e| format!("Windows OCR lines: {e}"))?;
    for i in 0..ocr_lines.Size().unwrap_or(0) {
        let line = ocr_lines
            .GetAt(i)
            .map_err(|e| format!("Windows OCR line: {e}"))?;
        let text = line.Text().map(|t| t.to_string()).unwrap_or_default();
        let mut words = Vec::new();
        if let Ok(ocr_words) = line.Words() {
            for j in 0..ocr_words.Size().unwrap_or(0) {
                if let Ok(word) = ocr_words.GetAt(j) {
                    let rect = word.BoundingRect().unwrap_or_default();
                    words.push(OcrWord {
                        text: word.Text().map(|t| t.to_string()).unwrap_or_default(),
                        rect: RectSer {
                            x: rect.X as i32,
                            y: rect.Y as i32,
                            width: rect.Width as i32,
                            height: rect.Height as i32,
                        },
                        confidence: -1.0,
                    });
                }
            }
        }
        let rect = if words.is_empty() {
            RectSer {
                x: 0,
                y: 0,
                width: frame.width as i32,
                height: 0,
            }
        } else {
            let x = words.iter().map(|w| w.rect.x).min().unwrap_or(0);
            let y = words.iter().map(|w| w.rect.y).min().unwrap_or(0);
            let right = words
                .iter()
                .map(|w| w.rect.x + w.rect.width)
                .max()
                .unwrap_or(0);
            let bottom = words
                .iter()
                .map(|w| w.rect.y + w.rect.height)
                .max()
                .unwrap_or(0);
            RectSer {
                x,
                y,
                width: right - x,
                height: bottom - y,
            }
        };
        if !text.trim().is_empty() {
            lines.push(OcrLine {
                text,
                rect,
                words,
                confidence: -1.0,
            });
        }
    }
    Ok(lines)
}
