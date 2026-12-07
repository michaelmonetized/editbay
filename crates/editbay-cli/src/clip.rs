use editbay_core::{
    ClipCutMode, ClipMark, DocumentCommand, DocumentEditor, DocumentVersion, FrameRate, TimeBase,
    load, ordered_marks_for_source, save_if_unchanged, split_clip_mark,
};
use editbay_interchange::kdenlive::{ClipBundleOptions, export_clip_bundle};
use editbay_media::{
    Cancellation,
    clip_extract::{ClipExportStatus, probe_stream_copy_support},
    clip_index::{ClipScrubber, ClipSource, IndexOptions, open_or_build_seek_index},
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    ffi::OsString,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicU64},
    time::{Duration, Instant},
};
use uuid::Uuid;

pub const CLIP_INDEX_HELP: &str = "Usage:
  editbay clip-index SOURCE [--stream N] [--cache-dir DIR]

Build or load the persistent .ebidx keyframe seek index for a local recording.
";

pub const CLIP_SEEK_HELP: &str = "Usage:
  editbay clip-seek SOURCE TIMESTAMP_MS [--stream N] [--exact] [--cache-dir DIR]

Decode a preview frame near TIMESTAMP_MS (nearest keyframe by default, or exact
frame <= TIMESTAMP_MS with --exact) using the persistent seek index.
";

pub const CLIP_MARKS_HELP: &str = "Usage:
  editbay clip-marks list FILE [SOURCE_PATH]
  editbay clip-marks add FILE SOURCE_PATH START_TICK END_TICK TIMEBASE_NUM TIMEBASE_DEN NAME [--mode auto|copy|accurate] [--stream N] [--color 0..8] [--notes TEXT]
  editbay clip-marks split FILE MARK_ID AT_TICK
  editbay clip-marks remove FILE MARK_ID

Inspect and edit typed clip marks in an EditBay project via DocumentEditor.
";

pub const CLIP_EXPORT_HELP: &str = "Usage:
  editbay clip-export FILE OUT_DIR [--source PATH] [--mode auto|copy|accurate] [--jobs N] [--cache-dir DIR] [--kdenlive] [--markers-only]

Batch-extract marked clips without overwriting existing files, optionally writing
a Kdenlive 1.1 project, sidecar markers JSON, and clip-manifest.json.
";

fn print_json(value: impl serde::Serialize) -> Result<(), Box<dyn std::error::Error>> {
    writeln!(
        std::io::stdout().lock(),
        "{}",
        serde_json::to_string_pretty(&value)?
    )?;
    Ok(())
}

fn as_str<'a>(arg: &'a OsString, label: &str) -> Result<&'a str, Box<dyn std::error::Error>> {
    arg.to_str()
        .ok_or_else(|| format!("{label} must be valid UTF-8").into())
}

fn parse_mode(value: &str) -> Result<ClipCutMode, Box<dyn std::error::Error>> {
    match value {
        "auto" => Ok(ClipCutMode::Auto),
        "copy" | "stream_copy" => Ok(ClipCutMode::StreamCopy),
        "accurate" | "frame_accurate" => Ok(ClipCutMode::FrameAccurate),
        other => Err(format!("unknown cut mode '{other}' (expected auto|copy|accurate)").into()),
    }
}

fn is_help_token(arg: &OsString) -> bool {
    arg == "--help" || arg == "-h"
}

pub fn run(args: &[OsString]) -> Result<(), Box<dyn std::error::Error>> {
    let cmd = args.first().and_then(|s| s.to_str()).unwrap_or("");
    match cmd {
        "clip-index" => {
            if args.get(1).is_some_and(is_help_token) {
                print!("{CLIP_INDEX_HELP}");
                return Ok(());
            }
            run_clip_index(&args[1..])
        }
        "clip-seek" => {
            if args.get(1).is_some_and(is_help_token) {
                print!("{CLIP_SEEK_HELP}");
                return Ok(());
            }
            run_clip_seek(&args[1..])
        }
        "clip-marks" => {
            if args.len() == 1 || args.get(1).is_some_and(is_help_token) {
                print!("{CLIP_MARKS_HELP}");
                return Ok(());
            }
            run_clip_marks(&args[1..])
        }
        "clip-export" => {
            if args.get(1).is_some_and(is_help_token) {
                print!("{CLIP_EXPORT_HELP}");
                return Ok(());
            }
            run_clip_export(&args[1..])
        }
        _ => Err(format!("unknown clip command '{cmd}'").into()),
    }
}

#[derive(Serialize)]
struct ClipIndexOutput<'a> {
    source: &'a Path,
    stream_index: u32,
    audio_stream_index: Option<u32>,
    width: u32,
    height: u32,
    time_base: TimeBase,
    frame_rate: FrameRate,
    keyframe_count: usize,
    total_video_packets: u64,
    first_pts: i64,
    last_pts: i64,
    end_pts: i64,
    duration_ms: u64,
    fastpath_container: bool,
    cache_hit: bool,
    cache_path: Option<PathBuf>,
    cache_bytes: Option<u64>,
    cache_warning: Option<String>,
    elapsed_ms: f64,
    stream_copy_supported: bool,
    stream_copy_reason: Option<String>,
}

#[derive(Serialize)]
struct ClipSeekOutput<'a> {
    source: &'a Path,
    requested_ms: u64,
    target_pts: i64,
    decoded_pts: i64,
    decoded_ms: i64,
    exact: bool,
    keyframe_aligned: bool,
    width: u32,
    height: u32,
    rgba_bytes: usize,
    rgba_sha256: String,
    index_cache_hit: bool,
    seek_elapsed_ms: f64,
}

fn run_clip_index(args: &[OsString]) -> Result<(), Box<dyn std::error::Error>> {
    if args.is_empty() {
        return Err(format!("missing SOURCE\n\n{CLIP_INDEX_HELP}").into());
    }
    let source_path = Path::new(&args[0]);
    let _ = as_str(&args[0], "source path")?;
    let mut stream: Option<u32> = None;
    let mut cache_dir: Option<PathBuf> = None;
    let mut i = 1;
    while i < args.len() {
        match as_str(&args[i], "flag")? {
            "-h" | "--help" => {
                print!("{CLIP_INDEX_HELP}");
                return Ok(());
            }
            "--stream" => {
                i += 1;
                let v = args.get(i).ok_or("--stream requires a stream index")?;
                stream = Some(as_str(v, "stream index")?.parse()?);
            }
            "--cache-dir" => {
                i += 1;
                let v = args.get(i).ok_or("--cache-dir requires a directory path")?;
                let _ = as_str(v, "cache-dir")?;
                cache_dir = Some(PathBuf::from(v));
            }
            other => {
                return Err(format!("unexpected argument '{other}'\n\n{CLIP_INDEX_HELP}").into());
            }
        }
        i += 1;
    }

    let cancel = Cancellation::new()?;
    let source = ClipSource::open(source_path, &cancel)?;
    let loaded = open_or_build_seek_index(
        &source,
        stream,
        cache_dir.as_deref(),
        IndexOptions::default(),
        &cancel,
        None,
    )?;
    let copy_probe = probe_stream_copy_support(&source, &loaded.index, &cancel)?;
    let idx = &loaded.index;
    print_json(ClipIndexOutput {
        source: source_path,
        stream_index: idx.stream_index,
        audio_stream_index: idx.audio_stream_index,
        width: idx.width,
        height: idx.height,
        time_base: idx.time_base,
        frame_rate: idx.frame_rate,
        keyframe_count: idx.keyframe_count(),
        total_video_packets: idx.total_video_packets,
        first_pts: idx.first_pts,
        last_pts: idx.last_pts,
        end_pts: idx.end_pts,
        duration_ms: idx.duration_ms(),
        fastpath_container: idx.used_fastpath(),
        cache_hit: loaded.cache_hit,
        cache_path: loaded.cache_path,
        cache_bytes: loaded.cache_bytes,
        cache_warning: loaded.cache_warning,
        elapsed_ms: loaded.elapsed_ms,
        stream_copy_supported: copy_probe.is_ok(),
        stream_copy_reason: copy_probe.err(),
    })
}

fn run_clip_seek(args: &[OsString]) -> Result<(), Box<dyn std::error::Error>> {
    if args.len() < 2 {
        return Err(format!("missing SOURCE or TIMESTAMP_MS\n\n{CLIP_SEEK_HELP}").into());
    }
    let source_path = Path::new(&args[0]);
    let _ = as_str(&args[0], "source path")?;
    let timestamp_ms: u64 = as_str(&args[1], "timestamp_ms")?.parse()?;
    let mut stream: Option<u32> = None;
    let mut exact = false;
    let mut cache_dir: Option<PathBuf> = None;
    let mut i = 2;
    while i < args.len() {
        match as_str(&args[i], "flag")? {
            "-h" | "--help" => {
                print!("{CLIP_SEEK_HELP}");
                return Ok(());
            }
            "--stream" => {
                i += 1;
                let v = args.get(i).ok_or("--stream requires a stream index")?;
                stream = Some(as_str(v, "stream index")?.parse()?);
            }
            "--exact" => exact = true,
            "--cache-dir" => {
                i += 1;
                let v = args.get(i).ok_or("--cache-dir requires a directory path")?;
                let _ = as_str(v, "cache-dir")?;
                cache_dir = Some(PathBuf::from(v));
            }
            other => {
                return Err(format!("unexpected argument '{other}'\n\n{CLIP_SEEK_HELP}").into());
            }
        }
        i += 1;
    }

    let cancel = Cancellation::new()?;
    let source = ClipSource::open(source_path, &cancel)?;
    let loaded = open_or_build_seek_index(
        &source,
        stream,
        cache_dir.as_deref(),
        IndexOptions::default(),
        &cancel,
        None,
    )?;
    let target_pts = loaded.index.timestamp_to_pts(timestamp_ms);
    let preemption = Arc::new(AtomicU64::new(1));
    let mut scrubber =
        ClipScrubber::open(&source, loaded.index, 960, 540, cancel.clone(), preemption)?;

    let seek_start = Instant::now();
    let frame = if exact {
        scrubber.scrub_exact(target_pts, 1)?
    } else {
        scrubber.scrub_keyframe(target_pts, 1)?
    };
    let seek_elapsed_ms = seek_start.elapsed().as_secs_f64() * 1000.0;
    source.check_current(&cancel)?;

    print_json(ClipSeekOutput {
        source: source_path,
        requested_ms: timestamp_ms,
        target_pts,
        decoded_pts: frame.pts,
        decoded_ms: frame.ms,
        exact,
        keyframe_aligned: frame.keyframe_aligned,
        width: frame.width,
        height: frame.height,
        rgba_bytes: frame.rgba.len(),
        rgba_sha256: format!("{:x}", Sha256::digest(&frame.rgba)),
        index_cache_hit: loaded.cache_hit,
        seek_elapsed_ms,
    })
}

fn run_clip_marks(args: &[OsString]) -> Result<(), Box<dyn std::error::Error>> {
    let sub = as_str(&args[0], "clip-marks subcommand")?;
    if args.get(1).is_some_and(is_help_token) {
        print!("{CLIP_MARKS_HELP}");
        return Ok(());
    }
    match sub {
        "list" => {
            if args.len() < 2 || args.len() > 3 {
                return Err(format!(
                    "usage: editbay clip-marks list FILE [SOURCE_PATH]\n\n{CLIP_MARKS_HELP}"
                )
                .into());
            }
            let project = load(Path::new(&args[1]))?;
            let marks: Vec<&ClipMark> = if let Some(src) = args.get(2) {
                ordered_marks_for_source(&project, Path::new(src))
            } else {
                let mut all: Vec<&ClipMark> = project.clip_marks.iter().collect();
                all.sort_by(|a, b| {
                    a.source_path
                        .cmp(&b.source_path)
                        .then_with(|| a.start_tick.cmp(&b.start_tick))
                        .then_with(|| a.end_tick.cmp(&b.end_tick))
                        .then_with(|| a.id.cmp(&b.id))
                });
                all
            };
            print_json(serde_json::json!({
                "project_id": project.id,
                "count": marks.len(),
                "clip_marks": marks,
            }))
        }
        "add" => {
            if args.len() < 8 {
                return Err(
                    format!("missing arguments for clip-marks add\n\n{CLIP_MARKS_HELP}").into(),
                );
            }
            let project_path = Path::new(&args[1]);
            let source_path = PathBuf::from(&args[2]);
            let start_tick: i64 = as_str(&args[3], "start_tick")?.parse()?;
            let end_tick: i64 = as_str(&args[4], "end_tick")?.parse()?;
            let tb_num: u32 = as_str(&args[5], "timebase_num")?.parse()?;
            let tb_den: u32 = as_str(&args[6], "timebase_den")?.parse()?;
            let name = as_str(&args[7], "name")?.to_string();

            let mut cut_mode = ClipCutMode::Auto;
            let mut stream_index = 0u32;
            let mut color = 0u8;
            let mut notes = String::new();
            let mut i = 8;
            while i < args.len() {
                match as_str(&args[i], "flag")? {
                    "-h" | "--help" => {
                        print!("{CLIP_MARKS_HELP}");
                        return Ok(());
                    }
                    "--mode" => {
                        i += 1;
                        let v = args.get(i).ok_or("--mode requires auto|copy|accurate")?;
                        cut_mode = parse_mode(as_str(v, "mode")?)?;
                    }
                    "--stream" => {
                        i += 1;
                        let v = args.get(i).ok_or("--stream requires a stream index")?;
                        stream_index = as_str(v, "stream")?.parse()?;
                    }
                    "--color" => {
                        i += 1;
                        let v = args.get(i).ok_or("--color requires 0..8")?;
                        color = as_str(v, "color")?.parse()?;
                    }
                    "--notes" => {
                        i += 1;
                        let v = args.get(i).ok_or("--notes requires text")?;
                        notes = as_str(v, "notes")?.to_string();
                    }
                    other => {
                        return Err(
                            format!("unexpected argument '{other}'\n\n{CLIP_MARKS_HELP}").into(),
                        );
                    }
                }
                i += 1;
            }

            let expected = load(project_path)?;
            let mark = ClipMark {
                id: Uuid::new_v4(),
                name,
                source_path,
                source_id: None,
                stream_index,
                time_base: TimeBase {
                    numerator: tb_num,
                    denominator: tb_den,
                },
                start_tick,
                end_tick,
                cut_mode,
                notes,
                color,
            };
            let mut editor = DocumentEditor::new(expected.clone())?;
            let receipt = editor.apply(
                DocumentVersion::of(&expected),
                "Add clip mark".into(),
                &[DocumentCommand::SetClipMark { mark: mark.clone() }],
            )?;
            save_if_unchanged(editor.project(), project_path, &expected)?;
            print_json(serde_json::json!({
                "receipt": receipt,
                "mark": mark,
                "saved": true,
            }))
        }
        "split" => {
            if args.len() != 4 {
                return Err(format!(
                    "usage: editbay clip-marks split FILE MARK_ID AT_TICK\n\n{CLIP_MARKS_HELP}"
                )
                .into());
            }
            let project_path = Path::new(&args[1]);
            let mark_id: Uuid = as_str(&args[2], "mark_id")?.parse()?;
            let at_tick: i64 = as_str(&args[3], "at_tick")?.parse()?;

            let expected = load(project_path)?;
            let commands = split_clip_mark(&expected, mark_id, at_tick)?;
            let mut editor = DocumentEditor::new(expected.clone())?;
            let receipt = editor.apply(
                DocumentVersion::of(&expected),
                "Split clip mark".into(),
                &commands,
            )?;
            save_if_unchanged(editor.project(), project_path, &expected)?;
            let left = commands.first().and_then(|c| match c {
                DocumentCommand::SetClipMark { mark } => Some(mark.clone()),
                _ => None,
            });
            let right = commands.get(1).and_then(|c| match c {
                DocumentCommand::SetClipMark { mark } => Some(mark.clone()),
                _ => None,
            });
            print_json(serde_json::json!({
                "receipt": receipt,
                "left": left,
                "right": right,
                "saved": true,
            }))
        }
        "remove" => {
            if args.len() != 3 {
                return Err(format!(
                    "usage: editbay clip-marks remove FILE MARK_ID\n\n{CLIP_MARKS_HELP}"
                )
                .into());
            }
            let project_path = Path::new(&args[1]);
            let mark_id: Uuid = as_str(&args[2], "mark_id")?.parse()?;
            let expected = load(project_path)?;
            let mut editor = DocumentEditor::new(expected.clone())?;
            let receipt = editor.apply(
                DocumentVersion::of(&expected),
                "Remove clip mark".into(),
                &[DocumentCommand::RemoveClipMark { id: mark_id }],
            )?;
            save_if_unchanged(editor.project(), project_path, &expected)?;
            print_json(serde_json::json!({
                "receipt": receipt,
                "removed": mark_id,
                "saved": true,
            }))
        }
        other => {
            Err(format!("unknown clip-marks subcommand '{other}'\n\n{CLIP_MARKS_HELP}").into())
        }
    }
}

fn run_clip_export(args: &[OsString]) -> Result<(), Box<dyn std::error::Error>> {
    if args.len() < 2 {
        return Err(format!("missing FILE or OUT_DIR\n\n{CLIP_EXPORT_HELP}").into());
    }
    let project_path = Path::new(&args[0]);
    let out_dir = Path::new(&args[1]);
    let mut source_filter: Option<PathBuf> = None;
    let mut mode_override: Option<ClipCutMode> = None;
    let mut jobs: usize = 0;
    let mut cache_dir: Option<PathBuf> = None;
    let mut write_kdenlive = false;
    let mut markers_only = false;

    let mut i = 2;
    while i < args.len() {
        match as_str(&args[i], "flag")? {
            "-h" | "--help" => {
                print!("{CLIP_EXPORT_HELP}");
                return Ok(());
            }
            "--source" => {
                i += 1;
                let v = args.get(i).ok_or("--source requires a recording path")?;
                source_filter = Some(PathBuf::from(v));
            }
            "--mode" => {
                i += 1;
                let v = args.get(i).ok_or("--mode requires auto|copy|accurate")?;
                mode_override = Some(parse_mode(as_str(v, "mode")?)?);
            }
            "--jobs" => {
                i += 1;
                let v = args.get(i).ok_or("--jobs requires a positive integer")?;
                let parsed: usize = as_str(v, "jobs")?.parse()?;
                if parsed == 0 {
                    return Err("--jobs must be >= 1".into());
                }
                jobs = parsed;
            }
            "--cache-dir" => {
                i += 1;
                let v = args.get(i).ok_or("--cache-dir requires a directory path")?;
                cache_dir = Some(PathBuf::from(v));
            }
            "--kdenlive" => write_kdenlive = true,
            "--markers-only" => markers_only = true,
            other => {
                return Err(format!("unexpected argument '{other}'\n\n{CLIP_EXPORT_HELP}").into());
            }
        }
        i += 1;
    }
    if markers_only && write_kdenlive {
        return Err("--markers-only cannot be combined with --kdenlive".into());
    }
    if markers_only && (mode_override.is_some() || jobs > 0) {
        return Err("--markers-only cannot be combined with --mode or --jobs".into());
    }

    let project = load(project_path)?;
    let source_path = match source_filter {
        Some(p) => p,
        None => {
            let unique: BTreeSet<&Path> = project
                .clip_marks
                .iter()
                .map(|m| m.source_path.as_path())
                .collect();
            match unique.len() {
                0 => return Err("project contains no clip marks".into()),
                1 => unique.into_iter().next().unwrap().to_path_buf(),
                _ => {
                    return Err(
                        "project has clip marks for multiple recordings; specify --source PATH"
                            .into(),
                    );
                }
            }
        }
    };

    let marks: Vec<ClipMark> = ordered_marks_for_source(&project, &source_path)
        .into_iter()
        .cloned()
        .collect();
    if marks.is_empty() {
        return Err(format!(
            "no clip marks found in project for source {}",
            source_path.display()
        )
        .into());
    }

    let stream = marks[0].stream_index;
    if marks.iter().any(|m| m.stream_index != stream) {
        return Err("all exported clip marks for a batch must reference the same stream".into());
    }

    let cancel = Cancellation::new()?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (mut interrupt, mut terminate) = {
        let _entered = runtime.enter();
        (
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?,
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?,
        )
    };
    let (stop, mut stopped) = tokio::sync::oneshot::channel::<()>();
    let sig_cancel = cancel.clone();
    let signals = std::thread::Builder::new()
        .name("editbay-clip-export-signals".into())
        .spawn(move || {
            runtime.block_on(async move {
                let mut signalled = false;
                loop {
                    tokio::select! {
                        _ = interrupt.recv() => {
                            if signalled {
                                std::process::exit(130);
                            }
                            signalled = true;
                            sig_cancel.cancel();
                        }
                        _ = terminate.recv() => {
                            if signalled {
                                std::process::exit(143);
                            }
                            signalled = true;
                            sig_cancel.cancel();
                        }
                        _ = &mut stopped => {
                            break;
                        }
                    }
                }
            });
        })?;

    struct SignalGuard {
        stop: Option<tokio::sync::oneshot::Sender<()>>,
        handle: Option<std::thread::JoinHandle<()>>,
    }
    impl Drop for SignalGuard {
        fn drop(&mut self) {
            if let Some(tx) = self.stop.take() {
                let _ = tx.send(());
            }
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }
    let _signal_guard = SignalGuard {
        stop: Some(stop),
        handle: Some(signals),
    };

    let result = (|| -> Result<_, Box<dyn std::error::Error>> {
        let source = ClipSource::open(&source_path, &cancel)?;
        let loaded = open_or_build_seek_index(
            &source,
            Some(stream),
            cache_dir.as_deref(),
            IndexOptions::default(),
            &cancel,
            None,
        )?;
        let mut last_log: Option<Instant> = None;
        let receipt = export_clip_bundle(
            &source,
            &loaded.index,
            &marks,
            out_dir,
            &ClipBundleOptions {
                project_name: project.name.clone(),
                mode_override,
                jobs,
                write_kdenlive,
                markers_only,
            },
            &cancel,
            |ev| {
                let is_terminal = matches!(
                    ev.status,
                    ClipExportStatus::Done | ClipExportStatus::Cancelled | ClipExportStatus::Failed
                );
                if is_terminal || last_log.is_none_or(|t| t.elapsed() >= Duration::from_millis(250))
                {
                    let mode_label = match ev.actual_mode {
                        Some(ClipCutMode::StreamCopy) => " [copy]",
                        Some(ClipCutMode::FrameAccurate) => " [re-encode]",
                        _ => "",
                    };
                    let _ = writeln!(
                        std::io::stderr().lock(),
                        "clip {}/{} {:?}{}: {}",
                        ev.completed,
                        ev.total,
                        ev.status,
                        mode_label,
                        ev.output_filename
                    );
                    last_log = Some(Instant::now());
                }
            },
        )?;
        Ok(receipt)
    })();

    print_json(result?)
}
