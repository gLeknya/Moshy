use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Instant;

use crate::cache::{BufferPool, YuvLruCache, MAX_CACHE_BYTES};
use crate::decoder::{read_raw_yuv_frame, PersistentM4vDecoder};
use crate::error::{MoshyError, Result};
use crate::mosh_vm::CompiledM4v;
use crate::mpeg4::parse_m4v_stream;

const NO_PENDING_SCRUB: u64 = u64::MAX;

/// Commands sent to the background `MoshWorker` over a bounded `sync_channel`.
#[derive(Debug)]
pub enum WorkerCommand {
    LoadCompiled {
        generation: u64,
        compiled: CompiledM4v,
        width: u32,
        height: u32,
    },
    LoadM4v {
        generation: u64,
        m4v_bytes: Vec<u8>,
        width: u32,
        height: u32,
    },
    SetPrerenderYuv {
        generation: u64,
        yuv_path: PathBuf,
    },
    WakeScrub,
    ClearCache,
    SetCacheLimit { max_bytes: usize },
    Shutdown,
}

/// Telemetry snapshot emitted by `MoshWorker`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WorkerTelemetry {
    pub frames_decoded: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub cache_evictions: u64,
    pub cache_bytes: usize,
    pub scrub_coalesced_count: u64,
    pub last_decode_ms: f64,
}

/// Events produced by `MoshWorker` for the UI/controller.
#[derive(Debug, Clone)]
pub enum WorkerEvent {
    FrameReady {
        generation: u64,
        frame: u64,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    Telemetry(WorkerTelemetry),
    Error(String),
}

/// Background decoding & scrubbing engine with bounded `sync_channel`, `AtomicU64` scrub coalescing,
/// `PersistentM4vDecoder` (zero per-frame process spawn), and O(1) Raw-YUV seek.
pub struct MoshWorker {
    tx: SyncSender<WorkerCommand>,
    pending_scrub: Arc<AtomicU64>,
    scrub_coalesced: Arc<AtomicU64>,
    handle: Option<JoinHandle<()>>,
}

impl MoshWorker {
    /// Spawns a new `MoshWorker` with a bounded command queue and 256 MiB YUV420p LRU cache.
    pub fn spawn(channel_capacity: usize) -> (Self, Receiver<WorkerEvent>) {
        Self::spawn_with_cache_limit(channel_capacity, MAX_CACHE_BYTES)
    }

    /// Spawns a `MoshWorker` with a custom LRU cache byte limit (useful for testing).
    pub fn spawn_with_cache_limit(
        channel_capacity: usize,
        max_cache_bytes: usize,
    ) -> (Self, Receiver<WorkerEvent>) {
        let (cmd_tx, cmd_rx) = mpsc::sync_channel::<WorkerCommand>(channel_capacity.max(1));
        let (evt_tx, evt_rx) = mpsc::channel::<WorkerEvent>();

        let pending_scrub = Arc::new(AtomicU64::new(NO_PENDING_SCRUB));
        let scrub_coalesced = Arc::new(AtomicU64::new(0));

        let pending_clone = Arc::clone(&pending_scrub);
        let coalesced_clone = Arc::clone(&scrub_coalesced);

        let handle = thread::Builder::new()
            .name("moshy-worker".into())
            .spawn(move || {
                worker_loop(
                    cmd_rx,
                    evt_tx,
                    pending_clone,
                    coalesced_clone,
                    max_cache_bytes,
                );
            })
            .expect("Failed to spawn moshy-worker thread");

        (
            Self {
                tx: cmd_tx,
                pending_scrub,
                scrub_coalesced,
                handle: Some(handle),
            },
            evt_rx,
        )
    }

    /// Loads a compiled `.m4v` stream directly for `PersistentM4vDecoder`.
    pub fn load_compiled(
        &self,
        generation: u64,
        compiled: CompiledM4v,
        width: u32,
        height: u32,
    ) -> Result<()> {
        self.tx
            .send(WorkerCommand::LoadCompiled {
                generation,
                compiled,
                width,
                height,
            })
            .map_err(|_| MoshyError::WorkerDisconnected)
    }

    /// Loads raw `.m4v` bytes for the given timeline `generation`.
    pub fn load_m4v(
        &self,
        generation: u64,
        m4v_bytes: Vec<u8>,
        width: u32,
        height: u32,
    ) -> Result<()> {
        self.tx
            .send(WorkerCommand::LoadM4v {
                generation,
                m4v_bytes,
                width,
                height,
            })
            .map_err(|_| MoshyError::WorkerDisconnected)
    }

    /// Registers a completed Raw-YUV420p prerender file for O(1) instant random-access seek (<1ms).
    pub fn set_prerender_yuv(&self, generation: u64, yuv_path: PathBuf) -> Result<()> {
        self.tx
            .send(WorkerCommand::SetPrerenderYuv {
                generation,
                yuv_path,
            })
            .map_err(|_| MoshyError::WorkerDisconnected)
    }

    /// Requests scrubbing to `frame`. Rapid calls coalesce via `AtomicU64` (latest-wins).
    pub fn request_scrub(&self, frame: u64) -> Result<()> {
        let prev = self.pending_scrub.swap(frame, Ordering::SeqCst);
        if prev != NO_PENDING_SCRUB {
            self.scrub_coalesced.fetch_add(1, Ordering::Relaxed);
        }
        match self.tx.try_send(WorkerCommand::WakeScrub) {
            Ok(()) | Err(TrySendError::Full(_)) => Ok(()),
            Err(TrySendError::Disconnected(_)) => Err(MoshyError::WorkerDisconnected),
        }
    }

    /// Clears the YUV420p LRU cache.
    pub fn clear_cache(&self) -> Result<()> {
        self.tx
            .send(WorkerCommand::ClearCache)
            .map_err(|_| MoshyError::WorkerDisconnected)
    }

    /// Updates the YUV420p LRU cache byte limit dynamically (evicting oldest entries if needed).
    pub fn set_cache_limit(&self, max_bytes: usize) -> Result<()> {
        self.tx
            .send(WorkerCommand::SetCacheLimit { max_bytes })
            .map_err(|_| MoshyError::WorkerDisconnected)
    }

    /// Returns total number of coalesced scrub requests observed so far.
    pub fn coalesced_scrubs(&self) -> u64 {
        self.scrub_coalesced.load(Ordering::Relaxed)
    }

    /// Shuts down the worker thread cleanly and waits for it to exit.
    pub fn shutdown(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = self.tx.send(WorkerCommand::Shutdown);
            let _ = handle.join();
        }
    }
}

impl Drop for MoshWorker {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct ActiveStream {
    generation: u64,
    compiled: CompiledM4v,
    width: u32,
    height: u32,
    prerender_yuv: Option<PathBuf>,
}

fn process_cmd(
    cmd: WorkerCommand,
    active: &mut Option<ActiveStream>,
    cache: &mut YuvLruCache,
    persistent: &mut PersistentM4vDecoder,
) -> bool {
    match cmd {
        WorkerCommand::LoadCompiled {
            generation,
            compiled,
            width,
            height,
        } => {
            persistent.reset();
            *active = Some(ActiveStream {
                generation,
                compiled,
                width,
                height,
                prerender_yuv: None,
            });
            false
        }
        WorkerCommand::LoadM4v {
            generation,
            m4v_bytes,
            width,
            height,
        } => {
            persistent.reset();
            if let Ok(parsed) = parse_m4v_stream(&m4v_bytes) {
                let compiled = CompiledM4v {
                    header: parsed.vos_vo_vol_header,
                    frames: parsed.frames.into_iter().map(|f| f.data).collect(),
                    frame_badges: Vec::new(),
                };
                *active = Some(ActiveStream {
                    generation,
                    compiled,
                    width,
                    height,
                    prerender_yuv: None,
                });
            }
            false
        }
        WorkerCommand::SetPrerenderYuv {
            generation,
            yuv_path,
        } => {
            if let Some(ref mut st) = active {
                if st.generation == generation {
                    st.prerender_yuv = Some(yuv_path);
                }
            }
            false
        }
        WorkerCommand::WakeScrub => false,
        WorkerCommand::ClearCache => {
            cache.clear();
            false
        }
        WorkerCommand::SetCacheLimit { max_bytes } => {
            cache.set_max_bytes(max_bytes);
            false
        }
        WorkerCommand::Shutdown => true,
    }
}

fn worker_loop(
    cmd_rx: Receiver<WorkerCommand>,
    evt_tx: mpsc::Sender<WorkerEvent>,
    pending_scrub: Arc<AtomicU64>,
    scrub_coalesced: Arc<AtomicU64>,
    max_cache_bytes: usize,
) {
    let pool = Arc::new(BufferPool::new(64));
    let mut cache = YuvLruCache::new(max_cache_bytes, Arc::clone(&pool));
    let mut persistent = PersistentM4vDecoder::new();
    let mut active: Option<ActiveStream> = None;
    let mut frames_decoded: u64 = 0;
    let mut last_decode_ms: f64 = 0.0;

    while let Ok(first_cmd) = cmd_rx.recv() {
        let mut should_exit = process_cmd(first_cmd, &mut active, &mut cache, &mut persistent);
        if !should_exit {
            while let Ok(next_cmd) = cmd_rx.try_recv() {
                if process_cmd(next_cmd, &mut active, &mut cache, &mut persistent) {
                    should_exit = true;
                    break;
                }
            }
        }

        if should_exit {
            break;
        }

        // Coalesced scrub: always take the latest requested frame.
        let target_frame = pending_scrub.swap(NO_PENDING_SCRUB, Ordering::SeqCst);
        if target_frame == NO_PENDING_SCRUB {
            continue;
        }

        let Some(ref stream) = active else {
            continue;
        };

        let key = (stream.generation, target_frame);
        if cache.get(key).is_none() {
            let t0 = Instant::now();
            // Fast path 1: O(1) seek in Raw-YUV420p prerender file (<1ms)
            if let Some(ref yuv_path) = stream.prerender_yuv {
                match read_raw_yuv_frame(
                    yuv_path,
                    target_frame,
                    stream.width,
                    stream.height,
                    &pool,
                ) {
                    Ok(frame) => {
                        last_decode_ms = t0.elapsed().as_secs_f64() * 1000.0;
                        frames_decoded += 1;
                        cache.insert(key, frame);
                    }
                    Err(e) => {
                        let _ = evt_tx.send(WorkerEvent::Error(e.to_string()));
                        continue;
                    }
                }
            } else {
                // Fast path 2: Persistent streaming ffmpeg decoder (no per-frame process spawn!)
                match persistent.decode_frame(
                    &stream.compiled,
                    stream.generation,
                    target_frame as usize,
                    stream.width,
                    stream.height,
                    &pool,
                    &mut cache,
                ) {
                    Ok(()) => {
                        last_decode_ms = t0.elapsed().as_secs_f64() * 1000.0;
                        frames_decoded += 1;
                    }
                    Err(e) => {
                        let _ = evt_tx.send(WorkerEvent::Error(e.to_string()));
                        continue;
                    }
                }
            }
        }

        if let Some(yuv_frame) = cache.get(key) {
            let mut rgba = Vec::new();
            match yuv_frame.to_rgba(&mut rgba) {
                Ok(()) => {
                    let _ = evt_tx.send(WorkerEvent::FrameReady {
                        generation: stream.generation,
                        frame: target_frame,
                        width: yuv_frame.width,
                        height: yuv_frame.height,
                        rgba,
                    });
                }
                Err(e) => {
                    let _ = evt_tx.send(WorkerEvent::Error(e.to_string()));
                }
            }
        } else {
            let _ = evt_tx.send(WorkerEvent::Error(format!(
                "Requested frame {} out of range for generation {}",
                target_frame, stream.generation
            )));
        }

        let telemetry = WorkerTelemetry {
            frames_decoded,
            cache_hits: cache.hits,
            cache_misses: cache.misses,
            cache_evictions: cache.evictions,
            cache_bytes: cache.current_bytes(),
            scrub_coalesced_count: scrub_coalesced.load(Ordering::Relaxed),
            last_decode_ms,
        };
        let _ = evt_tx.send(WorkerEvent::Telemetry(telemetry));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::{transcode_to_avi, TranscodeProfile};
    use crate::mosh_vm::compile_stream;
    use crate::mpeg4::parse_avi_mpeg4;
    use crate::process::run_command_capture;

    #[test]
    fn worker_coalesces_rapid_scrubs_and_delivers_latest_frame() {
        let dir = tempfile::tempdir().unwrap();
        let src_mp4 = dir.path().join("src.mp4");
        let avi_path = dir.path().join("proxy.avi");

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
                "testsrc=size=64x64:rate=10:duration=0.5",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                src_mp4.to_str().unwrap(),
            ],
        )
        .unwrap();

        transcode_to_avi(
            &src_mp4,
            &avi_path,
            &TranscodeProfile::FullResAvi {
                width: 64,
                height: 64,
                fps_num: 10,
                fps_den: 1,
                gop_size: 10,
                qscale: 4,
            },
        )
        .unwrap();

        let avi_bytes = std::fs::read(&avi_path).unwrap();
        let stream = parse_avi_mpeg4(&avi_bytes).unwrap();
        let compiled = compile_stream(&stream, &[]).unwrap();

        let (mut worker, rx) = MoshWorker::spawn(4);
        worker.load_compiled(1, compiled, 64, 64).unwrap();

        // Burst of scrub requests before worker processes them
        for f in 0..=4 {
            worker.request_scrub(f).unwrap();
        }

        let mut got_frame_4 = false;
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(WorkerEvent::FrameReady {
                generation,
                frame,
                width,
                height,
                rgba,
            }) = rx.recv_timeout(std::time::Duration::from_millis(200))
            {
                assert_eq!(generation, 1);
                assert_eq!(width, 64);
                assert_eq!(height, 64);
                assert_eq!(rgba.len(), 64 * 64 * 4);
                if frame == 4 {
                    got_frame_4 = true;
                    break;
                }
            }
        }
        assert!(got_frame_4, "Expected worker to deliver frame 4");

        // Now scrub to frame 2 -> should be a fast LRU cache hit!
        worker.request_scrub(2).unwrap();
        let mut got_frame_2 = false;
        let deadline2 = Instant::now() + std::time::Duration::from_secs(2);
        while Instant::now() < deadline2 {
            if let Ok(WorkerEvent::FrameReady { frame: 2, .. }) =
                rx.recv_timeout(std::time::Duration::from_millis(200))
            {
                got_frame_2 = true;
                break;
            }
        }
        assert!(got_frame_2, "Expected cached frame 2");
        worker.shutdown();
    }
}
