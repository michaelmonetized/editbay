use editbay_media::{
    Cancellation, Error,
    atomic_fs::PinnedDir,
    clip_index::{
        ClipScrubber, ClipSource, IndexOptions, SeekIndex, open_or_build_seek_index,
        set_preempt_serial,
    },
};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::Command,
    sync::{Arc, atomic::AtomicU64},
};

fn run_ffmpeg(args: &[&str]) {
    let status = Command::new("ffmpeg")
        .arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-y")
        .args(args)
        .status()
        .expect("ffmpeg must be installed for media tests");
    assert!(status.success(), "ffmpeg failed for args: {args:?}");
}

fn generate_bframe_mp4(path: &Path) {
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=30:duration=4",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=4",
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
        "96k",
        "-movflags",
        "+faststart",
        path.to_str().unwrap(),
    ]);
}

#[test]
fn atomic_fs_refuses_overwrite_and_dangling_symlinks_and_rolls_back_by_inode() {
    let dir = tempfile::tempdir().unwrap();
    let pinned = PinnedDir::open_existing(dir.path()).unwrap();

    // Publish new file
    let mut staged = pinned.stage_file().unwrap();
    std::io::Write::write_all(staged.file_mut(), b"hello-world").unwrap();
    let (dev, ino) = pinned.publish_no_overwrite(staged, "clip.mp4").unwrap();
    assert_eq!(
        fs::read(dir.path().join("clip.mp4")).unwrap(),
        b"hello-world"
    );

    // Second publish to same name fails with Error::Exists without modifying original
    let mut staged2 = pinned.stage_file().unwrap();
    std::io::Write::write_all(staged2.file_mut(), b"evil-overwrite").unwrap();
    assert!(matches!(
        pinned.publish_no_overwrite(staged2, "clip.mp4"),
        Err(Error::Exists(_))
    ));
    assert_eq!(
        fs::read(dir.path().join("clip.mp4")).unwrap(),
        b"hello-world"
    );

    // Dangling symlink is detected and refused
    symlink(
        dir.path().join("nonexistent-target"),
        dir.path().join("dangling.mp4"),
    )
    .unwrap();
    assert!(pinned.entry_exists("dangling.mp4").unwrap());
    let mut staged3 = pinned.stage_file().unwrap();
    std::io::Write::write_all(staged3.file_mut(), b"nope").unwrap();
    assert!(matches!(
        pinned.publish_no_overwrite(staged3, "dangling.mp4"),
        Err(Error::Exists(_))
    ));
    assert!(!dir.path().join("nonexistent-target").exists());

    // Wrong inode does not unlink; matching inode unlinks
    pinned
        .unlink_if_same_inode("clip.mp4", dev, ino.wrapping_add(1))
        .unwrap();
    assert!(dir.path().join("clip.mp4").exists());
    pinned.unlink_if_same_inode("clip.mp4", dev, ino).unwrap();
    assert!(!dir.path().join("clip.mp4").exists());

    // Exclusive subdir refuses second creation
    let sub = pinned.create_subdir_exclusive("clips", 0o755).unwrap();
    assert!(sub.path().ends_with("clips"));
    assert!(matches!(
        pinned.create_subdir_exclusive("clips", 0o755),
        Err(Error::Exists(_))
    ));
}

#[test]
fn ebidx_cache_corrupt_stale_symlink_and_permissions_are_handled_safely() {
    let dir = tempfile::tempdir().unwrap();
    let cache_dir = dir.path().join("cache");
    let media_path = dir.path().join("sample.mp4");
    generate_bframe_mp4(&media_path);

    let cancel = Cancellation::new().unwrap();
    let source = ClipSource::open(&media_path, &cancel).unwrap();
    let first = open_or_build_seek_index(
        &source,
        None,
        Some(&cache_dir),
        IndexOptions::default(),
        &cancel,
        None,
    )
    .unwrap();
    assert!(!first.cache_hit);
    assert!(first.index.keyframe_count() >= 4);
    assert!(first.index.has_audio());
    let ebidx_path = first.cache_path.clone().unwrap();
    let perms = fs::metadata(&ebidx_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(perms, 0o600);

    // Warm load hits persistent cache
    let warm = open_or_build_seek_index(
        &source,
        None,
        Some(&cache_dir),
        IndexOptions::default(),
        &cancel,
        None,
    )
    .unwrap();
    assert!(warm.cache_hit);
    assert_eq!(warm.index, first.index);

    // Corrupt matrix: each must trigger clean rebuild instead of crash/panic
    let valid_bytes = fs::read(&ebidx_path).unwrap();
    let mut bad_magic = valid_bytes.clone();
    bad_magic[0] = b'X';
    let mut bad_version = valid_bytes.clone();
    bad_version[4] = 99;
    let mut bitflip = valid_bytes.clone();
    bitflip[200] ^= 0x01;
    let mut huge_count = valid_bytes.clone();
    huge_count[144..148].copy_from_slice(&u32::MAX.to_le_bytes());

    for payload in [
        Vec::new(),
        vec![0u8; 32],
        valid_bytes[..valid_bytes.len() - 10].to_vec(),
        bad_magic,
        bad_version,
        bitflip,
        huge_count,
    ] {
        fs::write(&ebidx_path, &payload).unwrap();
        let rebuilt = open_or_build_seek_index(
            &source,
            None,
            Some(&cache_dir),
            IndexOptions::default(),
            &cancel,
            None,
        )
        .unwrap();
        assert!(!rebuilt.cache_hit, "corrupt cache must rebuild");
        assert_eq!(rebuilt.index.pts, first.index.pts);
    }

    // Symlink at cache path is refused (never followed/overwritten) and cleanly rebuilt
    let victim = dir.path().join("victim.txt");
    fs::write(&victim, b"do-not-touch").unwrap();
    fs::remove_file(&ebidx_path).unwrap();
    symlink(&victim, &ebidx_path).unwrap();
    let rebuilt_over_link = open_or_build_seek_index(
        &source,
        None,
        Some(&cache_dir),
        IndexOptions::default(),
        &cancel,
        None,
    )
    .unwrap();
    assert!(!rebuilt_over_link.cache_hit);
    assert_eq!(fs::read(&victim).unwrap(), b"do-not-touch");

    // Mutated source triggers SourceChanged on existing handle and cache miss on fresh open
    let mut bytes = fs::read(&media_path).unwrap();
    bytes.push(0);
    fs::write(&media_path, &bytes).unwrap();
    assert!(matches!(
        source.check_current(&cancel),
        Err(Error::SourceChanged(_))
    ));
}

#[test]
fn hostile_inputs_packet_cap_and_fifo_are_rejected_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let cancel = Cancellation::new().unwrap();

    // Missing file and directory
    assert!(ClipSource::open(&dir.path().join("missing.mp4"), &cancel).is_err());
    assert!(ClipSource::open(dir.path(), &cancel).is_err());

    // 0-byte and garbage files
    let empty = dir.path().join("empty.mp4");
    fs::write(&empty, b"").unwrap();
    let empty_src = ClipSource::open(&empty, &cancel).unwrap();
    assert!(
        open_or_build_seek_index(
            &empty_src,
            None,
            Some(&dir.path().join("cache")),
            IndexOptions::default(),
            &cancel,
            None,
        )
        .is_err()
    );

    let garbage = dir.path().join("garbage.mp4");
    fs::write(&garbage, b"not a valid video container at all").unwrap();
    let garbage_src = ClipSource::open(&garbage, &cancel).unwrap();
    assert!(
        open_or_build_seek_index(
            &garbage_src,
            None,
            Some(&dir.path().join("cache")),
            IndexOptions::default(),
            &cancel,
            None,
        )
        .is_err()
    );

    // ffconcat secondary-resource playlist rejected by format_whitelist / reject_secondary
    let ffconcat = dir.path().join("evil.ffconcat");
    fs::write(&ffconcat, b"ffconcat version 1.0\nfile '/etc/passwd'\n").unwrap();
    let ff_src = ClipSource::open(&ffconcat, &cancel).unwrap();
    assert!(
        open_or_build_seek_index(
            &ff_src,
            None,
            Some(&dir.path().join("cache")),
            IndexOptions::default(),
            &cancel,
            None,
        )
        .is_err()
    );

    // Audio-only file rejected
    let audio_only = dir.path().join("tone.wav");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000:duration=1",
        audio_only.to_str().unwrap(),
    ]);
    let audio_src = ClipSource::open(&audio_only, &cancel).unwrap();
    assert!(
        open_or_build_seek_index(
            &audio_src,
            None,
            Some(&dir.path().join("cache")),
            IndexOptions::default(),
            &cancel,
            None,
        )
        .is_err()
    );

    // Non-regular FIFO rejected immediately via O_NONBLOCK + S_ISREG without hanging
    let fifo = dir.path().join("pipe.mp4");
    let mkfifo = Command::new("mkfifo").arg(&fifo).status().unwrap();
    assert!(mkfifo.success());
    assert!(ClipSource::open(&fifo, &cancel).is_err());

    // Packet cap enforcement
    let valid = dir.path().join("cap.mp4");
    generate_bframe_mp4(&valid);
    let src = ClipSource::open(&valid, &cancel).unwrap();
    let capped = open_or_build_seek_index(
        &src,
        None,
        Some(&dir.path().join("cache")),
        IndexOptions {
            max_video_packets: 10,
            max_keyframes: 100,
            force_scan: true,
        },
        &cancel,
        None,
    );
    assert!(capped.is_err());

    // Out-of-range stream index rejected
    assert!(
        open_or_build_seek_index(
            &src,
            Some(99),
            Some(&dir.path().join("cache")),
            IndexOptions::default(),
            &cancel,
            None,
        )
        .is_err()
    );
}

#[test]
fn fastpaths_scrubber_stepping_preemption_and_preview_bounds_work_across_containers() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let cancel = Cancellation::new().unwrap();

    // 1. Non-B-frame MP4 hits container fast path
    let mp4_fast = dir.path().join("fast.mp4");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=640x360:rate=30:duration=3",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-bf",
        "0",
        "-g",
        "30",
        "-keyint_min",
        "30",
        "-sc_threshold",
        "0",
        "-pix_fmt",
        "yuv420p",
        mp4_fast.to_str().unwrap(),
    ]);
    let fast_src = ClipSource::open(&mp4_fast, &cancel).unwrap();
    let fast_idx = open_or_build_seek_index(
        &fast_src,
        None,
        Some(&cache),
        IndexOptions::default(),
        &cancel,
        None,
    )
    .unwrap();
    assert!(fast_idx.index.used_fastpath());
    assert!(fast_idx.index.frame_index_known());
    assert!(fast_idx.index.keyframe_count() >= 3);

    // 2. MKV with Cues hits container fast path and covers final GOP in end_pts
    let mkv_path = dir.path().join("cues.mkv");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=30:duration=3",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-bf",
        "0",
        "-g",
        "30",
        "-pix_fmt",
        "yuv420p",
        mkv_path.to_str().unwrap(),
    ]);
    let mkv_src = ClipSource::open(&mkv_path, &cancel).unwrap();
    let mkv_idx = open_or_build_seek_index(
        &mkv_src,
        None,
        Some(&cache),
        IndexOptions::default(),
        &cancel,
        None,
    )
    .unwrap();
    assert!(mkv_idx.index.used_fastpath());
    assert!(mkv_idx.index.duration_ms() >= 2800);

    // 3. MPEG-TS (non-zero first_pts, unindexed demuxer) exercises fallback scan + seeding
    let ts_path = dir.path().join("stream.ts");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=30:duration=3",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-g",
        "30",
        "-pix_fmt",
        "yuv420p",
        ts_path.to_str().unwrap(),
    ]);
    let ts_src = ClipSource::open(&ts_path, &cancel).unwrap();
    let ts_idx = open_or_build_seek_index(
        &ts_src,
        None,
        Some(&cache),
        IndexOptions::default(),
        &cancel,
        None,
    )
    .unwrap();
    assert!(!ts_idx.index.used_fastpath());
    assert!(ts_idx.index.first_pts > 0);
    let ts_preempt = Arc::new(AtomicU64::new(1));
    let mut ts_scrubber = ClipScrubber::open(
        &ts_src,
        ts_idx.index.clone(),
        960,
        540,
        cancel.clone(),
        ts_preempt,
    )
    .unwrap();
    let ts_frame = ts_scrubber
        .scrub_keyframe(ts_idx.index.timestamp_to_pts(1500), 1)
        .unwrap();
    assert!(ts_frame.pts >= ts_idx.index.first_pts);
    assert_eq!(
        ts_frame.rgba.len(),
        (ts_frame.width * ts_frame.height * 4) as usize
    );

    // 4. B-frame MP4 exact scrubbing, forward/backward stepping, LRU hit, and preemption
    let bframe_path = dir.path().join("bframe.mp4");
    generate_bframe_mp4(&bframe_path);
    let bf_src = ClipSource::open(&bframe_path, &cancel).unwrap();
    let bf_idx = open_or_build_seek_index(
        &bf_src,
        None,
        Some(&cache),
        IndexOptions::default(),
        &cancel,
        None,
    )
    .unwrap();
    assert!(!bf_idx.index.used_fastpath()); // video_delay > 0 forces exact demux scan
    let preempt = Arc::new(AtomicU64::new(1));
    let mut scrubber = ClipScrubber::open(
        &bf_src,
        bf_idx.index.clone(),
        960,
        540,
        cancel.clone(),
        preempt.clone(),
    )
    .unwrap();

    // Keyframe scrub lands on exact nearest keyframe
    let mid_pts = bf_idx.index.timestamp_to_pts(2500);
    let expected_kf = bf_idx
        .index
        .nearest_keyframe_at_or_before(mid_pts)
        .unwrap()
        .1;
    let kf_frame = scrubber.scrub_keyframe(mid_pts, 1).unwrap();
    assert_eq!(kf_frame.pts, expected_kf);
    assert!(kf_frame.keyframe_aligned);

    // Exact scrub lands <= mid_pts and matches repeated LRU hit
    let ex1 = scrubber.scrub_exact(mid_pts, 1).unwrap();
    assert!(ex1.pts <= mid_pts && ex1.pts >= expected_kf);
    let ex1_lru = scrubber.scrub_exact(ex1.pts, 1).unwrap();
    assert!(ex1_lru.lru_hit);
    assert_eq!(ex1_lru.rgba, ex1.rgba);

    // Step forward (+1) and step backward (-1) return strictly monotonic then original PTS
    let next = scrubber.step_next(ex1.pts, 1).unwrap();
    assert!(next.pts > ex1.pts);
    let back = scrubber.step_prev(next.pts, 1).unwrap();
    assert_eq!(back.pts, ex1.pts);

    // Target before first_pts clamps cleanly to first frame; target past end_pts clamps to last frame
    let clamped_start = scrubber
        .scrub_exact(bf_idx.index.first_pts - 10_000, 1)
        .unwrap();
    assert_eq!(clamped_start.pts, bf_idx.index.first_pts);
    let clamped_end = scrubber
        .scrub_exact(bf_idx.index.end_pts + 100_000, 1)
        .unwrap();
    assert!(clamped_end.pts <= bf_idx.index.last_pts);

    // In-flight preemption via latest_serial returns Error::Preempted immediately
    set_preempt_serial(&preempt, 99);
    let preempted = scrubber.scrub_exact(bf_idx.index.timestamp_to_pts(1200), 1);
    assert!(matches!(preempted, Err(Error::Preempted)));

    // 5. Portrait + odd-dimension + RGB gbrp scaling fits strictly inside 960x540
    let portrait = dir.path().join("portrait_rgb.mkv");
    run_ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=601x1081:rate=24:duration=1",
        "-c:v",
        "ffv1",
        "-pix_fmt",
        "gbrp",
        portrait.to_str().unwrap(),
    ]);
    let p_src = ClipSource::open(&portrait, &cancel).unwrap();
    let p_idx = open_or_build_seek_index(
        &p_src,
        None,
        Some(&cache),
        IndexOptions::default(),
        &cancel,
        None,
    )
    .unwrap();
    let p_preempt = Arc::new(AtomicU64::new(1));
    let mut p_scrubber = ClipScrubber::open(
        &p_src,
        p_idx.index.clone(),
        960,
        540,
        cancel.clone(),
        p_preempt,
    )
    .unwrap();
    let (pw, ph) = p_scrubber.preview_size();
    assert!(pw <= 960 && ph <= 540 && pw >= 1 && ph >= 1);
    let p_frame = p_scrubber.scrub_exact(p_idx.index.first_pts, 1).unwrap();
    assert_eq!((p_frame.width, p_frame.height), (pw, ph));

    // Exact cancellation check
    let cancelled = Cancellation::new().unwrap();
    cancelled.cancel();
    assert!(matches!(
        ClipSource::open(&bframe_path, &cancelled),
        Err(Error::Cancelled)
    ));
    let _ = SeekIndex::to_ebidx_bytes(&bf_idx.index).unwrap();
}
