use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{MoshyError, Result};
use crate::process::run_command_capture;
use crate::project::TargetFormat;

/// Probed metadata for a media file via `ffprobe`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaMetadata {
    pub width: u32,
    pub height: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub duration_secs: f64,
    pub nb_frames: u64,
    pub codec_name: String,
    pub pix_fmt: Option<String>,
    pub has_audio: bool,
}

impl MediaMetadata {
    pub fn fps(&self) -> f64 {
        if self.fps_den == 0 {
            0.0
        } else {
            self.fps_num as f64 / self.fps_den as f64
        }
    }
}

/// Preview proxy resolution quality presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PreviewQuality {
    Div8,
    Div4,
    #[default]
    Div2,
    Lossless,
}

impl PreviewQuality {
    pub fn divisor(self) -> u32 {
        match self {
            Self::Div8 => 8,
            Self::Div4 => 4,
            Self::Div2 => 2,
            Self::Lossless => 1,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Div8 => "8x",
            Self::Div4 => "4x",
            Self::Div2 => "2x",
            Self::Lossless => "Без потери",
        }
    }

    pub fn from_index(idx: usize) -> Self {
        match idx {
            0 => Self::Div8,
            1 => Self::Div4,
            2 => Self::Div2,
            _ => Self::Lossless,
        }
    }

    pub fn to_index(self) -> usize {
        match self {
            Self::Div8 => 0,
            Self::Div4 => 1,
            Self::Div2 => 2,
            Self::Lossless => 3,
        }
    }
}

/// Computes 16-pixel macroblock-aligned proxy dimensions for a given `PreviewQuality` (min 64x64).
pub fn proxy_dimensions_for_quality(target: &TargetFormat, quality: PreviewQuality) -> (u32, u32) {
    let div = quality.divisor().max(1);
    let raw_w = (target.width / div).max(64);
    let raw_h = (target.height / div).max(64);
    let w = raw_w.div_ceil(16) * 16;
    let h = raw_h.div_ceil(16) * 16;
    (w.max(64), h.max(64))
}

/// Computes 16-pixel macroblock-aligned proxy dimensions (<=540p) for MPEG-4 Part 2,
/// eliminating any stride or chroma-plane alignment shear in FFmpeg and `yuvutils-rs`.
pub fn proxy_dimensions(target: &TargetFormat) -> (u32, u32) {
    let target_h = target.height.min(540);
    let h = target_h.div_ceil(16) * 16;
    let raw_w = ((target.width as u64 * h as u64) / target.height.max(1) as u64) as u32;
    let w = raw_w.div_ceil(16) * 16;
    (w.max(16), h.max(16))
}

/// Transcoding profile for intermediate datamosh-ready AVI files (MPEG-4 Part 2, no B-frames).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscodeProfile {
    /// Fast <=540p macroblock-aligned proxy for interactive timeline scrubbing and preview.
    Proxy540p {
        width: u32,
        height: u32,
        gop_size: u32,
        qscale: u8,
    },
    /// Full-resolution AVI matching the project's target format for final export.
    FullResAvi {
        width: u32,
        height: u32,
        fps_num: u32,
        fps_den: u32,
        gop_size: u32,
        qscale: u8,
    },
}

impl Default for TranscodeProfile {
    fn default() -> Self {
        Self::Proxy540p {
            width: 960,
            height: 544,
            gop_size: 999_999,
            qscale: 4,
        }
    }
}

/// Parses an FFmpeg rational frame rate string like `"30000/1001"` or `"30"`.
pub fn parse_rational_fps(raw: &str) -> Option<(u32, u32)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((num_s, den_s)) = trimmed.split_once('/') {
        let num: u32 = num_s.trim().parse().ok()?;
        let den: u32 = den_s.trim().parse().ok()?;
        if num == 0 || den == 0 {
            return None;
        }
        Some((num, den))
    } else {
        let num: u32 = trimmed.parse().ok()?;
        if num == 0 {
            None
        } else {
            Some((num, 1))
        }
    }
}

/// Parses `ffprobe -print_format json -show_format -show_streams` output into `MediaMetadata`.
pub fn parse_ffprobe_json(json_str: &str) -> Result<MediaMetadata> {
    let root: Value = serde_json::from_str(json_str)?;
    let streams = root
        .get("streams")
        .and_then(Value::as_array)
        .ok_or_else(|| MoshyError::InvalidMedia("Missing 'streams' array in ffprobe output".into()))?;

    let video_stream = streams
        .iter()
        .find(|s| s.get("codec_type").and_then(Value::as_str) == Some("video"))
        .ok_or_else(|| MoshyError::InvalidMedia("No video stream found".into()))?;

    let has_audio = streams
        .iter()
        .any(|s| s.get("codec_type").and_then(Value::as_str) == Some("audio"));

    let width = video_stream
        .get("width")
        .and_then(Value::as_u64)
        .ok_or_else(|| MoshyError::InvalidMedia("Missing video width".into()))? as u32;
    let height = video_stream
        .get("height")
        .and_then(Value::as_u64)
        .ok_or_else(|| MoshyError::InvalidMedia("Missing video height".into()))? as u32;

    if width == 0 || height == 0 {
        return Err(MoshyError::InvalidDimensions { width, height });
    }

    let codec_name = video_stream
        .get("codec_name")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();

    let pix_fmt = video_stream
        .get("pix_fmt")
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let (fps_num, fps_den) = video_stream
        .get("avg_frame_rate")
        .and_then(Value::as_str)
        .and_then(parse_rational_fps)
        .or_else(|| {
            video_stream
                .get("r_frame_rate")
                .and_then(Value::as_str)
                .and_then(parse_rational_fps)
        })
        .unwrap_or((30, 1));

    let duration_secs = video_stream
        .get("duration")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| {
            root.get("format")
                .and_then(|f| f.get("duration"))
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<f64>().ok())
        })
        .unwrap_or(0.0);

    let nb_frames = video_stream
        .get("nb_frames")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or_else(|| {
            if duration_secs > 0.0 && fps_den > 0 {
                (duration_secs * (fps_num as f64 / fps_den as f64)).round() as u64
            } else {
                0
            }
        });

    Ok(MediaMetadata {
        width,
        height,
        fps_num,
        fps_den,
        duration_secs,
        nb_frames,
        codec_name,
        pix_fmt,
        has_audio,
    })
}

/// Probes a media file using external `ffprobe`.
pub fn probe_media(path: &Path) -> Result<MediaMetadata> {
    let path_str = path.to_string_lossy();
    let output = run_command_capture(
        "ffprobe",
        &[
            "-v",
            "quiet",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
            &path_str,
        ],
    )?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_ffprobe_json(&stdout)
}

/// Builds the exact `ffmpeg` CLI arguments for transcoding into datamosh-ready MPEG-4 Part 2 AVI.
pub fn build_transcode_args(
    input: &Path,
    output: &Path,
    profile: &TranscodeProfile,
) -> Vec<String> {
    let mut args = vec![
        "-y".to_string(),
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-i".to_string(),
        input.to_string_lossy().into_owned(),
    ];

    match profile {
        TranscodeProfile::Proxy540p {
            width,
            height,
            gop_size,
            qscale,
        } => {
            let vf = format!(
                "scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,setsar=1",
                w = width,
                h = height
            );
            args.extend([
                "-vf".to_string(),
                vf,
                "-c:v".to_string(),
                "mpeg4".to_string(),
                "-vtag".to_string(),
                "XVID".to_string(),
                "-bf".to_string(),
                "0".to_string(),
                "-g".to_string(),
                gop_size.to_string(),
                "-sc_threshold".to_string(),
                "0".to_string(),
                "-preset".to_string(),
                "ultrafast".to_string(),
                "-qscale:v".to_string(),
                qscale.clamp(&1, &31).to_string(),
            ]);
        }
        TranscodeProfile::FullResAvi {
            width,
            height,
            fps_num,
            fps_den,
            gop_size,
            qscale,
        } => {
            let vf = format!(
                "scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,setsar=1",
                w = width,
                h = height
            );
            let fps = format!("{}/{}", fps_num, fps_den.max(&1));
            args.extend([
                "-vf".to_string(),
                vf,
                "-r".to_string(),
                fps,
                "-c:v".to_string(),
                "mpeg4".to_string(),
                "-vtag".to_string(),
                "XVID".to_string(),
                "-bf".to_string(),
                "0".to_string(),
                "-g".to_string(),
                gop_size.to_string(),
                "-qscale:v".to_string(),
                qscale.clamp(&1, &31).to_string(),
            ]);
        }
    }

    args.extend([
        "-an".to_string(),
        "-f".to_string(),
        "avi".to_string(),
        output.to_string_lossy().into_owned(),
    ]);

    args
}

/// Transcodes a source media file 1:1 into an MPEG-4 Part 2 AVI (no B-frames) using external `ffmpeg`.
pub fn transcode_to_avi(
    input: &Path,
    output: &Path,
    profile: &TranscodeProfile,
) -> Result<()> {
    let args = build_transcode_args(input, output, profile);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_command_capture("ffmpeg", &arg_refs)?;
    Ok(())
}

/// Extracts audio from `source_path` into a 44100 Hz stereo 16-bit signed PCM WAV file.
pub fn extract_audio_wav(source_path: &Path, wav_path: &Path) -> Result<()> {
    let src = source_path.to_string_lossy();
    let dst = wav_path.to_string_lossy();
    let args = [
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-i",
        src.as_ref(),
        "-vn",
        "-acodec",
        "pcm_s16le",
        "-ar",
        "44100",
        "-ac",
        "2",
        dst.as_ref(),
    ];
    run_command_capture("ffmpeg", &args)?;
    Ok(())
}

/// Transcodes `input` into a retimed (reversed and/or speed-adjusted) MPEG-4 Part 2 AVI
/// preserving valid backward/forward P-VOP motion vectors at exact CFR FPS.
#[allow(clippy::too_many_arguments)]
pub fn transcode_retimed_to_avi(
    input: &Path,
    output: &Path,
    width: u32,
    height: u32,
    fps_num: u32,
    fps_den: u32,
    reversed: bool,
    speed: f32,
    qscale: u8,
) -> Result<()> {
    let clamped_speed = speed.clamp(0.25, 4.0);
    let mut vf = format!(
        "scale={width}:{height}:force_original_aspect_ratio=decrease,pad={width}:{height}:(ow-iw)/2:(oh-ih)/2,setsar=1"
    );
    if reversed {
        vf.push_str(",reverse");
    }
    if (clamped_speed - 1.0).abs() > 0.01 {
        vf.push_str(&format!(",setpts=PTS/{clamped_speed:.4}"));
    }

    let fps_arg = format!("{}/{}", fps_num.max(1), fps_den.max(1));
    let q_arg = qscale.to_string();
    let in_str = input.to_string_lossy();
    let out_str = output.to_string_lossy();

    let args = [
        "-y",
        "-hide_banner",
        "-loglevel",
        "error",
        "-i",
        in_str.as_ref(),
        "-vf",
        vf.as_str(),
        "-c:v",
        "mpeg4",
        "-vtag",
        "XVID",
        "-bf",
        "0",
        "-g",
        "999999",
        "-sc_threshold",
        "0",
        "-q:v",
        q_arg.as_str(),
        "-pix_fmt",
        "yuv420p",
        "-fps_mode",
        "cfr",
        "-r",
        fps_arg.as_str(),
        "-an",
        out_str.as_ref(),
    ];
    run_command_capture("ffmpeg", &args)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_rational_fps_handles_fractions_and_integers() {
        assert_eq!(parse_rational_fps("30000/1001"), Some((30000, 1001)));
        assert_eq!(parse_rational_fps("60/1"), Some((60, 1)));
        assert_eq!(parse_rational_fps("24"), Some((24, 1)));
        assert_eq!(parse_rational_fps("0/1"), None);
        assert_eq!(parse_rational_fps("30/0"), None);
        assert_eq!(parse_rational_fps("invalid"), None);
    }

    #[test]
    fn parse_ffprobe_json_extracts_metadata() {
        let sample = r#"{
            "streams": [
                {
                    "codec_type": "video",
                    "codec_name": "h264",
                    "width": 1920,
                    "height": 1080,
                    "pix_fmt": "yuv420p",
                    "avg_frame_rate": "30000/1001",
                    "r_frame_rate": "30000/1001",
                    "duration": "2.002000",
                    "nb_frames": "60"
                },
                {
                    "codec_type": "audio",
                    "codec_name": "aac"
                }
            ],
            "format": {
                "duration": "2.002000"
            }
        }"#;

        let meta = parse_ffprobe_json(sample).unwrap();
        assert_eq!(meta.width, 1920);
        assert_eq!(meta.height, 1080);
        assert_eq!(meta.fps_num, 30000);
        assert_eq!(meta.fps_den, 1001);
        assert_eq!(meta.nb_frames, 60);
        assert_eq!(meta.codec_name, "h264");
        assert_eq!(meta.pix_fmt.as_deref(), Some("yuv420p"));
        assert!(meta.has_audio);
    }

    #[test]
    fn build_transcode_args_proxy_and_fullres_have_no_bframes() {
        let (pw, ph) = proxy_dimensions(&TargetFormat::new(640, 350, 30, 1));
        assert_eq!(pw % 16, 0);
        assert_eq!(ph % 16, 0);
        assert_eq!((pw, ph), (656, 352));

        let proxy_args = build_transcode_args(
            Path::new("in.mp4"),
            Path::new("proxy.avi"),
            &TranscodeProfile::Proxy540p {
                width: pw,
                height: ph,
                gop_size: 999_999,
                qscale: 4,
            },
        );
        assert!(proxy_args.windows(2).any(|w| w == ["-bf", "0"]));
        assert!(proxy_args.windows(2).any(|w| w == ["-c:v", "mpeg4"]));
        assert!(proxy_args.iter().any(|a| a.contains("scale=656:352")));

        let full_args = build_transcode_args(
            Path::new("in.mp4"),
            Path::new("full.avi"),
            &TranscodeProfile::FullResAvi {
                width: 1920,
                height: 1080,
                fps_num: 30,
                fps_den: 1,
                gop_size: 120,
                qscale: 2,
            },
        );
        assert!(full_args.windows(2).any(|w| w == ["-bf", "0"]));
        assert!(full_args.windows(2).any(|w| w == ["-r", "30/1"]));
    }
}
