//! TTS wiring (translate.tts): Windows SAPI via System.Speech
//! (PowerShell bridge, zero extra deps) or edge-tts when installed.
//! Text is passed via stdin/environment, never interpolated into a
//! command line, so quotes in the text cannot break out.

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TtsProvider {
    /// Windows SAPI (System.Speech), offline, built into Windows.
    Sapi,
    /// edge-tts CLI (pip install edge-tts), online neural voices.
    EdgeTts,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TtsConfig {
    pub provider: TtsProvider,
    /// Voice name; empty = provider default. Edge: e.g. zh-CN-XiaoxiaoNeural.
    pub voice: String,
    /// -10..=10 (SAPI rate scale); edge maps to a percent.
    pub rate: i32,
}
impl Default for TtsConfig {
    fn default() -> Self {
        Self { provider: TtsProvider::Sapi, voice: String::new(), rate: 0 }
    }
}

/// Maximum characters per utterance. Longer text is rejected
/// explicitly (never silently truncated): a runaway caller must not
/// queue minutes of speech or an unbounded env/stdin payload.
pub const MAX_TTS_CHARS: usize = 2000;

/// Speak text (blocking until done; callers run it on a worker thread
/// or in the plugin worker so the UI never stalls).
pub fn speak(text: &str, cfg: &TtsConfig) -> Result<(), String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("TTS: empty text".into());
    }
    let chars = text.chars().count();
    if chars > MAX_TTS_CHARS {
        return Err(format!(
            "TTS: text too long ({chars} chars, limit {MAX_TTS_CHARS})"
        ));
    }
    match cfg.provider {
        TtsProvider::Sapi => speak_sapi(text, cfg),
        TtsProvider::EdgeTts => speak_edge(text, cfg),
    }
}

fn speak_sapi(text: &str, cfg: &TtsConfig) -> Result<(), String> {
    #[cfg(not(windows))]
    {
        let _ = (text, cfg);
        return Err("SAPI TTS is Windows-only; use edge-tts on this platform".into());
    }
    #[cfg(windows)]
    {
        // Script is fixed; text/voice/rate arrive via environment.
        let script = "Add-Type -AssemblyName System.Speech; \
            $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
            if ($env:FUSION_TTS_VOICE) { try { $s.SelectVoice($env:FUSION_TTS_VOICE) } catch {} } \
            $s.Rate = [int]$env:FUSION_TTS_RATE; \
            $s.Speak($env:FUSION_TTS_TEXT)";
        use std::os::windows::process::CommandExt;
        let status = Command::new("powershell")
            .creation_flags(0x08000000)
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .env("FUSION_TTS_TEXT", text)
            .env("FUSION_TTS_VOICE", &cfg.voice)
            .env("FUSION_TTS_RATE", cfg.rate.clamp(-10, 10).to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .status()
            .map_err(|e| format!("SAPI spawn: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("SAPI exited with {status}"))
        }
    }
}

fn speak_edge(text: &str, cfg: &TtsConfig) -> Result<(), String> {
    // edge-tts writes audio to a file/stdout; play via a temp file and
    // the OS default player path is platform-specific, so we generate
    // to a temp mp3 and hand it to the caller-visible path on failure.
    let dir = std::env::temp_dir();
    let mp3 = dir.join(format!("fusiondesk-tts-{}.mp3", std::process::id()));
    let voice = if cfg.voice.is_empty() { "zh-CN-XiaoxiaoNeural" } else { &cfg.voice };
    let rate_pct = cfg.rate.clamp(-10, 10) * 5;
    let rate_arg = format!("{rate_pct:+}%");
    let mut child = Command::new("edge-tts")
        .args(["--voice", voice, "--rate", &rate_arg, "--file", "-", "--write-media"])
        .arg(&mp3)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("edge-tts spawn (pip install edge-tts): {e}"))?;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(text.as_bytes())
        .map_err(|e| format!("edge-tts stdin: {e}"))?;
    let out = child.wait_with_output().map_err(|e| format!("edge-tts wait: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "edge-tts failed: {}",
            String::from_utf8_lossy(&out.stderr).chars().take(200).collect::<String>()
        ));
    }
    play_audio_file(&mp3)
}

fn play_audio_file(path: &std::path::Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        let script = "Add-Type -AssemblyName presentationCore; \
            $p = New-Object System.Windows.Media.MediaPlayer; \
            $p.Open([Uri]$env:FUSION_TTS_FILE); $p.Play(); \
            Start-Sleep -Milliseconds 300; \
            while ($p.Position -lt $p.NaturalDuration.TimeSpan) { Start-Sleep -Milliseconds 200 }";
        let status = Command::new("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .env("FUSION_TTS_FILE", path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|e| format!("audio play spawn: {e}"))?;
        let _ = std::fs::remove_file(path);
        if status.success() { Ok(()) } else { Err(format!("audio player exited {status}")) }
    }
    #[cfg(not(windows))]
    {
        for player in ["mpv", "ffplay", "afplay"] {
            if let Ok(status) = Command::new(player)
                .arg(path)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
            {
                let _ = std::fs::remove_file(path);
                if status.success() {
                    return Ok(());
                }
            }
        }
        Err(format!(
            "no audio player found (mpv/ffplay/afplay); audio kept at {}",
            path.display()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_text_rejected() {
        assert!(speak("  ", &TtsConfig::default()).is_err());
    }

    #[test]
    fn overlong_text_rejected_before_provider() {
        // Counted in chars, not bytes (CJK text included).
        let text = "字".repeat(MAX_TTS_CHARS + 1);
        let err = speak(&text, &TtsConfig::default()).unwrap_err();
        assert!(err.contains("too long"), "{err}");
        assert!(err.contains("2000"), "{err}");
        // Exactly at the limit passes the length gate (and then fails
        // only on platform/provider grounds off Windows).
        #[cfg(not(windows))]
        {
            let text = "字".repeat(MAX_TTS_CHARS);
            let err = speak(&text, &TtsConfig::default()).unwrap_err();
            assert!(err.contains("Windows-only"), "{err}");
        }
    }

    #[test]
    fn sapi_off_windows_is_explicit() {
        #[cfg(not(windows))]
        assert!(speak("hello", &TtsConfig::default()).unwrap_err().contains("Windows-only"));
    }
}
