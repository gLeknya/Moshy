use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

use moshy_core::cache::BufferPool;
use moshy_core::decoder::{decode_m4v_to_yuv_frames, decode_single_frame_m4v};
use moshy_core::media::{transcode_to_avi, TranscodeProfile};
use moshy_core::mosh_vm::{compile_project, compile_stream, FrameBadge};
use moshy_core::mpeg4::parse_avi_mpeg4;
use moshy_core::process::run_command_capture;
use moshy_core::project::{MoshEffectClip, MoshEffectKind, MoshyProject, TargetFormat, VideoClip};

fn generate_moving_avi(dir: &std::path::Path, name: &str, filter: &str, gop: u32) -> (PathBuf, moshy_core::mpeg4::Mpeg4Stream) {
    let mp4 = dir.join(format!("{name}.mp4"));
    let avi = dir.join(format!("{name}.avi"));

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
            filter,
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            mp4.to_str().unwrap(),
        ],
    )
    .unwrap();

    transcode_to_avi(
        &mp4,
        &avi,
        &TranscodeProfile::FullResAvi {
            width: 64,
            height: 64,
            fps_num: 15,
            fps_den: 1,
            gop_size: gop,
            qscale: 3,
        },
    )
    .unwrap();

    let bytes = std::fs::read(&avi).unwrap();
    let stream = parse_avi_mpeg4(&bytes).unwrap();
    (avi, stream)
}

fn mean_abs_diff(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let sum: u64 = a
        .iter()
        .zip(b.iter())
        .map(|(&x, &y)| x.abs_diff(y) as u64)
        .sum();
    sum as f64 / a.len() as f64
}

#[test]
fn test_mosh_effects_visibly_alter_pixels() {
    let dir = tempfile::tempdir().unwrap();
    let (_avi1, stream1) = generate_moving_avi(
        dir.path(),
        "clip1",
        "testsrc=size=64x64:rate=15:duration=1.0",
        30,
    );
    let (_avi2, stream2) = generate_moving_avi(
        dir.path(),
        "clip2",
        "smptebars=size=64x64:rate=15:duration=1.0",
        30,
    );

    let pool = BufferPool::new(32);

    // Baseline unmodified decode
    let base_m4v = compile_stream(&stream1, &[]).unwrap().to_bytes();
    let base_frames = decode_m4v_to_yuv_frames(&base_m4v, 64, 64, &pool).unwrap();
    assert!(base_frames.len() >= 12);

    // Verify Frame 0 is NOT uniform gray (variance check)
    let y0 = &base_frames[0].data[..64 * 64];
    let min_y = *y0.iter().min().unwrap();
    let max_y = *y0.iter().max().unwrap();
    assert!(max_y - min_y > 30, "Frame 0 should have strong contrast, got {min_y}..{max_y}");

    // 1. HoldPFrame (Bloom / Melting)
    let hold_fx = vec![MoshEffectClip {
        id: 1,
        name: "hold".into(),
        start_frame: 2,
        duration_frames: 8,
        enabled: true,
        fade_in_frames: 0,
        fade_out_frames: 0,
        layer: 1,
        kind: MoshEffectKind::HoldPFrame {
            source_frame_offset: 0,
            repeat_count: 8,
        },
    }];
    let hold_compiled = compile_stream(&stream1, &hold_fx).unwrap();
    assert_eq!(hold_compiled.frame_badges[5], FrameBadge::HeldP);
    let hold_frames = decode_m4v_to_yuv_frames(&hold_compiled.to_bytes(), 64, 64, &pool).unwrap();
    let hold_diff = mean_abs_diff(&base_frames[6].data, &hold_frames[6].data);
    assert!(hold_diff > 1.0, "HoldPFrame should visibly alter pixels, diff={hold_diff}");

    // 2. MotionVectorBoost
    let mv_fx = vec![MoshEffectClip {
        id: 2,
        name: "mv".into(),
        start_frame: 2,
        duration_frames: 8,
        enabled: true,
        fade_in_frames: 0,
        fade_out_frames: 0,
        layer: 1,
        kind: MoshEffectKind::MotionVectorBoost {
            gain: 3.0,
            threshold: 0,
        },
    }];
    let mv_compiled = compile_stream(&stream1, &mv_fx).unwrap();
    assert_eq!(mv_compiled.frame_badges[4], FrameBadge::MvBoost);
    let mv_frames = decode_m4v_to_yuv_frames(&mv_compiled.to_bytes(), 64, 64, &pool).unwrap();
    let mv_diff = mean_abs_diff(&base_frames[4].data, &mv_frames[4].data);
    assert!(mv_diff > 1.0, "MotionVectorBoost should visibly alter pixels, diff={mv_diff}");

    // 3. ByteGlitch
    let glitch_fx = vec![MoshEffectClip {
        id: 3,
        name: "glitch".into(),
        start_frame: 2,
        duration_frames: 8,
        enabled: true,
        fade_in_frames: 0,
        fade_out_frames: 0,
        layer: 1,
        kind: MoshEffectKind::ByteGlitch {
            seed: 42,
            intensity: 0.5,
            preserve_headers: true,
        },
    }];
    let glitch_compiled = compile_stream(&stream1, &glitch_fx).unwrap();
    assert_eq!(glitch_compiled.frame_badges[4], FrameBadge::Glitch);
    let glitch_frames = decode_m4v_to_yuv_frames(&glitch_compiled.to_bytes(), 64, 64, &pool).unwrap();
    let glitch_diff = mean_abs_diff(&base_frames[4].data, &glitch_frames[4].data);
    assert!(glitch_diff > 1.0, "ByteGlitch should visibly alter pixels, diff={glitch_diff}");

    // 4. Two-clip splice with drop_leading_iframe = true (continuous stream without VOL reset)
    let mut proj = MoshyProject::new("splice", Some(TargetFormat::new(64, 64, 15, 1)));
    let c1_len = stream1.frames.len() as u64;
    let c2_len = stream2.frames.len() as u64;
    let id1 = proj.add_clip(VideoClip {
        id: 0,
        name: "c1".into(),
        source_path: PathBuf::from("c1.mp4"),
        proxy_avi_path: None,
        full_avi_path: None,
        timeline_start_frame: 0,
        source_in_frame: 0,
        duration_frames: c1_len,
        width: 64,
        height: 64,
        fps_num: 15,
        fps_den: 1,
        proxy_width: 64,
        proxy_height: 64,
        layer: 0,
        drop_leading_iframe: false,
        audio_wav_path: None,
        hidden: false,
        reversed: false,
        speed: 1.0,
        retimed_proxy_avi_path: None,
    });
    let id2 = proj.add_clip(VideoClip {
        id: 0,
        name: "c2".into(),
        source_path: PathBuf::from("c2.mp4"),
        proxy_avi_path: None,
        full_avi_path: None,
        timeline_start_frame: c1_len,
        source_in_frame: 0,
        duration_frames: c2_len,
        width: 64,
        height: 64,
        fps_num: 15,
        fps_den: 1,
        proxy_width: 64,
        proxy_height: 64,
        layer: 0,
        drop_leading_iframe: true,
        audio_wav_path: None,
        hidden: false,
        reversed: false,
        speed: 1.0,
        retimed_proxy_avi_path: None,
    });

    let mut map = HashMap::new();
    map.insert(id1, &stream1);
    map.insert(id2, &stream2);
    let spliced = compile_project(&proj, &map).unwrap();
    assert_eq!(spliced.frame_badges[c1_len as usize], FrameBadge::DroppedI);

    let spliced_frames = decode_m4v_to_yuv_frames(&spliced.to_bytes(), 64, 64, &pool).unwrap();
    let c2_clean = decode_m4v_to_yuv_frames(&compile_stream(&stream2, &[]).unwrap().to_bytes(), 64, 64, &pool).unwrap();
    let splice_diff = mean_abs_diff(&spliced_frames[c1_len as usize].data, &c2_clean[0].data);
    assert!(splice_diff > 5.0, "Dropped I-frame at clip splice should smear previous clip pixels, diff={splice_diff}");
}

#[test]
fn test_single_frame_select_seek_returns_exact_one_frame() {
    let dir = tempfile::tempdir().unwrap();
    let (_avi, stream) = generate_moving_avi(
        dir.path(),
        "seek_src",
        "testsrc=size=64x64:rate=20:duration=1.0",
        50,
    );

    let m4v_bytes = compile_stream(&stream, &[]).unwrap().to_bytes();
    let pool = BufferPool::new(16);

    let all_frames = decode_m4v_to_yuv_frames(&m4v_bytes, 64, 64, &pool).unwrap();
    assert!(all_frames.len() >= 16);

    let t0 = Instant::now();
    let single = decode_single_frame_m4v(&m4v_bytes, 15, 64, 64, &pool).unwrap();
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
    println!("Single-frame select=eq(n,15) decode time: {elapsed_ms:.2} ms");

    assert_eq!(single.width, 64);
    assert_eq!(single.height, 64);
    assert_eq!(single.data, all_frames[15].data);
}

#[test]
fn test_persistent_decoder_and_raw_yuv_seek_latency() {
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use moshy_core::cache::YuvLruCache;
    use moshy_core::decoder::{
        prerender_raw_yuv_cancellable, read_raw_yuv_frame, PersistentM4vDecoder,
    };

    let dir = tempfile::tempdir().unwrap();
    let (_avi, stream) = generate_moving_avi(
        dir.path(),
        "perf_src",
        "testsrc=size=64x64:rate=20:duration=1.0",
        50,
    );
    let compiled = compile_stream(&stream, &[]).unwrap();
    let pool = Arc::new(BufferPool::new(32));
    let mut cache = YuvLruCache::default_256mb(Arc::clone(&pool));

    let mut persistent = PersistentM4vDecoder::new();
    persistent
        .decode_frame(&compiled, 1, 0, 64, 64, &pool, &mut cache)
        .unwrap();

    let t_seq = Instant::now();
    for f in 1..=10 {
        persistent
            .decode_frame(&compiled, 1, f, 64, 64, &pool, &mut cache)
            .unwrap();
    }
    let seq_ms = t_seq.elapsed().as_secs_f64() * 1000.0;
    println!("PersistentM4vDecoder 10 sequential frames total: {seq_ms:.2} ms ({:.2} ms/frame)", seq_ms / 10.0);
    assert!(cache.get((1, 10)).is_some());

    let yuv_path = dir.path().join("prerender.yuv");
    let cancel = AtomicBool::new(false);
    prerender_raw_yuv_cancellable(&compiled.to_bytes(), &yuv_path, &cancel).unwrap();

    let t_seek = Instant::now();
    let f15 = read_raw_yuv_frame(&yuv_path, 15, 64, 64, &pool).unwrap();
    let seek_ms = t_seek.elapsed().as_secs_f64() * 1000.0;
    println!("Raw YUV O(1) seek frame 15: {seek_ms:.3} ms");
    assert_eq!(f15.width, 64);
    assert_eq!(f15.height, 64);
}

#[test]
fn test_640x350_non_16_9_no_diagonal_stride_shear() {
    use moshy_core::media::{probe_media, proxy_dimensions};
    use moshy_core::worker::{MoshWorker, WorkerEvent};

    let dir = tempfile::tempdir().unwrap();
    let src_mp4 = dir.path().join("split_640x350.mp4");
    let proxy_avi = dir.path().join("proxy_640x350.avi");

    // Generate 640x350 @ 30fps: left half BLUE, right half RED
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
            "color=c=blue:s=320x350:r=30:d=0.2",
            "-f",
            "lavfi",
            "-i",
            "color=c=red:s=320x350:r=30:d=0.2",
            "-filter_complex",
            "[0:v][1:v]hstack=inputs=2",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            src_mp4.to_str().unwrap(),
        ],
    )
    .unwrap();

    let meta = probe_media(&src_mp4).unwrap();
    assert_eq!((meta.width, meta.height), (640, 350));

    let mut project = MoshyProject::new("non16_9", None);
    assert!(project.target_format.is_none());

    let tf = TargetFormat::new(meta.width, meta.height, meta.fps_num, meta.fps_den);
    let (pw, ph) = proxy_dimensions(&tf);
    assert_eq!((pw, ph), (656, 352));

    transcode_to_avi(
        &src_mp4,
        &proxy_avi,
        &TranscodeProfile::Proxy540p {
            width: pw,
            height: ph,
            gop_size: 999_999,
            qscale: 2,
        },
    )
    .unwrap();

    let proxy_meta = probe_media(&proxy_avi).unwrap();
    let stream = parse_avi_mpeg4(&std::fs::read(&proxy_avi).unwrap()).unwrap();

    let clip_id = project.add_clip(VideoClip {
        id: 0,
        name: "640x350".into(),
        source_path: src_mp4,
        proxy_avi_path: Some(proxy_avi),
        full_avi_path: None,
        timeline_start_frame: 0,
        source_in_frame: 0,
        duration_frames: stream.frames.len() as u64,
        width: meta.width,
        height: meta.height,
        fps_num: meta.fps_num,
        fps_den: meta.fps_den,
        proxy_width: proxy_meta.width,
        proxy_height: proxy_meta.height,
        layer: 0,
        drop_leading_iframe: false,
        audio_wav_path: None,
        hidden: false,
        reversed: false,
        speed: 1.0,
        retimed_proxy_avi_path: None,
    });

    assert_eq!(project.target_format, Some(tf));

    let mut map = HashMap::new();
    map.insert(clip_id, &stream);
    let compiled = compile_project(&project, &map).unwrap();

    let (mut worker, rx) = MoshWorker::spawn(4);
    worker
        .load_compiled(1, compiled, proxy_meta.width, proxy_meta.height)
        .unwrap();
    worker.request_scrub(2).unwrap();

    let mut got_rgba: Option<(u32, u32, Vec<u8>)> = None;
    let deadline = Instant::now() + std::time::Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Ok(WorkerEvent::FrameReady {
            width,
            height,
            rgba,
            ..
        }) = rx.recv_timeout(std::time::Duration::from_millis(200))
        {
            got_rgba = Some((width, height, rgba));
            break;
        }
    }
    worker.shutdown();

    let (w, h, rgba) = got_rgba.expect("Expected FrameReady for 640x350 proxy");
    assert_eq!((w, h), (656, 352));

    // Check top, middle, and bottom rows to guarantee NO diagonal stride shear
    for y in [16u32, h / 2, h - 16] {
        let left_idx = ((y * w + w / 4) * 4) as usize;
        let (r_l, _g_l, b_l) = (rgba[left_idx], rgba[left_idx + 1], rgba[left_idx + 2]);
        assert!(
            b_l > 180 && r_l < 60,
            "Expected BLUE at left quarter y={y}, got R={r_l} B={b_l}"
        );

        let right_idx = ((y * w + (3 * w) / 4) * 4) as usize;
        let (r_r, _g_r, b_r) = (rgba[right_idx], rgba[right_idx + 1], rgba[right_idx + 2]);
        assert!(
            r_r > 180 && b_r < 60,
            "Expected RED at right quarter y={y}, got R={r_r} B={b_r}"
        );
    }
}

#[test]
fn test_cross_layer_fx_visibly_modifies_frame_and_invalidates_prerender() {
    let dir = tempfile::tempdir().unwrap();
    let (_avi, stream) = generate_moving_avi(
        dir.path(),
        "cross_layer",
        "testsrc=size=64x64:rate=15:duration=1.0",
        30,
    );

    let mut proj = MoshyProject::new("cross", None);
    let cid = proj.add_clip(VideoClip {
        id: 0,
        name: "clip_l0".into(),
        source_path: PathBuf::from("clip.mp4"),
        proxy_avi_path: None,
        full_avi_path: None,
        timeline_start_frame: 0,
        source_in_frame: 0,
        duration_frames: stream.frames.len() as u64,
        width: 64,
        height: 64,
        fps_num: 15,
        fps_den: 1,
        proxy_width: 64,
        proxy_height: 64,
        layer: 0,
        drop_leading_iframe: false,
        audio_wav_path: None,
        hidden: false,
        reversed: false,
        speed: 1.0,
        retimed_proxy_avi_path: None,
    });

    let mut map = HashMap::new();
    map.insert(cid, &stream);

    let pool = BufferPool::new(32);
    let clean_m4v = compile_project(&proj, &map).unwrap();
    let clean_frames = decode_m4v_to_yuv_frames(&clean_m4v.to_bytes(), 64, 64, &pool).unwrap();

    // Place HoldPFrame and ByteGlitch on layer = 1 (different from clip layer = 0)
    let fx_id = proj.add_effect(MoshEffectClip {
        id: 0,
        name: "hold_l1".into(),
        start_frame: 2,
        duration_frames: 8,
        enabled: true,
        fade_in_frames: 0,
        fade_out_frames: 0,
        layer: 1,
        kind: MoshEffectKind::HoldPFrame {
            source_frame_offset: 0,
            repeat_count: 8,
        },
    });
    proj.add_effect(MoshEffectClip {
        id: 0,
        name: "glitch_l1".into(),
        start_frame: 5,
        duration_frames: 5,
        enabled: true,
        fade_in_frames: 0,
        fade_out_frames: 0,
        layer: 1,
        kind: MoshEffectKind::ByteGlitch {
            seed: 99,
            intensity: 0.4,
            preserve_headers: true,
        },
    });

    let fx_m4v = compile_project(&proj, &map).unwrap();
    assert_eq!(fx_m4v.frame_badges[3], FrameBadge::HeldP);
    assert_eq!(fx_m4v.frame_badges[6], FrameBadge::Glitch);

    let fx_frames = decode_m4v_to_yuv_frames(&fx_m4v.to_bytes(), 64, 64, &pool).unwrap();
    let diff = mean_abs_diff(&clean_frames[6].data, &fx_frames[6].data);
    assert!(diff > 1.0, "Cross-layer FX on layer=1 must visibly alter frame, diff={diff}");

    // Verify editing FX parameters produces a distinct compiled stream (requiring prerender invalidation)
    if let Some(fx) = proj.effects.iter_mut().find(|e| e.id == fx_id) {
        fx.enabled = false;
    }
    let updated_m4v = compile_project(&proj, &map).unwrap();
    assert_ne!(fx_m4v.to_bytes(), updated_m4v.to_bytes());
}

#[test]
fn test_gap_between_clips_renders_black_and_clean_cut() {
    use moshy_core::decoder::generate_black_frame_packets;
    use moshy_core::mosh_vm::compile_project_with_black;

    let dir = tempfile::tempdir().unwrap();
    let (_avi1, stream1) = generate_moving_avi(
        dir.path(),
        "gap_c1",
        "color=c=red:size=64x64:rate=15:duration=0.4",
        50,
    );
    let (_avi2, stream2) = generate_moving_avi(
        dir.path(),
        "gap_c2",
        "color=c=blue:size=64x64:rate=15:duration=0.4",
        50,
    );

    let c1_len = stream1.frames.len() as u64;
    let c2_len = stream2.frames.len() as u64;
    let gap = 4u64;

    let mut proj = MoshyProject::new("gap_test", Some(TargetFormat::new(64, 64, 15, 1)));
    let id1 = proj.add_clip(VideoClip {
        id: 0,
        name: "c1".into(),
        source_path: PathBuf::from("c1.mp4"),
        proxy_avi_path: None,
        full_avi_path: None,
        timeline_start_frame: 0,
        source_in_frame: 0,
        duration_frames: c1_len,
        width: 64,
        height: 64,
        fps_num: 15,
        fps_den: 1,
        proxy_width: 64,
        proxy_height: 64,
        layer: 0,
        drop_leading_iframe: false,
        audio_wav_path: None,
        hidden: false,
        reversed: false,
        speed: 1.0,
        retimed_proxy_avi_path: None,
    });
    let id2 = proj.add_clip(VideoClip {
        id: 0,
        name: "c2".into(),
        source_path: PathBuf::from("c2.mp4"),
        proxy_avi_path: None,
        full_avi_path: None,
        timeline_start_frame: c1_len + gap,
        source_in_frame: 0,
        duration_frames: c2_len,
        width: 64,
        height: 64,
        fps_num: 15,
        fps_den: 1,
        proxy_width: 64,
        proxy_height: 64,
        layer: 0,
        drop_leading_iframe: false,
        audio_wav_path: None,
        hidden: false,
        reversed: false,
        speed: 1.0,
        retimed_proxy_avi_path: None,
    });

    let mut map = HashMap::new();
    map.insert(id1, &stream1);
    map.insert(id2, &stream2);

    let black = generate_black_frame_packets(64, 64, 15, 1).unwrap();
    let compiled = compile_project_with_black(&proj, &map, Some(&black)).unwrap();

    assert_eq!(compiled.frame_count(), (c1_len + gap + c2_len) as usize);
    assert_eq!(compiled.frame_badges[c1_len as usize], FrameBadge::Black);
    assert_eq!(compiled.frame_badges[(c1_len + gap - 1) as usize], FrameBadge::Black);
    assert_eq!(compiled.frame_badges[(c1_len + gap) as usize], FrameBadge::IFrame);
}

#[test]
fn test_audio_extraction_timeline_mix_and_mp4_export() {
    use moshy_core::audio::{read_wav_pcm_i16, render_timeline_audio_wav};
    use moshy_core::decoder::{export_mp4_with_audio, generate_black_frame_packets};
    use moshy_core::media::{extract_audio_wav, probe_media};
    use moshy_core::mosh_vm::compile_project_with_black;
    use moshy_core::process::{run_command_capture, HardwareEncoder};

    let dir = tempfile::tempdir().unwrap();
    let src_mp4 = dir.path().join("av_src.mp4");
    let src_s = src_mp4.to_string_lossy();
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
            "testsrc=s=320x240:r=30:d=1",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=44100:duration=1",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
            src_s.as_ref(),
        ],
    )
    .unwrap();

    let meta = probe_media(&src_mp4).unwrap();
    assert!(meta.has_audio, "Source video must have audio");

    let wav_path = dir.path().join("audio_1.wav");
    extract_audio_wav(&src_mp4, &wav_path).unwrap();
    assert!(wav_path.exists());

    let proxy_avi = dir.path().join("proxy.avi");
    let profile = TranscodeProfile::Proxy540p {
        width: 320,
        height: 240,
        gop_size: 999_999,
        qscale: 4,
    };
    transcode_to_avi(&src_mp4, &proxy_avi, &profile).unwrap();
    let avi_bytes = std::fs::read(&proxy_avi).unwrap();
    let stream = parse_avi_mpeg4(&avi_bytes).unwrap();

    // Place 10 frames at [0..10), gap of 10 frames [10..20), and 10 frames at [20..30)
    let mut proj = MoshyProject::new("audio_test", Some(TargetFormat::new(320, 240, 30, 1)));
    let id1 = proj.add_clip(VideoClip {
        id: 0,
        name: "part1".into(),
        source_path: src_mp4.clone(),
        proxy_avi_path: Some(proxy_avi.clone()),
        full_avi_path: None,
        timeline_start_frame: 0,
        source_in_frame: 0,
        duration_frames: 10,
        width: 320,
        height: 240,
        fps_num: 30,
        fps_den: 1,
        proxy_width: 320,
        proxy_height: 240,
        layer: 0,
        drop_leading_iframe: false,
        audio_wav_path: Some(wav_path.clone()),
        hidden: false,
        reversed: false,
        speed: 1.0,
        retimed_proxy_avi_path: None,
    });
    let id2 = proj.add_clip(VideoClip {
        id: 0,
        name: "part2".into(),
        source_path: src_mp4.clone(),
        proxy_avi_path: Some(proxy_avi.clone()),
        full_avi_path: None,
        timeline_start_frame: 20,
        source_in_frame: 10,
        duration_frames: 10,
        width: 320,
        height: 240,
        fps_num: 30,
        fps_den: 1,
        proxy_width: 320,
        proxy_height: 240,
        layer: 0,
        drop_leading_iframe: false,
        audio_wav_path: Some(wav_path.clone()),
        hidden: false,
        reversed: false,
        speed: 1.0,
        retimed_proxy_avi_path: None,
    });

    let mix_wav = dir.path().join("mix.wav");
    let has_mix = render_timeline_audio_wav(&proj, &mix_wav).unwrap();
    assert!(has_mix);
    let pcm = read_wav_pcm_i16(&mix_wav).unwrap();
    assert_eq!(pcm.len(), 44_100 * 2);

    // Check non-zero samples in clip 1 [0..10 frames) and silence in gap [10..20 frames)
    let c1_max = pcm[1000..14000].iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
    // Gap is frames 10..20 -> ~0.333s..0.667s -> sample index 15500..28500 (stereo *2)
    let gap_max = pcm[32000..56000].iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
    let c2_max = pcm[62000..84000].iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
    assert!(c1_max > 100, "Clip 1 should have non-zero audio, got {c1_max}");
    assert_eq!(gap_max, 0, "Gap between clips must be silent, got {gap_max}");
    assert!(c2_max > 100, "Clip 2 should have non-zero audio, got {c2_max}");

    let mut map = HashMap::new();
    map.insert(id1, &stream);
    map.insert(id2, &stream);
    let black = generate_black_frame_packets(320, 240, 30, 1).unwrap();
    let compiled = compile_project_with_black(&proj, &map, Some(&black)).unwrap();

    let out_mp4 = dir.path().join("exported_av.mp4");
    export_mp4_with_audio(
        &compiled.to_bytes(),
        &proj,
        &out_mp4,
        HardwareEncoder::Libx264,
        20,
    )
    .unwrap();

    let out_meta = probe_media(&out_mp4).unwrap();
    assert!(out_meta.has_audio, "Exported MP4 must contain audio stream");
}

#[test]
fn test_motion_transfer_applies_donor_motion_to_static_target() {
    let dir = tempfile::tempdir().unwrap();
    let (_avi_target, target_stream) = generate_moving_avi(
        dir.path(),
        "mt_target",
        "smptebars=size=64x64:rate=15:duration=0.8",
        50,
    );
    let (_avi_donor, donor_stream) = generate_moving_avi(
        dir.path(),
        "mt_donor",
        "smptebars=size=64x64:rate=15:duration=0.8,scroll=horizontal=0.15",
        50,
    );

    let len = target_stream
        .frames
        .len()
        .min(donor_stream.frames.len()) as u64;
    let mut proj = MoshyProject::new("mt_test", Some(TargetFormat::new(64, 64, 15, 1)));
    let id_target = proj.add_clip(VideoClip {
        id: 0,
        name: "target".into(),
        source_path: PathBuf::from("target.mp4"),
        proxy_avi_path: None,
        full_avi_path: None,
        timeline_start_frame: 0,
        source_in_frame: 0,
        duration_frames: len,
        width: 64,
        height: 64,
        fps_num: 15,
        fps_den: 1,
        proxy_width: 64,
        proxy_height: 64,
        layer: 0,
        drop_leading_iframe: false,
        audio_wav_path: None,
        hidden: false,
        reversed: false,
        speed: 1.0,
        retimed_proxy_avi_path: None,
    });
    let id_donor = proj.add_clip(VideoClip {
        id: 0,
        name: "donor".into(),
        source_path: PathBuf::from("donor.mp4"),
        proxy_avi_path: None,
        full_avi_path: None,
        timeline_start_frame: 0,
        source_in_frame: 0,
        duration_frames: len,
        width: 64,
        height: 64,
        fps_num: 15,
        fps_den: 1,
        proxy_width: 64,
        proxy_height: 64,
        layer: 1,
        drop_leading_iframe: false,
        audio_wav_path: None,
        hidden: false,
        reversed: false,
        speed: 1.0,
        retimed_proxy_avi_path: None,
    });

    let mut map = HashMap::new();
    map.insert(id_target, &target_stream);
    map.insert(id_donor, &donor_stream);

    let clean = compile_project(&proj, &map).unwrap();
    let pool = BufferPool::new(16);
    let clean_frames = decode_m4v_to_yuv_frames(&clean.to_bytes(), 64, 64, &pool).unwrap();

    proj.add_effect(MoshEffectClip {
        id: 0,
        name: "MT".into(),
        start_frame: 2,
        duration_frames: len.saturating_sub(2),
        enabled: true,
        fade_in_frames: 0,
        fade_out_frames: 0,
        layer: 2,
        kind: MoshEffectKind::MotionTransfer {
            donor_clip_id: None,
            intensity: 1.5,
        },
    });

    let mt_m4v = compile_project(&proj, &map).unwrap();
    assert_eq!(mt_m4v.frame_badges[4], FrameBadge::MotionTransfer);
    let mt_frames = decode_m4v_to_yuv_frames(&mt_m4v.to_bytes(), 64, 64, &pool).unwrap();
    let diff = mean_abs_diff(&clean_frames[4].data, &mt_frames[4].data);
    assert!(
        diff > 0.5,
        "MotionTransfer should deform static target pixels using donor P-VOPs, diff={diff}"
    );
}

#[test]
fn test_bake_to_iframe_freezes_glitch_as_new_keyframe() {
    use moshy_core::decoder::{decode_single_frame_m4v, encode_yuv420p_to_ivop};
    use moshy_core::project::BakedIFrame;

    let dir = tempfile::tempdir().unwrap();
    let (_avi, stream) = generate_moving_avi(
        dir.path(),
        "bake_src",
        "testsrc=size=64x64:rate=15:duration=0.8",
        50,
    );
    let len = stream.frames.len() as u64;
    let mut proj = MoshyProject::new("bake_test", Some(TargetFormat::new(64, 64, 15, 1)));
    let cid = proj.add_clip(VideoClip {
        id: 0,
        name: "src".into(),
        source_path: PathBuf::from("src.mp4"),
        proxy_avi_path: None,
        full_avi_path: None,
        timeline_start_frame: 0,
        source_in_frame: 0,
        duration_frames: len,
        width: 64,
        height: 64,
        fps_num: 15,
        fps_den: 1,
        proxy_width: 64,
        proxy_height: 64,
        layer: 0,
        drop_leading_iframe: false,
        audio_wav_path: None,
        hidden: false,
        reversed: false,
        speed: 1.0,
        retimed_proxy_avi_path: None,
    });
    proj.add_effect(MoshEffectClip {
        id: 0,
        name: "Glitch".into(),
        start_frame: 2,
        duration_frames: 4,
        enabled: true,
        fade_in_frames: 0,
        fade_out_frames: 0,
        layer: 1,
        kind: MoshEffectKind::ByteGlitch {
            seed: 42,
            intensity: 0.4,
            preserve_headers: true,
        },
    });

    let mut map = HashMap::new();
    map.insert(cid, &stream);
    let glitched = compile_project(&proj, &map).unwrap();
    let pool = BufferPool::new(8);
    let yuv = decode_single_frame_m4v(&glitched.to_bytes(), 4, 64, 64, &pool).unwrap();
    let ivop = encode_yuv420p_to_ivop(&yuv.data, 64, 64, 15, 1).unwrap();
    let baked_path = dir.path().join("baked_4.m4v");
    std::fs::write(&baked_path, &ivop).unwrap();

    // Remove the glitch effect and bake frame 4; also add DropIFrame on frame 4 to verify protection!
    proj.effects.clear();
    proj.add_effect(MoshEffectClip {
        id: 0,
        name: "DropI".into(),
        start_frame: 4,
        duration_frames: 2,
        enabled: true,
        fade_in_frames: 0,
        fade_out_frames: 0,
        layer: 1,
        kind: MoshEffectKind::DropIFrame {
            include_first_in_stream: false,
            preserve_frame_count: true,
        },
    });
    proj.baked_frames.push(BakedIFrame {
        id: "b1".into(),
        timeline_frame: 4,
        proxy_ivop_path: baked_path,
        fullres_ivop_path: None,
    });

    let compiled_baked = compile_project(&proj, &map).unwrap();
    assert_eq!(compiled_baked.frame_badges[4], FrameBadge::BakedI);
    let clean_after = compile_stream(&stream, &[]).unwrap();
    let baked_frames = decode_m4v_to_yuv_frames(&compiled_baked.to_bytes(), 64, 64, &pool).unwrap();
    let clean_frames = decode_m4v_to_yuv_frames(&clean_after.to_bytes(), 64, 64, &pool).unwrap();
    let diff = mean_abs_diff(&clean_frames[5].data, &baked_frames[5].data);
    assert!(
        diff > 0.5,
        "Subsequent P-frame 5 must deform relative to baked I-frame 4, diff={diff}"
    );
}

#[test]
fn test_cross_layer_multi_fx_stacking() {
    let dir = tempfile::tempdir().unwrap();
    let (_avi, stream) = generate_moving_avi(
        dir.path(),
        "multi_fx",
        "testsrc=size=64x64:rate=15:duration=0.8",
        50,
    );
    let len = stream.frames.len() as u64;
    let mut proj = MoshyProject::new("multi_fx", Some(TargetFormat::new(64, 64, 15, 1)));
    let cid = proj.add_clip(VideoClip {
        id: 0,
        name: "src".into(),
        source_path: PathBuf::from("src.mp4"),
        proxy_avi_path: None,
        full_avi_path: None,
        timeline_start_frame: 0,
        source_in_frame: 0,
        duration_frames: len,
        width: 64,
        height: 64,
        fps_num: 15,
        fps_den: 1,
        proxy_width: 64,
        proxy_height: 64,
        layer: 0,
        drop_leading_iframe: false,
        audio_wav_path: None,
        hidden: false,
        reversed: false,
        speed: 1.0,
        retimed_proxy_avi_path: None,
    });
    proj.add_effect(MoshEffectClip {
        id: 0,
        name: "HoldP".into(),
        start_frame: 2,
        duration_frames: 6,
        enabled: true,
        fade_in_frames: 0,
        fade_out_frames: 0,
        layer: 1,
        kind: MoshEffectKind::HoldPFrame {
            source_frame_offset: 0,
            repeat_count: 6,
        },
    });
    proj.add_effect(MoshEffectClip {
        id: 0,
        name: "Glitch".into(),
        start_frame: 2,
        duration_frames: 6,
        enabled: true,
        fade_in_frames: 0,
        fade_out_frames: 0,
        layer: 2,
        kind: MoshEffectKind::ByteGlitch {
            seed: 77,
            intensity: 0.35,
            preserve_headers: true,
        },
    });

    let mut map = HashMap::new();
    map.insert(cid, &stream);
    let compiled = compile_project(&proj, &map).unwrap();
    // ByteGlitch on L2 runs after HoldPFrame on L1 on the same interval [2..8)
    assert_eq!(compiled.frame_badges[4], FrameBadge::Glitch);
    let pool = BufferPool::new(8);
    let frames = decode_m4v_to_yuv_frames(&compiled.to_bytes(), 64, 64, &pool).unwrap();
    assert_eq!(frames.len(), len as usize);
}

#[test]
fn test_fx_envelope_fade_in_out_scales_intensity() {
    let dir = tempfile::tempdir().unwrap();
    let (_avi, stream) = generate_moving_avi(
        dir.path(),
        "env_src",
        "testsrc=duration=1.5:size=64x64:rate=15",
        999,
    );
    let len = (stream.frames.len() as u64).min(18);
    assert!(len >= 15);

    let mut proj = MoshyProject::new(
        "Envelope Test",
        Some(TargetFormat {
            width: 64,
            height: 64,
            fps_num: 15,
            fps_den: 1,
        }),
    );
    let cid = proj.add_clip(VideoClip {
        id: 0,
        name: "clip".into(),
        source_path: PathBuf::from("env_src.mp4"),
        proxy_avi_path: Some(PathBuf::from("env_src.avi")),
        full_avi_path: None,
        timeline_start_frame: 0,
        source_in_frame: 0,
        duration_frames: len,
        width: 64,
        height: 64,
        fps_num: 15,
        fps_den: 1,
        proxy_width: 64,
        proxy_height: 64,
        layer: 0,
        drop_leading_iframe: false,
        audio_wav_path: None,
        hidden: false,
        reversed: false,
        speed: 1.0,
        retimed_proxy_avi_path: None,
    });
    let fx = MoshEffectClip {
        id: 0,
        name: "Glitch Fade".into(),
        start_frame: 2,
        duration_frames: 12,
        enabled: true,
        fade_in_frames: 4,
        fade_out_frames: 4,
        layer: 1,
        kind: MoshEffectKind::ByteGlitch {
            seed: 42,
            intensity: 0.4,
            preserve_headers: true,
        },
    };
    assert!((fx.envelope_weight(2) - 0.2).abs() < 1e-6);
    assert!((fx.envelope_weight(3) - 0.4).abs() < 1e-6);
    assert!((fx.envelope_weight(6) - 1.0).abs() < 1e-6);
    assert!((fx.envelope_weight(13) - 0.2).abs() < 1e-6);
    assert!((fx.envelope_weight(14) - 0.0).abs() < 1e-6);

    let mut proj_full = proj.clone();
    proj_full.add_effect(MoshEffectClip {
        fade_in_frames: 0,
        fade_out_frames: 0,
        ..fx.clone()
    });
    proj.add_effect(fx);

    let mut map = HashMap::new();
    map.insert(cid, &stream);
    let compiled = compile_project(&proj, &map).unwrap();
    let compiled_full = compile_project(&proj_full, &map).unwrap();

    // At frame 2 (start of fade_in, weight 0.2), faded output differs from unfaded output (weight 1.0).
    assert_ne!(compiled.frames[2], compiled_full.frames[2]);
    // At frame 7 (middle of plateau, weight 1.0), ByteGlitch matches full intensity and mutates the P-frame.
    assert_eq!(compiled.frames[7], compiled_full.frames[7]);
    assert_ne!(compiled.frames[7], stream.frames[7].data);

    let pool = BufferPool::new(8);
    let frames = decode_m4v_to_yuv_frames(&compiled.to_bytes(), 64, 64, &pool).unwrap();
    assert_eq!(frames.len(), len as usize);
}

#[test]
fn test_clip_reverse_and_speed_retime_pipeline() {
    let dir = tempfile::tempdir().unwrap();
    let src_mp4 = dir.path().join("retime_src.mp4");
    let src_wav = dir.path().join("retime_src.wav");
    let retimed_avi = dir.path().join("retimed.avi");
    let out_wav = dir.path().join("rendered_mix.wav");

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
            "testsrc=duration=1.0:size=64x64:rate=15",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            src_mp4.to_str().unwrap(),
        ],
    )
    .unwrap();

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
            "sine=frequency=440:duration=1.0",
            "-ar",
            "44100",
            "-ac",
            "2",
            "-c:a",
            "pcm_s16le",
            src_wav.to_str().unwrap(),
        ],
    )
    .unwrap();

    moshy_core::media::transcode_retimed_to_avi(&src_mp4, &retimed_avi, 64, 64, 15, 1, true, 2.0, 4)
        .unwrap();

    let avi_bytes = std::fs::read(&retimed_avi).unwrap();
    let stream = parse_avi_mpeg4(&avi_bytes).unwrap();
    assert!(
        (6..=11).contains(&stream.frames.len()),
        "expected ~7-10 frames at 2.0x speed, got {}",
        stream.frames.len()
    );

    let compiled_clean = compile_stream(&stream, &[]).unwrap();
    let pool = BufferPool::new(8);
    let frames = decode_m4v_to_yuv_frames(&compiled_clean.to_bytes(), 64, 64, &pool).unwrap();
    assert_eq!(frames.len(), stream.frames.len());

    let mut proj = MoshyProject::new(
        "Retime Audio Test",
        Some(TargetFormat {
            width: 64,
            height: 64,
            fps_num: 15,
            fps_den: 1,
        }),
    );
    proj.add_clip(VideoClip {
        id: 0,
        name: "retimed".into(),
        source_path: src_mp4,
        proxy_avi_path: Some(retimed_avi.clone()),
        full_avi_path: None,
        timeline_start_frame: 0,
        source_in_frame: 0,
        duration_frames: stream.frames.len() as u64,
        width: 64,
        height: 64,
        fps_num: 15,
        fps_den: 1,
        proxy_width: 64,
        proxy_height: 64,
        layer: 0,
        drop_leading_iframe: false,
        audio_wav_path: Some(src_wav),
        hidden: false,
        reversed: true,
        speed: 2.0,
        retimed_proxy_avi_path: Some(retimed_avi),
    });

    let has_audio = moshy_core::audio::render_timeline_audio_wav(&proj, &out_wav).unwrap();
    assert!(has_audio);
    let pcm = moshy_core::audio::read_wav_pcm_i16(&out_wav).unwrap();
    assert!(!pcm.is_empty());
}




