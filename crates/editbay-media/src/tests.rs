use crate::{
    Cancellation, DeliveryFormat, Error, LosslessMovProfile, LosslessMovWriter, PixelEncoding,
    SourceFile, VideoReader,
    clip_index::{ClipSource, IndexOptions, open_or_build_seek_index},
    ffi::NativeScrubber,
    planes::RightGuardedBuf,
};
use editbay_core::FrameRate;
use std::{
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicU64,
};
use tempfile::tempdir;

const SENTINEL: u8 = 0xa5;
const PREFILL: u8 = 0x5a;
const GUARD_BYTES: usize = 256;

struct NarrowFixture {
    path: PathBuf,
    width: u32,
    height: u32,
    label: &'static str,
    expected_pix_fmt: &'static str,
}

fn run_ffmpeg_fixture(args: &[&str], out: &Path) {
    let output = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-y", "-threads", "1"])
        .args(args)
        .arg(out)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "ffmpeg fixture failed ({}): {}",
        out.display(),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn ffmpeg_reference_raw(path: &Path, pix_fmt: &str, frames: usize) -> Vec<u8> {
    let output = Command::new("ffmpeg")
        .args(["-nostdin", "-v", "error", "-threads", "1", "-i"])
        .arg(path)
        .args([
            "-frames:v",
            &frames.to_string(),
            "-sws_flags",
            "bilinear",
            "-pix_fmt",
            pix_fmt,
            "-f",
            "rawvideo",
            "-",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "ffmpeg reference decode failed ({}, {pix_fmt}): {}",
        path.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn build_shared_narrow_fixtures(dir: &Path) -> Vec<NarrowFixture> {
    let mut fixtures = Vec::new();

    // Even yuv420p fixtures via libx264 (3 distinct frames from testsrc)
    for (w, h) in [
        (2u32, 2u32),
        (4, 4),
        (6, 4),
        (8, 8),
        (14, 8),
        (16, 4),
        (18, 8),
        (32, 2),
        (258, 8),
    ] {
        let path = dir.join(format!("yuv420p_{w}x{h}.mkv"));
        let src = format!("testsrc=size={w}x{h}:rate=1:duration=3");
        run_ffmpeg_fixture(
            &[
                "-f",
                "lavfi",
                "-i",
                &src,
                "-frames:v",
                "3",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-pix_fmt",
                "yuv420p",
            ],
            &path,
        );
        fixtures.push(NarrowFixture {
            path,
            width: w,
            height: h,
            label: "yuv420p/libx264",
            expected_pix_fmt: "yuv420p",
        });
    }

    // Odd & narrow yuv444p fixtures via ffv1 (testsrc preserves exact odd dims including 1x1)
    for (w, h) in [(1u32, 1u32), (3, 3), (7, 5), (15, 9), (31, 3)] {
        let path = dir.join(format!("yuv444p_{w}x{h}.mkv"));
        let src = format!("testsrc=size={w}x{h}:rate=1:duration=3");
        run_ffmpeg_fixture(
            &[
                "-f",
                "lavfi",
                "-i",
                &src,
                "-frames:v",
                "3",
                "-c:v",
                "ffv1",
                "-pix_fmt",
                "yuv444p",
            ],
            &path,
        );
        fixtures.push(NarrowFixture {
            path,
            width: w,
            height: h,
            label: "yuv444p/ffv1",
            expected_pix_fmt: "yuv444p",
        });
    }

    // True planar gbrp fixtures via utvideo (ffv1 silently falls back to packed bgr0)
    for (w, h) in [(1u32, 1u32), (3, 3), (7, 5)] {
        let path = dir.join(format!("gbrp_{w}x{h}.mkv"));
        let src = format!("testsrc=size={w}x{h}:rate=1:duration=3");
        run_ffmpeg_fixture(
            &[
                "-f",
                "lavfi",
                "-i",
                &src,
                "-frames:v",
                "3",
                "-c:v",
                "utvideo",
                "-pix_fmt",
                "gbrp",
            ],
            &path,
        );
        fixtures.push(NarrowFixture {
            path,
            width: w,
            height: h,
            label: "gbrp/utvideo",
            expected_pix_fmt: "gbrp",
        });
    }

    fixtures
}

fn rmse(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let sum: f64 = a
        .iter()
        .zip(b)
        .map(|(&x, &y)| (f64::from(x) - f64::from(y)).powi(2))
        .sum();
    (sum / a.len() as f64).sqrt()
}

#[test]
fn narrow_native_picture_conversion_preserves_output_boundaries() {
    let directory = tempdir().unwrap();
    let cache_dir = directory.path().join("cache");
    let fixtures = build_shared_narrow_fixtures(directory.path());

    for fixture in &fixtures {
        let ctx = format!("{} {}x{}", fixture.label, fixture.width, fixture.height);
        let cancel = Cancellation::new().unwrap();
        let source = SourceFile::open(&fixture.path, &cancel).unwrap();
        let probe = source.probe(cancel.clone()).unwrap();
        assert_eq!(
            probe.streams[0]
                .metadata
                .get("editbay.pixel_format_name")
                .map(String::as_str),
            Some(fixture.expected_pix_fmt),
            "unexpected pixel format for {ctx}"
        );

        let bytes = fixture.width as usize * fixture.height as usize * 4;
        let expected_all = ffmpeg_reference_raw(&fixture.path, "rgba", 3);
        assert_eq!(expected_all.len(), bytes * 3, "{ctx}");

        // 1. VideoReader sequential decode into RightGuardedBuf + 256-byte sentinel Vec
        let mut reader = VideoReader::open(&fixture.path).unwrap();
        assert_eq!(
            (reader.info.width as u32, reader.info.height as u32),
            (fixture.width, fixture.height),
            "{ctx}"
        );

        let mut page_buf = RightGuardedBuf::new(bytes, PREFILL);
        let first_meta = reader
            .read_picture(page_buf.as_mut_slice(), None)
            .unwrap()
            .unwrap();
        page_buf.assert_leading_untouched(&format!("reader seq0 {ctx}"));
        assert_eq!(page_buf.as_slice(), &expected_all[..bytes], "seq0 {ctx}");

        let mut guarded = vec![SENTINEL; bytes + GUARD_BYTES * 2];
        guarded[GUARD_BYTES..GUARD_BYTES + bytes].fill(PREFILL);
        let second_meta = reader
            .read_picture(&mut guarded[GUARD_BYTES..GUARD_BYTES + bytes], None)
            .unwrap()
            .unwrap();
        assert_eq!(&guarded[..GUARD_BYTES], &[SENTINEL; GUARD_BYTES], "{ctx}");
        assert_eq!(
            &guarded[GUARD_BYTES + bytes..],
            &[SENTINEL; GUARD_BYTES],
            "{ctx}"
        );
        assert_eq!(
            &guarded[GUARD_BYTES..GUARD_BYTES + bytes],
            &expected_all[bytes..bytes * 2],
            "seq1 {ctx}"
        );

        let third_meta = reader
            .read_picture(page_buf.as_mut_slice(), None)
            .unwrap()
            .unwrap();
        page_buf.assert_leading_untouched(&format!("reader seq2 {ctx}"));
        assert_eq!(
            page_buf.as_slice(),
            &expected_all[bytes * 2..bytes * 3],
            "seq2 {ctx}"
        );
        assert!(
            first_meta.source_tick < second_meta.source_tick
                && second_meta.source_tick < third_meta.source_tick,
            "timestamps not increasing for {ctx}"
        );

        // Multi-frame exact seek exercising skip-forward (details->pts < tick)
        let target_tick = third_meta.source_tick.unwrap();
        let mut seek_buf = RightGuardedBuf::new(bytes, PREFILL);
        let seek_meta = reader
            .read_picture(seek_buf.as_mut_slice(), Some(target_tick))
            .unwrap()
            .unwrap();
        seek_buf.assert_leading_untouched(&format!("reader seek {ctx}"));
        assert_eq!(seek_meta.source_tick, Some(target_tick), "{ctx}");
        assert_eq!(
            seek_buf.as_slice(),
            &expected_all[bytes * 2..bytes * 3],
            "seek2 {ctx}"
        );

        // 2. NativeScrubber (clip_index.c) 1:1 narrow conversion through RightGuardedBuf + sentinels
        let clip_source = ClipSource::open(&fixture.path, &cancel).unwrap();
        let loaded = open_or_build_seek_index(
            &clip_source,
            None,
            Some(&cache_dir),
            IndexOptions::default(),
            &cancel,
            None,
        )
        .unwrap();
        let index = loaded.index;
        let preempt = AtomicU64::new(1);
        let mut scrubber = NativeScrubber::open(
            clip_source.file(),
            clip_source.path(),
            index.stream_index,
            fixture.width,
            fixture.height,
            cancel.clone(),
        )
        .unwrap();
        scrubber
            .seed_keyframes(&index.pts, &index.dts, &index.pos)
            .unwrap();
        assert_eq!(
            (scrubber.dst_width, scrubber.dst_height),
            (fixture.width, fixture.height),
            "scrubber dims {ctx}"
        );

        let kf_pts = index.pts[0];
        let kf_dts = index.dts[0];
        let nom = index.nominal_frame_ticks();

        // Call order: decode(exact=false) -> decode(exact=true) -> step_next -> step_prev
        let mut fast_buf = RightGuardedBuf::new(bytes, PREFILL);
        let fast_pts = scrubber
            .decode(
                false,
                kf_pts,
                kf_pts,
                kf_dts,
                nom,
                Some(&preempt),
                1,
                fast_buf.as_mut_slice(),
            )
            .unwrap();
        fast_buf.assert_leading_untouched(&format!("scrubber fast {ctx}"));
        assert_eq!(fast_pts, kf_pts, "{ctx}");
        assert_ne!(
            fast_buf.as_slice(),
            vec![PREFILL; bytes].as_slice(),
            "{ctx}"
        );

        let mut exact_buf = RightGuardedBuf::new(bytes, PREFILL);
        let exact_pts = scrubber
            .decode(
                true,
                kf_pts,
                kf_pts,
                kf_dts,
                nom,
                Some(&preempt),
                1,
                exact_buf.as_mut_slice(),
            )
            .unwrap();
        exact_buf.assert_leading_untouched(&format!("scrubber exact0 {ctx}"));
        assert_eq!(exact_pts, kf_pts, "{ctx}");
        assert_eq!(
            exact_buf.as_slice(),
            &expected_all[..bytes],
            "scrubber exact0 pixel parity {ctx}"
        );
        assert!(
            rmse(fast_buf.as_slice(), exact_buf.as_slice()) <= 4.0,
            "scrubber fast vs exact RMS {ctx}"
        );

        let mut step_guarded = vec![SENTINEL; bytes + GUARD_BYTES * 2];
        step_guarded[GUARD_BYTES..GUARD_BYTES + bytes].fill(PREFILL);
        let next_pts = scrubber
            .step_next(
                exact_pts,
                Some(&preempt),
                1,
                &mut step_guarded[GUARD_BYTES..GUARD_BYTES + bytes],
            )
            .unwrap();
        assert_eq!(
            &step_guarded[..GUARD_BYTES],
            &[SENTINEL; GUARD_BYTES],
            "scrubber step_next lead {ctx}"
        );
        assert_eq!(
            &step_guarded[GUARD_BYTES + bytes..],
            &[SENTINEL; GUARD_BYTES],
            "scrubber step_next trail {ctx}"
        );
        assert!(next_pts > exact_pts, "scrubber step_next monotonic {ctx}");
        assert_eq!(
            &step_guarded[GUARD_BYTES..GUARD_BYTES + bytes],
            &expected_all[bytes..bytes * 2],
            "scrubber step_next pixel parity {ctx}"
        );

        let mut prev_buf = RightGuardedBuf::new(bytes, PREFILL);
        let prev_pts = scrubber
            .step_prev(
                next_pts,
                kf_pts,
                kf_dts,
                Some(&preempt),
                1,
                prev_buf.as_mut_slice(),
            )
            .unwrap();
        prev_buf.assert_leading_untouched(&format!("scrubber step_prev {ctx}"));
        assert_eq!(prev_pts, exact_pts, "scrubber step_prev pts {ctx}");
        assert_eq!(
            prev_buf.as_slice(),
            &expected_all[..bytes],
            "scrubber step_prev pixel parity {ctx}"
        );
    }

    // 3. Rgba16Le and RgbaF32Le narrow guarded conversion (exercises 8-bpp RGBA64LE staging & F32)
    for (w, h, file, max_rms) in [
        (8u32, 8u32, "yuv420p_8x8.mkv", 20.0f64),
        (18, 8, "yuv420p_18x8.mkv", 20.0f64),
        (7, 5, "yuv444p_7x5.mkv", 2.0f64),
    ] {
        let path = directory.path().join(file);
        let expected_8 = ffmpeg_reference_raw(&path, "rgba", 1);
        let bytes16 = w as usize * h as usize * 8;

        let mut r16 = VideoReader::open_with_encoding(&path, PixelEncoding::Rgba16Le).unwrap();
        let mut buf16 = RightGuardedBuf::new(bytes16, PREFILL);
        assert!(
            r16.read_picture(buf16.as_mut_slice(), None)
                .unwrap()
                .is_some()
        );
        buf16.assert_leading_untouched(&format!("rgba16 {file}"));
        let high_bytes: Vec<u8> = buf16
            .as_slice()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&le| (u16::from_le_bytes(le) >> 8) as u8)
            .collect();
        let high_rms = rmse(&high_bytes, &expected_8);
        assert!(
            high_rms <= max_rms,
            "rgba16 high bytes diverged from rgba8 reference ({file}): rmse={high_rms}"
        );
        // Every opaque pixel's 16-bit alpha channel must decode to u16::MAX.
        assert!(
            buf16
                .as_slice()
                .as_chunks::<8>()
                .0
                .iter()
                .all(|px| u16::from_le_bytes([px[6], px[7]]) == u16::MAX),
            "rgba16 alpha mismatch ({file})"
        );

        let mut sent16 = vec![SENTINEL; bytes16 + GUARD_BYTES * 2];
        sent16[GUARD_BYTES..GUARD_BYTES + bytes16].fill(PREFILL);
        let mut r16_b = VideoReader::open_with_encoding(&path, PixelEncoding::Rgba16Le).unwrap();
        assert!(
            r16_b
                .read_picture(&mut sent16[GUARD_BYTES..GUARD_BYTES + bytes16], None)
                .unwrap()
                .is_some()
        );
        assert_eq!(&sent16[..GUARD_BYTES], &[SENTINEL; GUARD_BYTES]);
        assert_eq!(&sent16[GUARD_BYTES + bytes16..], &[SENTINEL; GUARD_BYTES]);
        assert_eq!(
            &sent16[GUARD_BYTES..GUARD_BYTES + bytes16],
            buf16.as_slice()
        );

        let expected_f32: Vec<u8> = buf16
            .as_slice()
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|&le| (f32::from(u16::from_le_bytes(le)) / 65535.0f32).to_le_bytes())
            .collect();
        let bytes32 = w as usize * h as usize * 16;
        assert_eq!(expected_f32.len(), bytes32);
        let mut rf32 = VideoReader::open_with_encoding(&path, PixelEncoding::RgbaF32Le).unwrap();
        let mut buf32 = RightGuardedBuf::new(bytes32, PREFILL);
        assert!(
            rf32.read_picture(buf32.as_mut_slice(), None)
                .unwrap()
                .is_some()
        );
        buf32.assert_leading_untouched(&format!("rgbaf32 {file}"));
        assert_eq!(buf32.as_slice(), expected_f32.as_slice(), "rgbaf32 {file}");
    }

    // Exact byte-for-byte Rgba16Le parity against ffmpeg on narrow odd 10-bit planar gbrp10le
    let gbrp10_path = directory.path().join("gbrp10le_7x5.mkv");
    run_ffmpeg_fixture(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=7x5:rate=1:duration=1",
            "-frames:v",
            "1",
            "-c:v",
            "ffv1",
            "-pix_fmt",
            "gbrp10le",
        ],
        &gbrp10_path,
    );
    let expected_gbrp10 = ffmpeg_reference_raw(&gbrp10_path, "rgba64le", 1);
    let mut r_g10 = VideoReader::open_with_encoding(&gbrp10_path, PixelEncoding::Rgba16Le).unwrap();
    let mut buf_g10 = RightGuardedBuf::new(7 * 5 * 8, PREFILL);
    assert!(
        r_g10
            .read_picture(buf_g10.as_mut_slice(), None)
            .unwrap()
            .is_some()
    );
    buf_g10.assert_leading_untouched("rgba16 gbrp10le 7x5");
    assert_eq!(buf_g10.as_slice(), expected_gbrp10.as_slice());

    // 4. Negative geometry & cancellation checks leave sentinels and pre-filled payload untouched
    let sample_path = directory.path().join("yuv420p_8x8.mkv");
    let bytes = 8 * 8 * 4;
    let mut reader = VideoReader::open(&sample_path).unwrap();
    for bad_len in [bytes - 1, bytes + 1] {
        let mut buf = vec![SENTINEL; bad_len + GUARD_BYTES * 2];
        buf[GUARD_BYTES..GUARD_BYTES + bad_len].fill(PREFILL);
        assert!(
            reader
                .read_picture(&mut buf[GUARD_BYTES..GUARD_BYTES + bad_len], None)
                .is_err()
        );
        assert_eq!(&buf[..GUARD_BYTES], &[SENTINEL; GUARD_BYTES]);
        assert_eq!(
            &buf[GUARD_BYTES..GUARD_BYTES + bad_len],
            &vec![PREFILL; bad_len]
        );
        assert_eq!(&buf[GUARD_BYTES + bad_len..], &[SENTINEL; GUARD_BYTES]);
    }

    let cancel = Cancellation::new().unwrap();
    let owned = SourceFile::open(&sample_path, &cancel).unwrap();
    let mut c_reader = VideoReader::open_stream(&owned, 0, cancel.clone()).unwrap();
    cancel.cancel();
    let mut c_buf = vec![SENTINEL; bytes + GUARD_BYTES * 2];
    c_buf[GUARD_BYTES..GUARD_BYTES + bytes].fill(PREFILL);
    assert!(matches!(
        c_reader.read_picture(&mut c_buf[GUARD_BYTES..GUARD_BYTES + bytes], None),
        Err(Error::Cancelled)
    ));
    assert_eq!(&c_buf[..GUARD_BYTES], &[SENTINEL; GUARD_BYTES]);
    assert_eq!(
        &c_buf[GUARD_BYTES..GUARD_BYTES + bytes],
        &vec![PREFILL; bytes]
    );
    assert_eq!(&c_buf[GUARD_BYTES + bytes..], &[SENTINEL; GUARD_BYTES]);
}

#[test]
fn narrow_scrubber_downscale_and_error_paths_preserve_boundaries() {
    let directory = tempdir().unwrap();
    let cache_dir = directory.path().join("cache");
    let bframe_path = directory.path().join("bframe_64x48.mp4");
    run_ffmpeg_fixture(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=64x48:rate=24:duration=1",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-g",
            "12",
            "-bf",
            "2",
            "-pix_fmt",
            "yuv420p",
        ],
        &bframe_path,
    );

    let cancel = Cancellation::new().unwrap();
    let clip_source = ClipSource::open(&bframe_path, &cancel).unwrap();
    let loaded = open_or_build_seek_index(
        &clip_source,
        None,
        Some(&cache_dir),
        IndexOptions::default(),
        &cancel,
        None,
    )
    .unwrap();
    let index = loaded.index;
    let preempt = AtomicU64::new(1);
    let kf_pts = index.pts[0];
    let kf_dts = index.dts[0];
    let nom = index.nominal_frame_ticks();

    // Width-binding max bounds exercising odd and narrow dst_width values
    for (max_w, max_h, exp_w, exp_h) in [
        (1u32, 1u32, 1u32, 1u32),
        (3, 3, 3, 2),
        (7, 6, 7, 5),
        (8, 8, 8, 6),
        (15, 12, 15, 11),
        (17, 14, 17, 12),
        (31, 24, 31, 23),
    ] {
        let mut scrubber = NativeScrubber::open(
            clip_source.file(),
            clip_source.path(),
            index.stream_index,
            max_w,
            max_h,
            cancel.clone(),
        )
        .unwrap();
        scrubber
            .seed_keyframes(&index.pts, &index.dts, &index.pos)
            .unwrap();
        assert_eq!(
            (scrubber.dst_width, scrubber.dst_height),
            (exp_w, exp_h),
            "preview_dims({max_w}x{max_h})"
        );
        let bytes = exp_w as usize * exp_h as usize * 4;

        let mut fast_buf = RightGuardedBuf::new(bytes, PREFILL);
        let fast_pts = scrubber
            .decode(
                false,
                kf_pts,
                kf_pts,
                kf_dts,
                nom,
                Some(&preempt),
                1,
                fast_buf.as_mut_slice(),
            )
            .unwrap();
        fast_buf.assert_leading_untouched(&format!("downscale fast {exp_w}x{exp_h}"));
        assert_ne!(fast_buf.as_slice(), vec![PREFILL; bytes].as_slice());

        let mut exact_buf = RightGuardedBuf::new(bytes, PREFILL);
        let exact_pts = scrubber
            .decode(
                true,
                kf_pts,
                kf_pts,
                kf_dts,
                nom,
                Some(&preempt),
                1,
                exact_buf.as_mut_slice(),
            )
            .unwrap();
        exact_buf.assert_leading_untouched(&format!("downscale exact {exp_w}x{exp_h}"));
        assert_eq!(exact_pts, fast_pts);

        let mut step_buf = RightGuardedBuf::new(bytes, PREFILL);
        let next_pts = scrubber
            .step_next(exact_pts, Some(&preempt), 1, step_buf.as_mut_slice())
            .unwrap();
        step_buf.assert_leading_untouched(&format!("downscale step_next {exp_w}x{exp_h}"));
        assert!(next_pts > exact_pts);

        let mut prev_buf = RightGuardedBuf::new(bytes, PREFILL);
        let prev_pts = scrubber
            .step_prev(
                next_pts,
                kf_pts,
                kf_dts,
                Some(&preempt),
                1,
                prev_buf.as_mut_slice(),
            )
            .unwrap();
        prev_buf.assert_leading_untouched(&format!("downscale step_prev {exp_w}x{exp_h}"));
        assert_eq!(prev_pts, exact_pts);
        assert_eq!(prev_buf.as_slice(), exact_buf.as_slice());

        // Undersized buffer fails cleanly without touching sentinels or payload
        let small = bytes - 1;
        let mut small_buf = vec![SENTINEL; small + GUARD_BYTES * 2];
        small_buf[GUARD_BYTES..GUARD_BYTES + small].fill(PREFILL);
        assert!(
            scrubber
                .decode(
                    true,
                    kf_pts,
                    kf_pts,
                    kf_dts,
                    nom,
                    Some(&preempt),
                    1,
                    &mut small_buf[GUARD_BYTES..GUARD_BYTES + small],
                )
                .is_err()
        );
        assert_eq!(&small_buf[..GUARD_BYTES], &[SENTINEL; GUARD_BYTES]);
        assert_eq!(
            &small_buf[GUARD_BYTES..GUARD_BYTES + small],
            &vec![PREFILL; small]
        );
        assert_eq!(&small_buf[GUARD_BYTES + small..], &[SENTINEL; GUARD_BYTES]);
    }

    // Cancellation leaves sentinels and pre-filled payload untouched
    let cancel_scrubber = Cancellation::new().unwrap();
    let mut scrubber = NativeScrubber::open(
        clip_source.file(),
        clip_source.path(),
        index.stream_index,
        7,
        6,
        cancel_scrubber.clone(),
    )
    .unwrap();
    let bytes = scrubber.dst_width as usize * scrubber.dst_height as usize * 4;
    cancel_scrubber.cancel();
    let mut c_buf = vec![SENTINEL; bytes + GUARD_BYTES * 2];
    c_buf[GUARD_BYTES..GUARD_BYTES + bytes].fill(PREFILL);
    assert!(matches!(
        scrubber.decode(
            true,
            kf_pts,
            kf_pts,
            kf_dts,
            nom,
            Some(&preempt),
            1,
            &mut c_buf[GUARD_BYTES..GUARD_BYTES + bytes],
        ),
        Err(Error::Cancelled)
    ));
    assert_eq!(&c_buf[..GUARD_BYTES], &[SENTINEL; GUARD_BYTES]);
    assert_eq!(
        &c_buf[GUARD_BYTES..GUARD_BYTES + bytes],
        &vec![PREFILL; bytes]
    );
    assert_eq!(&c_buf[GUARD_BYTES + bytes..], &[SENTINEL; GUARD_BYTES]);
}

#[test]
fn narrow_delivery_writer_avoids_simd_overreads_and_preserves_signal() {
    let cancel = Cancellation::new().unwrap();

    let encode_and_verify_rgba8 =
        |format: DeliveryFormat, width: u32, height: u32, vary_alpha: bool| {
            if format.availability().status != "available" {
                return;
            }
            let profile = LosslessMovProfile {
                width,
                height,
                frame_rate: FrameRate::new(24, 1).unwrap(),
                first_frame: 0,
                frames: 3,
                sample_rate: 48000,
                channels: vec!["FL".into(), "FR".into()],
            };
            let file = tempfile::NamedTempFile::new().unwrap();
            let mut writer =
                LosslessMovWriter::encoded(file.as_file(), profile.clone(), format, cancel.clone())
                    .unwrap();

            let make_frame = |frame: u64| -> Vec<u8> {
                let mut out = Vec::with_capacity(width as usize * height as usize * 4);
                for y in 0..height {
                    for x in 0..width {
                        let r = (64 + (x % 32) * 3) as u8;
                        let g = (64 + frame as u32 * 12 + (x + y) % 16 * 2) as u8;
                        let b = (64 + (y % 32) * 4) as u8;
                        let a = if vary_alpha {
                            (128 + ((x * 5 + y * 7 + frame as u32 * 11) % 120)) as u8
                        } else {
                            255
                        };
                        out.extend_from_slice(&[r, g, b, a]);
                    }
                }
                out
            };

            let mut sample = 0u64;
            for frame in 0..profile.frames {
                let expected = make_frame(frame);
                let mut guarded = RightGuardedBuf::new(expected.len(), 0);
                guarded.as_mut_slice().copy_from_slice(&expected);
                writer.picture(frame, guarded.as_slice()).unwrap();
                guarded.assert_leading_untouched(&format!("{format:?} {width}x{height} f{frame}"));
                let end = profile.samples_through(frame + 1).unwrap();
                while sample < end {
                    let count = (end - sample).min(4096);
                    let pcm = vec![0.0f32; count as usize * 2];
                    writer.sound(sample, &pcm).unwrap();
                    sample += count;
                }
            }
            writer.finish().unwrap();
            file.as_file().sync_all().unwrap();

            let source = SourceFile::open(file.path(), &cancel).unwrap();
            let mut reader = VideoReader::open_stream(&source, 0, cancel.clone()).unwrap();
            assert_eq!(
                (reader.info.width as u32, reader.info.height as u32),
                (width, height),
                "{format:?}"
            );
            let mut count = 0u64;
            let mut rgb_sq = 0.0f64;
            let mut alpha_sq = 0.0f64;
            while let Some(decoded) = reader.next_frame().unwrap() {
                let expected = make_frame(count);
                assert_eq!(decoded.rgba.len(), expected.len());
                for (a, e) in decoded
                    .rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(expected.as_chunks::<4>().0)
                {
                    for ch in 0..3 {
                        rgb_sq += (f64::from(a[ch]) - f64::from(e[ch])).powi(2);
                    }
                    alpha_sq += (f64::from(a[3]) - f64::from(e[3])).powi(2);
                }
                count += 1;
            }
            assert_eq!(count, profile.frames, "{format:?} {width}x{height}");
            let pixels = (count * u64::from(width) * u64::from(height)) as f64;
            let rgb_rms = (rgb_sq / (pixels * 3.0)).sqrt();
            let alpha_rms = (alpha_sq / pixels).sqrt();
            assert!(
                rgb_rms < 24.0,
                "{format:?} {width}x{height} RGB RMS too high: {rgb_rms}"
            );
            if vary_alpha {
                assert!(
                    alpha_rms < 8.0,
                    "{format:?} {width}x{height} alpha RMS too high: {alpha_rms}"
                );
            }
        };

    // H264Mp4: even narrow widths including 2..14 (red->green SIGSEGV repro widths for codec.c)
    for (w, h) in [(2u32, 2u32), (4, 4), (8, 8), (14, 8), (18, 8)] {
        encode_and_verify_rgba8(DeliveryFormat::H264Mp4, w, h, false);
    }

    // ProresMov: narrow & odd widths with varying straight alpha
    for (w, h) in [(1u32, 1u32), (3, 3), (7, 5), (8, 8), (14, 8), (15, 9)] {
        encode_and_verify_rgba8(DeliveryFormat::ProresMov, w, h, true);
    }

    // HevcMainMp4: 18x16 with RGBA16LE (8 bpp) input staging into sws_scale
    if DeliveryFormat::HevcMainMp4.availability().status == "available" {
        let (width, height) = (18u32, 16u32);
        let profile = LosslessMovProfile {
            width,
            height,
            frame_rate: FrameRate::new(24, 1).unwrap(),
            first_frame: 0,
            frames: 2,
            sample_rate: 48000,
            channels: vec!["FL".into(), "FR".into()],
        };
        let file = tempfile::NamedTempFile::new().unwrap();
        let mut writer = LosslessMovWriter::encoded(
            file.as_file(),
            profile.clone(),
            DeliveryFormat::HevcMainMp4,
            cancel.clone(),
        )
        .unwrap();
        let make_frame16 = |frame: u64| -> Vec<u8> {
            let mut out = Vec::with_capacity(width as usize * height as usize * 8);
            for y in 0..height {
                for x in 0..width {
                    let r = ((64 + (x % 32) * 3) as u16) * 257;
                    let g = ((64 + frame as u32 * 12 + (x + y) % 16 * 2) as u16) * 257;
                    let b = ((64 + (y % 32) * 4) as u16) * 257;
                    for ch in [r, g, b, u16::MAX] {
                        out.extend_from_slice(&ch.to_le_bytes());
                    }
                }
            }
            out
        };
        let mut sample = 0u64;
        for frame in 0..profile.frames {
            let expected = make_frame16(frame);
            let mut guarded = RightGuardedBuf::new(expected.len(), 0);
            guarded.as_mut_slice().copy_from_slice(&expected);
            writer.picture(frame, guarded.as_slice()).unwrap();
            guarded.assert_leading_untouched(&format!("HevcMainMp4 18x16 f{frame}"));
            let end = profile.samples_through(frame + 1).unwrap();
            while sample < end {
                let count = (end - sample).min(4096);
                writer
                    .sound(sample, &vec![0.0f32; count as usize * 2])
                    .unwrap();
                sample += count;
            }
        }
        writer.finish().unwrap();
        file.as_file().sync_all().unwrap();

        let source = SourceFile::open(file.path(), &cancel).unwrap();
        let mut reader = VideoReader::open_stream(&source, 0, cancel.clone()).unwrap();
        assert_eq!(
            (reader.info.width as u32, reader.info.height as u32),
            (width, height)
        );
        let mut count = 0u64;
        let mut rgb_sq = 0.0f64;
        while let Some(decoded) = reader.next_frame().unwrap() {
            let expected16 = make_frame16(count);
            for (actual, exp) in decoded
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .zip(expected16.as_chunks::<8>().0)
            {
                for ch in 0..3 {
                    let e8 = f64::from(u16::from_le_bytes([exp[ch * 2], exp[ch * 2 + 1]]) / 257);
                    rgb_sq += (f64::from(actual[ch]) - e8).powi(2);
                }
            }
            count += 1;
        }
        assert_eq!(count, profile.frames, "HevcMainMp4 18x16");
        let rgb_rms = (rgb_sq / (count as f64 * f64::from(width * height) * 3.0)).sqrt();
        assert!(
            rgb_rms < 24.0,
            "HevcMainMp4 18x16 RGB RMS too high: {rgb_rms}"
        );
    }
}
