# Moshy Architecture

**Moshy** is a desktop non-destructive datamosh video editor for **Windows 11**, built with **Rust**, **Slint**, and external **FFmpeg / FFprobe** CLI tools.

---

## 1. Cargo Workspace Structure

The repository is split into two crates with strict responsibility boundaries:

- **`crates/moshy-core`** — Pure headless core library **with zero dependency on Slint or GUI frameworks**:
  - `project.rs` — `.moshy` JSON project model (`MoshyProject`, `TargetFormat`, `VideoClip` with `reversed`/`speed`/`retimed_proxy_avi_path`, `MoshEffectClip` with `fade_in_frames`/`fade_out_frames` and `envelope_weight()`, `MoshEffectKind`, `BakedIFrame`, `UndoStack`).
  - `mpeg4.rs` — RIFF/AVI and MPEG-4 Part 2 (`XVID`) elementary stream parser (`parse_avi_mpeg4`, `Mpeg4Stream`, VOP start code `00 00 01 B6`, I-VOP / P-VOP classification, motion vector scaling, and deterministic VOP-header-safe byte glitching).
  - `mosh_vm.rs` — Non-destructive datamosh virtual machine (`compile_project_with_black`, `compile_project_for_export`, `Multi-FX Layering` ordered by `(layer, start_frame)`, `DropIFrame`, `HoldPFrame`, `MotionVectorBoost`, `ByteGlitch`, `MotionTransfer`, `BakedIFrame`, and `envelope_weight` scaling).
  - `media.rs` — Media probing (`probe_media`), proxy & full-res AVI transcoding (`transcode_to_avi`), retimed AVI generation (`transcode_retimed_to_avi`), and WAV audio extraction (`extract_audio_wav`).
  - `decoder.rs` — Persistent low-delay MPEG-4 pipe decoder (`PersistentM4vDecoder`), single-frame decoding (`decode_single_frame_m4v`), `BakedIFrame` encoding (`encode_yuv420p_to_ivop`), cancellable Raw YUV420p prerendering (`prerender_raw_yuv_cancellable`), and final MP4 export with audio (`export_mp4_with_audio`).
  - `cache.rs` — `BufferPool` and bounded LRU RGBA cache with YUV420p-to-RGBA conversion.
  - `worker.rs` — Background `MoshWorker` with bounded channels and atomic frame coalescing (`DecodeLatestFrame`) for lag-free scrubbing.
  - `audio.rs` — Real-time synchronized PCM audio playback (`44100 Hz`, stereo, `i16`) via `rodio` (`AudioEngine`, `TimelineAudioSource`) with `reversed`/`speed` retiming (`map_retimed_sample_index`) and timeline WAV mixdown (`render_timeline_audio_wav`).
  - `process.rs` — Safe subprocess execution (`CREATE_NO_WINDOW = 0x0800_0000`, RAII `ChildGuard`), hardware encoder detection (`detect_h264_encoder` for `h264_nvenc` / `libx264`), autonomous app directory layout (`resolve_app_base_dir`, `ensure_app_dirs`), and priority `ffmpeg`/`ffprobe` binary resolution.
  - `perf.rs` & `error.rs` — System RAM telemetry and typed `MoshyError` definitions.

- **`crates/moshy-ui`** — Desktop shell (binary crate) depending on `moshy-core` and Slint:
  - `ui/*.slint` — Declarative UI (`main.slint`, `topbar.slint`, `canvas.slint`, `viewport_bg.slint`, `player_bar.slint`, `fx_popover.slint`, `clip_popover.slint`, `context_menu.slint`, `icons.slint`).
  - `src/app_state.rs` — Application state, timeline editing, undo/redo, 45s atomic autosave for persisted projects (`AUTOSAVE_INTERVAL`), and background job coordination.
  - `src/canvas.rs` & `src/timeline_items.rs` — Infinite 2D TouchDesigner-style pan/zoom camera, adaptive grid, snapping, non-overlapping clip collision clamping, and FX fade handle hit-testing.
  - `src/playback.rs` — Frame-accurate playback and J-K-L shuttle controller (`-4x`..`4x`) with `HH:MM:SS:FF` timecode formatting.
  - `src/recent_projects.rs` — `RecentProjectsStore` (`MAX_RECENT_PROJECTS = 8`) stored in `<app_dir>\recent_projects.json` with one-time migration from `%APPDATA%\Moshy\recent_projects.json`.
  - `src/updater.rs` — Startup `.moshy` CLI argument parser (`find_startup_moshy_file`) and silent Inno Setup update launcher (`launch_installer_update`).
  - `src/clipboard_win.rs`, `src/file_drop_win.rs`, `src/win_backdrop.rs` — Windows 11 native `CF_HDROP` paste, Explorer drag-and-drop, frameless window dragging, and DWM rounded corners/dark mode.

This separation allows the entire bitstream, VM, retiming, and audio pipeline to be verified headlessly via `cargo test -p moshy-core`.

---

## 2. External `ffmpeg` / `ffprobe` CLI Pipeline

Instead of C bindings (`ffmpeg-next`), which complicate Windows MSVC builds and tie binaries to external DLL ABIs, Moshy invokes **`ffmpeg.exe` and `ffprobe.exe` via `std::process::Command`**:

- All child processes are spawned with `CREATE_NO_WINDOW` (`0x0800_0000`) and wrapped in `ChildGuard` (`kill()` + `wait()` on `Drop`) to prevent console flashes and zombie processes.
- Binary lookup priority (`resolve_tool_binary`):
  1. `<exe_dir>\bin\<tool>.exe`
  2. `<exe_dir>\<tool>.exe`
  3. `<app_dir>\bin\<tool>.exe`
  4. System `PATH`

---

## 3. Intermediate `AVI + MPEG-4 Part 2 (XVID)` Stream

Datamoshing requires frame-exact control over `I-VOP` keyframes and `P-VOP` delta frames without B-frames or automatic scene-cut keyframes. Both proxy and full-res export streams are transcoded using a strict CFR profile:

```text
-c:v mpeg4 -vtag XVID -bf 0 -g 999999 -sc_threshold 0 -fps_mode cfr -pix_fmt yuv420p -an
```

- **`-c:v mpeg4 -vtag XVID`** — MPEG-4 Part 2 with clean `00 00 01 B6` VOP headers for fast indexing and direct bitstream manipulation.
- **`-bf 0`** — Disables B-frames so every non-keyframe depends strictly on the preceding frame.
- **`-g 999999 -sc_threshold 0`** — Prevents automatic scene-cut I-frames, keeping keyframes only at explicit clip boundaries or `BakedIFrame` positions.
- **1:1 Frame Index Parity** — Proxy streams (`540p` or quality-scaled) and full-res export streams share identical CFR `fps_num / fps_den` and frame counts, ensuring `source_in_frame`, `duration_frames`, and `MoshEffectClip` ranges match between preview and final export.
- **Clip Retiming** — When `reversed` or `speed != 1.0` is enabled on a `VideoClip`, `transcode_retimed_to_avi` rebuilds the MPEG-4 stream with `reverse` / `setpts=PTS/{speed}` filters so motion vectors remain physically valid in the new direction and speed.

---

## 4. Non-Destructive Datamosh VM (`mosh_vm`)

Source AVI files on disk are **never modified**. `mosh_vm::compile_project_with_black` / `compile_project_for_export` evaluates the timeline into a compiled elementary stream (`CompiledM4v`) with per-frame `FrameBadge` telemetry:

- **`DropIFrame`** — Drops I-frames in the effect zone (or at clip cuts) and repeats the previous P-frame.
- **`HoldPFrame`** — Freezes and repeats a selected P-frame across the effect interval.
- **`MotionVectorBoost`** — Scales MPEG-4 motion vectors inside P-VOP macroblocks.
- **`ByteGlitch`** — Applies deterministic payload mutations to P-frames while preserving VOP headers and avoiding false `00 00 01` start codes.
- **`MotionTransfer`** — Injects motion vectors from a donor clip (e.g., on another layer) into the target clip.
- **`BakedIFrame`** — Replaces a specific timeline frame with a pre-encoded I-VOP keyframe (protected from `DropIFrame`).
- **Multi-FX Layering & Envelopes** — Effects across different layers stack deterministically in `(layer, start_frame)` order, scaled by `MoshEffectClip::envelope_weight(frame)` (`Fade In / Fade Out`).

---

## 5. `.moshy` Project Format (Version 1)

`.moshy` files are human-readable JSON documents (`CURRENT_PROJECT_VERSION = 1`) with backward compatibility enforced via `#[serde(default)]` on all added fields:

- **`target_format: Option<TargetFormat>`** (`width`, `height`, `fps_num`, `fps_den`) — Automatically locked to the first imported video clip. Subsequent clips are scaled and conformed to this CFR format.
- **`clips: Vec<VideoClip>`** — Timeline clips with `timeline_start_frame`, `source_in_frame`, `duration_frames`, `layer`, `drop_leading_iframe`, `reversed`, `speed`, `retimed_proxy_avi_path`, and `audio_wav_path`.
- **`effects: Vec<MoshEffectClip>`** — Non-destructive effect intervals with `layer`, `enabled`, `fade_in_frames`, `fade_out_frames`, and `MoshEffectKind`.
- **`baked_frames: Vec<BakedIFrame>`** — Frozen I-VOP keyframes baked from glitched frames.

---

## 6. Windows 11 Deployment & Offline Installer

- **Autonomous Directory Layout (`resolve_app_base_dir`):**
  - Installed builds use the directory containing `Moshy.exe` (`%LOCALAPPDATA%\Programs\Moshy`); development builds running from `target\debug` or `target\release` also target `%LOCALAPPDATA%\Programs\Moshy`.
  - Automatically creates `bin\`, `Projects\`, `Cache\`, and stores `recent_projects.json` at the app root.
- **Offline Installer (`installer/moshy.iss` + `scripts/build_installer.ps1`):**
  - Packages `Moshy.exe`, `ffmpeg.exe`, and `ffprobe.exe` into `Moshy-Setup-x64.exe` with `LZMA2/ultra64` compression, per-user installation (`PrivilegesRequired=lowest`, no UAC), `.moshy` Explorer file associations (`HKCU\Software\Classes`), and seamless updates preserving user projects and recent history.
