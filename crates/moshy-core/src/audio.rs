use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use rodio::{OutputStream, Source};

use crate::error::{MoshyError, Result};
use crate::project::MoshyProject;

pub const AUDIO_SAMPLE_RATE: u32 = 44_100;
pub const AUDIO_CHANNELS: u16 = 2;

#[derive(Debug, Clone)]
pub struct AudioClipEntry {
    pub start_frame: u64,
    pub duration_frames: u64,
    pub source_in_frame: u64,
    pub fps_num: u32,
    pub fps_den: u32,
    pub reversed: bool,
    pub speed: f32,
    pub samples: Arc<Vec<i16>>,
}

#[derive(Debug, Clone)]
pub struct AudioTimelineData {
    pub clips: Vec<AudioClipEntry>,
    pub fps_num: u32,
    pub fps_den: u32,
}

impl Default for AudioTimelineData {
    fn default() -> Self {
        Self {
            clips: Vec::new(),
            fps_num: 30,
            fps_den: 1,
        }
    }
}

/// Reads interleaved 16-bit signed PCM samples from a WAV file.
pub fn read_wav_pcm_i16(path: &Path) -> Result<Vec<i16>> {
    let bytes = std::fs::read(path)?;
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err(MoshyError::InvalidMedia(format!(
            "Invalid WAV header in {}",
            path.display()
        )));
    }

    let mut pos = 12usize;
    while pos + 8 <= bytes.len() {
        let chunk_id = &bytes[pos..pos + 4];
        let chunk_size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let data_start = pos + 8;
        let data_end = data_start.saturating_add(chunk_size).min(bytes.len());

        if chunk_id == b"data" {
            let sample_count = (data_end - data_start) / 2;
            let mut out = Vec::with_capacity(sample_count);
            for &chunk in bytes[data_start..data_start + sample_count * 2]
                .as_chunks::<2>()
                .0
            {
                out.push(i16::from_le_bytes(chunk));
            }
            return Ok(out);
        }

        // RIFF chunks are word-aligned (padded to even byte boundary).
        let padded = chunk_size + (chunk_size & 1);
        pos = data_start.saturating_add(padded);
    }

    Err(MoshyError::InvalidMedia(format!(
        "No data chunk found in WAV {}",
        path.display()
    )))
}

/// Writes interleaved 44100 Hz stereo 16-bit signed PCM samples to a WAV file.
pub fn write_wav_pcm_i16(path: &Path, samples: &[i16]) -> Result<()> {
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);
    let byte_rate = AUDIO_SAMPLE_RATE * (AUDIO_CHANNELS as u32) * 2;
    let block_align = AUDIO_CHANNELS * 2;

    let file = File::create(path)?;
    let mut w = BufWriter::new(file);
    w.write_all(b"RIFF")?;
    w.write_all(&riff_size.to_le_bytes())?;
    w.write_all(b"WAVE")?;
    w.write_all(b"fmt ")?;
    w.write_all(&16u32.to_le_bytes())?; // PCM fmt chunk size
    w.write_all(&1u16.to_le_bytes())?; // PCM format tag
    w.write_all(&AUDIO_CHANNELS.to_le_bytes())?;
    w.write_all(&AUDIO_SAMPLE_RATE.to_le_bytes())?;
    w.write_all(&byte_rate.to_le_bytes())?;
    w.write_all(&block_align.to_le_bytes())?;
    w.write_all(&16u16.to_le_bytes())?; // bits per sample
    w.write_all(b"data")?;
    w.write_all(&data_bytes.to_le_bytes())?;

    for &s in samples {
        w.write_all(&s.to_le_bytes())?;
    }
    w.flush()?;
    Ok(())
}

fn map_retimed_sample_index(
    offset_samples: usize,
    dur_samples: usize,
    src_in_samples: usize,
    total_src_stereo_samples: usize,
    reversed: bool,
    speed: f32,
) -> Option<usize> {
    if total_src_stereo_samples == 0 {
        return None;
    }
    let sp = speed.clamp(0.25, 4.0) as f64;
    let src_span = (dur_samples as f64 * sp).round() as usize;
    let scaled_off = (offset_samples as f64 * sp) as usize;
    let idx = if reversed {
        let end_s = (src_in_samples + src_span).min(total_src_stereo_samples);
        end_s.saturating_sub(1 + scaled_off)
    } else {
        src_in_samples + scaled_off
    };
    if idx < total_src_stereo_samples {
        Some(idx)
    } else {
        None
    }
}

/// Renders the timeline audio mix to a temporary 44100 Hz stereo PCM WAV file.
/// Returns `Ok(true)` if at least one visible clip had audio and `out_wav` was written,
/// or `Ok(false)` if the project has no audible clips.
pub fn render_timeline_audio_wav(project: &MoshyProject, out_wav: &Path) -> Result<bool> {
    let total_frames = project.total_duration_frames();
    if total_frames == 0 {
        return Ok(false);
    }

    let mut loaded: Vec<(&crate::project::VideoClip, Vec<i16>)> = Vec::new();
    for clip in &project.clips {
        if clip.hidden || project.is_layer_hidden(clip.layer) || project.is_layer_muted(clip.layer) {
            continue;
        }
        if let Some(ref wav_path) = clip.audio_wav_path {
            if wav_path.exists() {
                if let Ok(samples) = read_wav_pcm_i16(wav_path) {
                    loaded.push((clip, samples));
                }
            }
        }
    }

    if loaded.is_empty() {
        return Ok(false);
    }

    let tf = project.effective_target_format();
    let tl_fps = tf.fps().max(1.0);
    let total_stereo_samples =
        ((total_frames as f64 / tl_fps) * AUDIO_SAMPLE_RATE as f64).round() as usize;
    let mut mix = vec![0i16; total_stereo_samples * 2];

    for (clip, samples) in loaded {
        let clip_fps = if clip.fps_den == 0 {
            tl_fps
        } else {
            (clip.fps_num as f64 / clip.fps_den as f64).max(1.0)
        };
        let start_s =
            ((clip.timeline_start_frame as f64 / clip_fps) * AUDIO_SAMPLE_RATE as f64).round()
                as usize;
        let dur_s =
            ((clip.duration_frames as f64 / clip_fps) * AUDIO_SAMPLE_RATE as f64).round() as usize;
        let src_in_s =
            ((clip.source_in_frame as f64 / clip_fps) * AUDIO_SAMPLE_RATE as f64).round() as usize;
        let total_src = samples.len() / 2;

        for offset in 0..dur_s {
            let dst_idx = (start_s + offset) * 2;
            if dst_idx + 1 >= mix.len() {
                break;
            }
            if let Some(s_idx) = map_retimed_sample_index(
                offset,
                dur_s,
                src_in_s,
                total_src,
                clip.reversed,
                clip.speed,
            ) {
                let src_idx = s_idx * 2;
                mix[dst_idx] = mix[dst_idx].saturating_add(samples[src_idx]);
                mix[dst_idx + 1] = mix[dst_idx + 1].saturating_add(samples[src_idx + 1]);
            }
        }
    }

    write_wav_pcm_i16(out_wav, &mix)?;
    Ok(true)
}

/// Real-time `rodio::Source` reading mixed timeline PCM samples.
pub struct TimelineAudioSource {
    timeline: Arc<RwLock<AudioTimelineData>>,
    is_playing: Arc<AtomicBool>,
    current_sample: Arc<AtomicU64>,
    channel_idx: u8,
    pending_right: i16,
}

impl TimelineAudioSource {
    pub fn new(
        timeline: Arc<RwLock<AudioTimelineData>>,
        is_playing: Arc<AtomicBool>,
        current_sample: Arc<AtomicU64>,
    ) -> Self {
        Self {
            timeline,
            is_playing,
            current_sample,
            channel_idx: 0,
            pending_right: 0,
        }
    }

    fn sample_stereo(&self, sample_idx: u64) -> (i16, i16) {
        let Ok(guard) = self.timeline.try_read() else {
            return (0, 0);
        };
        let mut left: i16 = 0;
        let mut right: i16 = 0;
        for clip in &guard.clips {
            let clip_fps = if clip.fps_den == 0 {
                30.0
            } else {
                (clip.fps_num as f64 / clip.fps_den as f64).max(1.0)
            };
            let start_s =
                ((clip.start_frame as f64 / clip_fps) * AUDIO_SAMPLE_RATE as f64).round() as u64;
            let dur_s =
                ((clip.duration_frames as f64 / clip_fps) * AUDIO_SAMPLE_RATE as f64).round() as usize;
            let end_s = start_s + dur_s as u64;
            if sample_idx >= start_s && sample_idx < end_s {
                let src_in_s =
                    ((clip.source_in_frame as f64 / clip_fps) * AUDIO_SAMPLE_RATE as f64).round()
                        as usize;
                let offset = (sample_idx - start_s) as usize;
                let total_src = clip.samples.len() / 2;
                if let Some(s_idx) = map_retimed_sample_index(
                    offset,
                    dur_s,
                    src_in_s,
                    total_src,
                    clip.reversed,
                    clip.speed,
                ) {
                    let src_idx = s_idx * 2;
                    left = left.saturating_add(clip.samples[src_idx]);
                    right = right.saturating_add(clip.samples[src_idx + 1]);
                }
            }
        }
        (left, right)
    }
}

impl Iterator for TimelineAudioSource {
    type Item = i16;

    fn next(&mut self) -> Option<Self::Item> {
        if !self.is_playing.load(Ordering::Relaxed) {
            self.channel_idx = 0;
            self.pending_right = 0;
            return Some(0);
        }

        if self.channel_idx == 0 {
            let sample_idx = self.current_sample.fetch_add(1, Ordering::Relaxed);
            let (l, r) = self.sample_stereo(sample_idx);
            self.pending_right = r;
            self.channel_idx = 1;
            Some(l)
        } else {
            self.channel_idx = 0;
            Some(self.pending_right)
        }
    }
}

impl Source for TimelineAudioSource {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> u16 {
        AUDIO_CHANNELS
    }

    fn sample_rate(&self) -> u32 {
        AUDIO_SAMPLE_RATE
    }

    fn total_duration(&self) -> Option<Duration> {
        None
    }
}

/// Synchronous timeline audio playback engine backed by `rodio::OutputStream`.
/// Falls back to silent mode without panicking if no audio output device is available.
pub struct AudioEngine {
    timeline: Arc<RwLock<AudioTimelineData>>,
    is_playing: Arc<AtomicBool>,
    current_sample: Arc<AtomicU64>,
    cache: HashMap<PathBuf, Arc<Vec<i16>>>,
    _stream: Option<OutputStream>,
}

impl AudioEngine {
    pub fn new() -> Self {
        let timeline = Arc::new(RwLock::new(AudioTimelineData::default()));
        let is_playing = Arc::new(AtomicBool::new(false));
        let current_sample = Arc::new(AtomicU64::new(0));

        let stream = match OutputStream::try_default() {
            Ok((stream, handle)) => {
                let src = TimelineAudioSource::new(
                    Arc::clone(&timeline),
                    Arc::clone(&is_playing),
                    Arc::clone(&current_sample),
                );
                if handle.play_raw(src.convert_samples()).is_ok() {
                    Some(stream)
                } else {
                    None
                }
            }
            Err(_) => None,
        };

        Self {
            timeline,
            is_playing,
            current_sample,
            cache: HashMap::new(),
            _stream: stream,
        }
    }

    pub fn sync_project(&mut self, project: &MoshyProject) {
        let tf = project.effective_target_format();
        let mut entries = Vec::new();
        for clip in &project.clips {
            if clip.hidden || project.is_layer_hidden(clip.layer) || project.is_layer_muted(clip.layer) {
                continue;
            }
            let Some(ref wav_path) = clip.audio_wav_path else {
                continue;
            };
            if !wav_path.exists() {
                continue;
            }
            let samples = if let Some(cached) = self.cache.get(wav_path) {
                Arc::clone(cached)
            } else if let Ok(pcm) = read_wav_pcm_i16(wav_path) {
                let arc = Arc::new(pcm);
                self.cache.insert(wav_path.clone(), Arc::clone(&arc));
                arc
            } else {
                continue;
            };

            entries.push(AudioClipEntry {
                start_frame: clip.timeline_start_frame,
                duration_frames: clip.duration_frames,
                source_in_frame: clip.source_in_frame,
                fps_num: if clip.fps_den == 0 {
                    tf.fps_num
                } else {
                    clip.fps_num
                },
                fps_den: if clip.fps_den == 0 {
                    tf.fps_den
                } else {
                    clip.fps_den
                },
                reversed: clip.reversed,
                speed: clip.speed,
                samples,
            });
        }

        if let Ok(mut guard) = self.timeline.write() {
            guard.clips = entries;
            guard.fps_num = tf.fps_num;
            guard.fps_den = tf.fps_den;
        }
    }

    pub fn set_playing(&self, playing: bool) {
        self.is_playing.store(playing, Ordering::Relaxed);
    }

    pub fn seek_to_frame(&self, frame: u64) {
        let (fps_num, fps_den) = self
            .timeline
            .read()
            .map(|g| (g.fps_num, g.fps_den))
            .unwrap_or((30, 1));
        let fps = if fps_den == 0 {
            30.0
        } else {
            (fps_num as f64 / fps_den as f64).max(1.0)
        };
        let sample = ((frame as f64 / fps) * AUDIO_SAMPLE_RATE as f64).round() as u64;
        self.current_sample.store(sample, Ordering::Relaxed);
    }

    pub fn clear_cache(&mut self) {
        self.set_playing(false);
        self.cache.clear();
        if let Ok(mut guard) = self.timeline.write() {
            guard.clips.clear();
        }
    }
}

impl Default for AudioEngine {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::{LayerState, TargetFormat, VideoClip};

    #[test]
    fn hidden_and_muted_layers_are_excluded_from_audio_mix_and_engine() {
        let dir = tempfile::tempdir().unwrap();
        let wav_path = dir.path().join("tone.wav");
        let out_wav = dir.path().join("mix.wav");
        // 1000 stereo samples of non-zero signal
        let samples = vec![10_000i16; 2000];
        write_wav_pcm_i16(&wav_path, &samples).unwrap();

        let mut proj = MoshyProject::new("audio_layers", Some(TargetFormat::p720_30()));
        proj.add_clip(VideoClip {
            id: 0,
            name: "clip".into(),
            source_path: PathBuf::from("clip.mp4"),
            proxy_avi_path: None,
            full_avi_path: None,
            timeline_start_frame: 0,
            source_in_frame: 0,
            duration_frames: 10,
            width: 1280,
            height: 720,
            fps_num: 30,
            fps_den: 1,
            proxy_width: 640,
            proxy_height: 360,
            layer: 2,
            drop_leading_iframe: false,
            audio_wav_path: Some(wav_path),
            hidden: false,
            reversed: false,
            speed: 1.0,
            retimed_proxy_avi_path: None,
        });

        let mut engine = AudioEngine::new();

        // Visible & unmuted -> audible
        assert!(render_timeline_audio_wav(&proj, &out_wav).unwrap());
        engine.sync_project(&proj);
        assert_eq!(engine.timeline.read().unwrap().clips.len(), 1);

        // Hidden layer -> silent
        proj.layers.insert(
            2,
            LayerState {
                locked: false,
                hidden: true,
                muted: false,
            },
        );
        assert!(!render_timeline_audio_wav(&proj, &out_wav).unwrap());
        engine.sync_project(&proj);
        assert!(engine.timeline.read().unwrap().clips.is_empty());

        // Visible but muted media layer -> silent
        proj.layers.insert(
            2,
            LayerState {
                locked: false,
                hidden: false,
                muted: true,
            },
        );
        assert!(!render_timeline_audio_wav(&proj, &out_wav).unwrap());
        engine.sync_project(&proj);
        assert!(engine.timeline.read().unwrap().clips.is_empty());
    }
}
