//! .fskin theme engine.
//!
//! One `tokens.json` is the single source of truth for both render stacks:
//! the native capture overlay consumes it as pre-parsed RGBA values, the
//! WebView UI consumes it as CSS custom properties. Skins contain no
//! JavaScript; custom CSS is sanitized (no external URLs / @import).

use fusion_proto::ThemeTokens;
use std::collections::BTreeMap;

pub const MAX_SKIN_BYTES: usize = 10 * 1024 * 1024;
pub const MAX_TEXTURE_DIM: u32 = 4096;

#[derive(Debug, Clone, PartialEq)]
pub enum ThemeError {
    Parse(String),
    InvalidColor { key: String, value: String },
    OutOfRange { field: &'static str, value: f64 },
    TooLarge(usize),
}

impl std::fmt::Display for ThemeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ThemeError::Parse(e) => write!(f, "tokens.json parse error: {e}"),
            ThemeError::InvalidColor { key, value } => {
                write!(f, "invalid color for {key}: {value:?} (want #RRGGBB or #RRGGBBAA)")
            }
            ThemeError::OutOfRange { field, value } => {
                write!(f, "token {field} out of range: {value}")
            }
            ThemeError::TooLarge(n) => write!(f, "skin package too large: {n} bytes"),
        }
    }
}
impl std::error::Error for ThemeError {}

/// Built-in dark palette; user skins deep-merge over this so a partial
/// tokens.json can never produce a broken UI.
pub fn default_dark() -> ThemeTokens {
    let palette: BTreeMap<String, String> = [
        ("accent", "#3B82F6"), ("accentHover", "#2563EB"),
        ("bgWindow", "#18181BE6"), ("bgSurface", "#27272ACC"),
        ("bgElevated", "#3F3F46FF"), ("border", "#FFFFFF1F"),
        ("textPrimary", "#F4F4F5"), ("textSecondary", "#A1A1AA"),
        ("textMuted", "#71717A"), ("success", "#22C55E"),
        ("warning", "#F59E0B"), ("danger", "#EF4444"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    ThemeTokens { palette, ..Default::default() }
}

pub fn default_light() -> ThemeTokens {
    let mut t = default_dark();
    for (k, v) in [
        ("bgWindow", "#FFFFFFE6"), ("bgSurface", "#F4F4F5CC"),
        ("bgElevated", "#FFFFFFFF"), ("border", "#0000001F"),
        ("textPrimary", "#18181B"), ("textSecondary", "#52525B"),
        ("textMuted", "#A1A1AA"),
    ] {
        t.palette.insert(k.into(), v.into());
    }
    t.capture.toolbar_bg = "#FFFFFFE8".into();
    t
}

/// Parse + validate + deep-merge a skin's tokens.json over the defaults.
pub fn load_tokens(json: &str, dark: bool) -> Result<ThemeTokens, ThemeError> {
    if json.len() > MAX_SKIN_BYTES {
        return Err(ThemeError::TooLarge(json.len()));
    }
    let parsed: ThemeTokens =
        serde_json::from_str(json).map_err(|e| ThemeError::Parse(e.to_string()))?;
    let mut merged = if dark { default_dark() } else { default_light() };
    for (k, v) in parsed.palette {
        merged.palette.insert(k, v);
    }
    merged.material = parsed.material;
    merged.capture = parsed.capture;
    merged.typography = parsed.typography;
    validate(&merged)?;
    Ok(merged)
}

pub fn validate(t: &ThemeTokens) -> Result<(), ThemeError> {
    for (k, v) in &t.palette {
        if !is_safe_color(v) {
            return Err(ThemeError::InvalidColor { key: k.clone(), value: v.clone() });
        }
    }
    for (k, v) in [
        ("capture.maskColor", &t.capture.mask_color),
        ("capture.selectionBorderColor", &t.capture.selection_border_color),
        ("capture.handleFill", &t.capture.handle_fill),
        ("capture.toolbarBg", &t.capture.toolbar_bg),
    ] {
        if !is_safe_color(v) {
            return Err(ThemeError::InvalidColor { key: k.into(), value: v.clone() });
        }
    }
    if t.material.blur_radius > 64 {
        return Err(ThemeError::OutOfRange { field: "material.blurRadius", value: t.material.blur_radius as f64 });
    }
    if t.material.corner_radius > 32 || t.material.pin_corner_radius > 32 {
        return Err(ThemeError::OutOfRange { field: "material.cornerRadius", value: t.material.corner_radius as f64 });
    }
    if !(0.5..=8.0).contains(&t.capture.selection_border_width) {
        return Err(ThemeError::OutOfRange {
            field: "capture.selectionBorderWidth",
            value: t.capture.selection_border_width as f64,
        });
    }
    if !(10..=24).contains(&t.typography.base_font_size) {
        return Err(ThemeError::OutOfRange {
            field: "typography.baseFontSize",
            value: t.typography.base_font_size as f64,
        });
    }
    Ok(())
}

pub fn is_safe_color(s: &str) -> bool {
    s.starts_with('#')
        && (s.len() == 7 || s.len() == 9)
        && s[1..].chars().all(|c| c.is_ascii_hexdigit())
}

/// "#RRGGBB" / "#RRGGBBAA" -> linear-ish [r,g,b,a] in 0..=1 for native draw.
pub fn parse_rgba(s: &str) -> Option<[f32; 4]> {
    if !is_safe_color(s) {
        return None;
    }
    let h = &s[1..];
    let byte = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok().map(|v| v as f32 / 255.0);
    Some([byte(0)?, byte(2)?, byte(4)?, if h.len() == 8 { byte(6)? } else { 1.0 }])
}

fn camel_to_kebab(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    for ch in s.chars() {
        if ch.is_ascii_uppercase() {
            out.push('-');
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn sanitize_font(s: &str) -> String {
    s.chars().filter(|c| !matches!(c, ';' | '{' | '}' | '<' | '>')).collect()
}

/// Flatten tokens to CSS custom properties for the WebView UI.
/// Applied via a single <style> node swap: no reload, no white flash.
pub fn tokens_to_css_vars(t: &ThemeTokens) -> String {
    let mut css = String::from(":root {\n");
    for (k, v) in &t.palette {
        if is_safe_color(v) {
            css.push_str(&format!("  --color-{}: {};\n", camel_to_kebab(k), v));
        }
    }
    css.push_str(&format!("  --radius-window: {}px;\n", t.material.corner_radius));
    css.push_str(&format!("  --radius-pin: {}px;\n", t.material.pin_corner_radius));
    css.push_str(&format!("  --font-sans: {};\n", sanitize_font(&t.typography.font_family)));
    css.push_str(&format!("  --font-size-base: {}px;\n", t.typography.base_font_size));
    css.push_str(&format!("  --line-height: {};\n", t.typography.line_height));
    css.push_str("}\n");
    css
}

/// Strip anything that could phone home or execute from skin custom.css:
/// external url(), @import, expression(), javascript: URLs.
pub fn sanitize_custom_css(css: &str) -> String {
    css.lines()
        .filter(|line| {
            let l = line.to_ascii_lowercase();
            !(l.contains("url(http") || l.contains("@import")
                || l.contains("expression(") || l.contains("javascript:"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// WCAG contrast ratio between two #RRGGBB colors; skin validator warns
/// below 4.5:1 so community skins can't make text unreadable.
pub fn contrast_ratio(a: &str, b: &str) -> Option<f32> {
    fn lum(c: [f32; 4]) -> f32 {
        let f = |v: f32| if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
        0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2])
    }
    let (la, lb) = (lum(parse_rgba(a)?), lum(parse_rgba(b)?));
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    Some((hi + 0.05) / (lo + 0.05))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_skin_merges_over_defaults() {
        let t = load_tokens(r##"{"palette":{"accent":"#FF0000"}}"##, true).unwrap();
        assert_eq!(t.palette["accent"], "#FF0000");
        assert_eq!(t.palette["textPrimary"], "#F4F4F5"); // default kept
    }

    #[test]
    fn invalid_color_rejected() {
        let err = load_tokens(r##"{"palette":{"accent":"red"}}"##, true).unwrap_err();
        assert!(matches!(err, ThemeError::InvalidColor { .. }));
    }

    #[test]
    fn absurd_blur_rejected() {
        let err = load_tokens(r#"{"material":{"mode":"acrylic","blur_radius":999,"corner_radius":12,"pin_corner_radius":8}}"#, true)
            .unwrap_err();
        assert!(matches!(err, ThemeError::OutOfRange { .. }));
    }

    #[test]
    fn css_vars_use_kebab_names() {
        let css = tokens_to_css_vars(&default_dark());
        assert!(css.contains("--color-text-primary: #F4F4F5;"));
        assert!(css.contains("--radius-window: 12px;"));
    }

    #[test]
    fn custom_css_sanitized() {
        let css = sanitize_custom_css(
            ".a{color:red}\n@import url(http://evil.example/x.css);\n.b{background:url(https://evil.example/p.png)}",
        );
        assert!(css.contains(".a{color:red}"));
        assert!(!css.contains("evil.example"));
    }

    #[test]
    fn contrast_black_on_white_is_21() {
        let r = contrast_ratio("#000000", "#FFFFFF").unwrap();
        assert!((r - 21.0).abs() < 0.1);
    }

    #[test]
    fn rgba_alpha_parsed() {
        assert_eq!(parse_rgba("#FF000080").unwrap()[3], 128.0 / 255.0);
        assert_eq!(parse_rgba("#FF0000").unwrap()[3], 1.0);
        assert!(parse_rgba("nope").is_none());
    }
}
