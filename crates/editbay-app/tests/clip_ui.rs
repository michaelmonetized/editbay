use editbay_app::{
    clip_ui::ExportDialogDraft,
    studio::{Studio, WorkspaceMode},
};
use eframe::egui::{self, Event, Key, Modifiers, Pos2, RawInput, Rect, vec2};
use std::{
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

fn studio_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_editbay-studio"))
}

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

fn key_event(key: Key, modifiers: Modifiers) -> Event {
    Event::Key {
        key,
        physical_key: Some(key),
        pressed: true,
        repeat: false,
        modifiers,
    }
}

fn step_frame(ctx: &egui::Context, studio: &mut Studio, events: Vec<Event>) -> egui::FullOutput {
    ctx.run_ui(
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1440., 900.))),
            events,
            ..Default::default()
        },
        |ui| studio.run_headless_step(ui),
    )
}

fn assert_no_pua_in_accesskit(full: &egui::FullOutput) -> Vec<String> {
    let update = full
        .platform_output
        .accesskit_update
        .as_ref()
        .expect("AccessKit update expected");
    let mut labels = Vec::new();
    for (_, node) in &update.nodes {
        if let Some(label) = node.label() {
            assert!(
                !label
                    .chars()
                    .any(|c| ('\u{E000}'..='\u{F8FF}').contains(&c)),
                "AccessKit node leaked Private Use Area glyph: {label:?}"
            );
            labels.push(label.to_owned());
        }
    }
    labels
}

fn wait_until<F>(ctx: &egui::Context, studio: &mut Studio, timeout: Duration, mut pred: F)
where
    F: FnMut(&Studio) -> bool,
{
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let full = step_frame(ctx, studio, Vec::new());
        full.drop_without_applying_deltas();
        if pred(studio) {
            return;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    panic!("condition not satisfied within {timeout:?}");
}

fn make_test_video(path: &Path) {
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
        "128k",
        "-movflags",
        "+faststart",
        path.to_str().unwrap(),
    ]);
}

#[test]
fn clip_extract_keyboard_workflow_accesskit_crash_resilience_and_export_worker() {
    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("recording.mp4");
    make_test_video(&video);

    let ctx = egui::Context::default();
    ctx.enable_accesskit();
    let mut studio = Studio::new(
        ctx.clone(),
        dir.path().into(),
        dir.path().into(),
        dir.path().join("state"),
        Vec::new(),
        rfd::AsyncFileDialog::new(),
    );
    studio.clip.set_worker_executable(studio_bin());
    studio.clip.set_cache_dir(dir.path().join("cache"));

    // 1. Opening a video switches cleanly to ClipExtract mode and spawns --clip-worker
    studio.classify_and_open_paths(vec![video.clone()], &ctx);
    wait_until(&ctx, &mut studio, Duration::from_secs(10), |s| {
        s.mode == WorkspaceMode::ClipExtract
            && s.clip.index().is_some()
            && s.clip.displayed_serial() > 0
    });
    assert_eq!(studio.workspace.tabs.len(), 1);
    let tab_id = studio.workspace.active.unwrap();

    // 2. AccessKit audit on ClipExtract mode (zero PUA glyphs anywhere!)
    let full = step_frame(&ctx, &mut studio, Vec::new());
    let labels = assert_no_pua_in_accesskit(&full);
    assert!(
        labels.iter().any(|l| l.contains("Recording scrubber")),
        "expected scrubber slider label in AccessKit tree"
    );
    assert!(
        labels.iter().any(|l| l.contains("Mark clip In point")),
        "expected accessible Mark In button"
    );
    assert!(
        labels.iter().any(|l| l.contains("Batch export clips")),
        "expected accessible Batch Export button"
    );
    let scrubber_ak_id = studio.clip.scrubber_id().accesskit_id();
    let update = full
        .platform_output
        .accesskit_update
        .as_ref()
        .expect("AccessKit update expected");
    let (_, scrubber_node) = update
        .nodes
        .iter()
        .find(|(id, _)| *id == scrubber_ak_id)
        .expect("scrubber node must bind ClipPane::scrubber_id()");
    assert!(
        scrubber_node.supports_action(egui::accesskit::Action::SetValue),
        "scrubber must advertise Action::SetValue"
    );
    assert!(
        scrubber_node.supports_action(egui::accesskit::Action::Increment),
        "scrubber must advertise Action::Increment"
    );
    assert!(
        scrubber_node.supports_action(egui::accesskit::Action::Decrement),
        "scrubber must advertise Action::Decrement"
    );
    full.drop_without_applying_deltas();

    // 2b. AccessKit SetValue action and scrubber focus-lock (ArrowRight stays on scrubber)
    ctx.memory_mut(|m| m.request_focus(studio.clip.scrubber_id()));
    let ak_req = Event::AccessKitActionRequest(egui::accesskit::ActionRequest {
        action: egui::accesskit::Action::SetValue,
        target_tree: egui::accesskit::TreeId::ROOT,
        target_node: scrubber_ak_id,
        data: Some(egui::accesskit::ActionData::NumericValue(1500.0)),
    });
    step_frame(&ctx, &mut studio, vec![ak_req]).drop_without_applying_deltas();
    assert!(
        studio.clip.playhead_pts() > 0,
        "AccessKit SetValue(1500ms) must seek playhead forward"
    );
    step_frame(
        &ctx,
        &mut studio,
        vec![key_event(Key::ArrowRight, Modifiers::NONE)],
    )
    .drop_without_applying_deltas();
    assert_eq!(
        ctx.memory(|m| m.focused()),
        Some(studio.clip.scrubber_id()),
        "ArrowRight while scrubber focused must keep focus locked on scrubber"
    );
    // Reset to start for keyboard workflow below
    step_frame(
        &ctx,
        &mut studio,
        vec![key_event(Key::Home, Modifiers::NONE)],
    )
    .drop_without_applying_deltas();
    ctx.memory_mut(|m| m.surrender_focus(studio.clip.scrubber_id()));

    // 3. Mouse-free keyboard workflow:
    //    I (mark in at 0s) -> Shift+Right twice (jump to keyframe 2 = 2s) -> O -> M (commit Clip 001)
    step_frame(&ctx, &mut studio, vec![key_event(Key::I, Modifiers::NONE)])
        .drop_without_applying_deltas();
    step_frame(
        &ctx,
        &mut studio,
        vec![key_event(Key::ArrowRight, Modifiers::SHIFT)],
    )
    .drop_without_applying_deltas();
    step_frame(
        &ctx,
        &mut studio,
        vec![key_event(Key::ArrowRight, Modifiers::SHIFT)],
    )
    .drop_without_applying_deltas();
    let serial_before = studio.clip.displayed_serial();
    wait_until(&ctx, &mut studio, Duration::from_secs(5), |s| {
        s.clip.displayed_serial() > serial_before || s.clip.playhead_pts() > 0
    });
    assert!(studio.clip.playhead_pts() > 0);
    step_frame(&ctx, &mut studio, vec![key_event(Key::O, Modifiers::NONE)])
        .drop_without_applying_deltas();
    step_frame(&ctx, &mut studio, vec![key_event(Key::M, Modifiers::NONE)])
        .drop_without_applying_deltas();
    assert_eq!(
        studio.workspace.tabs[0].editor.project().clip_marks.len(),
        1
    );

    // Jump back 1 keyframe and press S to split Clip 001 into 2 clips!
    step_frame(
        &ctx,
        &mut studio,
        vec![key_event(Key::ArrowLeft, Modifiers::SHIFT)],
    )
    .drop_without_applying_deltas();
    step_frame(&ctx, &mut studio, vec![key_event(Key::S, Modifiers::NONE)])
        .drop_without_applying_deltas();
    assert_eq!(
        studio.workspace.tabs[0].editor.project().clip_marks.len(),
        2
    );

    // Press X to delete selected clip -> 1 clip, then Ctrl+Z undo -> back to 2 clips!
    step_frame(&ctx, &mut studio, vec![key_event(Key::X, Modifiers::NONE)])
        .drop_without_applying_deltas();
    assert_eq!(
        studio.workspace.tabs[0].editor.project().clip_marks.len(),
        1
    );
    step_frame(
        &ctx,
        &mut studio,
        vec![key_event(Key::Z, Modifiers::CTRL | Modifiers::COMMAND)],
    )
    .drop_without_applying_deltas();
    assert_eq!(
        studio.workspace.tabs[0].editor.project().clip_marks.len(),
        2
    );

    // 4. Modal shortcut suppression: Ctrl+E opens export modal; pressing X inside modal must NOT delete a clip!
    step_frame(
        &ctx,
        &mut studio,
        vec![key_event(Key::E, Modifiers::CTRL | Modifiers::COMMAND)],
    )
    .drop_without_applying_deltas();
    assert!(studio.modal_active());
    let modal_full = step_frame(&ctx, &mut studio, vec![key_event(Key::X, Modifiers::NONE)]);
    let _ = assert_no_pua_in_accesskit(&modal_full);
    modal_full.drop_without_applying_deltas();
    assert_eq!(
        studio.workspace.tabs[0].editor.project().clip_marks.len(),
        2,
        "modal did not suppress clip delete shortcut"
    );
    // Close modal via Escape
    step_frame(
        &ctx,
        &mut studio,
        vec![key_event(Key::Escape, Modifiers::NONE)],
    )
    .drop_without_applying_deltas();
    assert!(!studio.modal_active());

    // 5. Killed --clip-worker resilience: kill -9 worker -> surfaces visible error AND preserves unsaved clip_marks!
    let pid = studio
        .clip
        .worker_pid()
        .expect("clip worker must be running");
    let _ = Command::new("kill").args(["-9", &pid.to_string()]).status();
    wait_until(&ctx, &mut studio, Duration::from_secs(5), |s| {
        !s.errors().is_empty()
    });
    assert_eq!(
        studio.workspace.tabs[0].editor.project().clip_marks.len(),
        2,
        "unsaved clip marks must survive a preview worker crash"
    );

    // 6. Isolated --clip-export-worker produces full verified Kdenlive bundle
    let bundle_dir = dir.path().join("gui_bundle");
    let draft = ExportDialogDraft {
        output_dir: bundle_dir.to_string_lossy().into_owned(),
        write_kdenlive: true,
        markers_only: false,
        mode_override: None,
        jobs: 2,
    };
    studio
        .clip
        .start_batch_export(&studio.workspace, tab_id, &draft, &ctx)
        .unwrap();
    wait_until(&ctx, &mut studio, Duration::from_secs(15), |s| {
        !s.clip.exporting()
    });
    assert!(bundle_dir.join("clips").is_dir());
    assert!(bundle_dir.join("clip-manifest.json").is_file());
    assert!(
        std::fs::read_dir(&bundle_dir)
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| e.file_name().to_string_lossy().ends_with(".kdenlive")),
        "expected .kdenlive output from --clip-export-worker"
    );

    // 7. Cooperative shutdown/cancel retires cleanly
    studio.clip.cancel_all();
    wait_until(&ctx, &mut studio, Duration::from_secs(5), |s| {
        !s.clip.busy()
    });
}
