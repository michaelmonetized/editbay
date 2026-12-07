use editbay_core::{
    CommandGroup, DocumentCommand, DocumentEditor, DocumentVersion, Project, checkpoint, load,
    recover_copy, recovery_catalog, save_if_unchanged, save_new,
};
use editbay_media::{Cancellation, SourceFile, VideoReader};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    io::{Read, Write},
    path::Path,
    process::ExitCode,
};
mod captions;
mod clip;
mod exchange;
mod job;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TimelineRequest {
    expected: DocumentVersion,
    action: editbay_core::TimelineAction,
}

const HELP: &str = "EditBay native media editor

Native Workspace (GUI):
  editbay
  editbay PROJECT.editbay
  editbay VIDEO_FILE

Clip Extraction & Kdenlive Hand-Off:
  editbay clip-index SOURCE [--stream N] [--cache-dir DIR]
  editbay clip-seek SOURCE TIMESTAMP_MS [--stream N] [--exact] [--cache-dir DIR]
  editbay clip-marks list FILE [SOURCE_PATH]
  editbay clip-marks add FILE SOURCE_PATH START_TICK END_TICK TIMEBASE_NUM TIMEBASE_DEN NAME [--mode auto|copy|accurate] [--stream N] [--color 0..8] [--notes TEXT]
  editbay clip-marks split FILE MARK_ID AT_TICK
  editbay clip-marks remove FILE MARK_ID
  editbay clip-export FILE OUT_DIR [--source PATH] [--mode auto|copy|accurate] [--jobs N] [--cache-dir DIR] [--kdenlive] [--markers-only]

Project & Timeline:
  editbay new FILE NAME
  editbay info FILE
  editbay rename FILE NAME
  editbay apply FILE COMMAND_GROUP_JSON
  editbay timeline FILE ACTION_JSON
  editbay build-job MANIFEST_JSON NEW_PROJECT
  editbay archive FILE NEW_DIRECTORY
  editbay clips FILE COMPOSITION_ID
  editbay migrate SOURCE NEW_FILE
  editbay frame-plan FILE COMPOSITION_ID FRAME

Editorial Exchange & Captions:
  editbay exchange-import SOURCE NEW_PROJECT FORMAT [OPTIONS_JSON]
  editbay exchange-export FILE COMPOSITION_ID NEW_FILE FORMAT
  editbay relink FILE ASSET_ID MOVED_ORIGINAL
  editbay captions-import FILE COMPOSITION_ID SOURCE_SRT_OR_VTT
  editbay captions-export FILE TRACK_ID NEW_SRT_OR_VTT

Media & Delivery:
  editbay probe-media SOURCE
  editbay delivery-formats
  editbay ingest FILE SOURCE STREAM_INDICES
  editbay source-profile FILE SOURCE_ID STREAM_INDEX ICC_FILE|none
  editbay decode-frame SOURCE STREAM_INDEX SOURCE_TICK
  editbay export FILE COMPOSITION_ID NEW_MOV [SAMPLE_RATE]
  editbay export-range FILE COMPOSITION_ID NEW_MOV START_FRAME END_FRAME [SAMPLE_RATE]
  editbay export-profile FILE COMPOSITION_ID NEW_FILE lossless_mov|lossless16_mov|h264_mp4|prores_mov|dnxhr_hqx_mov|dnxhr_hqx_mxf|hevc_main10_mp4|hevc_main_mp4|vp9_profile2_webm [SAMPLE_RATE [START_FRAME END_FRAME]]

Recovery & Meta:
  editbay checkpoint FILE RECOVERY_DIRECTORY
  editbay recoveries RECOVERY_DIRECTORY
  editbay recover CHECKPOINT NEW_FILE
  editbay help [COMMAND]
  editbay --version | -V

The same document and commands drive the native editor and this CLI.
New/recovered files never overwrite an existing file. Recovery keeps the original.
";

fn print(value: impl serde::Serialize) -> Result<(), Box<dyn std::error::Error>> {
    writeln!(
        std::io::stdout().lock(),
        "{}",
        serde_json::to_string_pretty(&value)?
    )?;
    Ok(())
}

fn name(value: &OsString) -> Result<&str, Box<dyn std::error::Error>> {
    value
        .to_str()
        .ok_or_else(|| "project name must be valid UTF-8".into())
}

fn read_bounded(path: &Path, limit: u64) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(format!("request exceeds its {limit}-byte read budget").into());
    }
    Ok(bytes)
}

fn export(args: &[OsString]) -> Result<(), Box<dyn std::error::Error>> {
    let profile = args[0] == "export-profile";
    let range = args[0] == "export-range" || (profile && args.len() == 8);
    let request = editbay_delivery::DeliveryRequest {
        format: if profile {
            match name(&args[4])? {
                "lossless_mov" => editbay_delivery::DeliveryFormat::LosslessMov,
                "lossless16_mov" => editbay_delivery::DeliveryFormat::Lossless16Mov,
                "h264_mp4" => editbay_delivery::DeliveryFormat::H264Mp4,
                "prores_mov" => editbay_delivery::DeliveryFormat::ProresMov,
                "dnxhr_hqx_mov" => editbay_delivery::DeliveryFormat::DnxhrHqxMov,
                "dnxhr_hqx_mxf" => editbay_delivery::DeliveryFormat::DnxhrHqxMxf,
                "hevc_main10_mp4" => editbay_delivery::DeliveryFormat::HevcMain10Mp4,
                "vp9_profile2_webm" => editbay_delivery::DeliveryFormat::Vp9Profile2Webm,
                "hevc_main_mp4" => editbay_delivery::DeliveryFormat::HevcMainMp4,
                _ => return Err("Unknown export profile".into()),
            }
        } else {
            editbay_delivery::DeliveryFormat::default()
        },
        composition: name(&args[2])?.parse()?,
        sample_rate: match args.get(if profile {
            5
        } else if range {
            6
        } else {
            4
        }) {
            Some(rate) => name(rate)?.parse()?,
            None => 48000,
        },
        range: if range {
            Some(editbay_core::FrameRange {
                start: name(&args[if profile { 6 } else { 4 }])?.parse()?,
                end: name(&args[if profile { 7 } else { 5 }])?.parse()?,
            })
        } else {
            None
        },
    };
    let project = std::sync::Arc::new(load(Path::new(&args[1]))?);
    let control = editbay_delivery::DeliveryControl::new()?;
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
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let cancel = control.clone();
    let signals = std::thread::Builder::new()
        .name("editbay-export-signals".into())
        .spawn(move || {
            runtime.block_on(async move {
                tokio::select! {
                    _ = interrupt.recv() => { cancel.cancel(); },
                    _ = terminate.recv() => { cancel.cancel(); },
                    _ = stopped => {},
                }
            });
        })?;
    let mut last = std::time::Instant::now();
    let mut phase = None;
    let result = editbay_delivery::deliver(
        &std::env::current_exe()?,
        project,
        request,
        Path::new(&args[3]),
        &control,
        |progress, _| {
            if phase != Some(progress.phase)
                || last.elapsed() >= std::time::Duration::from_millis(500)
            {
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "{:?}: {}/{} pictures, {}/{} samples",
                    progress.phase,
                    progress.pictures,
                    progress.total_pictures,
                    progress.samples,
                    progress.total_samples
                );
                phase = Some(progress.phase);
                last = std::time::Instant::now();
            }
        },
    );
    let _ = stop.send(());
    signals
        .join()
        .map_err(|_| "Delivery signal handler failed")?;
    print(result?)
}

fn run(args: &[OsString]) -> Result<(), Box<dyn std::error::Error>> {
    let command = args
        .first()
        .and_then(|arg| arg.to_str())
        .unwrap_or("--help");
    match (command, args.len()) {
        ("delivery-formats", 1) => print(serde_json::json!({
            "schema":"editbay.delivery-capabilities.v1",
            "native_runtime":editbay_media::version(),
            "profiles":editbay_media::DeliveryFormat::ALL.map(|format| format.availability()),
            "proof_boundary":"Registration and negotiation only. This command does not encode, run QC or qualify any matrix case."
        }))?,
        ("captions-import" | "captions-export", 4) => captions::run(args)?,
        ("exchange-import", 4 | 5) | ("exchange-export", 5) | ("relink", 4) => exchange::run(args)?,
        ("build-job", 3) => print(job::build(Path::new(&args[1]), Path::new(&args[2]))?)?,
        ("archive", 3) => print(
            serde_json::json!({"project": editbay_core::archive_project(&load(Path::new(&args[1]))?, Path::new(&args[2]))?}),
        )?,
        ("clip-index" | "clip-seek" | "clip-marks" | "clip-export", _) => clip::run(args)?,
        ("help", 1) | ("--help" | "-h", 0 | 1) => print!("{HELP}"),
        ("help", 2) => match args[1].to_str() {
            Some("clip-index") => print!("{}", clip::CLIP_INDEX_HELP),
            Some("clip-seek") => print!("{}", clip::CLIP_SEEK_HELP),
            Some("clip-marks") => print!("{}", clip::CLIP_MARKS_HELP),
            Some("clip-export") => print!("{}", clip::CLIP_EXPORT_HELP),
            _ => print!("{HELP}"),
        },
        ("--version" | "-V", 1) => println!("editbay {}", env!("CARGO_PKG_VERSION")),
        ("new", 3) => {
            let project = Project::new(name(&args[2])?)?;
            save_new(&project, Path::new(&args[1]))?;
            print(project)?;
        }
        ("info", 2) => print(load(Path::new(&args[1]))?)?,
        ("clips", 3) => print(editbay_core::timeline_clips(
            &load(Path::new(&args[1]))?,
            name(&args[2])?.parse()?,
        )?)?,
        ("timeline", 3) => {
            let path = Path::new(&args[1]);
            let expected = load(path)?;
            let request = serde_json::from_slice::<TimelineRequest>(&read_bounded(
                Path::new(&args[2]),
                64 * 1024,
            )?)?;
            let change = editbay_core::timeline_edit(&expected, &request.action)?;
            let mut editor = DocumentEditor::new(expected.clone())?;
            let receipt =
                editor.apply(request.expected, "Timeline edit".into(), &change.commands)?;
            save_if_unchanged(editor.project(), path, &expected)?;
            print(
                serde_json::json!({"receipt":receipt,"composition":change.composition,"clip":change.clip,"saved":true}),
            )?;
        }
        ("export", 4 | 5) => export(args)?,
        ("export-range", 6 | 7) => export(args)?,
        ("export-profile", 5 | 6 | 8) => export(args)?,
        ("rename", 3) => {
            let path = Path::new(&args[1]);
            let expected = load(path)?;
            let mut editor = DocumentEditor::new(expected.clone())?;
            editor.apply(
                DocumentVersion::of(&expected),
                "Rename project".into(),
                &[DocumentCommand::RenameProject {
                    name: name(&args[2])?.into(),
                }],
            )?;
            save_if_unchanged(editor.project(), path, &expected)?;
            print(editor.project())?;
        }
        ("apply", 3) => {
            let path = Path::new(&args[1]);
            let expected = load(path)?;
            let bytes = read_bounded(Path::new(&args[2]), 8 * 1024 * 1024)?;
            let group: CommandGroup = serde_json::from_slice(&bytes)?;
            let mut editor = DocumentEditor::new(expected.clone())?;
            let receipt = editor.apply(group.expected, group.label, &group.commands)?;
            save_if_unchanged(editor.project(), path, &expected)?;
            print(serde_json::json!({"receipt":receipt,"saved":true}))?;
        }
        ("migrate", 3) => {
            let source = Path::new(&args[1]);
            let source_bytes = read_bounded(source, editbay_core::MAX_DOCUMENT_BYTES)?;
            let old: Project = serde_json::from_slice(&source_bytes)?;
            let from_schema = old.schema;
            let project = old.migrate()?;
            save_new(&project, Path::new(&args[2]))?;
            print(
                serde_json::json!({"from_schema":from_schema,"to_schema":project.schema,
                "project_id":project.id,"revision":project.revision,"source_preserved":true,
                "conversion_losses":[],"destination":Path::new(&args[2])}),
            )?;
        }
        ("frame-plan", 4) => {
            let project = load(Path::new(&args[1]))?;
            let composition = name(&args[2])?.parse()?;
            let frame = name(&args[3])?.parse()?;
            print(project.frame_plan(composition, frame)?)?;
        }
        ("probe-media", 2) => {
            let cancel = Cancellation::new()?;
            let source = SourceFile::open(Path::new(&args[1]), &cancel)?;
            print(source.probe(cancel)?)?;
        }
        ("source-profile", 5) => {
            let path = Path::new(&args[1]);
            let expected = load(path)?;
            let cancel = Cancellation::new()?;
            let profile = if args[4] == "none" {
                None
            } else {
                let profile =
                    editbay_media::ColorTransform::read_profile(Path::new(&args[4]), &cancel)?;
                editbay_media::ColorTransform::new(
                    &profile,
                    expected.color.working_gamut,
                    editbay_core::AlphaMode::Straight,
                    cancel,
                )?;
                Some(profile)
            };
            let command = editbay_core::source_icc_command(
                &expected,
                name(&args[2])?.parse()?,
                name(&args[3])?.parse()?,
                profile,
            )?;
            let mut editor = DocumentEditor::new(expected.clone())?;
            let receipt = editor.apply(
                DocumentVersion::of(&expected),
                "Assign source ICC profile".into(),
                &[command],
            )?;
            save_if_unchanged(editor.project(), path, &expected)?;
            print(serde_json::json!({"receipt":receipt,"saved":true}))?;
        }
        ("ingest", 4) => {
            let path = Path::new(&args[1]);
            let expected = load(path)?;
            let mut editor = DocumentEditor::new(expected.clone())?;
            let indices: Vec<u32> = name(&args[3])?
                .split(',')
                .map(str::parse)
                .collect::<Result<_, _>>()?;
            let cancel = Cancellation::new()?;
            let source = SourceFile::open(Path::new(&args[2]), &cancel)?;
            let source_name = source
                .path()
                .file_name()
                .ok_or("source has no filename")?
                .to_string_lossy()
                .into_owned();
            let imported = source.ingest(source_name, &indices, cancel.clone(), |_, _| {})?;
            let receipt = editor.apply(
                DocumentVersion::of(&expected),
                "Import media".into(),
                &imported.commands(),
            )?;
            source.verify(&cancel)?;
            save_if_unchanged(editor.project(), path, &expected)?;
            print(
                serde_json::json!({"receipt":receipt,"source":imported.source.id,
                "asset":imported.asset.id,"fingerprint":source.fingerprint(),"saved":true}),
            )?;
        }
        ("decode-frame", 4) => {
            let cancel = Cancellation::new()?;
            let source = SourceFile::open(Path::new(&args[1]), &cancel)?;
            let stream = name(&args[2])?.parse()?;
            let tick = name(&args[3])?.parse()?;
            let mut reader = VideoReader::open_stream(&source, stream, cancel.clone())?;
            let frame = reader.frame_at(tick)?;
            source.verify(&cancel)?;
            print(
                serde_json::json!({"fingerprint":source.fingerprint(),"stream":stream,
                "source_tick":frame.source_tick,"timestamp_ns":frame.timestamp_ns,
                "width":reader.info.width,"height":reader.info.height,"format":"rgba8",
                "rgba_bytes":frame.rgba.len(),"rgba_sha256":format!("{:x}",Sha256::digest(&frame.rgba))}),
            )?;
        }
        ("checkpoint", 3) => {
            let source = Path::new(&args[1]);
            let project = load(source)?;
            let path = checkpoint(&project, Some(source), Path::new(&args[2]))?;
            print(
                serde_json::json!({"checkpoint":path,"project_id":project.id,"revision":project.revision}),
            )?;
        }
        ("recoveries", 2) => print(recovery_catalog(Path::new(&args[1]))?)?,
        ("recover", 3) => print(recover_copy(Path::new(&args[1]), Path::new(&args[2]))?)?,
        _ => return Err(format!("invalid command or arguments\n\n{HELP}").into()),
    }
    Ok(())
}

fn main() -> ExitCode {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--sound-device-worker"))
    {
        return match editbay_audio::serve_device_worker() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("editbay sound device worker: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--delivery-worker")) {
        return match editbay_delivery::serve() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("editbay delivery worker: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--pcm-worker")) {
        return match editbay_media::pcm_worker::serve() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("editbay sound worker: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--picture-worker")) {
        return match editbay_media::picture_worker::serve() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("editbay picture worker: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--clip-worker")) {
        return match editbay_media::clip_worker::serve() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("editbay clip worker: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--clip-export-worker")) {
        return match editbay_interchange::export_worker::serve_export_worker() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("editbay clip export worker: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--media-worker")) {
        return match editbay_media::worker::serve() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("editbay media worker: {error}");
                ExitCode::FAILURE
            }
        };
    }
    match run(&std::env::args_os().skip(1).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("editbay: {error}");
            ExitCode::FAILURE
        }
    }
}
