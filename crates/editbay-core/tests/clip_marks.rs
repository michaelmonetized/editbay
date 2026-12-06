use editbay_core::{
    AlphaMode, AssetKind, AssetReference, ClipCutMode, ClipMark, DocumentCommand, DocumentEditor,
    DocumentVersion, Error, FrameRate, MAX_CLIP_MARKS, MediaSource, PictureTiming, Project,
    SourceColor, SourceStream, StreamFormat, TimeBase, adjacent_edge, archive_project, checkpoint,
    clip_output_filename, load, next_clip_mark_name, ordered_marks_for_source, recover_copy,
    recovery_catalog, sanitize_slug, save_new, split_clip_mark,
};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::PathBuf};
use uuid::Uuid;

fn sample_mark(source_path: &str, start_tick: i64, end_tick: i64) -> ClipMark {
    ClipMark {
        id: Uuid::new_v4(),
        name: "Intro clip".into(),
        source_path: PathBuf::from(source_path),
        source_id: None,
        stream_index: 0,
        time_base: TimeBase {
            numerator: 1,
            denominator: 30_000,
        },
        start_tick,
        end_tick,
        cut_mode: ClipCutMode::Auto,
        notes: "Good hook\tline 1\nline 2".into(),
        color: 2,
    }
}

fn attach_ingested_video(project: &mut Project, media_path: PathBuf, bytes: &[u8]) -> (Uuid, Uuid) {
    let sha = format!("{:x}", Sha256::digest(bytes));
    let asset_id = Uuid::new_v4();
    let source_id = Uuid::new_v4();
    project.assets.push(AssetReference {
        id: asset_id,
        kind: AssetKind::Media,
        path: media_path,
        sha256: sha,
        bytes: bytes.len() as u64,
        provenance: "test fixture".into(),
    });
    project.sources.push(MediaSource {
        id: source_id,
        name: "Recording".into(),
        asset: asset_id,
        metadata: BTreeMap::new(),
        streams: vec![
            SourceStream {
                hdr_metadata: Default::default(),
                icc_profile: None,
                index: 0,
                codec: "h264".into(),
                time_base: TimeBase {
                    numerator: 1,
                    denominator: 30_000,
                },
                start_tick: 0,
                duration_ticks: Some(90_000),
                metadata: BTreeMap::new(),
                format: StreamFormat::Video {
                    width: 1920,
                    height: 1080,
                    sample_aspect: FrameRate::new(1, 1).unwrap(),
                    timing: PictureTiming::Constant {
                        rate: FrameRate::new(30, 1).unwrap(),
                    },
                    color: SourceColor::default(),
                    alpha: AlphaMode::Opaque,
                },
            },
            SourceStream {
                hdr_metadata: Default::default(),
                icc_profile: None,
                index: 1,
                codec: "aac".into(),
                time_base: TimeBase {
                    numerator: 1,
                    denominator: 48_000,
                },
                start_tick: 0,
                duration_ticks: Some(144_000),
                metadata: BTreeMap::new(),
                format: StreamFormat::Audio {
                    sample_rate: 48_000,
                    channels: vec!["FL".into(), "FR".into()],
                },
            },
        ],
    });
    (asset_id, source_id)
}

#[test]
fn clip_mark_validation_rejects_invalid_boundaries_controls_and_foreign_keys() {
    let mut project = Project::new("Clip validation").unwrap();
    let (_, source_id) = attach_ingested_video(&mut project, PathBuf::from("/tmp/rec.mp4"), b"abc");

    let valid = sample_mark("/tmp/rec.mp4", 1_000, 61_000);
    assert!(valid.validate(&project).is_ok());

    // Nil identity
    let mut bad = valid.clone();
    bad.id = Uuid::nil();
    assert!(bad.validate(&project).is_err());

    // Cross-namespace UUID collision (with project id and sequence id)
    for collide in [project.id, project.sequences[0].id] {
        let mut p = project.clone();
        let mut m = valid.clone();
        m.id = collide;
        p.clip_marks.push(m);
        assert!(p.validate().is_err());
    }

    // Empty / whitespace / too-long / control-char names
    for name in [
        "",
        "   ",
        &"é".repeat(121),
        "bad\0name",
        "bad\nname",
        "bad\x1bname",
        "bad\u{FFFE}name",
    ] {
        let mut bad = valid.clone();
        bad.name = name.into();
        assert!(
            bad.validate(&project).is_err(),
            "accepted bad name {name:?}"
        );
    }
    // Multibyte UTF-8 at exact 120-char boundary is valid
    let mut exact_name = valid.clone();
    exact_name.name = "é".repeat(120);
    assert!(exact_name.validate(&project).is_ok());

    // Notes bounds & XML-illegal controls (tab/newline allowed)
    let mut ok_notes = valid.clone();
    ok_notes.notes = "é".repeat(500);
    assert!(ok_notes.validate(&project).is_ok());
    for notes in [
        &"é".repeat(501),
        "bad\0note",
        "bad\rnote",
        "bad\x08note",
        "bad\x1fnote",
        "bad\u{FFFF}note",
    ] {
        let mut bad = valid.clone();
        bad.notes = notes.into();
        assert!(bad.validate(&project).is_err());
    }

    // Source path bounds & control chars
    for path in ["", "bad\0path", "bad\npath", &"a".repeat(32_769)] {
        let mut bad = valid.clone();
        bad.source_path = PathBuf::from(path);
        assert!(bad.validate(&project).is_err());
    }

    // Time ranges, sentinel i64::MIN, overflow, invalid TimeBase
    for (s, e) in [
        (100, 100),
        (200, 100),
        (i64::MIN, 0),
        (0, i64::MIN),
        (-10, i64::MAX),
    ] {
        let mut bad = valid.clone();
        bad.start_tick = s;
        bad.end_tick = e;
        assert!(bad.validate(&project).is_err(), "accepted ({s}, {e})");
    }
    let mut bad_tb = valid.clone();
    bad_tb.time_base = TimeBase {
        numerator: 0,
        denominator: 1000,
    };
    assert!(bad_tb.validate(&project).is_err());

    // Color > 8
    let mut bad_color = valid.clone();
    bad_color.color = 9;
    assert!(bad_color.validate(&project).is_err());

    // source_id referential integrity
    let mut linked = valid.clone();
    linked.source_id = Some(source_id);
    assert!(linked.validate(&project).is_ok());

    let mut nil_source = valid.clone();
    nil_source.source_id = Some(Uuid::nil());
    assert!(nil_source.validate(&project).is_err());

    let mut missing_source = valid.clone();
    missing_source.source_id = Some(Uuid::new_v4());
    assert!(missing_source.validate(&project).is_err());

    let mut audio_stream = linked.clone();
    audio_stream.stream_index = 1;
    assert!(audio_stream.validate(&project).is_err());

    let mut mismatched_tb = linked.clone();
    mismatched_tb.time_base = TimeBase {
        numerator: 1,
        denominator: 90_000,
    };
    assert!(mismatched_tb.validate(&project).is_err());

    // RemoveSource refused while ClipMark references it
    let mut p = project.clone();
    p.clip_marks.push(linked);
    let mut editor = DocumentEditor::new(p).unwrap();
    let v = DocumentVersion::of(editor.project());
    assert!(
        editor
            .apply(
                v,
                "Remove referenced source".into(),
                &[DocumentCommand::RemoveSource { id: source_id }]
            )
            .is_err()
    );

    // Collection cap > MAX_CLIP_MARKS rejected
    let mut over = project.clone();
    for i in 0..=MAX_CLIP_MARKS {
        let mut m = sample_mark("/tmp/rec.mp4", i as i64 * 10, i as i64 * 10 + 5);
        m.name = format!("Clip {i}");
        over.clip_marks.push(m);
    }
    assert!(over.validate().is_err());
}

#[test]
fn clip_mark_commands_undo_redo_impact_and_split_work_atomically() {
    assert!(DocumentCommand::capabilities().contains(&"set_clip_mark"));
    assert!(DocumentCommand::capabilities().contains(&"remove_clip_mark"));

    let mut editor = DocumentEditor::new(Project::new("Marks").unwrap()).unwrap();
    let mark1 = sample_mark("/recordings/stream.mp4", 1_000, 91_000);
    let id1 = mark1.id;

    let v0 = DocumentVersion::of(editor.project());
    let r1 = editor
        .apply(
            v0,
            "Add mark".into(),
            &[DocumentCommand::SetClipMark {
                mark: mark1.clone(),
            }],
        )
        .unwrap();
    assert!(r1.changed);
    assert_eq!(r1.after.revision, 1);
    assert_eq!(r1.impact.entities, vec![id1]);
    assert!(r1.impact.compositions.is_empty());

    // No-op repeat leaves revision unchanged
    let r_noop = editor
        .apply(
            r1.after,
            "Repeat mark".into(),
            &[DocumentCommand::SetClipMark {
                mark: mark1.clone(),
            }],
        )
        .unwrap();
    assert!(!r_noop.changed);
    assert_eq!(r_noop.after.revision, 1);

    // Stale version and absent removal fail atomically
    assert!(matches!(
        editor.apply(
            v0,
            "Stale".into(),
            &[DocumentCommand::RemoveClipMark { id: id1 }]
        ),
        Err(Error::StaleCommand {
            expected: 0,
            current: 1
        })
    ));
    assert!(
        editor
            .apply(
                r1.after,
                "Missing".into(),
                &[DocumentCommand::RemoveClipMark { id: Uuid::new_v4() }]
            )
            .is_err()
    );

    // Update mark in place preserving order, including a 120-char UTF-8 name before split
    let mut renamed = mark1.clone();
    renamed.name = "é".repeat(120);
    renamed.cut_mode = ClipCutMode::StreamCopy;
    let r2 = editor
        .apply(
            r1.after,
            "Rename mark".into(),
            &[DocumentCommand::SetClipMark { mark: renamed }],
        )
        .unwrap();
    assert_eq!(editor.project().clip_marks.len(), 1);
    assert_eq!(
        editor.project().clip_marks[0].cut_mode,
        ClipCutMode::StreamCopy
    );

    // Split bounds checks + atomic split with 120-char name truncation
    assert!(split_clip_mark(editor.project(), id1, 1_000).is_err());
    assert!(split_clip_mark(editor.project(), id1, 91_000).is_err());
    assert!(split_clip_mark(editor.project(), Uuid::new_v4(), 45_000).is_err());
    let split_cmds = split_clip_mark(editor.project(), id1, 45_000).unwrap();
    assert_eq!(split_cmds.len(), 2);
    let r3 = editor
        .apply(r2.after, "Split mark".into(), &split_cmds)
        .unwrap();
    assert_eq!(editor.project().clip_marks.len(), 2);
    assert_eq!(editor.project().clip_marks[0].end_tick, 45_000);
    assert_eq!(editor.project().clip_marks[1].start_tick, 45_000);
    assert!(editor.project().clip_marks[1].name.chars().count() <= 120);
    assert!(editor.project().clip_marks[1].name.ends_with(" (2)"));
    assert_eq!(r3.impact.entities.len(), 2);
    assert!(r3.impact.compositions.is_empty());

    // Undo and redo split with monotonic revisions
    let r4 = editor.undo(r3.after).unwrap();
    assert_eq!(r4.after.revision, 4);
    assert_eq!(editor.project().clip_marks.len(), 1);
    assert_eq!(editor.project().clip_marks[0].end_tick, 91_000);

    let r5 = editor.redo(r4.after).unwrap();
    assert_eq!(r5.after.revision, 5);
    assert_eq!(editor.project().clip_marks.len(), 2);

    // Remove mark
    let right_id = editor.project().clip_marks[1].id;
    let r6 = editor
        .apply(
            r5.after,
            "Remove split half".into(),
            &[DocumentCommand::RemoveClipMark { id: right_id }],
        )
        .unwrap();
    assert_eq!(editor.project().clip_marks.len(), 1);
    assert_eq!(r6.impact.entities, vec![right_id]);
}

#[test]
fn slug_ordering_and_adjacent_edge_helpers_isolate_sources() {
    assert_eq!(
        sanitize_slug("Intro: Scene #1 / Best!"),
        "intro-scene-1-best"
    );
    assert_eq!(sanitize_slug("...---___"), "clip");
    assert_eq!(sanitize_slug("../evil/path"), "evil-path");
    assert_eq!(clip_output_filename(7, "Café & Tea"), "007_caf-tea.mp4");
    assert!(sanitize_slug(&"a".repeat(200)).len() <= 64);

    let mut project = Project::new("Multi source").unwrap();
    let a1 = sample_mark("/rec/a.mp4", 300, 600);
    let a2 = sample_mark("/rec/a.mp4", 100, 200);
    let b1 = sample_mark("/rec/b.mp4", 150, 450);
    project.clip_marks = vec![a1.clone(), a2.clone(), b1];

    assert_eq!(next_clip_mark_name(&project.clip_marks), "Clip 004");
    let ordered = ordered_marks_for_source(&project, std::path::Path::new("/rec/a.mp4"));
    assert_eq!(ordered.len(), 2);
    assert_eq!(ordered[0].id, a2.id);
    assert_eq!(ordered[1].id, a1.id);

    // adjacent_edge ignores /rec/b.mp4 (150, 450)
    assert_eq!(
        adjacent_edge(
            &project.clip_marks,
            std::path::Path::new("/rec/a.mp4"),
            250,
            -1
        ),
        Some(200)
    );
    assert_eq!(
        adjacent_edge(
            &project.clip_marks,
            std::path::Path::new("/rec/a.mp4"),
            250,
            1
        ),
        Some(300)
    );
    assert_eq!(
        adjacent_edge(
            &project.clip_marks,
            std::path::Path::new("/rec/a.mp4"),
            100,
            -1
        ),
        None
    );
    assert_eq!(
        adjacent_edge(
            &project.clip_marks,
            std::path::Path::new("/rec/a.mp4"),
            600,
            1
        ),
        None
    );
    assert_eq!(
        adjacent_edge(
            &project.clip_marks,
            std::path::Path::new("/rec/a.mp4"),
            250,
            0
        ),
        None
    );
}

#[test]
fn schema_compatibility_recovery_and_relocated_archive_preserve_clip_marks() {
    // Empty clip_marks is omitted from schema 2 JSON
    let empty_project = Project::new("Clean schema 2").unwrap();
    let json = serde_json::to_string(&empty_project).unwrap();
    assert!(!json.contains("clip_marks"));
    let parsed: Project = serde_json::from_str(&json).unwrap();
    assert!(parsed.clip_marks.is_empty());

    // Schema 1 project with clip_marks is rejected by migrate()
    let mut schema1 = Project::new("Old schema").unwrap();
    schema1.schema = 1;
    schema1.clip_marks.push(sample_mark("/tmp/rec.mp4", 0, 100));
    assert!(schema1.migrate().is_err());

    // Existing schema1.checkpoint still passes SHA-256 verification and migrates cleanly
    let dir = tempfile::tempdir().unwrap();
    let recovery_dir = dir.path().join("recovery");
    let legacy_bucket = recovery_dir.join("legacy-project");
    fs::create_dir_all(&legacy_bucket).unwrap();
    let fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/schema1.checkpoint");
    let copied_legacy = legacy_bucket.join("schema1.checkpoint");
    fs::copy(&fixture, &copied_legacy).unwrap();
    let catalog = recovery_catalog(&recovery_dir).unwrap();
    assert_eq!(catalog.valid.len(), 1);
    assert!(catalog.invalid.is_empty());
    let migrated =
        recover_copy(&catalog.valid[0].path, dir.path().join("migrated.editbay")).unwrap();
    assert!(migrated.clip_marks.is_empty());

    // Recovery checkpoint round-trip preserves clip_marks without touching original
    let mut with_marks = Project::new("Marked project").unwrap();
    let mark = sample_mark("/tmp/rec.mp4", 5_000, 25_000);
    with_marks.clip_marks.push(mark.clone());
    let original_path = dir.path().join("orig.editbay");
    save_new(&with_marks, &original_path).unwrap();
    let cp = checkpoint(&with_marks, Some(&original_path), &recovery_dir).unwrap();
    let recovered = recover_copy(&cp, dir.path().join("recovered.editbay")).unwrap();
    assert_eq!(recovered.clip_marks, vec![mark.clone()]);

    // Archiving with un-ingested clip_marks fails BEFORE creating the archive dir
    let uningested_archive = dir.path().join("archive-uningested");
    assert!(archive_project(&with_marks, &uningested_archive).is_err());
    assert!(!uningested_archive.exists());

    // Archiving with source_id-backed clip_marks remaps to relative .editbay-media/<sha256> and survives relocation
    let media_bytes = b"fake-video-bytes-for-archive-test";
    let media_path = dir.path().join("source.mp4");
    fs::write(&media_path, media_bytes).unwrap();
    let mut archivable = Project::new("Archivable marks").unwrap();
    let (_, source_id) = attach_ingested_video(&mut archivable, media_path.clone(), media_bytes);
    let mut linked_mark = sample_mark(media_path.to_str().unwrap(), 0, 30_000);
    linked_mark.source_id = Some(source_id);
    archivable.clip_marks.push(linked_mark);

    let archive_dir = dir.path().join("archive-v1");
    let archived_proj_path = archive_project(&archivable, &archive_dir).unwrap();
    let raw_archive_json = fs::read_to_string(&archived_proj_path).unwrap();
    assert!(raw_archive_json.contains(".editbay-media/"));
    assert!(!raw_archive_json.contains(media_path.to_str().unwrap()));

    // Relocate archive directory and verify load + save keep clip mark portable
    let relocated_dir = dir.path().join("archive-moved");
    fs::rename(&archive_dir, &relocated_dir).unwrap();
    let relocated_proj_path = relocated_dir.join("Project.editbay");
    let loaded = load(&relocated_proj_path).unwrap();
    assert_eq!(loaded.clip_marks.len(), 1);
    assert_eq!(loaded.clip_marks[0].source_path, loaded.assets[0].path);
    assert!(loaded.clip_marks[0].source_path.starts_with(&relocated_dir));
    assert!(loaded.clip_marks[0].source_path.exists());
}
