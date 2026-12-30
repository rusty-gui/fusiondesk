//! Windows FFmpeg execution. Only trusted process configuration chooses the binary.
use fusion_core::platform::WorkerGuard;
use serde_json::{json, Value};
use std::os::windows::process::CommandExt;
use std::{
    io::Write,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

pub struct Session {
    child: Child,
    partial: PathBuf,
    output: PathBuf,
}

impl Session {
    fn finish(mut self) -> Result<Value, String> {
        if let Some(mut input) = self.child.stdin.take() {
            let _ = input.write_all(b"q\n");
        }
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            if let Some(status) = self.child.try_wait().map_err(|e| e.to_string())? {
                if !status.success() || self.partial.metadata().map_or(true, |m| m.len() == 0) {
                    return Err(format!(
                        "Recording failed ({status}). Inspect {}",
                        self.partial.display()
                    ));
                }
                std::fs::rename(&self.partial, &self.output).map_err(|e| e.to_string())?;
                return Ok(json!({"recording":false,"path":self.output}));
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                return Err(format!(
                    "Encoder timeout. Partial output: {}",
                    self.partial.display()
                ));
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    }
}

fn encoder(format: &str) -> Result<Vec<&'static str>, String> {
    Ok(match format {
        "mp4"=>vec!["-vf","pad=ceil(iw/2)*2:ceil(ih/2)*2","-c:v","libx264","-preset","veryfast","-threads","4","-pix_fmt","yuv420p","-g","60","-movflags","+frag_keyframe+empty_moov"],
        "webp"=>vec!["-vf","fps=12","-c:v","libwebp_anim","-loop","0","-quality","80"],
        "gif"=>vec!["-vf","fps=12,scale=min(1280\\,iw):-1:flags=lanczos,split[a][b];[a]palettegen=stats_mode=single[p];[b][p]paletteuse=new=1:dither=bayer","-loop","0"],
        _=>return Err("Expected mp4, gif or webp".into())
    })
}

fn region_args(rect: Option<fusion_capture::Rect>) -> Vec<String> {
    match rect {
        None => Vec::new(),
        Some(r) => vec![
            "-offset_x".into(),
            r.x.to_string(),
            "-offset_y".into(),
            r.y.to_string(),
            "-video_size".into(),
            format!("{}x{}", r.width, r.height),
        ],
    }
}
#[test]
fn region_handles_negative_coordinates() {
    assert_eq!(
        region_args(Some(fusion_capture::Rect::new(-420, 27, 351, 201))),
        [
            "-offset_x",
            "-420",
            "-offset_y",
            "27",
            "-video_size",
            "351x201"
        ]
    );
    assert!(region_args(None).is_empty());
}
pub fn toggle(
    slot: &mut Option<Session>,
    format: &str,
    guard: &WorkerGuard,
    region: Option<fusion_capture::Rect>,
) -> Result<Value, String> {
    if let Some(active) = slot.take() {
        return active.finish();
    }
    let args = encoder(format)?;
    let binary = PathBuf::from(
        std::env::var_os("FUSIONDESK_FFMPEG")
            .ok_or("Set FUSIONDESK_FFMPEG to the absolute path of ffmpeg.exe")?,
    );
    if !binary.is_absolute() || !binary.is_file() {
        return Err("FFmpeg path is unavailable".into());
    }
    if let Ok(expected) = std::env::var("FUSIONDESK_FFMPEG_SHA256") {
        fusion_media::record::verify_binary(&binary, &expected)?;
    }
    let dir = PathBuf::from(std::env::var_os("USERPROFILE").ok_or("No user profile")?)
        .join("Videos")
        .join("FusionDesk");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_millis();
    let output = dir.join(format!("FusionDesk-{stamp}.{format}"));
    let partial = dir.join(format!("FusionDesk-{stamp}.partial.{format}"));
    let mut child = Command::new(binary)
        .creation_flags(0x08000000)
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-n",
            "-f",
            "gdigrab",
            "-framerate",
            "30",
            "-draw_mouse",
            "1",
        ])
        .args(region_args(region))
        .args(["-i", "desktop", "-an"])
        .args(args)
        .arg(&partial)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    if let Err(e) = guard.adopt(&child) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(e.to_string());
    }
    std::thread::sleep(Duration::from_millis(450));
    if let Ok(Some(status)) = child.try_wait() {
        return Err(format!("Encoder could not start: {status}"));
    }
    let response = json!({"recording":true,"path":output,"audio":false});
    *slot = Some(Session {
        child,
        partial,
        output,
    });
    Ok(response)
}

pub fn stop(slot: &mut Option<Session>) -> Result<(), String> {
    if let Some(active) = slot.take() {
        active.finish()?;
    }
    Ok(())
}

pub fn poll(slot: &mut Option<Session>) {
    if slot
        .as_mut()
        .is_some_and(|s| matches!(s.child.try_wait(), Ok(Some(_))))
    {
        if let Err(e) = stop(slot) {
            eprintln!("{e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn allowed_formats() {
        assert!(encoder("other").is_err());
        assert!(encoder("mp4")
            .unwrap()
            .contains(&"+frag_keyframe+empty_moov"));
    }

    #[test]
    #[ignore = "requires FUSIONDESK_FFMPEG"]
    fn synthetic_encodes() {
        let exe = std::env::var("FUSIONDESK_FFMPEG").unwrap();
        for format in ["mp4", "gif", "webp"] {
            let dest = std::env::temp_dir()
                .join(format!("fusiondesk-test-{}.{format}", std::process::id()));
            let result = Command::new(&exe)
                .args([
                    "-v",
                    "error",
                    "-n",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc2=size=320x180:rate=30:duration=1",
                ])
                .args(encoder(format).unwrap())
                .arg(&dest)
                .status()
                .unwrap();
            assert!(result.success());
            assert!(dest.metadata().unwrap().len() > 1000);
            if format != "webp" {
                assert!(Command::new(&exe)
                    .args(["-v", "error", "-i"])
                    .arg(&dest)
                    .args(["-f", "null", "-"])
                    .status()
                    .unwrap()
                    .success());
            } else {
                assert!(std::fs::read(&dest)
                    .unwrap()
                    .windows(4)
                    .any(|w| w == b"ANIM"));
            }
            std::fs::remove_file(dest).unwrap();
        }
    }
}
