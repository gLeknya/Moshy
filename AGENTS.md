# Руководство для AI-агентов (AGENTS.md)

Этот документ описывает архитектуру, жёсткие границы ответственности, правила производительности/безопасности и критерии приёмки (Definition of Done) для кодовой базы **Moshy**.

---

## 1. Обзор проекта и стек

- **Назначение:** **Moshy** — десктопный нелинейный датамош-видеоредактор под **Windows 11**.
- **Стек:**
  - **Rust** (Cargo Workspace, edition `2021`, `resolver = "2"` в корневом `Cargo.toml`) с двумя крейтами: `crates/moshy-core` и `crates/moshy-ui`.
  - **Slint** (`slint = "1.9"`, `slint-build = "1.9"`) — декларативный GUI (`crates/moshy-ui/ui/*.slint`, компиляция через `crates/moshy-ui/build.rs`).
  - **Внешний CLI `ffmpeg` / `ffprobe`** через `std::process::Command` (`crates/moshy-core/src/ffmpeg.rs`). Использование C-биндингов (`ffmpeg-next`) **запрещено** во избежание усложнения сборки под Windows MSVC и привязки к ABI внешних DLL.
- **Формат проектов `.moshy`:**
  - Версионированный JSON (`CURRENT_PROJECT_VERSION = 1` в `crates/moshy-core/src/project.rs`, структура `MoshyProject`).
  - Эталонное разрешение и FPS проекта (`MoshyProject::target_format: Option<TimelineFormat>`) фиксируются автоматически по первому добавленному видеоклипу (`MediaAsset` через `MoshyProject::add_asset` и `media::import_asset_into_project`). Все последующие ассеты при генерации proxy/full-res приводятся к `target_format`.

---

## 2. Архитектурные границы (Strict Boundaries)

### `crates/moshy-core` — чистое headless-ядро
- **Без зависимости от `slint` и GUI** (проверять `crates/moshy-core/Cargo.toml`).
- Вся доменная логика сосредоточена здесь и должна полностью тестироваться через `cargo test` в headless-режиме:
  - `project.rs` — модель `.moshy` (`MoshyProject`, `LayerState`, `layers: BTreeMap<i32, LayerState>`, `TimelineFormat`, `MediaAsset`, `VideoClip` с `reversed`/`speed`/`retimed_proxy_avi_path`, `MoshEffectClip` с `fade_in_frames`/`fade_out_frames` и `envelope_weight()`, `MoshEffectKind` включая `MotionTransfer`, `BakedIFrame`, `AudioTrack`, `AudioClip`, `ProjectError`). Удаление последнего клипа (`remove_clip`) автоматически сбрасывает `target_format = None`.
  - `bitstream/avi.rs` — парсер и сборщик RIFF/AVI (`AviStream`, `RawVideoPacket`, `AviIndexEntry`, `build_avi_bytes`, `write_avi_from_packets`, `build_minimal_hdrl`, пересчёт `RIFF`, `movi`, `idx1`, `avih.dwTotalFrames`, `strh.dwLength`).
  - `bitstream/mpeg4.rs` — парсинг заголовков VOL/VOP MPEG-4 Part 2 (`VOP_START_CODE = [0x00, 0x00, 0x01, 0xB6]`, `detect_frame_type`, `parse_vol_header`, `VolHeaderInfo`), масштабирование векторов движения (`apply_motion_vector_boost`, `MotionBoostOutcome`) и контролируемые мутации P-кадров (`apply_controlled_byte_glitch`, `ByteGlitchParams`) без повреждения VOP-заголовка и без генерации ложных стартовых кодов `00 00 01`.
  - `mosh_vm.rs` — недеструктивная виртуальная машина датамошинга (`compile_project_with_black`, `compile_project_for_export`, `Multi-FX Layering` по `(layer, start_frame)`, огибающие `envelope_weight`, `MotionTransfer`, `BakedIFrame` с защитой от `DropIFrame`). Исходные AVI-файлы на диске никогда не модифицируются.
  - `process.rs` — безопасный запуск `ffmpeg`/`ffprobe` (`CREATE_NO_WINDOW = 0x0800_0000`, `ChildGuard`), автономная структура директорий (`resolve_app_base_dir`, `ensure_app_dirs` -> `bin/`, `Projects/`, `Cache/`), переопределения путей из настроек (`set_ffmpeg_override`, `set_ffprobe_override`) и приоритетный поиск бинарников (`override` -> `<exe_dir>\bin\` -> `<exe_dir>\` -> `<app_dir>\bin\` -> `PATH`).
  - `media.rs` — инспекция медиафайлов (`probe_video`, `ProbedMedia`), расчёт чётных размеров (`compute_transcode_dimensions`), генерация промежуточных и ретайм-потоков (`transcode_to_mosh_avi`, `transcode_retimed_to_avi`, `TranscodeMode`, `ProjectCacheDirs`, `import_asset_into_project`).
  - `cache.rs` / `worker.rs` — `YuvLruCache` с динамическим изменением лимита (`set_max_bytes`, `WorkerCommand::SetCacheLimit`).
  - `preview.rs` — потоковый декодер предпросмотра (`PreviewEngine`, `PreviewOptions`, `DecodedFrame`), батч-декодирование от ближайшего предыдущего ключевого `I`-кадра с окном `lookahead_frames` и LRU-кэшем RGBA.
  - `export.rs` — финальный рендер и кодирование в MP4 (`export_project`, `ExportSettings`, прогресс через `ffmpeg -progress pipe:1`).
  - `audio.rs` — синхронное воспроизведение PCM-аудио (`44100 Hz`, стерео, `i16`) через `rodio` (`AudioEngine`, `TimelineAudioSource`) с поддержкой `reversed`/`speed` (`map_retimed_sample_index`) и рендер финального аудиомикса `render_timeline_audio_wav` для экспорта MP4 (`export_mp4_with_audio`).
  - `error.rs` — единый тип ошибок ядра `MoshyError`.

### `crates/moshy-ui` — только GUI и фоновый воркер
- Содержит Slint-разметку (`ui/main.slint`, `ui/topbar.slint`, `ui/canvas.slint`, `ui/track_headers.slint`, `ui/player_bar.slint`, `ui/fx_popover.slint`, `ui/clip_popover.slint`, `ui/context_menu.slint`, `ui/settings_modal.slint`), управление состоянием в `src/app_state.rs` (`AppState`), настройки и RU/EN-локализацию в `src/settings.rs` (`AppSettings`, `<app_dir>\settings.json`, `calculate_dir_size_bytes`, `clear_dir_contents`), историю недавних проектов в `src/recent_projects.rs` (`RecentProjectsStore`, `MAX_RECENT_PROJECTS = 8`, `<app_dir>\recent_projects.json` с миграцией из `%APPDATA%\Moshy\recent_projects.json`), атомарное автосохранение с настраиваемым интервалом (`autosave_enabled`, `autosave_interval_secs`, строго только при `project_path.is_some()` и `dirty == true` без активного перетаскивания), Drag & Drop из Проводника в `src/file_drop_win.rs` (`SetWindowSubclass`, `ChangeWindowMessageFilterEx`, `EnumChildWindows`, `DragQueryPoint`, подключение строго после `ui.show()`), модуль обновления `src/updater.rs` (`launch_installer_update`, `find_startup_moshy_file`, `check_github_update`), нативные диалоги (`rfd`) в `src/main.rs` и Offline-установщик (`installer/moshy.iss` + `scripts/build_installer.ps1`, упаковывающий `Moshy.exe` и `dist\staging\bin\{ffmpeg.exe,ffprobe.exe}` со сжатием `LZMA2/ultra64`).
- **Запрещено** размещать бизнес-логику редактирования битовых потоков, парсинга AVI/MPEG-4 или оценки таймлайна внутри UI-компонентов или `.slint`-обработчиков. UI отправляет намерения пользователя в `moshy_core::worker::MoshWorker` и отображает присланные `WorkerEvent`.

### Синхронизация Proxy и Full-Res
- Оба промежуточных `.avi` в кэше проекта (`ProjectCacheDirs`: `<stem>_cache/proxy/<asset_id>.avi` с `DEFAULT_PROXY_MAX_HEIGHT = 540` и `<stem>_cache/fullres/<asset_id>.avi`) кодируются функцией `media::transcode_to_mosh_avi` со строгим профилем:
  ```text
  -r <fps_num>/<fps_den> -fps_mode cfr -c:v mpeg4 -vtag XVID -bf 0 -g 999999 -sc_threshold 0 -q:v 3 -pix_fmt yuv420p -an
  ```
- Оба потока обязаны иметь **идентичный CFR FPS** и **строгое 1:1 соответствие номеров кадров (`frame_index`)**, а также чётные ширину и высоту (`compute_transcode_dimensions`), чтобы индексы `source_in_frame`, `source_out_frame` и диапазоны `MoshEffectClip` совпадали в превью и при финальном экспорте.

### Обратная совместимость `.moshy`
- При добавлении любых новых полей в структуры модели проекта в `crates/moshy-core/src/project.rs` (`MoshyProject`, `MediaAsset`, `VideoClip`, `MoshEffectClip`, `AudioTrack`, `AudioClip`) **обязательно** использовать `#[serde(default)]` (или `#[serde(default = "...")]`), как уже сделано для `MoshyProject::audio_tracks`, `MediaAsset::fullres_avi_path`, `AudioTrack::{muted, gain, clips}` и `AudioClip::volume`. Существующие `.moshy` файлы версии `1` без новых полей должны открываться без миграции и ошибок десериализации.

---

## 3. Правила оптимизации, многопоточности и защиты от утечек памяти

1. **Никаких блокировок UI-потока Slint:**
   - Все тяжёлые и I/O-операции (`import_asset_into_project`, загрузка `AviStream`, `evaluate_timeline_from_streams`, `PreviewEngine::get_frame`, `export_project`) выполняются строго в фоновом потоке `moshy-engine-worker` (`crates/moshy-ui/src/engine_worker.rs`).
   - Обновление свойств и моделей `MoshyApp` из фоновых потоков выполняется исключительно через `slint::invoke_from_event_loop` (с захватом `slint::Weak<MoshyApp>`), как реализовано в `src/main.rs`.

2. **Ограниченные каналы и Frame Coalescing:**
   - Для связи UI-потока и `worker_loop` используется ограниченный канал `std::sync::mpsc::sync_channel::<WorkerCommand>(WORKER_CHANNEL_CAPACITY)` (`WORKER_CHANNEL_CAPACITY = 64`), чтобы исключить неограниченное накопление команд в памяти.
   - Запросы кадров при скраббинге (`scrub-to-frame`) и воспроизведении **обязаны схлопываться (frame coalescing)** через `Arc<AtomicU64>` (`EngineHandle::latest_requested_frame` и `latest_frame_seq` + `try_send(WorkerCommand::DecodeLatestFrame { seq })`): воркер дренирует накопившиеся `DecodeLatestFrame` и декодирует только последний актуальный `frame_index`, не копя очередь устаревших RGBA-буферов в RAM.

3. **Контроль кэша и ресурсов ОС:**
   - **Лимит памяти превью:** кэш декодированных RGBA-кадров в `PreviewEngine` (`crates/moshy-core/src/preview.rs`) обязан строго соблюдать байтовый бюджет `PreviewOptions::max_cache_bytes` (по умолчанию `DEFAULT_MAX_CACHE_BYTES = 256 * 1024 * 1024`) через `lru::LruCache` и счётчик `current_cache_bytes`, а также сбрасываться при `update_timeline` и изменении `show_motion_vectors`.
   - **Безопасный запуск `ffmpeg` / `ffprobe` на Windows:**
     - Все дочерние процессы должны создаваться исключительно через `ffmpeg::new_ffmpeg_command`, который выставляет флаг `CREATE_NO_WINDOW` (`0x0800_0000`) на Windows.
     - Долгоживущие или pipe-процессы должны оборачиваться в `ffmpeg::ChildGuard`, гарантирующий вызов `kill()` + `wait()` в `Drop` при раннем выходе, ошибке чтения/записи пайпов или панике (в `preview.rs::decode_avi_to_rgba` и `export.rs::export_project` запись в `stdin` и чтение `stdout`/`stderr` выполняются параллельно внутри `std::thread::scope` с обязательным `.wait()`). Не допускать утечек дескрипторов и зомби-процессов.
   - **Корректное завершение потоков:** все фоновые потоки (включая `moshy-engine-worker`) обязаны иметь механизм явного завершения (`shutdown_flag: Arc<AtomicBool>` + `WorkerCommand::Shutdown`) и корректно завершаться при закрытии приложения (`Drop for EngineHandle` + `join()`).

Никогда не вызывать rfd::FileDialog внутри RefCell::borrow_mut() — только отложенно через Timer::single_shot(0) с закрытием меню до запуска диалога; в таймерах использовать try_borrow_mut()

---

## 4. Конвенции кода и обязательный чеклист проверки (Definition of Done)

- **Версия проекта (`Cargo.toml` -> `[workspace.package] version`):** единый источник правды для версии приложения, UI (`CARGO_PKG_VERSION`) и установщика (`scripts/build_installer.ps1` -> `/DAppVersion`). **AI-агентам запрещено изменять номер версии** в `Cargo.toml`, `installer/moshy.iss` и `.slint` без прямого указания пользователя.
- Явные, типизированные ошибки в `moshy-core` через `thiserror` (`MoshyError`, `ProjectError`, `AviError`, `MoshVmError`), без подавления ошибок пайпов и exit-кодов `ffmpeg`/`ffprobe`.
- При изменении логики `bitstream` (`avi.rs`, `mpeg4.rs`), виртуальной машины `mosh_vm.rs` или схемы/сериализации `.moshy` (`project.rs`) **обязательно** добавлять или обновлять соответствующие юнит-тесты.

### Обязательный чеклист перед завершением любой задачи
Агент обязан выполнить обе команды в корне workspace и убедиться в их успешном прохождении без ошибок и предупреждений:

1. `cargo clippy --workspace --all-targets -- -D warnings` — **0 предупреждений**.
2. `cargo test --workspace` — **все юнит- и интеграционные тесты проходят** (включая headless-тесты `moshy-core`; примечание: `crates/moshy-core/tests/ffmpeg_pipeline.rs` автоматически пропускает E2E-проверку, если `ffmpeg`/`ffprobe` отсутствуют в `PATH`).
