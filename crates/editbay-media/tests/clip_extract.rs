use editbay_core::ClipCutMode;
use editbay_media::{
    Cancellation, Error,
    atomic_fs::PinnedDir,
    clip_extract::{
        ClipExportItem, ClipExportPlan, ClipExportStatus, probe_stream_copy_support, run_clip_batch,
    },
    clip_index::{ClipSource, IndexOptions, open_or_build_seek_index},
};
use sha2::{Digest, Sha256};
use std::{fs, os::unix::fs::symlink, path::Path, process::Command};
use uuid::Uuid;

fn run_ffmpeg(args: &[&str]) {
    let out = Command::new("ffmpeg")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-y")
        .args(args)
        .output()
        .expect("ffmpeg must be installed");
    assert!(
        out.status.success(),
        "ffmpeg failed for {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn sha256_file(path: &Path) -> String {
    let bytes = fs::read(path).unwrap();
    let digest = Sha256::digest(&bytes);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(64);
    for b in digest {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

/// Inspect top-level ISO BMFF boxes and verify `moov` precedes `mdat`.
fn assert_moov_before_mdat(path: &Path) {
    let bytes = fs::read(path).unwrap();
    let mut off = 0usize;
    let mut moov_off = None;
    let mut mdat_off = None;
    while off + 8 <= bytes.len() {
        let size32 = u32::from_be_bytes(bytes[off..off + 4].try_into().unwrap()) as usize;
        let box_type = &bytes[off + 4..off + 8];
        let box_size = if size32 == 1 {
            assert!(off + 16 <= bytes.len());
            u64::from_be_bytes(bytes[off + 8..off + 16].try_into().unwrap()) as usize
        } else if size32 == 0 {
            bytes.len() - off
        } else {
            size32
        };
        assert!(box_size >= 8, "invalid MP4 box size {box_size}");
        if box_type == b"moov" {
            moov_off = Some(off);
        } else if box_type == b"mdat" {
            mdat_off = Some(off);
        }
        off = off.saturating_add(box_size);
    }
    let m = moov_off.expect("MP4 missing moov box");
    let d = mdat_off.expect("MP4 missing mdat box");
    assert!(
        m < d,
        "expected moov ({m}) before mdat ({d}) in {}",
        path.display()
    );
}

fn verify_clean_decode_and_probe(path: &Path) -> serde_json::Value {
    // 1. Full decode check with ffmpeg -v error -f null -
    let dec = Command::new("ffmpeg")
        .args(["-hide_banner", "-v", "error", "-i"])
        .arg(path)
        .args(["-f", "null", "-"])
        .output()
        .unwrap();
    assert!(
        dec.status.success() && dec.stderr.is_empty(),
        "ffmpeg decode error on {}: {}",
        path.display(),
        String::from_utf8_lossy(&dec.stderr)
    );

    // 2. ffprobe JSON metadata
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ])
        .arg(path)
        .output()
        .unwrap();
    assert!(probe.status.success(), "ffprobe failed");
    serde_json::from_slice(&probe.stdout).unwrap()
}

fn assert_audio_non_silent(path: &Path) {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-v", "error", "-i"])
        .arg(path)
        .args(["-vn", "-f", "f32le", "-ac", "1", "-ar", "48000", "pipe:1"])
        .output()
        .unwrap();
    assert!(out.status.success(), "audio decode failed");
    assert!(out.stdout.len() >= 4000, "decoded audio unexpectedly short");
    let peak = out
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c).abs())
        .fold(0.0f32, f32::max);
    assert!(
        peak > 0.01,
        "expected audible audio signal in {}, got peak {peak}",
        path.display()
    );
}

fn make_item(
    index: usize,
    name: &str,
    filename: &str,
    start_tick: i64,
    end_tick: i64,
    mode: ClipCutMode,
) -> ClipExportItem {
    ClipExportItem {
        mark_id: Uuid::new_v4(),
        index,
        name: name.into(),
        output_filename: filename.into(),
        start_tick,
        end_tick,
        requested_mode: mode,
        notes: String::new(),
        color: 0,
    }
}

#[test]
fn bframe_mp4_auto_copy_snap_and_accurate_batch_verifies_moov_sync_and_hashes() {
    let dir = tempfile::tempdir().unwrap();
    let src_path = dir.path().join("stream_bframe.mp4");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=30:duration=6",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=6",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-g",
        "30",
        "-keyint_min",
        "30",
        "-sc_threshold",
        "0",
        "-bf",
        "2",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "aac",
        "-b:a",
        "128k",
        "-movflags",
        "+faststart",
        src_path.to_str().unwrap(),
    ]);
    let src_hash_before = sha256_file(&src_path);

    let cancel = Cancellation::new().unwrap();
    let source = ClipSource::open(&src_path, &cancel).unwrap();
    let cache_dir = dir.path().join("cache");
    let loaded = open_or_build_seek_index(
        &source,
        None,
        Some(cache_dir.as_path()),
        IndexOptions::default(),
        &cancel,
        None,
    )
    .unwrap();
    let idx = loaded.index;
    assert!(
        probe_stream_copy_support(&source, &idx, &cancel)
            .unwrap()
            .is_ok()
    );
    assert!(idx.pts.len() >= 4, "need at least 4 keyframes");

    let kf1 = idx.pts[1]; // ~1s
    let kf2 = idx.pts[2]; // ~2s
    let kf3 = idx.pts[3]; // ~3s
    let mid_gop = kf2 + idx.nominal_frame_ticks() * 10; // ~2.33s (non-KF)
    let end_mid = kf3 + idx.nominal_frame_ticks() * 15; // ~3.5s

    let out_dir = dir.path().join("clips");
    fs::create_dir(&out_dir).unwrap();
    let pinned = PinnedDir::open_existing(&out_dir).unwrap();

    let plan = ClipExportPlan {
        items: vec![
            make_item(
                1,
                "Auto Copy KF",
                "001_auto_kf.mp4",
                kf1,
                kf2,
                ClipCutMode::Auto,
            ),
            make_item(
                2,
                "Auto Mid Fallback",
                "002_auto_mid.mp4",
                mid_gop,
                end_mid,
                ClipCutMode::Auto,
            ),
            make_item(
                3,
                "Forced Copy Snap",
                "003_copy_snap.mp4",
                mid_gop,
                end_mid,
                ClipCutMode::StreamCopy,
            ),
            make_item(
                4,
                "Forced Accurate",
                "004_accurate.mp4",
                mid_gop,
                end_mid,
                ClipCutMode::FrameAccurate,
            ),
        ],
        jobs: 2,
    };

    let mut progress_events = Vec::new();
    let receipt = run_clip_batch(&source, &idx, &pinned, "clips", &plan, &cancel, |ev| {
        progress_events.push(ev);
    })
    .unwrap();

    assert_eq!(receipt.items.len(), 4);
    assert_eq!(receipt.copy_count, 2);
    assert_eq!(receipt.reencode_count, 2);
    assert!(
        progress_events
            .iter()
            .any(|e| e.status == ClipExportStatus::Done)
    );

    // Item 1: Auto on exact KF -> StreamCopy with zero snap delta
    assert_eq!(receipt.items[0].actual_mode, ClipCutMode::StreamCopy);
    assert_eq!(receipt.items[0].fallback_reason, None);
    assert_eq!(receipt.items[0].keyframe_snap_delta_ticks, 0);
    assert_eq!(receipt.items[0].relative_path, "clips/001_auto_kf.mp4");

    // Item 2: Auto mid-GOP -> FrameAccurate with clear fallback reason
    assert_eq!(receipt.items[1].actual_mode, ClipCutMode::FrameAccurate);
    assert!(receipt.items[1].fallback_reason.is_some());
    assert_eq!(receipt.items[1].keyframe_snap_delta_ticks, 0);

    // Item 3: Explicit StreamCopy mid-GOP -> snaps back to kf2 honestly
    assert_eq!(receipt.items[2].actual_mode, ClipCutMode::StreamCopy);
    assert_eq!(receipt.items[2].actual_start_tick, kf2);
    assert!(receipt.items[2].keyframe_snap_delta_ticks < 0);

    // Item 4: Explicit FrameAccurate
    assert_eq!(receipt.items[3].actual_mode, ClipCutMode::FrameAccurate);
    assert_eq!(receipt.items[3].fallback_reason, None);

    // Independently verify every emitted clip via box parser, ffmpeg decode, ffprobe, audio RMS, and SHA-256
    for item in &receipt.items {
        let p = out_dir.join(&item.output_filename);
        assert_eq!(fs::metadata(&p).unwrap().len(), item.file_bytes);
        assert_eq!(sha256_file(&p), item.sha256);
        assert_moov_before_mdat(&p);
        let probe = verify_clean_decode_and_probe(&p);
        let streams = probe["streams"].as_array().unwrap();
        assert_eq!(
            streams.len(),
            2,
            "expected video + audio in {}",
            p.display()
        );
        assert!(item.has_audio);
        assert!(item.video_frames >= 20);
        assert!(item.audio_packets > 0);

        let v_start: f64 = streams[0]["start_time"]
            .as_str()
            .unwrap_or("0")
            .parse()
            .unwrap();
        assert!(
            v_start.abs() < 0.15,
            "expected zero-based video start_time, got {v_start}"
        );
        let v_dur: f64 = streams[0]["duration"]
            .as_str()
            .unwrap_or("0")
            .parse()
            .unwrap();
        let a_dur: f64 = streams[1]["duration"]
            .as_str()
            .unwrap_or("0")
            .parse()
            .unwrap();
        assert!(
            (v_dur - a_dur).abs() < 0.25,
            "A/V duration drift too high in {}: v={v_dur} a={a_dur}",
            p.display()
        );
        assert_audio_non_silent(&p);
    }

    // Source recording byte-for-byte untouched
    assert_eq!(sha256_file(&src_path), src_hash_before);
}

#[test]
fn incompatible_mkv_pcm_and_webm_vp9_opus_never_silently_drop_audio() {
    let dir = tempfile::tempdir().unwrap();
    let mkv_pcm = dir.path().join("h264_pcm.mkv");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=30:duration=3",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=520:sample_rate=48000:duration=3",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-g",
        "30",
        "-c:a",
        "pcm_s16le",
        mkv_pcm.to_str().unwrap(),
    ]);

    let cancel = Cancellation::new().unwrap();
    let source = ClipSource::open(&mkv_pcm, &cancel).unwrap();
    let loaded = open_or_build_seek_index(
        &source,
        None,
        Some(&dir.path().join("cache")),
        IndexOptions::default(),
        &cancel,
        None,
    )
    .unwrap();
    let idx = loaded.index;
    assert!(
        probe_stream_copy_support(&source, &idx, &cancel)
            .unwrap()
            .is_err()
    );

    let out_copy = dir.path().join("copy_out");
    fs::create_dir(&out_copy).unwrap();
    let pinned_copy = PinnedDir::open_existing(&out_copy).unwrap();
    let start = idx.first_pts;
    let end = idx.first_pts + idx.nominal_frame_ticks() * 30;
    let copy_plan = ClipExportPlan {
        items: vec![make_item(
            1,
            "Bad Copy",
            "001_bad.mp4",
            start,
            end,
            ClipCutMode::StreamCopy,
        )],
        jobs: 1,
    };
    let err =
        run_clip_batch(&source, &idx, &pinned_copy, "", &copy_plan, &cancel, |_| {}).unwrap_err();
    assert!(
        matches!(err, Error::StreamCopyUnsupported(_)),
        "expected StreamCopyUnsupported, got {err:?}"
    );
    assert!(fs::read_dir(&out_copy).unwrap().next().is_none());

    // Auto falls back to FrameAccurate and preserves non-silent AAC audio
    let out_auto = dir.path().join("auto_out");
    fs::create_dir(&out_auto).unwrap();
    let pinned_auto = PinnedDir::open_existing(&out_auto).unwrap();
    let auto_plan = ClipExportPlan {
        items: vec![make_item(
            1,
            "Auto Fallback",
            "001_ok.mp4",
            start,
            end,
            ClipCutMode::Auto,
        )],
        jobs: 1,
    };
    let receipt =
        run_clip_batch(&source, &idx, &pinned_auto, "", &auto_plan, &cancel, |_| {}).unwrap();
    assert_eq!(receipt.items[0].actual_mode, ClipCutMode::FrameAccurate);
    assert!(receipt.items[0].fallback_reason.is_some());
    assert!(receipt.items[0].has_audio);
    let out_file = out_auto.join("001_ok.mp4");
    assert_moov_before_mdat(&out_file);
    let probe = verify_clean_decode_and_probe(&out_file);
    assert_eq!(probe["streams"].as_array().unwrap().len(), 2);
    assert_audio_non_silent(&out_file);

    // Also verify WebM (VP9 + Opus): StreamCopy rejected, Auto falls back cleanly with AAC audio
    let webm_path = dir.path().join("vp9_opus.webm");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=160x90:rate=30:duration=2",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=660:sample_rate=48000:duration=2",
        "-c:v",
        "libvpx-vp9",
        "-deadline",
        "realtime",
        "-cpu-used",
        "8",
        "-c:a",
        "libopus",
        "-b:a",
        "96k",
        webm_path.to_str().unwrap(),
    ]);
    let webm_src = ClipSource::open(&webm_path, &cancel).unwrap();
    let webm_idx = open_or_build_seek_index(
        &webm_src,
        None,
        Some(&dir.path().join("cache")),
        IndexOptions::default(),
        &cancel,
        None,
    )
    .unwrap()
    .index;
    assert!(
        probe_stream_copy_support(&webm_src, &webm_idx, &cancel)
            .unwrap()
            .is_err()
    );
    let out_webm = dir.path().join("webm_out");
    fs::create_dir(&out_webm).unwrap();
    let pinned_webm = PinnedDir::open_existing(&out_webm).unwrap();
    let webm_receipt = run_clip_batch(
        &webm_src,
        &webm_idx,
        &pinned_webm,
        "",
        &ClipExportPlan {
            items: vec![make_item(
                1,
                "WebM Auto",
                "001_webm.mp4",
                webm_idx.first_pts,
                webm_idx.first_pts + webm_idx.nominal_frame_ticks() * 30,
                ClipCutMode::Auto,
            )],
            jobs: 1,
        },
        &cancel,
        |_| {},
    )
    .unwrap();
    assert_eq!(
        webm_receipt.items[0].actual_mode,
        ClipCutMode::FrameAccurate
    );
    assert!(webm_receipt.items[0].fallback_reason.is_some());
    assert!(webm_receipt.items[0].has_audio);
    let webm_mp4 = out_webm.join("001_webm.mp4");
    assert_moov_before_mdat(&webm_mp4);
    let _ = verify_clean_decode_and_probe(&webm_mp4);
    assert_audio_non_silent(&webm_mp4);
}

#[test]
fn odd_dimensions_full_range_video_only_and_nonzero_first_pts_extract_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = Cancellation::new().unwrap();
    let cache = dir.path().join("cache");

    // 1. Odd dimension RGB FFV1 MKV (321x181) -> padded to 322x182 with YUV-correct black!
    let odd_src = dir.path().join("odd_rgb.mkv");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "color=c=white:size=321x181:rate=30:duration=2",
        "-c:v",
        "ffv1",
        "-pix_fmt",
        "rgb24",
        odd_src.to_str().unwrap(),
    ]);
    let source_odd = ClipSource::open(&odd_src, &cancel).unwrap();
    let idx_odd = open_or_build_seek_index(
        &source_odd,
        None,
        Some(cache.as_path()),
        IndexOptions::default(),
        &cancel,
        None,
    )
    .unwrap()
    .index;
    let out_odd = dir.path().join("out_odd");
    fs::create_dir(&out_odd).unwrap();
    let pinned_odd = PinnedDir::open_existing(&out_odd).unwrap();
    let rec_odd = run_clip_batch(
        &source_odd,
        &idx_odd,
        &pinned_odd,
        "",
        &ClipExportPlan {
            items: vec![make_item(
                1,
                "Odd Pad",
                "001_odd.mp4",
                idx_odd.first_pts,
                idx_odd.first_pts + idx_odd.nominal_frame_ticks() * 30,
                ClipCutMode::FrameAccurate,
            )],
            jobs: 1,
        },
        &cancel,
        |_| {},
    )
    .unwrap();
    assert_eq!(rec_odd.items[0].src_width, 321);
    assert_eq!(rec_odd.items[0].src_height, 181);
    assert_eq!(rec_odd.items[0].out_width, 322);
    assert_eq!(rec_odd.items[0].out_height, 182);
    assert!(!rec_odd.items[0].has_audio);
    assert!(rec_odd.items[0].expected_adjustment.is_some());
    let odd_mp4 = out_odd.join("001_odd.mp4");
    assert_moov_before_mdat(&odd_mp4);
    let probe_odd = verify_clean_decode_and_probe(&odd_mp4);
    assert_eq!(probe_odd["streams"][0]["width"].as_u64(), Some(322));
    assert_eq!(probe_odd["streams"][0]["height"].as_u64(), Some(182));

    // Verify bottom-right padded pixel is neutral dark (not green Y=0,U=0,V=0)!
    let raw_rgb = Command::new("ffmpeg")
        .args(["-hide_banner", "-v", "error", "-i"])
        .arg(&odd_mp4)
        .args([
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "pipe:1",
        ])
        .output()
        .unwrap();
    assert!(raw_rgb.status.success());
    assert_eq!(raw_rgb.stdout.len(), 322 * 182 * 3);
    let corner = &raw_rgb.stdout[(322 * 182 - 1) * 3..];
    assert!(
        corner[0] < 40 && corner[1] < 40 && corner[2] < 40,
        "expected neutral black pad at bottom-right corner, got RGB={corner:?}"
    );

    // 2. Full-range + non-zero first_pts video-only MP4
    let full_src = dir.path().join("fullrange_offset.mp4");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=30:duration=3",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-g",
        "30",
        "-pix_fmt",
        "yuvj420p",
        "-color_range",
        "pc",
        "-output_ts_offset",
        "3600",
        full_src.to_str().unwrap(),
    ]);
    let source_full = ClipSource::open(&full_src, &cancel).unwrap();
    let idx_full = open_or_build_seek_index(
        &source_full,
        None,
        Some(cache.as_path()),
        IndexOptions::default(),
        &cancel,
        None,
    )
    .unwrap()
    .index;
    assert!(idx_full.first_pts > 0);
    let out_full = dir.path().join("out_full");
    fs::create_dir(&out_full).unwrap();
    let pinned_full = PinnedDir::open_existing(&out_full).unwrap();
    let rec_full = run_clip_batch(
        &source_full,
        &idx_full,
        &pinned_full,
        "",
        &ClipExportPlan {
            items: vec![
                make_item(
                    1,
                    "Full Copy",
                    "001_copy.mp4",
                    idx_full.pts[0],
                    idx_full.pts[1],
                    ClipCutMode::StreamCopy,
                ),
                make_item(
                    2,
                    "Full Accurate",
                    "002_acc.mp4",
                    idx_full.pts[0] + idx_full.nominal_frame_ticks() * 5,
                    idx_full.pts[1] + idx_full.nominal_frame_ticks() * 5,
                    ClipCutMode::FrameAccurate,
                ),
            ],
            jobs: 2,
        },
        &cancel,
        |_| {},
    )
    .unwrap();
    assert!(!rec_full.items[0].has_audio);
    assert!(!rec_full.items[1].has_audio);
    let probe_acc = verify_clean_decode_and_probe(&out_full.join("002_acc.mp4"));
    assert_eq!(probe_acc["streams"][0]["color_range"].as_str(), Some("pc"));
    let start_s: f64 = probe_acc["streams"][0]["start_time"]
        .as_str()
        .unwrap_or("0")
        .parse()
        .unwrap();
    assert!(
        start_s.abs() < 0.15,
        "expected zero-based start, got {start_s}"
    );
}

#[test]
fn refuses_overwrite_dangling_symlink_source_alias_and_leaves_zero_temp_on_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let src_path = dir.path().join("source.mp4");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=30:duration=5",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=5",
        "-c:v",
        "libx264",
        "-preset",
        "veryfast",
        "-g",
        "30",
        "-pix_fmt",
        "yuv420p",
        "-c:a",
        "aac",
        src_path.to_str().unwrap(),
    ]);
    let src_hash_before = sha256_file(&src_path);
    let cancel = Cancellation::new().unwrap();
    let source = ClipSource::open(&src_path, &cancel).unwrap();
    let idx = open_or_build_seek_index(
        &source,
        None,
        Some(&dir.path().join("cache")),
        IndexOptions::default(),
        &cancel,
        None,
    )
    .unwrap()
    .index;

    // 1. Source alias refusal (output filename == source.mp4 in same directory)
    let src_dir = PinnedDir::open_existing(dir.path()).unwrap();
    let alias_err = run_clip_batch(
        &source,
        &idx,
        &src_dir,
        "",
        &ClipExportPlan {
            items: vec![make_item(
                1,
                "Alias",
                "source.mp4",
                idx.pts[0],
                idx.pts[1],
                ClipCutMode::StreamCopy,
            )],
            jobs: 1,
        },
        &cancel,
        |_| {},
    )
    .unwrap_err();
    assert!(matches!(alias_err, Error::Exists(_) | Error::Invalid(_)));
    assert_eq!(sha256_file(&src_path), src_hash_before);

    // 2. Existing file and dangling symlink refusal
    let out_dir = dir.path().join("out");
    fs::create_dir(&out_dir).unwrap();
    fs::write(out_dir.join("001_exists.mp4"), b"precious").unwrap();
    symlink(dir.path().join("missing"), out_dir.join("002_dangling.mp4")).unwrap();
    let pinned_out = PinnedDir::open_existing(&out_dir).unwrap();

    for name in ["001_exists.mp4", "002_dangling.mp4"] {
        let err = run_clip_batch(
            &source,
            &idx,
            &pinned_out,
            "",
            &ClipExportPlan {
                items: vec![make_item(
                    1,
                    "No Overwrite",
                    name,
                    idx.pts[0],
                    idx.pts[1],
                    ClipCutMode::StreamCopy,
                )],
                jobs: 1,
            },
            &cancel,
            |_| {},
        )
        .unwrap_err();
        assert!(
            matches!(err, Error::Exists(_)),
            "expected Exists for {name}, got {err:?}"
        );
    }
    assert_eq!(
        fs::read(out_dir.join("001_exists.mp4")).unwrap(),
        b"precious"
    );

    // 3. Mid-batch cancellation leaves ZERO temp files
    let cancel_dir = dir.path().join("cancel_out");
    fs::create_dir(&cancel_dir).unwrap();
    let pinned_cancel = PinnedDir::open_existing(&cancel_dir).unwrap();
    let cancel_tok = Cancellation::new().unwrap();
    let cancel_trigger = cancel_tok.clone();
    let items: Vec<_> = (1..=12)
        .map(|i| {
            make_item(
                i,
                &format!("Clip {i}"),
                &format!("{i:03}_clip.mp4"),
                idx.pts[0] + idx.nominal_frame_ticks() * 3,
                idx.pts[2],
                ClipCutMode::FrameAccurate,
            )
        })
        .collect();
    let cancel_res = run_clip_batch(
        &source,
        &idx,
        &pinned_cancel,
        "",
        &ClipExportPlan { items, jobs: 2 },
        &cancel_tok,
        move |ev| {
            if ev.status == ClipExportStatus::Done {
                cancel_trigger.cancel();
            }
        },
    );
    assert!(
        matches!(cancel_res, Err(Error::Cancelled)),
        "expected Cancelled, got {cancel_res:?}"
    );
    for entry in fs::read_dir(&cancel_dir).unwrap() {
        let entry = entry.unwrap();
        let fname = entry.file_name().to_string_lossy().into_owned();
        assert!(
            !fname.starts_with(".editbay-tmp"),
            "temp file leaked after cancel: {fname}"
        );
        // Any clip that completed before cancel must be a valid decodable MP4
        let _ = verify_clean_decode_and_probe(&entry.path());
    }
}
