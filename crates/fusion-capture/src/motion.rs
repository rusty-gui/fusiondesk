//! Native Apple-style motion (pure logic, no GUI dependency).
//!
//! The Windows overlay/pin painter drives these helpers from a 16 ms
//! `WM_TIMER` that exists only while an animation runs; the frozen
//! capture path itself never waits on animation. Curves/durations
//! mirror the skin motion tokens (fusion-proto `MotionSpec`).

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MotionMode {
    #[default]
    Full,
    Reduced,
    Off,
}

impl MotionMode {
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "full" => Some(Self::Full),
            "reduced" => Some(Self::Reduced),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Reduced => "reduced",
            Self::Off => "off",
        }
    }
    pub fn scale_ms(self, ms: u32) -> u32 {
        match self {
            Self::Full => ms,
            Self::Reduced => ms.min(80),
            Self::Off => 0,
        }
    }
}

pub const SPRING: [f32; 4] = [0.34, 1.56, 0.64, 1.0];
pub const MICRO_MS: u32 = 120;
pub const STATE_MS: u32 = 250;

/// CSS cubic-bezier easing at progress `x`; overshooting y preserved.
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
        if err.abs() < 1e-6 || deriv(t, x1, x2).abs() < 1e-6 {
            break;
        }
        t = (t - err / deriv(t, x1, x2)).clamp(0.0, 1.0);
    }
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

/// One timed animation; duration already scaled by the motion mode,
/// so `Off` (0 ms) is instantly done and needs no timer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Anim {
    pub start_ms: u64,
    pub duration_ms: u32,
}

impl Anim {
    pub fn new(start_ms: u64, duration_ms: u32, mode: MotionMode) -> Self {
        Self {
            start_ms,
            duration_ms: mode.scale_ms(duration_ms),
        }
    }
    pub fn done() -> Self {
        Self {
            start_ms: 0,
            duration_ms: 0,
        }
    }
    pub fn raw_progress(&self, now_ms: u64) -> f32 {
        if self.duration_ms == 0 {
            return 1.0;
        }
        ((now_ms.saturating_sub(self.start_ms)) as f32 / self.duration_ms as f32)
            .clamp(0.0, 1.0)
    }
    /// Spring-eased progress; may overshoot past 1.0 mid-flight,
    /// exactly 1.0 once finished.
    pub fn progress(&self, now_ms: u64) -> f32 {
        let raw = self.raw_progress(now_ms);
        if raw >= 1.0 {
            1.0
        } else {
            cubic_bezier_y(SPRING, raw)
        }
    }
    pub fn is_running(&self, now_ms: u64) -> bool {
        self.duration_ms > 0 && now_ms < self.start_ms + self.duration_ms as u64
    }
    pub fn is_done(&self, now_ms: u64) -> bool {
        !self.is_running(now_ms)
    }
}

/// Toolbar entrance: (alpha 0..=1, y offset px). Rises 8 px with a
/// slight spring overshoot past the resting spot.
pub fn toolbar_entrance(anim: &Anim, now_ms: u64) -> (f32, f32) {
    let p = anim.progress(now_ms);
    (p.clamp(0.0, 1.0), (8.0 * (1.0 - p)).clamp(-2.0, 8.0))
}

/// Hover highlight blend 0..=1 (entering fades in, leaving fades out).
pub fn hover_blend(anim: &Anim, now_ms: u64, entering: bool) -> f32 {
    let p = anim.progress(now_ms).clamp(0.0, 1.0);
    if entering {
        p
    } else {
        1.0 - p
    }
}

/// Pin entrance: (alpha, scale). Full mode scales 0.96 -> 1 with
/// overshoot; reduced/off never scale the user's image.
pub fn pin_entrance(anim: &Anim, now_ms: u64, mode: MotionMode) -> (f32, f32) {
    let p = anim.progress(now_ms);
    let scale = match mode {
        MotionMode::Full => (0.96 + 0.04 * p).clamp(0.96, 1.01),
        _ => 1.0,
    };
    (p.clamp(0.0, 1.0), scale)
}

/// COLORREF (0x00BBGGRR) channel-wise interpolation.
pub fn lerp_color(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |shift: u32| {
        let (ca, cb) = (((a >> shift) & 0xff) as f32, ((b >> shift) & 0xff) as f32);
        (ca + (cb - ca) * t).round() as u32
    };
    ch(0) | (ch(8) << 8) | (ch(16) << 16)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_parse_and_scale() {
        assert_eq!(MotionMode::from_str("reduced"), Some(MotionMode::Reduced));
        assert_eq!(MotionMode::from_str("wild"), None);
        assert_eq!(MotionMode::Full.scale_ms(250), 250);
        assert_eq!(MotionMode::Reduced.scale_ms(250), 80);
        assert_eq!(MotionMode::Off.scale_ms(250), 0);
    }

    #[test]
    fn spring_endpoints_and_overshoot() {
        assert_eq!(cubic_bezier_y(SPRING, 0.0), 0.0);
        assert_eq!(cubic_bezier_y(SPRING, 1.0), 1.0);
        let peak = (0..=100)
            .map(|i| cubic_bezier_y(SPRING, i as f32 / 100.0))
            .fold(0.0f32, f32::max);
        assert!(peak > 1.05 && peak < 1.2, "peak {peak}");
    }

    #[test]
    fn anim_lifecycle_and_off_is_instant() {
        let a = Anim::new(1000, STATE_MS, MotionMode::Full);
        assert_eq!(a.raw_progress(1000), 0.0);
        assert!(a.is_running(1100));
        assert_eq!(a.progress(1250), 1.0);
        assert!(a.is_done(1250));
        let off = Anim::new(1000, STATE_MS, MotionMode::Off);
        assert_eq!(off.progress(1000), 1.0);
        assert!(!off.is_running(1000));
    }

    #[test]
    fn toolbar_rise_and_hover_blend() {
        let a = Anim::new(0, STATE_MS, MotionMode::Full);
        assert_eq!(toolbar_entrance(&a, 0), (0.0, 8.0));
        assert_eq!(toolbar_entrance(&a, STATE_MS as u64), (1.0, 0.0));
        let (alpha, y) = toolbar_entrance(&a, 125);
        assert!(alpha > 0.5 && y < 4.0, "{alpha} {y}");
        assert_eq!(hover_blend(&a, 0, true), 0.0);
        assert_eq!(hover_blend(&a, STATE_MS as u64, true), 1.0);
        assert_eq!(hover_blend(&a, STATE_MS as u64, false), 0.0);
    }

    #[test]
    fn pin_entrance_scales_only_in_full() {
        let a = Anim::new(0, STATE_MS, MotionMode::Full);
        let (alpha, scale) = pin_entrance(&a, 0, MotionMode::Full);
        assert_eq!((alpha, scale), (0.0, 0.96));
        assert_eq!(pin_entrance(&a, 250, MotionMode::Full), (1.0, 1.0));
        let r = Anim::new(0, STATE_MS, MotionMode::Reduced);
        assert_eq!(pin_entrance(&r, 0, MotionMode::Reduced).1, 1.0);
    }

    #[test]
    fn lerp_color_channels() {
        assert_eq!(lerp_color(0x000000, 0xFFFFFF, 0.0), 0x000000);
        assert_eq!(lerp_color(0x000000, 0xFFFFFF, 1.0), 0xFFFFFF);
        assert_eq!(lerp_color(0x0000FF, 0xFF0000, 0.5), 0x800080);
        assert_eq!(lerp_color(0x000000, 0xFFFFFF, 2.0), 0xFFFFFF);
    }
}
