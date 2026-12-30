//! .fskin theme engine.
//!
//! One `tokens.json` is the single source of truth for both render stacks:
//! the native capture overlay consumes it as pre-parsed RGBA values, the
//! WebView UI consumes it as CSS custom properties. Skins contain no
//! JavaScript; custom CSS is sanitized (no external URLs / @import).

pub mod fskin;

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
                write!(
                    f,
                    "invalid color for {key}: {value:?} (want #RRGGBB or #RRGGBBAA)"
                )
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
        ("accent", "#3B82F6"),
        ("accentHover", "#2563EB"),
        ("bgWindow", "#18181BE6"),
        ("bgSurface", "#27272ACC"),
        ("bgElevated", "#3F3F46FF"),
        ("border", "#FFFFFF1F"),
        ("textPrimary", "#F4F4F5"),
        ("textSecondary", "#A1A1AA"),
        ("textMuted", "#71717A"),
        ("success", "#22C55E"),
        ("warning", "#F59E0B"),
        ("danger", "#EF4444"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    ThemeTokens {
        palette,
        ..Default::default()
    }
}

pub fn default_light() -> ThemeTokens {
    let mut t = default_dark();
    for (k, v) in [
        ("bgWindow", "#FFFFFFE6"),
        ("bgSurface", "#F4F4F5CC"),
        ("bgElevated", "#FFFFFFFF"),
        ("border", "#0000001F"),
        ("textPrimary", "#18181B"),
        ("textSecondary", "#52525B"),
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
    let mut merged = if dark {
        default_dark()
    } else {
        default_light()
    };
    for (k, v) in parsed.palette {
        merged.palette.insert(k, v);
    }
    merged.material = parsed.material;
    merged.capture = parsed.capture;
    merged.typography = parsed.typography;
    merged.motion = parsed.motion;
    validate(&merged)?;
    Ok(merged)
}

pub fn validate(t: &ThemeTokens) -> Result<(), ThemeError> {
    for (k, v) in &t.palette {
        if !is_safe_color(v) {
            return Err(ThemeError::InvalidColor {
                key: k.clone(),
                value: v.clone(),
            });
        }
    }
    for (k, v) in [
        ("capture.maskColor", &t.capture.mask_color),
        (
            "capture.selectionBorderColor",
            &t.capture.selection_border_color,
        ),
        ("capture.handleFill", &t.capture.handle_fill),
        ("capture.toolbarBg", &t.capture.toolbar_bg),
    ] {
        if !is_safe_color(v) {
            return Err(ThemeError::InvalidColor {
                key: k.into(),
                value: v.clone(),
            });
        }
    }
    if t.material.blur_radius > 64 {
        return Err(ThemeError::OutOfRange {
            field: "material.blurRadius",
            value: t.material.blur_radius as f64,
        });
    }
    if t.material.corner_radius > 32 || t.material.pin_corner_radius > 32 {
        return Err(ThemeError::OutOfRange {
            field: "material.cornerRadius",
            value: t.material.corner_radius as f64,
        });
    }
    if !(0.5..=8.0).contains(&t.capture.selection_border_width) {
        return Err(ThemeError::OutOfRange {
            field: "capture.selectionBorderWidth",
            value: t.capture.selection_border_width as f64,
        });
    }
    // Motion tokens: bounded so a skin cannot make the UI unusable
    // (multi-second animations, invisible press targets, NaN curves).
    let m = &t.motion;
    let bad = |field: &'static str, value: f64| ThemeError::OutOfRange { field, value };
    if m.spring.iter().any(|v| !v.is_finite())
        || !(0.0..=1.0).contains(&m.spring[0])
        || !(0.0..=1.0).contains(&m.spring[2])
        || !(-2.0..=3.0).contains(&m.spring[1])
        || !(-2.0..=3.0).contains(&m.spring[3])
    {
        return Err(bad("motion.spring", m.spring[1] as f64));
    }
    for (field, v, max) in [
        ("motion.microMs", m.micro_ms, 1000),
        ("motion.stateMs", m.state_ms, 2000),
        ("motion.pageMs", m.page_ms, 3000),
        ("motion.staggerMs", m.stagger_ms, 500),
        ("motion.glassBlurPx", m.glass_blur_px, 64),
    ] {
        if v > max {
            return Err(bad(field, v as f64));
        }
    }
    if !(0.8..=1.0).contains(&m.press_scale) {
        return Err(bad("motion.pressScale", m.press_scale as f64));
    }
    if !(0.0..=64.0).contains(&m.rise_px) {
        return Err(bad("motion.risePx", m.rise_px as f64));
    }
    if !(0.0..=4.0).contains(&m.glass_saturate) {
        return Err(bad("motion.glassSaturate", m.glass_saturate as f64));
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
    let byte = |i: usize| {
        u8::from_str_radix(&h[i..i + 2], 16)
            .ok()
            .map(|v| v as f32 / 255.0)
    };
    Some([
        byte(0)?,
        byte(2)?,
        byte(4)?,
        if h.len() == 8 { byte(6)? } else { 1.0 },
    ])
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
    s.chars()
        .filter(|c| !matches!(c, ';' | '{' | '}' | '<' | '>'))
        .collect()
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
    css.push_str(&format!(
        "  --radius-window: {}px;\n",
        t.material.corner_radius
    ));
    css.push_str(&format!(
        "  --radius-pin: {}px;\n",
        t.material.pin_corner_radius
    ));
    css.push_str(&format!(
        "  --font-sans: {};\n",
        sanitize_font(&t.typography.font_family)
    ));
    css.push_str(&format!(
        "  --font-size-base: {}px;\n",
        t.typography.base_font_size
    ));
    css.push_str(&format!("  --line-height: {};\n", t.typography.line_height));
    // Motion + Liquid-Glass tokens (v1.2). Pages animate transform /
    // opacity only, driven by these variables, so a skin retunes the
    // feel without touching page CSS.
    let m = &t.motion;
    css.push_str(&format!(
        "  --motion-spring: cubic-bezier({}, {}, {}, {});\n",
        m.spring[0], m.spring[1], m.spring[2], m.spring[3]
    ));
    css.push_str(&format!("  --motion-micro: {}ms;\n", m.micro_ms));
    css.push_str(&format!("  --motion-state: {}ms;\n", m.state_ms));
    css.push_str(&format!("  --motion-page: {}ms;\n", m.page_ms));
    css.push_str(&format!("  --motion-press-scale: {};\n", m.press_scale));
    css.push_str(&format!("  --motion-stagger: {}ms;\n", m.stagger_ms));
    css.push_str(&format!("  --motion-rise: {}px;\n", m.rise_px));
    css.push_str(&format!("  --glass-blur: {}px;\n", m.glass_blur_px));
    css.push_str(&format!("  --glass-saturate: {};\n", m.glass_saturate));
    css.push_str(&format!(
        "  --motion-reduced: {};\n",
        if m.reduced_motion { 1 } else { 0 }
    ));
    css.push_str("}\n");
    css
}

/// Strip anything that could phone home or execute from skin custom.css:
/// external url(), @import, expression(), javascript: URLs.
pub fn sanitize_custom_css(css: &str) -> String {
    css.lines()
        .filter(|line| {
            let l = line.to_ascii_lowercase();
            !(l.contains("url(http")
                || l.contains("@import")
                || l.contains("expression(")
                || l.contains("javascript:"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// WCAG contrast ratio between two #RRGGBB colors; skin validator warns
/// below 4.5:1 so community skins can't make text unreadable.
pub fn contrast_ratio(a: &str, b: &str) -> Option<f32> {
    fn lum(c: [f32; 4]) -> f32 {
        let f = |v: f32| {
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2])
    }
    let (la, lb) = (lum(parse_rgba(a)?), lum(parse_rgba(b)?));
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    Some((hi + 0.05) / (lo + 0.05))
}

/// Evaluate a CSS cubic-bezier easing at progress `x` (0..=1).
/// Newton iteration with bisection fallback, same math the WebView
/// applies to `--motion-spring`, so native toolbar/pin motion matches
/// the WebView pages frame for frame. Overshooting y (spring) is
/// preserved: the result may exceed 1.0 mid-flight.
pub fn cubic_bezier_y(curve: [f32; 4], x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    if x == 0.0 || x == 1.0 {
        return x;
    }
    let (x1, y1, x2, y2) = (curve[0], curve[1], curve[2], curve[3]);
    let bez = |t: f32, a: f32, b: f32| {
        let u = 1.0 - t;
        3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
    };
    let deriv = |t: f32, a: f32, b: f32| {
        let u = 1.0 - t;
        3.0 * u * u * a + 6.0 * u * t * (b - a) + 3.0 * t * t * (1.0 - b)
    };
    let mut t = x;
    for _ in 0..8 {
        let err = bez(t, x1, x2) - x;
        if err.abs() < 1e-6 {
            break;
        }
        let d = deriv(t, x1, x2);
        if d.abs() < 1e-6 {
            break;
        }
        t = (t - err / d).clamp(0.0, 1.0);
    }
    // Bisection polish if Newton stalled (flat derivative regions).
    if (bez(t, x1, x2) - x).abs() > 1e-4 {
        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        for _ in 0..24 {
            t = (lo + hi) / 2.0;
            if bez(t, x1, x2) < x {
                lo = t;
            } else {
                hi = t;
            }
        }
    }
    bez(t, y1, y2)
}

/// Pre-converted render values for the native capture overlay.
///
/// `ThemeTokens` stores colors as hex strings (the skin file format); parsing
/// them on every frame would waste the overlay's frame budget, so the overlay
/// converts once into `[f32; 4]` RGBA + plain numbers and only reconverts when
/// the theme actually changes. `version` increases on every [`Self::update`]
/// so renderers can cheaply detect "theme changed since I last drew", and
/// `needs_redraw` is the one-shot flag they clear with [`Self::mark_clean`]
/// after repainting.
#[derive(Debug, Clone, PartialEq)]
pub struct ThemeRenderCache {
    pub accent: [f32; 4],
    pub accent_hover: [f32; 4],
    pub bg_window: [f32; 4],
    pub bg_surface: [f32; 4],
    pub bg_elevated: [f32; 4],
    pub border: [f32; 4],
    pub text_primary: [f32; 4],
    pub text_secondary: [f32; 4],
    pub text_muted: [f32; 4],
    pub success: [f32; 4],
    pub warning: [f32; 4],
    pub danger: [f32; 4],
    /// Capture overlay: dimming mask outside the selection.
    pub mask: [f32; 4],
    pub selection_border: [f32; 4],
    pub handle: [f32; 4],
    pub toolbar_bg: [f32; 4],
    pub corner_radius: f32,
    pub pin_corner_radius: f32,
    pub blur_radius: f32,
    pub selection_border_width: f32,
    pub base_font_size: f32,
    pub line_height: f32,
    /// Motion tokens pre-converted for the native overlay/pin painter.
    pub motion: fusion_proto::MotionSpec,
    /// Monotonic theme generation; starts at the value passed to
    /// [`Self::from_tokens`] and increments on every update.
    pub version: u64,
    needs_redraw: bool,
}

/// Fallback used when a palette key is missing or unparseable: opaque magenta
/// is impossible to miss in a screenshot, unlike a silently-black overlay.
const FALLBACK_RGBA: [f32; 4] = [1.0, 0.0, 1.0, 1.0];

fn palette_rgba(t: &ThemeTokens, key: &str) -> [f32; 4] {
    t.palette
        .get(key)
        .and_then(|v| parse_rgba(v))
        .unwrap_or(FALLBACK_RGBA)
}

fn capture_rgba(value: &str) -> [f32; 4] {
    parse_rgba(value).unwrap_or(FALLBACK_RGBA)
}

impl ThemeRenderCache {
    /// Convert tokens once. The fresh cache starts dirty (`needs_redraw`)
    /// because nothing has been drawn with it yet.
    pub fn from_tokens(t: &ThemeTokens, version: u64) -> Self {
        Self {
            accent: palette_rgba(t, "accent"),
            accent_hover: palette_rgba(t, "accentHover"),
            bg_window: palette_rgba(t, "bgWindow"),
            bg_surface: palette_rgba(t, "bgSurface"),
            bg_elevated: palette_rgba(t, "bgElevated"),
            border: palette_rgba(t, "border"),
            text_primary: palette_rgba(t, "textPrimary"),
            text_secondary: palette_rgba(t, "textSecondary"),
            text_muted: palette_rgba(t, "textMuted"),
            success: palette_rgba(t, "success"),
            warning: palette_rgba(t, "warning"),
            danger: palette_rgba(t, "danger"),
            mask: capture_rgba(&t.capture.mask_color),
            selection_border: capture_rgba(&t.capture.selection_border_color),
            handle: capture_rgba(&t.capture.handle_fill),
            toolbar_bg: capture_rgba(&t.capture.toolbar_bg),
            corner_radius: t.material.corner_radius as f32,
            pin_corner_radius: t.material.pin_corner_radius as f32,
            blur_radius: t.material.blur_radius as f32,
            selection_border_width: t.capture.selection_border_width,
            base_font_size: t.typography.base_font_size as f32,
            line_height: t.typography.line_height,
            motion: t.motion.clone(),
            version,
            needs_redraw: true,
        }
    }

    /// Reconvert from new tokens (skin switch / system dark-mode flip).
    /// Bumps `version` and marks dirty so every renderer repaints once.
    pub fn update(&mut self, t: &ThemeTokens) {
        let next_version = self.version.wrapping_add(1);
        *self = Self::from_tokens(t, next_version);
    }

    pub fn needs_redraw(&self) -> bool {
        self.needs_redraw
    }

    /// Call after repainting with the current values.
    pub fn mark_clean(&mut self) {
        self.needs_redraw = false;
    }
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
    fn motion_tokens_merge_validate_and_css() {
        let t = load_tokens(
            r#"{"motion":{"micro_ms":90,"press_scale":0.94,"reduced_motion":true}}"#,
            true,
        )
        .unwrap();
        assert_eq!(t.motion.micro_ms, 90);
        assert_eq!(t.motion.state_ms, 250); // default kept
        assert!(t.motion.reduced_motion);
        let css = tokens_to_css_vars(&t);
        assert!(css.contains("--motion-spring: cubic-bezier(0.34, 1.56, 0.64, 1);"), "{css}");
        assert!(css.contains("--motion-micro: 90ms;"));
        assert!(css.contains("--motion-press-scale: 0.94;"));
        assert!(css.contains("--glass-blur: 24px;"));
        assert!(css.contains("--glass-saturate: 1.8;"));
        assert!(css.contains("--motion-reduced: 1;"));
        // Absurd motion values are rejected, not clamped silently.
        for json in [
            r#"{"motion":{"page_ms":99999}}"#,
            r#"{"motion":{"press_scale":0.5}}"#,
            r#"{"motion":{"spring":[2.0,1.56,0.64,1.0]}}"#,
            r#"{"motion":{"glass_saturate":9.0}}"#,
        ] {
            assert!(
                matches!(load_tokens(json, true), Err(ThemeError::OutOfRange { .. })),
                "{json}"
            );
        }
    }

    #[test]
    fn spring_bezier_overshoots_and_lands() {
        let spring = [0.34, 1.56, 0.64, 1.0];
        assert_eq!(cubic_bezier_y(spring, 0.0), 0.0);
        assert_eq!(cubic_bezier_y(spring, 1.0), 1.0);
        // Mid-flight overshoot is the whole point of the spring curve.
        let peak = (0..=100)
            .map(|i| cubic_bezier_y(spring, i as f32 / 100.0))
            .fold(0.0f32, f32::max);
        assert!(peak > 1.05 && peak < 1.2, "peak {peak}");
        // Linear curve stays linear.
        assert!((cubic_bezier_y([0.0, 0.0, 1.0, 1.0], 0.37) - 0.37).abs() < 0.01);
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

    #[test]
    fn render_cache_preconverts_tokens() {
        let cache = ThemeRenderCache::from_tokens(&default_dark(), 7);
        // accent #3B82F6, mask #00000080, selection border #3B82F6,
        // handle #FFFFFF, toolbar #18181BE8, textPrimary #F4F4F5.
        assert_eq!(cache.accent, parse_rgba("#3B82F6").unwrap());
        assert_eq!(cache.mask, [0.0, 0.0, 0.0, 128.0 / 255.0]);
        assert_eq!(cache.selection_border, cache.accent);
        assert_eq!(cache.handle, [1.0, 1.0, 1.0, 1.0]);
        assert_eq!(cache.toolbar_bg[3], 232.0 / 255.0);
        assert_eq!(cache.text_primary, parse_rgba("#F4F4F5").unwrap());
        assert_eq!(cache.corner_radius, 12.0);
        assert_eq!(cache.pin_corner_radius, 8.0);
        assert_eq!(cache.blur_radius, 24.0);
        assert_eq!(cache.selection_border_width, 2.0);
        assert_eq!(cache.base_font_size, 14.0);
        assert_eq!(cache.version, 7);
        assert!(cache.needs_redraw()); // fresh cache has never been drawn
    }

    #[test]
    fn render_cache_update_bumps_version_and_dirties() {
        let mut cache = ThemeRenderCache::from_tokens(&default_dark(), 1);
        cache.mark_clean();
        assert!(!cache.needs_redraw());
        cache.update(&default_light());
        assert_eq!(cache.version, 2);
        assert!(cache.needs_redraw());
        assert_eq!(cache.text_primary, parse_rgba("#18181B").unwrap());
        cache.mark_clean();
        assert!(!cache.needs_redraw());
        assert_eq!(cache.version, 2); // mark_clean does not bump
    }

    #[test]
    fn render_cache_missing_palette_key_falls_back() {
        let tokens = ThemeTokens::default(); // empty palette, default capture
        let cache = ThemeRenderCache::from_tokens(&tokens, 0);
        assert_eq!(cache.accent, FALLBACK_RGBA);
        assert_eq!(cache.text_primary, FALLBACK_RGBA);
        // Capture colors come from CaptureStyle defaults, not the palette.
        assert_eq!(cache.mask, [0.0, 0.0, 0.0, 128.0 / 255.0]);
    }
}
