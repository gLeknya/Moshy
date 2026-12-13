use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use crate::cache::{expected_yuv420_len, BufferPool, Yuv420Frame, YuvLruCache};
use crate::error::{MoshyError, Result};
use crate::mosh_vm::CompiledM4v;
use crate::process::{ChildGuard, HardwareEncoder};

/// Returns the `ffmpeg` CLI arguments for the persistent streaming `.m4v` decoder.
pub fn build_persistent_decode_args() -> Vec<String> {
    vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-ec".into(),
        "0".into(),
        "-flags".into(),
        "+low_delay".into(),
        "-threads".into(),
        "1".into(),
        "-probesize".into(),
        "65536".into(),
        "-analyzeduration".into(),
        "0".into(),
        "-f".into(),
        "m4v".into(),
        "-i".into(),
        "pipe:0".into(),
        "-f".into(),
        "rawvideo".into(),
        "-pix_fmt".into(),
        "yuv420p".into(),
        "pipe:1".into(),
    ]
}

/// Returns the `ffmpeg` CLI arguments for live pipe decoding `.m4v` -> raw `yuv420p` (`-ec 0`).
pub fn build_live_decode_args() -> Vec<String> {
    build_persistent_decode_args()
}

/// Returns the `ffmpeg` CLI arguments for decoding a single `target_frame` without sending all frames over `pipe:1`.
pub fn build_single_frame_decode_args(target_frame: u64) -> Vec<String> {
    vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-ec".into(),
        "0".into(),
        "-flags".into(),
        "+low_delay".into(),
        "-probesize".into(),
        "65536".into(),
        "-analyzeduration".into(),
        "0".into(),
        "-f".into(),
        "m4v".into(),
        "-i".into(),
        "pipe:0".into(),
        "-vf".into(),
        format!("select=eq(n\\,{target_frame})"),
        "-fps_mode".into(),
        "passthrough".into(),
        "-frames:v".into(),
        "1".into(),
        "-f".into(),
        "rawvideo".into(),
        "-pix_fmt".into(),
        "yuv420p".into(),
        "pipe:1".into(),
    ]
}

/// Returns the `ffmpeg` CLI arguments for decoding a window `start..=end` of frames during playback.
pub fn build_window_decode_args(start_frame: u64, end_frame: u64) -> Vec<String> {
    let end = end_frame.max(start_frame);
    let count = end - start_frame + 1;
    vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-ec".into(),
        "0".into(),
        "-flags".into(),
        "+low_delay".into(),
        "-probesize".into(),
        "65536".into(),
        "-analyzeduration".into(),
        "0".into(),
        "-f".into(),
        "m4v".into(),
        "-i".into(),
        "pipe:0".into(),
        "-vf".into(),
        format!("select=between(n\\,{start_frame}\\,{end})"),
        "-fps_mode".into(),
        "passthrough".into(),
        "-frames:v".into(),
        count.to_string(),
        "-f".into(),
        "rawvideo".into(),
        "-pix_fmt".into(),
        "yuv420p".into(),
        "pipe:1".into(),
    ]
}

/// Returns the `ffmpeg` CLI arguments for All-I prerender (fast frame-accurate scrubbing, `-ec 0`).
pub fn build_prerender_all_i_args(output_path: &Path, crf: u8) -> Vec<String> {
    vec![
        "-y".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-ec".into(),
        "0".into(),
        "-f".into(),
        "m4v".into(),
        "-i".into(),
        "pipe:0".into(),
        "-c:v".into(),
        "libx264".into(),
        "-g".into(),
        "1".into(),
        "-keyint_min".into(),
        "1".into(),
        "-preset".into(),
        "ultrafast".into(),
        "-crf".into(),
        crf.clamp(0, 51).to_string(),
        "-pix_fmt".into(),
        "yuv420p".into(),
        output_path.to_string_lossy().into_owned(),
    ]
}

/// Returns the `ffmpeg` CLI arguments for final MP4 export (`h264_nvenc` or `libx264`, `-ec 0`),
/// optionally muxing a 44100 Hz stereo WAV audio track (`-c:a aac -b:a 192k -shortest`).
pub fn build_export_mp4_args_with_audio(
    output_mp4: &Path,
    encoder: HardwareEncoder,
    quality: u8,
    audio_wav: Option<&Path>,
) -> Vec<String> {
    let mut args = vec![
        "-y".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-ec".into(),
        "0".into(),
        "-f".into(),
        "m4v".into(),
        "-i".into(),
        "pipe:0".into(),
    ];

    if let Some(wav) = audio_wav {
        args.push("-i".into());
        args.push(wav.to_string_lossy().into_owned());
    }

    args.extend(["-c:v".into(), encoder.ffmpeg_name().into()]);

    match encoder {
        HardwareEncoder::Nvenc => {
            args.extend([
                "-preset".into(),
                "p4".into(),
                "-cq".into(),
                quality.clamp(1, 51).to_string(),
            ]);
        }
        HardwareEncoder::Libx264 => {
            args.extend([
                "-preset".into(),
                "medium".into(),
                "-crf".into(),
                quality.clamp(0, 51).to_string(),
            ]);
        }
    }

    args.extend(["-pix_fmt".into(), "yuv420p".into()]);

    if audio_wav.is_some() {
        args.extend([
            "-c:a".into(),
            "aac".into(),
            "-b:a".into(),
            "192k".into(),
            "-shortest".into(),
        ]);
    }

    args.extend([
        "-movflags".into(),
        "+faststart".into(),
        output_mp4.to_string_lossy().into_owned(),
    ]);

    args
}

/// Returns the `ffmpeg` CLI arguments for final MP4 export (`h264_nvenc` or `libx264`, `-ec 0`).
pub fn build_export_mp4_args(
    output_mp4: &Path,
    encoder: HardwareEncoder,
    quality: u8,
) -> Vec<String> {
    build_export_mp4_args_with_audio(output_mp4, encoder, quality, None)
}

fn run_ffmpeg_decode_with_args(
    args: &[String],
    m4v_bytes: &[u8],
    width: u32,
    height: u32,
    pool: &BufferPool,
) -> Result<Vec<Yuv420Frame>> {
    let frame_len = expected_yuv420_len(width, height)?;

    let mut cmd = Command::new(crate::process::resolve_ffmpeg_bin());
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut guard = ChildGuard::spawn(cmd)?;
    let child = guard
        .as_mut()
        .ok_or_else(|| MoshyError::InvalidMedia("Child missing after spawn".into()))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| MoshyError::InvalidMedia("Failed to open ffmpeg stdin".into()))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| MoshyError::InvalidMedia("Failed to open ffmpeg stdout".into()))?;
    let mut stderr = child.stderr.take();

    let (frames, write_res) = thread::scope(|s| {
        let write_task = s.spawn(move || {
            let res = stdin.write_all(m4v_bytes);
            let _ = stdin.flush();
            drop(stdin);
            res
        });

        let mut frames = Vec::new();
        loop {
            let mut buf = pool.acquire(frame_len);
            match read_exact_or_eof(&mut stdout, &mut buf) {
                Ok(true) => {
                    frames.push(Yuv420Frame::new(width, height, buf)?);
                }
                Ok(false) => {
                    pool.release(buf);
                    break;
                }
                Err(e) => {
                    pool.release(buf);
                    return Err(MoshyError::Io(e));
                }
            }
        }

        let write_res = write_task
            .join()
            .map_err(|_| MoshyError::InvalidMedia("stdin writer thread panicked".into()))?;
        Ok::<(Vec<Yuv420Frame>, std::io::Result<()>), MoshyError>((frames, write_res))
    })?;

    let status = guard.wait()?;
    let mut stderr_buf = String::new();
    if let Some(mut err) = stderr.take() {
        let _ = err.read_to_string(&mut stderr_buf);
    }

    if !status.success() {
        return Err(MoshyError::ProcessFailed {
            program: "ffmpeg".into(),
            code: status.code(),
            stderr: stderr_buf.trim().to_string(),
        });
    }

    if let Err(e) = write_res {
        // BrokenPipe is expected when ffmpeg exits early after `-frames:v 1` or `-frames:v N`.
        if frames.is_empty() && e.kind() != std::io::ErrorKind::BrokenPipe {
            return Err(MoshyError::Io(e));
        }
    }

    Ok(frames)
}

/// Decodes a compiled `.m4v` stream into all `Yuv420Frame`s via `ffmpeg -f m4v -i pipe:0`.
pub fn decode_m4v_to_yuv_frames(
    m4v_bytes: &[u8],
    width: u32,
    height: u32,
    pool: &BufferPool,
) -> Result<Vec<Yuv420Frame>> {
    let args = build_live_decode_args();
    run_ffmpeg_decode_with_args(&args, m4v_bytes, width, height, pool)
}

/// Decodes ONLY `target_frame` from `.m4v` via `select=eq(n\,target_frame)` and `-frames:v 1`.
pub fn decode_single_frame_m4v(
    m4v_bytes: &[u8],
    target_frame: u64,
    width: u32,
    height: u32,
    pool: &BufferPool,
) -> Result<Yuv420Frame> {
    let args = build_single_frame_decode_args(target_frame);
    let mut frames = run_ffmpeg_decode_with_args(&args, m4v_bytes, width, height, pool)?;
    frames.pop().ok_or_else(|| {
        MoshyError::InvalidMedia(format!(
            "Target frame {target_frame} produced no output from ffmpeg"
        ))
    })
}

/// Decodes a window `start_frame..=end_frame` of frames from `.m4v` via `select=between(...)`.
pub fn decode_window_m4v(
    m4v_bytes: &[u8],
    start_frame: u64,
    end_frame: u64,
    width: u32,
    height: u32,
    pool: &BufferPool,
) -> Result<Vec<Yuv420Frame>> {
    let args = build_window_decode_args(start_frame, end_frame);
    run_ffmpeg_decode_with_args(&args, m4v_bytes, width, height, pool)
}

fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> std::io::Result<bool> {
    let mut total = 0;
    while total < buf.len() {
        match reader.read(&mut buf[total..]) {
            Ok(0) => {
                if total == 0 {
                    return Ok(false);
                }
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "Partial YUV420p frame at EOF",
                ));
            }
            Ok(n) => total += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

/// Runs an `ffmpeg` pipe-in command (`pipe:0`) writing `m4v_bytes` to stdin with optional cancellation.
fn run_ffmpeg_pipe_in(
    args: &[String],
    m4v_bytes: &[u8],
    cancel: Option<&AtomicBool>,
) -> Result<()> {
    let mut cmd = Command::new(crate::process::resolve_ffmpeg_bin());
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut guard = ChildGuard::spawn(cmd)?;
    let child = guard
        .as_mut()
        .ok_or_else(|| MoshyError::InvalidMedia("Child missing after spawn".into()))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| MoshyError::InvalidMedia("Failed to open ffmpeg stdin".into()))?;
    let mut stderr = child.stderr.take();

    let write_res = thread::scope(|s| {
        let writer = s.spawn(move || {
            let res = stdin.write_all(m4v_bytes);
            drop(stdin);
            res
        });

        let mut stderr_str = String::new();
        let err_reader = s.spawn(move || {
            if let Some(ref mut err) = stderr {
                let _ = err.read_to_string(&mut stderr_str);
            }
            stderr_str
        });

        let w = writer
            .join()
            .map_err(|_| MoshyError::InvalidMedia("stdin writer thread panicked".into()))?;

        // Poll for cancellation while waiting for child
        if let Some(flag) = cancel {
            loop {
                if flag.load(Ordering::Relaxed) {
                    guard.kill_and_wait();
                    return Err(MoshyError::Cancelled);
                }
                if let Some(c) = guard.as_mut() {
                    if c.try_wait()?.is_some() {
                        break;
                    }
                } else {
                    break;
                }
                thread::sleep(Duration::from_millis(15));
            }
        }

        let err_s = err_reader.join().unwrap_or_default();
        Ok::<(std::io::Result<()>, String), MoshyError>((w, err_s))
    })?;

    let status = guard.wait()?;
    if !status.success() {
        return Err(MoshyError::ProcessFailed {
            program: "ffmpeg".into(),
            code: status.code(),
            stderr: write_res.1.trim().to_string(),
        });
    }
    write_res.0?;
    Ok(())
}

/// Renders a compiled `.m4v` stream into an All-I intermediate file for instant scrubbing.
pub fn prerender_all_i(m4v_bytes: &[u8], output_path: &Path, crf: u8) -> Result<()> {
    let args = build_prerender_all_i_args(output_path, crf);
    run_ffmpeg_pipe_in(&args, m4v_bytes, None)
}

/// Cancellable version of `prerender_all_i` for debounced background prerendering.
pub fn prerender_all_i_cancellable(
    m4v_bytes: &[u8],
    output_path: &Path,
    crf: u8,
    cancel: &AtomicBool,
) -> Result<()> {
    let args = build_prerender_all_i_args(output_path, crf);
    run_ffmpeg_pipe_in(&args, m4v_bytes, Some(cancel))
}

/// Exports a compiled `.m4v` stream to a final H.264 MP4 using `h264_nvenc` or `libx264`.
pub fn export_mp4(
    m4v_bytes: &[u8],
    output_mp4: &Path,
    encoder: HardwareEncoder,
    quality: u8,
) -> Result<()> {
    let args = build_export_mp4_args(output_mp4, encoder, quality);
    run_ffmpeg_pipe_in(&args, m4v_bytes, None)
}

struct TempWavGuard(std::path::PathBuf);
impl Drop for TempWavGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Exports a compiled `.m4v` stream and muxes the timeline audio mix (if any visible clip has audio).
pub fn export_mp4_with_audio(
    m4v_bytes: &[u8],
    project: &crate::project::MoshyProject,
    output_mp4: &Path,
    encoder: HardwareEncoder,
    quality: u8,
) -> Result<()> {
    let mix_dir = std::env::temp_dir().join("moshy_proxies");
    let _ = std::fs::create_dir_all(&mix_dir);
    let mix_wav = mix_dir.join(format!("export_mix_{}.wav", std::process::id()));
    let _guard = TempWavGuard(mix_wav.clone());

    let has_audio = crate::audio::render_timeline_audio_wav(project, &mix_wav)?;
    let args = build_export_mp4_args_with_audio(
        output_mp4,
        encoder,
        quality,
        if has_audio { Some(mix_wav.as_path()) } else { None },
    );
    run_ffmpeg_pipe_in(&args, m4v_bytes, None)
}

/// Persistent streaming `.m4v` decoder that keeps one `ffmpeg` process alive with a dedicated
/// `stdout` reader thread (`mpsc::Receiver<Vec<u8>>`) and feeds `[0x00, 0x00, 0x01, 0xB6]` on the
/// final frame so `mpeg4video_parser` flushes immediately without closing the pipe.
pub struct PersistentM4vDecoder {
    guard: Option<ChildGuard>,
    stdin: Option<std::process::ChildStdin>,
    frame_rx: Option<std::sync::mpsc::Receiver<Vec<u8>>>,
    generation: u64,
    width: u32,
    height: u32,
    fed_frames: usize,
    decoded_frames: usize,
}

impl PersistentM4vDecoder {
    pub fn new() -> Self {
        Self {
            guard: None,
            stdin: None,
            frame_rx: None,
            generation: 0,
            width: 0,
            height: 0,
            fed_frames: 0,
            decoded_frames: 0,
        }
    }

    pub fn reset(&mut self) {
        self.stdin.take();
        self.frame_rx.take();
        if let Some(mut g) = self.guard.take() {
            g.kill_and_wait();
        }
        self.fed_frames = 0;
        self.decoded_frames = 0;
    }

    fn ensure_started(&mut self, generation: u64, width: u32, height: u32) -> Result<()> {
        if self.guard.is_some()
            && self.generation == generation
            && self.width == width
            && self.height == height
        {
            return Ok(());
        }

        self.reset();
        let frame_len = expected_yuv420_len(width, height)?;
        let args = build_persistent_decode_args();
        let mut cmd = Command::new(crate::process::resolve_ffmpeg_bin());
        cmd.args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());

        let mut guard = ChildGuard::spawn(cmd)?;
        let child = guard
            .as_mut()
            .ok_or_else(|| MoshyError::InvalidMedia("Persistent ffmpeg missing".into()))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| MoshyError::InvalidMedia("Persistent stdin missing".into()))?;
        let mut stdout = child
            .stdout
            .take()
            .ok_or_else(|| MoshyError::InvalidMedia("Persistent stdout missing".into()))?;

        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        thread::Builder::new()
            .name("moshy-m4v-stdout".into())
            .spawn(move || loop {
                let mut buf = vec![0u8; frame_len];
                match read_exact_or_eof(&mut stdout, &mut buf) {
                    Ok(true) => {
                        if tx.send(buf).is_err() {
                            break;
                        }
                    }
                    _ => break,
                }
            })?;

        self.guard = Some(guard);
        self.stdin = Some(stdin);
        self.frame_rx = Some(rx);
        self.generation = generation;
        self.width = width;
        self.height = height;
        self.fed_frames = 0;
        self.decoded_frames = 0;
        Ok(())
    }

    /// Decodes up to `target_frame` using the persistent `ffmpeg` process, caching all frames
    /// into `cache`. Falls back cleanly to `decode_window_m4v` if the pipe times out on tiny streams.
    #[allow(clippy::too_many_arguments)]
    pub fn decode_frame(
        &mut self,
        compiled: &CompiledM4v,
        generation: u64,
        target_frame: usize,
        width: u32,
        height: u32,
        pool: &BufferPool,
        cache: &mut YuvLruCache,
    ) -> Result<()> {
        if compiled.frames.is_empty() {
            return Err(MoshyError::InvalidMpeg4("Empty CompiledM4v".into()));
        }
        let total = compiled.frames.len();
        let target = target_frame.min(total - 1);

        if self.generation != generation || target < self.decoded_frames {
            self.reset();
        }

        self.ensure_started(generation, width, height)?;

        let feed_until = (target + 1).min(total - 1);
        let at_end = target == total - 1;

        {
            let stdin = self
                .stdin
                .as_mut()
                .ok_or_else(|| MoshyError::InvalidMedia("Persistent stdin closed".into()))?;

            if self.fed_frames == 0 {
                stdin.write_all(&compiled.header)?;
            }
            while self.fed_frames <= feed_until {
                stdin.write_all(&compiled.frames[self.fed_frames])?;
                self.fed_frames += 1;
            }
            if at_end {
                stdin.write_all(&[0x00, 0x00, 0x01, 0xB6])?;
            }
            stdin.flush()?;
        }

        let rx = self
            .frame_rx
            .as_ref()
            .ok_or_else(|| MoshyError::InvalidMedia("Persistent stdout rx missing".into()))?;

        while self.decoded_frames <= target {
            match rx.recv_timeout(Duration::from_millis(120)) {
                Ok(buf) => {
                    let yuv = Yuv420Frame::new(width, height, buf)?;
                    cache.insert((generation, self.decoded_frames as u64), yuv);
                    self.decoded_frames += 1;
                }
                Err(_) => {
                    // Fallback for tiny streams (<32KB AVIO buffer): decode 0..=target via closed-stdin window.
                    self.reset();
                    let decoded = decode_window_m4v(
                        &compiled.to_bytes(),
                        self.decoded_frames as u64,
                        target as u64,
                        width,
                        height,
                        pool,
                    )?;
                    for (idx, frame) in decoded.into_iter().enumerate() {
                        cache.insert((generation, idx as u64), frame);
                    }
                    return Ok(());
                }
            }
        }

        if at_end {
            self.reset();
        }

        Ok(())
    }
}

impl Default for PersistentM4vDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for PersistentM4vDecoder {
    fn drop(&mut self) {
        self.reset();
    }
}

/// Renders a compiled `.m4v` stream into a flat Raw YUV420p file for O(1) instant random-access seek (<1ms).
pub fn prerender_raw_yuv_cancellable(
    m4v_bytes: &[u8],
    output_yuv: &Path,
    cancel: &AtomicBool,
) -> Result<()> {
    let args = vec![
        "-y".to_string(),
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-ec".to_string(),
        "0".to_string(),
        "-f".to_string(),
        "m4v".to_string(),
        "-i".to_string(),
        "pipe:0".to_string(),
        "-f".to_string(),
        "rawvideo".to_string(),
        "-pix_fmt".to_string(),
        "yuv420p".to_string(),
        output_yuv.to_string_lossy().into_owned(),
    ];
    run_ffmpeg_pipe_in(&args, m4v_bytes, Some(cancel))
}

/// Reads a single frame from a Raw YUV420p prerender file in O(1) via `seek` (<1ms).
pub fn read_raw_yuv_frame(
    yuv_path: &Path,
    frame_index: u64,
    width: u32,
    height: u32,
    pool: &BufferPool,
) -> Result<Yuv420Frame> {
    let frame_len = expected_yuv420_len(width, height)?;
    let offset = frame_index.saturating_mul(frame_len as u64);
    let mut file = File::open(yuv_path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = pool.acquire(frame_len);
    if let Err(e) = file.read_exact(&mut buf) {
        pool.release(buf);
        return Err(MoshyError::Io(e));
    }
    Yuv420Frame::new(width, height, buf)
}

/// Generates cached black MPEG-4 Part 2 packets (`i_vop` + `p_vop`) for filling empty timeline gaps.
pub fn generate_black_frame_packets(
    width: u32,
    height: u32,
    fps_num: u32,
    fps_den: u32,
) -> Result<crate::mosh_vm::BlackFramePackets> {
    let color_src = format!(
        "color=c=black:s={}x{}:r={}/{}",
        width,
        height,
        fps_num.max(1),
        fps_den.max(1)
    );
    let out = crate::process::run_command_capture(
        "ffmpeg",
        &[
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            &color_src,
            "-frames:v",
            "2",
            "-c:v",
            "mpeg4",
            "-bf",
            "0",
            "-g",
            "999999",
            "-sc_threshold",
            "0",
            "-f",
            "m4v",
            "pipe:1",
        ],
    )?;

    let parsed = crate::mpeg4::parse_m4v_stream(&out.stdout)?;
    if parsed.frames.len() < 2 {
        return Err(MoshyError::InvalidMpeg4(
            "Failed to generate 2 black MPEG-4 frames".into(),
        ));
    }

    Ok(crate::mosh_vm::BlackFramePackets {
        header: parsed.vos_vo_vol_header,
        i_vop: parsed.frames[0].data.clone(),
        p_vop: parsed.frames[1].data.clone(),
    })
}

/// Encodes a single raw `yuv420p` frame into a clean MPEG-4 Part 2 `I-VOP` packet (without VOL header).
pub fn encode_yuv420p_to_ivop(
    yuv_data: &[u8],
    width: u32,
    height: u32,
    fps_num: u32,
    fps_den: u32,
) -> Result<Vec<u8>> {
    scale_yuv420p_to_ivop(yuv_data, width, height, width, height, fps_num, fps_den)
}

/// Scales (if needed) and encodes a single raw `yuv420p` frame into a clean MPEG-4 Part 2 `I-VOP` packet.
pub fn scale_yuv420p_to_ivop(
    yuv_data: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    fps_num: u32,
    fps_den: u32,
) -> Result<Vec<u8>> {
    let expected = expected_yuv420_len(src_w, src_h)?;
    if yuv_data.len() < expected {
        return Err(MoshyError::InvalidMedia(format!(
            "YUV420p buffer too small: {} < {}",
            yuv_data.len(),
            expected
        )));
    }
    let yuv_slice = &yuv_data[..expected];
    let size_arg = format!("{src_w}x{src_h}");
    let rate_arg = format!("{}/{}", fps_num.max(1), fps_den.max(1));
    let mut args = vec![
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-f".to_string(),
        "rawvideo".to_string(),
        "-pix_fmt".to_string(),
        "yuv420p".to_string(),
        "-s".to_string(),
        size_arg,
        "-r".to_string(),
        rate_arg,
        "-i".to_string(),
        "pipe:0".to_string(),
    ];
    if src_w != dst_w || src_h != dst_h {
        args.push("-vf".to_string());
        args.push(format!("scale={dst_w}:{dst_h}:flags=lanczos"));
    }
    args.extend([
        "-frames:v".to_string(),
        "1".to_string(),
        "-c:v".to_string(),
        "mpeg4".to_string(),
        "-vtag".to_string(),
        "XVID".to_string(),
        "-bf".to_string(),
        "0".to_string(),
        "-q:v".to_string(),
        "2".to_string(),
        "-f".to_string(),
        "m4v".to_string(),
        "pipe:1".to_string(),
    ]);

    let mut cmd = Command::new(crate::process::resolve_ffmpeg_bin());
    cmd.args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut guard = ChildGuard::spawn(cmd)?;
    let child = guard
        .as_mut()
        .ok_or_else(|| MoshyError::InvalidMedia("Child missing after spawn".into()))?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| MoshyError::InvalidMedia("Failed to open ffmpeg stdin".into()))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| MoshyError::InvalidMedia("Failed to open ffmpeg stdout".into()))?;
    let mut stderr = child.stderr.take();

    let (m4v_out, err_str) = thread::scope(|s| {
        let writer = s.spawn(move || {
            let _ = stdin.write_all(yuv_slice);
            drop(stdin);
        });
        let reader = s.spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout.read_to_end(&mut buf);
            buf
        });
        let err_reader = s.spawn(move || {
            let mut msg = String::new();
            if let Some(ref mut err) = stderr {
                let _ = err.read_to_string(&mut msg);
            }
            msg
        });
        let _ = writer.join();
        let buf = reader.join().unwrap_or_default();
        let err = err_reader.join().unwrap_or_default();
        (buf, err)
    });

    let status = guard
        .as_mut()
        .ok_or_else(|| MoshyError::InvalidMedia("Child lost".into()))?
        .wait()?;
    if !status.success() {
        return Err(MoshyError::ProcessFailed {
            program: "ffmpeg".into(),
            code: status.code(),
            stderr: err_str,
        });
    }

    let parsed = crate::mpeg4::parse_m4v_stream(&m4v_out)?;
    let first = parsed
        .frames
        .into_iter()
        .next()
        .ok_or_else(|| MoshyError::InvalidMpeg4("No I-VOP encoded from YUV frame".into()))?;
    Ok(first.data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{probe_media, transcode_to_avi, TranscodeProfile};
    use crate::mosh_vm::compile_stream;
    use crate::mpeg4::parse_avi_mpeg4;
    use crate::process::{detect_h264_encoder, run_command_capture};
    use crate::project::{MoshEffectClip, MoshEffectKind};

    #[test]
    fn cli_arg_builders_match_expected_flags() {
        let live = build_live_decode_args();
        assert!(live.windows(2).any(|w| w == ["-ec", "0"]));
        assert!(live.windows(2).any(|w| w == ["-f", "m4v"]));
        assert!(live.windows(2).any(|w| w == ["-pix_fmt", "yuv420p"]));

        let single = build_single_frame_decode_args(15);
        assert!(single.windows(2).any(|w| w == ["-ec", "0"]));
        assert!(single.windows(2).any(|w| w == ["-frames:v", "1"]));
        assert!(single.contains(&"select=eq(n\\,15)".to_string()));

        let all_i = build_prerender_all_i_args(Path::new("cache.mp4"), 18);
        assert!(all_i.windows(2).any(|w| w == ["-ec", "0"]));
        assert!(all_i.windows(2).any(|w| w == ["-g", "1"]));

        let nvenc = build_export_mp4_args(Path::new("out.mp4"), HardwareEncoder::Nvenc, 20);
        assert!(nvenc.windows(2).any(|w| w == ["-ec", "0"]));
        assert!(nvenc.windows(2).any(|w| w == ["-c:v", "h264_nvenc"]));
        assert!(nvenc.windows(2).any(|w| w == ["-movflags", "+faststart"]));
    }

    #[test]
    fn end_to_end_ffmpeg_transcode_parse_mosh_decode_and_export() {
        let dir = tempfile::tempdir().unwrap();
        let src_mp4 = dir.path().join("src.mp4");
        let avi_path = dir.path().join("proxy.avi");
        let all_i_path = dir.path().join("prerender.mp4");
        let out_mp4 = dir.path().join("final.mp4");

        run_command_capture(
            "ffmpeg",
            &[
                "-y",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=64x64:rate=10:duration=0.6",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                src_mp4.to_str().unwrap(),
            ],
        )
        .unwrap();

        let meta = probe_media(&src_mp4).unwrap();
        assert_eq!(meta.width, 64);
        assert_eq!(meta.height, 64);
        assert!(meta.nb_frames >= 5);

        transcode_to_avi(
            &src_mp4,
            &avi_path,
            &TranscodeProfile::FullResAvi {
                width: 64,
                height: 64,
                fps_num: 10,
                fps_den: 1,
                gop_size: 3,
                qscale: 4,
            },
        )
        .unwrap();

        let avi_bytes = std::fs::read(&avi_path).unwrap();
        let stream = parse_avi_mpeg4(&avi_bytes).unwrap();
        assert!(!stream.vos_vo_vol_header.is_empty());
        assert!(stream.frames.len() >= 5);

        let effects = vec![MoshEffectClip {
            id: 1,
            name: "drop_i".into(),
            start_frame: 1,
            duration_frames: 5,
            enabled: true,
            layer: 1,
            kind: MoshEffectKind::DropIFrame {
                include_first_in_stream: false,
                preserve_frame_count: true,
            },
            fade_in_frames: 0,
            fade_out_frames: 0,
        }];
        let compiled = compile_stream(&stream, &effects).unwrap();
        let m4v_bytes = compiled.to_bytes();

        let pool = BufferPool::new(16);
        let yuv_frames = decode_m4v_to_yuv_frames(&m4v_bytes, 64, 64, &pool).unwrap();
        assert_eq!(yuv_frames.len(), compiled.frame_count());
        let mut rgba = Vec::new();
        yuv_frames[0].to_rgba(&mut rgba).unwrap();
        assert_eq!(rgba.len(), 64 * 64 * 4);

        prerender_all_i(&m4v_bytes, &all_i_path, 23).unwrap();
        assert!(all_i_path.exists());

        let encoder = detect_h264_encoder("ffmpeg");
        export_mp4(&m4v_bytes, &out_mp4, encoder, 23).unwrap();
        let out_meta = probe_media(&out_mp4).unwrap();
        assert_eq!(out_meta.width, 64);
        assert_eq!(out_meta.height, 64);
    }
}
