# Moshy

**Moshy** is a non-destructive, node-canvas datamosh video editor for **Windows 11**, built with **Rust**, **Slint**, and **FFmpeg** (MPEG-4 Part 2 / XVID bitstream manipulation).

---

## Features

- **Non-Destructive Datamosh VM (`moshy-core`):** Source clips are never overwritten; all effects are compiled on the fly into an MPEG-4 Part 2 bitstream.
- **Datamosh Effect Suite:**
  - `Drop I-Frame` — classic bloom / smear across scene cuts.
  - `Hold P-Frame` — freeze and repeat motion vectors across an interval.
  - `Motion Vector Boost` — amplify or invert MPEG-4 motion vectors.
  - `Byte Glitch` — deterministic P-frame payload corruption with VOP header preservation.
  - `Motion Transfer` — inject motion vectors from a donor clip onto a target clip.
  - `Bake to I-Frame` — freeze the current glitched frame into a clean keyframe.
- **Multi-FX Layering & Envelopes:** Stack multiple effects across layers with interactive `Fade In / Fade Out` corner handles and envelope curves.
- **Clip Retiming & Synchronized Audio:** Reverse and speed-scale (`0.25x`–`4.0x`) video clips with retimed motion vectors and synchronized PCM audio playback (`rodio`) + MP4 export.
- **Infinite 2D Canvas UI (`moshy-ui`):** TouchDesigner-inspired infinite pan/zoom timeline overlaid on a full-window video preview, J-K-L shuttle playback, Raw YUV prerendering (`Enter`), Drag & Drop from Explorer, `Ctrl+V` clipboard file import, Recent Projects, and atomic 45s autosave.
- **Portable & Offline Installer:** Ships as a self-contained Windows 11 installer (`Moshy-Setup-x64.exe`) bundling `Moshy.exe`, `ffmpeg.exe`, `ffprobe.exe`, and `.moshy` file associations.

---

## Architecture

```text
moshy/
├── crates/
│   ├── moshy-core/     # Headless datamosh VM, AVI/MPEG-4 parser, FFmpeg/FFprobe CLI wrapper, audio mixer, preview & export
│   └── moshy-ui/       # Slint GUI, infinite 2D canvas, playback/shuttle controller, recent projects, autosave, updater
├── installer/
│   └── moshy.iss       # Inno Setup 6 offline installer script
└── scripts/
    └── build_installer.ps1
```

---

## Requirements

- **Windows 11 (x64)**
- **Rust** toolchain (edition 2021, MSVC)
- **FFmpeg** & **FFprobe** (`ffmpeg.exe`, `ffprobe.exe` in `PATH`, `dist/bin/`, or `<app_dir>/bin/`)
- **Inno Setup 6** (`ISCC.exe`, optional — required only to build `Moshy-Setup-x64.exe`)

---

## Building from Source

```powershell
# Run tests
cargo test --workspace

# Run clippy
cargo clippy --workspace --all-targets -- -D warnings

# Run the editor
cargo run --release -p moshy-ui
```

---

## Building the Windows Installer

Place `ffmpeg.exe` and `ffprobe.exe` in `dist\bin\` (or have them in `PATH` / `%LOCALAPPDATA%\Programs\Moshy\bin`), then run:

```powershell
.\scripts\build_installer.ps1
```

This compiles the release binary, stages `Moshy.exe` + `ffmpeg.exe` + `ffprobe.exe`, and builds `dist\Moshy-Setup-x64.exe`.

---

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Space` / `K` | Play / Pause |
| `J` / `L` | Shuttle Reverse / Forward (`-4x`..`4x`) |
| `Left` / `Right` | Step ±1 frame (`Shift` for ±5s) |
| `Home` / `End` | Jump to start / end |
| `Enter` | Prerender Raw YUV cache |
| `Ctrl+B` | Split clip or FX at playhead |
| `Delete` | Delete selected clip or FX |
| `Ctrl+Z` / `Ctrl+Y` | Undo / Redo |
| `Ctrl+N` / `Ctrl+O` / `Ctrl+S` | New / Open / Save `.moshy` |
| `Ctrl+I` / `Ctrl+V` | Import / Paste video file |
| `Ctrl+Shift+S` | Export MP4 |
| `2×Ctrl` | Focus timeline |

---

## License

GNU GPLv3
