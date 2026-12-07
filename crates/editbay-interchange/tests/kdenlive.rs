use editbay_core::{ClipCutMode, ClipMark, FrameRate, TimeBase};
use editbay_interchange::kdenlive::{
    ClipBundleOptions, KdenliveError, KdenliveMarker, export_clip_bundle, render_kdenlive_markers,
    render_kdenlive_xml, ticks_to_frames,
};
use editbay_media::{
    Cancellation,
    clip_extract::{ClipBatchReceipt, ClipExportItemReceipt},
    clip_index::{ClipSource, IndexOptions, open_or_build_seek_index},
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};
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
        "ffmpeg failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn synthetic_receipt(
    index: usize,
    name: &str,
    rel: &str,
    has_audio: bool,
    out_duration_ticks: i64,
    notes: &str,
    color: u8,
) -> ClipExportItemReceipt {
    ClipExportItemReceipt {
        mark_id: Uuid::new_v4(),
        index,
        name: name.into(),
        output_filename: rel.rsplit('/').next().unwrap().into(),
        relative_path: rel.into(),
        requested_mode: ClipCutMode::Auto,
        actual_mode: ClipCutMode::StreamCopy,
        fallback_reason: None,
        expected_adjustment: None,
        requested_start_tick: 0,
        requested_end_tick: out_duration_ticks,
        actual_start_tick: 0,
        actual_end_tick: out_duration_ticks,
        keyframe_snap_delta_ticks: 0,
        out_duration_ticks,
        out_time_base: TimeBase {
            numerator: 1,
            denominator: 30000,
        },
        out_frame_rate: FrameRate::new(30000, 1001).unwrap(),
        video_frames: 1,
        audio_packets: if has_audio { 10 } else { 0 },
        src_width: 1920,
        src_height: 1080,
        out_width: 1920,
        out_height: 1080,
        has_audio,
        file_bytes: 12345,
        sha256: "a".repeat(64),
        elapsed_ms: 1.5,
        notes: notes.into(),
        color,
        published_dev_ino: None,
    }
}

#[test]
fn kdenlive_xml_escapes_adversarial_inputs_rejects_controls_and_matches_schema_1_1() {
    let fps = FrameRate::new(30000, 1001).unwrap();
    let batch = ClipBatchReceipt {
        source_path: PathBuf::from("recording.mp4"),
        source_sha256_partial: "0".repeat(64),
        source_file_bytes: 999999,
        stream_index: 0,
        source_time_base: TimeBase {
            numerator: 1,
            denominator: 30000,
        },
        source_frame_rate: fps,
        source_first_pts: 90000,
        jobs_used: 2,
        total_elapsed_ms: 12.0,
        copy_count: 2,
        reencode_count: 0,
        items: vec![
            // 1-frame A/V clip with adversarial XML + JSON chars
            synthetic_receipt(
                1,
                "Clip <1> & \"quoted\" 'apos' ]]> \u{00E9}",
                "clips/001_clip_1.mp4",
                true,
                1001, // exactly 1 frame at 30000/1001 in 1/30000 tb
                "note </property> & \"json\"",
                2,
            ),
            // Video-only 30-frame clip (must emit <blank> on A1 and be skipped in AVSplit!)
            synthetic_receipt(
                2,
                "Silent B-Roll",
                "clips/002_silent.mp4",
                false,
                30030, // exactly 30 frames
                "",
                4,
            ),
            // Second A/V clip starting at frame 31
            synthetic_receipt(
                3,
                "Outro",
                "clips/003_outro.mp4",
                true,
                15015, // 15 frames
                "final",
                1,
            ),
        ],
    };

    let seq_uuid = Uuid::parse_str("11111111-2222-4333-8444-555555555555").unwrap();
    let xml_bytes = render_kdenlive_xml("Stream <Test> & \"Clips\"", &batch, seq_uuid, 42).unwrap();
    let xml = String::from_utf8(xml_bytes).unwrap();

    // 1. No `root=` on <mlt>, no CDATA, proper escaping
    assert!(xml.contains("<mlt LC_NUMERIC=\"C\" producer=\"main_bin\" version=\"7.42.0\">"));
    assert!(!xml.contains("root="));
    assert!(!xml.contains("<![CDATA["));
    assert!(xml.contains("&lt;1&gt; &amp; &quot;quoted&quot; &apos;apos&apos; ]]&gt;"));

    // 2. Exact Kdenlive 1.1 element ordering:
    // black_track < bin chains < timeline chains < tractor0 < tractor1 < seq tractor < main_bin < wrapper tractor2
    let p_black = xml.find("id=\"black_track\"").unwrap();
    let p_chain1 = xml.find("id=\"chain1\"").unwrap();
    let p_chain_v1 = xml.find("id=\"chain_v1\"").unwrap();
    let p_t0 = xml.find("id=\"tractor0\"").unwrap();
    let p_t1 = xml.find("id=\"tractor1\"").unwrap();
    let p_seq = xml
        .find("tractor id=\"{11111111-2222-4333-8444-555555555555}\"")
        .unwrap();
    let p_main_bin = xml.find("playlist id=\"main_bin\"").unwrap();
    let p_wrap = xml.find("id=\"tractor2\"").unwrap();
    assert!(p_black < p_chain1);
    assert!(p_chain1 < p_chain_v1);
    assert!(p_chain_v1 < p_t0);
    assert!(p_t0 < p_t1);
    assert!(p_t1 < p_seq);
    assert!(p_seq < p_main_bin);
    assert!(p_main_bin < p_wrap);

    // 3. Required Kdenlive 1.1 properties & transitions
    assert!(xml.contains("<property name=\"xml_retain\">1</property>"));
    assert!(xml.contains("<property name=\"kdenlive:docproperties.version\">1.1</property>"));
    assert!(xml.contains("<property name=\"kdenlive:projectTractor\">1</property>"));
    assert!(xml.contains("<property name=\"global_feed\">1</property>"));
    assert!(xml.contains("<property name=\"internal_added\">237</property>"));
    assert!(xml.contains("<property name=\"always_active\">1</property>"));
    assert!(xml.contains("<property name=\"kdenlive:producer_type\">17</property>"));

    // 4. 1-frame clip has inclusive out="0" and length="1"
    assert!(xml.contains("<chain id=\"chain1\" in=\"0\" out=\"0\">"));
    assert!(xml.contains("<property name=\"length\">1</property>"));

    // 5. Video-only clip emits clip_type=2, <blank length="30"/> on A1, NO chain_a2, and ONLY 2 AVSplit entries (at pos 0 and pos 31)!
    assert!(!xml.contains("id=\"chain_a2\""));
    assert!(xml.contains("<property name=\"kdenlive:clip_type\">2</property>"));
    assert!(xml.contains("<blank length=\"30\"/>"));
    assert!(xml.contains("0:0"));
    assert!(xml.contains("1:0"));
    assert!(!xml.contains("0:1"));
    assert!(xml.contains("0:31"));
    assert!(xml.contains("1:31"));

    // 6. Illegal XML 1.0 control character rejected
    let mut bad_batch = batch.clone();
    bad_batch.items[0].name = "bad\x07bell".into();
    assert!(matches!(
        render_kdenlive_xml("ok", &bad_batch, seq_uuid, 1),
        Err(KdenliveError::Invalid(_))
    ));

    // 7. Reject absolute path in clip relative_path
    let mut abs_batch = batch.clone();
    abs_batch.items[0].relative_path = "/etc/passwd".into();
    assert!(matches!(
        render_kdenlive_xml("ok", &abs_batch, seq_uuid, 1),
        Err(KdenliveError::Invalid(_))
    ));

    // 8. Sidecar markers anchored to source_first_pts with fractional FPS + duration >= 1
    let marks = vec![
        ClipMark {
            id: Uuid::new_v4(),
            name: "First".into(),
            source_path: PathBuf::from("recording.mp4"),
            source_id: None,
            stream_index: 0,
            time_base: TimeBase {
                numerator: 1,
                denominator: 30000,
            },
            start_tick: 90000 + 30030, // 30 frames after first_pts
            end_tick: 90000 + 90090,   // 90 frames after first_pts -> duration 60
            cut_mode: ClipCutMode::Auto,
            notes: "intro note".into(),
            color: 3,
        },
        ClipMark {
            id: Uuid::new_v4(),
            name: "Tiny".into(),
            source_path: PathBuf::from("recording.mp4"),
            source_id: None,
            stream_index: 0,
            time_base: TimeBase {
                numerator: 1,
                denominator: 30000,
            },
            start_tick: 90000,
            end_tick: 90100, // sub-frame -> duration clamps to 1
            cut_mode: ClipCutMode::FrameAccurate,
            notes: String::new(),
            color: 0,
        },
    ];
    let markers_bytes = render_kdenlive_markers(&marks, 90000, fps).unwrap();
    let parsed: Vec<KdenliveMarker> = serde_json::from_slice(&markers_bytes).unwrap();
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].pos, 30);
    assert_eq!(parsed[0].duration, 60);
    assert_eq!(parsed[0].comment, "First — intro note");
    assert_eq!(parsed[0].kind, 3);
    assert_eq!(parsed[1].pos, 0);
    assert_eq!(parsed[1].duration, 1);
    assert_eq!(parsed[1].comment, "Tiny");

    // Fractional conversion check for 24000/1001
    let fps_23976 = FrameRate::new(24000, 1001).unwrap();
    assert_eq!(
        ticks_to_frames(
            24024,
            TimeBase {
                numerator: 1,
                denominator: 24000
            },
            fps_23976
        )
        .unwrap(),
        24
    );
}

fn check_melt_available() -> bool {
    Command::new("melt")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

#[test]
fn export_clip_bundle_is_atomic_refuses_overwrite_and_renders_relocated_in_melt() {
    let dir = tempfile::tempdir().unwrap();
    let src_path = dir.path().join("stream.mp4");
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
    assert!(idx.pts.len() >= 4);

    let marks = vec![
        ClipMark {
            id: Uuid::new_v4(),
            name: "Opening Hook".into(),
            source_path: src_path.clone(),
            source_id: None,
            stream_index: idx.stream_index,
            time_base: idx.time_base,
            start_tick: idx.pts[0],
            end_tick: idx.pts[1],
            cut_mode: ClipCutMode::Auto,
            notes: "keyframe copy".into(),
            color: 1,
        },
        ClipMark {
            id: Uuid::new_v4(),
            name: "Mid Highlight".into(),
            source_path: src_path.clone(),
            source_id: None,
            stream_index: idx.stream_index,
            time_base: idx.time_base,
            start_tick: idx.pts[2] + idx.nominal_frame_ticks() * 10,
            end_tick: idx.pts[3] + idx.nominal_frame_ticks() * 10,
            cut_mode: ClipCutMode::Auto,
            notes: "accurate cut".into(),
            color: 2,
        },
    ];

    let orig_bundle = dir.path().join("orig_bundle");
    let opts = ClipBundleOptions {
        project_name: "Evening Stream".into(),
        mode_override: None,
        jobs: 2,
        write_kdenlive: true,
        markers_only: false,
    };
    let receipt =
        export_clip_bundle(&source, &idx, &marks, &orig_bundle, &opts, &cancel, |_| {}).unwrap();
    let kdenlive_path = receipt.kdenlive_project.as_ref().unwrap();
    let markers_path = receipt.kdenlive_markers.as_ref().unwrap();
    let manifest_path = receipt.manifest_path.as_ref().unwrap();
    assert!(kdenlive_path.exists());
    assert!(markers_path.exists());
    assert!(manifest_path.exists());

    // Second export into the same directory refuses overwrite
    let dup = export_clip_bundle(&source, &idx, &marks, &orig_bundle, &opts, &cancel, |_| {});
    assert!(matches!(dup, Err(KdenliveError::Exists(_))));

    // Markers-only export works cleanly in a separate dir
    let markers_only_dir = dir.path().join("markers_only");
    let mo_opts = ClipBundleOptions {
        markers_only: true,
        ..opts.clone()
    };
    let mo_rec = export_clip_bundle(
        &source,
        &idx,
        &marks,
        &markers_only_dir,
        &mo_opts,
        &cancel,
        |_| {},
    )
    .unwrap();
    assert!(mo_rec.clips_dir.is_none());
    assert!(mo_rec.kdenlive_project.is_none());
    assert!(mo_rec.kdenlive_markers.as_ref().unwrap().exists());

    // Relocate the ENTIRE bundle to a different path and invoke melt from an unrelated CWD!
    let relocated = dir.path().join("relocated_bundle");
    let kdenlive_name = kdenlive_path.file_name().unwrap().to_os_string();
    fs::rename(&orig_bundle, &relocated).unwrap();
    let relocated_kdenlive = relocated.join(&kdenlive_name);
    assert!(relocated_kdenlive.exists());

    let elsewhere = dir.path().join("unrelated_cwd");
    fs::create_dir(&elsewhere).unwrap();

    if check_melt_available() {
        // Pass 1: melt -consumer xml all=1
        let xml_out = Command::new("melt")
            .current_dir(&elsewhere)
            .env("QT_QPA_PLATFORM", "offscreen")
            .env("QT_QPA_PLATFORMTHEME", "minimal")
            .arg(&relocated_kdenlive)
            .args(["-consumer", "xml", "all=1"])
            .output()
            .unwrap();
        assert!(
            xml_out.status.success(),
            "melt -consumer xml failed: {}",
            String::from_utf8_lossy(&xml_out.stderr)
        );
        let resolved_xml = String::from_utf8_lossy(&xml_out.stdout);
        assert!(
            resolved_xml.contains("kdenlive:projectTractor")
                && resolved_xml.contains("320x180 30fps"),
            "melt xml stdout:\n{resolved_xml}"
        );

        // Pass 2: melt -consumer avformat:<tmp.mp4> (actually decodes every frame & audio sample!)
        let rendered_mp4 = elsewhere.join("melt_rendered.mp4");
        let render_arg = format!("avformat:{}", rendered_mp4.display());
        let render_out = Command::new("melt")
            .current_dir(&elsewhere)
            .env("QT_QPA_PLATFORM", "offscreen")
            .env("QT_QPA_PLATFORMTHEME", "minimal")
            .arg(&relocated_kdenlive)
            .args(["-consumer", &render_arg, "vcodec=libx264", "acodec=aac"])
            .output()
            .unwrap();
        assert!(
            render_out.status.success(),
            "melt avformat render failed: {}",
            String::from_utf8_lossy(&render_out.stderr)
        );
        assert!(rendered_mp4.exists());

        // Verify melt's rendered output with ffprobe + non-silent audio
        let probe = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-print_format",
                "json",
                "-show_format",
                "-show_streams",
            ])
            .arg(&rendered_mp4)
            .output()
            .unwrap();
        assert!(probe.status.success());
        let info: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
        let streams = info["streams"].as_array().unwrap();
        assert_eq!(streams.len(), 2, "expected video + audio from melt render");
        assert_eq!(streams[0]["width"].as_u64(), Some(320));
        assert_eq!(streams[0]["height"].as_u64(), Some(180));
        let dur: f64 = info["format"]["duration"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!(
            (1.6..=2.5).contains(&dur),
            "expected ~2.0s stitched timeline from melt, got {dur}s"
        );
        assert_audio_audible(&rendered_mp4);
    }
}

fn assert_audio_audible(path: &Path) {
    let out = Command::new("ffmpeg")
        .args(["-hide_banner", "-v", "error", "-i"])
        .arg(path)
        .args(["-vn", "-f", "f32le", "-ac", "1", "-ar", "48000", "pipe:1"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let peak = out
        .stdout
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c).abs())
        .fold(0.0f32, f32::max);
    assert!(peak > 0.01, "expected audible melt output, peak={peak}");
}
