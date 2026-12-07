//! Keyboard-first, icon-first clip extraction workspace (`ClipExtract` mode)
//! backed by isolated `--clip-worker` (scrubbing/indexing) and `--clip-export-worker`
//! (batch split/export + Kdenlive 1.1 hand-off) child processes.

use crate::{icons, preview::PreviewPane, theme::Palette, workspace::Workspace};
use editbay_core::{
    ClipCutMode, ClipMark, DocumentCommand, DocumentVersion, adjacent_edge, next_clip_mark_name,
    ordered_marks_for_source, split_clip_mark,
};
use editbay_interchange::{
    export_worker::{ClipExportWorker, ExportWorkerCommand, ExportWorkerEvent},
    kdenlive::ClipBundleReceipt,
};
use editbay_media::{
    clip_extract::ClipExportStatus,
    clip_index::SeekIndex,
    clip_worker::{ClipWorker, WorkerCommand, WorkerEvent},
};
use eframe::egui::{
    self, Align2, Color32, ColorImage, CornerRadius, EventFilter, FontId, Key, Modifiers, Rect,
    RichText, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, WidgetInfo, WidgetType,
    pos2, vec2,
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct ExportDialogDraft {
    pub output_dir: String,
    pub write_kdenlive: bool,
    pub markers_only: bool,
    pub mode_override: Option<ClipCutMode>,
    pub jobs: usize,
}

#[derive(Debug, Clone)]
struct ClipExportItemState {
    status: ClipExportStatus,
    actual_mode: Option<ClipCutMode>,
    fallback_reason: Option<String>,
    snap_delta_ticks: Option<i64>,
    message: Option<String>,
}

/// Interactive clip-extraction workspace pane.
pub struct ClipPane {
    worker_exe: Option<PathBuf>,
    cache_dir: Option<PathBuf>,
    source_path: Option<PathBuf>,
    index: Option<SeekIndex>,
    indexing: bool,
    indexed_packets: u64,
    worker: Option<ClipWorker>,
    retiring_workers: Vec<ClipWorker>,
    scrub_serial: u64,
    displayed_serial: u64,
    last_drag_kf_pts: Option<i64>,
    playhead_pts: i64,
    decoded_pts: Option<i64>,
    keyframe_aligned: bool,
    preview_texture: Option<TextureHandle>,
    preview_size: (u32, u32),
    playing: bool,
    play_anchor: Option<(Instant, i64)>,
    last_play_dispatch_pts: Option<i64>,
    audition_end_pts: Option<i64>,
    pending_in: Option<i64>,
    pending_out: Option<i64>,
    selected_mark: Option<Uuid>,
    renaming: Option<(Uuid, String)>,
    rename_focus_needed: bool,
    had_focus_prev_frame: bool,
    jump_input: String,
    jump_error: Option<String>,
    default_cut_mode: ClipCutMode,
    scrubber_id: egui::Id,
    drag_start_x: Option<f32>,
    drag_start_pts: i64,
    drag_target_pts: Option<i64>,
    last_drag_shift: bool,
    worker_crashed: bool,
    export_modal: Option<ExportDialogDraft>,
    export_worker: Option<ClipExportWorker>,
    retiring_exports: Vec<ClipExportWorker>,
    expected_output_dir: Option<PathBuf>,
    export_statuses: HashMap<Uuid, ClipExportItemState>,
    export_progress: Option<(usize, usize)>,
    export_cancelling: bool,
    export_receipt: Option<ClipBundleReceipt>,
    export_error: Option<String>,
    external_children: Vec<Child>,
    pending_errors: Vec<(String, String, Option<PathBuf>)>,
    pub pending_open_video_dialog: bool,
    pub pending_pick_export_dir: bool,
}

impl Default for ClipPane {
    fn default() -> Self {
        Self {
            worker_exe: None,
            cache_dir: None,
            source_path: None,
            index: None,
            indexing: false,
            indexed_packets: 0,
            worker: None,
            retiring_workers: Vec::new(),
            scrub_serial: 0,
            displayed_serial: 0,
            last_drag_kf_pts: None,
            playhead_pts: 0,
            decoded_pts: None,
            keyframe_aligned: false,
            preview_texture: None,
            preview_size: (0, 0),
            playing: false,
            play_anchor: None,
            last_play_dispatch_pts: None,
            audition_end_pts: None,
            pending_in: None,
            pending_out: None,
            selected_mark: None,
            renaming: None,
            rename_focus_needed: false,
            had_focus_prev_frame: false,
            jump_input: String::new(),
            jump_error: None,
            default_cut_mode: ClipCutMode::Auto,
            scrubber_id: egui::Id::new("clip-extract-scrubber"),
            drag_start_x: None,
            drag_start_pts: 0,
            drag_target_pts: None,
            last_drag_shift: false,
            worker_crashed: false,
            export_modal: None,
            export_worker: None,
            retiring_exports: Vec::new(),
            expected_output_dir: None,
            export_statuses: HashMap::new(),
            export_progress: None,
            export_cancelling: false,
            export_receipt: None,
            export_error: None,
            external_children: Vec::new(),
            pending_errors: Vec::new(),
            pending_open_video_dialog: false,
            pending_pick_export_dir: false,
        }
    }
}

impl Drop for ClipPane {
    fn drop(&mut self) {
        self.cancel_all();
    }
}

impl ClipPane {
    /// Override worker executable path (for deterministic headless integration tests).
    pub fn set_worker_executable(&mut self, exe: PathBuf) {
        self.worker_exe = Some(exe);
    }

    /// Override seek-index cache directory (for deterministic tests).
    pub fn set_cache_dir(&mut self, dir: PathBuf) {
        self.cache_dir = Some(dir);
    }

    pub fn modal_open(&self) -> bool {
        self.export_modal.is_some()
    }

    pub fn busy(&self) -> bool {
        self.indexing
            || self.export_worker.is_some()
            || !self.retiring_workers.is_empty()
            || !self.retiring_exports.is_empty()
    }

    pub fn exporting(&self) -> bool {
        self.export_worker.is_some()
    }

    pub fn is_renaming(&self) -> bool {
        self.renaming.is_some()
    }

    pub fn scrubber_id(&self) -> egui::Id {
        self.scrubber_id
    }

    pub fn can_open_export_modal(&self, workspace: &Workspace, tab_id: Uuid) -> bool {
        let Some(source_path) = &self.source_path else {
            return false;
        };
        if self.index.is_none() || self.export_worker.is_some() || !self.retiring_exports.is_empty()
        {
            return false;
        }
        workspace
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .is_some_and(|t| !ordered_marks_for_source(t.editor.project(), source_path).is_empty())
    }

    pub fn pause_playback(&mut self) {
        self.playing = false;
        self.play_anchor = None;
        self.last_play_dispatch_pts = None;
        self.audition_end_pts = None;
    }

    pub fn source_path(&self) -> Option<&Path> {
        self.source_path.as_deref()
    }

    pub fn index(&self) -> Option<&SeekIndex> {
        self.index.as_ref()
    }

    pub fn playhead_pts(&self) -> i64 {
        self.playhead_pts
    }

    pub fn displayed_serial(&self) -> u64 {
        self.displayed_serial
    }

    pub fn worker_pid(&self) -> Option<u32> {
        self.worker.as_ref().and_then(ClipWorker::pid)
    }

    pub fn take_errors(&mut self) -> Vec<(String, String, Option<PathBuf>)> {
        std::mem::take(&mut self.pending_errors)
    }

    pub fn set_export_output_dir(&mut self, path: PathBuf) {
        if let Some(draft) = &mut self.export_modal {
            draft.output_dir = path.to_string_lossy().into_owned();
        }
    }

    /// Open the batch export modal (e.g., from `Ctrl+E` or the toolbar Export button).
    pub fn open_export_modal(&mut self, default_dir: &Path) {
        if self.export_worker.is_some() || !self.retiring_exports.is_empty() {
            return;
        }
        let suggested = self
            .source_path
            .as_ref()
            .and_then(|p| p.parent())
            .unwrap_or(default_dir)
            .join("editbay-clips");
        self.export_modal = Some(ExportDialogDraft {
            output_dir: suggested.to_string_lossy().into_owned(),
            write_kdenlive: true,
            markers_only: false,
            mode_override: None,
            jobs: 0,
        });
    }

    /// Cancel only the active indexing/preview worker without disturbing any running batch export.
    pub fn cancel_indexing(&mut self) {
        self.pause_playback();
        if let Some(mut w) = self.worker.take() {
            w.request_cancel();
            w.retire();
            self.retiring_workers.push(w);
        }
        self.indexing = false;
    }

    /// Request cooperative cancellation for all active scrub/index and batch-export workers.
    pub fn cancel_all(&mut self) {
        self.pause_playback();
        if let Some(mut w) = self.worker.take() {
            w.request_cancel();
            w.retire();
            self.retiring_workers.push(w);
        }
        if let Some(mut ew) = self.export_worker.take() {
            ew.request_cancel();
            ew.retire();
            self.retiring_exports.push(ew);
            self.transition_unfinished_exports(ClipExportStatus::Cancelled);
        }
        self.indexing = false;
        self.export_cancelling = false;
        self.expected_output_dir = None;
    }

    fn transition_unfinished_exports(&mut self, terminal: ClipExportStatus) {
        for st in self.export_statuses.values_mut() {
            if matches!(
                st.status,
                ClipExportStatus::Pending | ClipExportStatus::Running
            ) {
                st.status = terminal;
            }
        }
    }

    /// Open a local video recording in an isolated `--clip-worker` without blocking the UI thread.
    pub fn open_video(&mut self, path: PathBuf, ctx: &egui::Context) {
        self.pause_playback();
        if let Some(mut old) = self.worker.take() {
            old.request_cancel();
            old.retire();
            self.retiring_workers.push(old);
        }
        self.source_path = Some(path.clone());
        self.index = None;
        self.indexing = true;
        self.indexed_packets = 0;
        self.preview_texture = None;
        self.preview_size = (0, 0);
        self.pending_in = None;
        self.pending_out = None;
        self.selected_mark = None;
        self.renaming = None;
        self.rename_focus_needed = false;
        self.jump_error = None;
        self.drag_start_x = None;
        self.drag_target_pts = None;
        self.last_drag_shift = false;
        self.worker_crashed = false;
        self.decoded_pts = None;
        self.keyframe_aligned = false;
        self.last_drag_kf_pts = None;
        self.scrub_serial = self.scrub_serial.saturating_add(1);
        self.displayed_serial = 0;

        let exe = match &self.worker_exe {
            Some(p) => p.clone(),
            None => match std::env::current_exe() {
                Ok(p) => p,
                Err(err) => {
                    self.indexing = false;
                    self.pending_errors.push((
                        "Cannot locate EditBay worker".into(),
                        err.to_string(),
                        Some(path),
                    ));
                    return;
                }
            },
        };
        let wake_ctx = ctx.clone();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || wake_ctx.request_repaint());
        match ClipWorker::spawn(&exe, Some(wake)) {
            Ok(mut worker) => {
                if let Err(err) = worker.send(WorkerCommand::Open {
                    path: path.clone(),
                    stream: None,
                    cache_dir: self.cache_dir.clone(),
                    max_width: 960,
                    max_height: 540,
                }) {
                    self.indexing = false;
                    self.pending_errors.push((
                        "Could not start indexing".into(),
                        err.to_string(),
                        Some(path),
                    ));
                    worker.retire();
                    self.retiring_workers.push(worker);
                } else {
                    self.worker = Some(worker);
                }
            }
            Err(err) => {
                self.indexing = false;
                self.pending_errors.push((
                    "Could not spawn clip worker".into(),
                    err.to_string(),
                    Some(path),
                ));
            }
        }
    }

    fn dispatch_scrub(&mut self, target_pts: i64, exact: bool) {
        let Some(idx) = &self.index else { return };
        let clamped = target_pts.clamp(idx.first_pts, idx.end_pts);
        self.playhead_pts = clamped;
        if !exact {
            if let Some((_, kf_pts)) = idx.nearest_keyframe_at_or_before(clamped) {
                if self.last_drag_kf_pts == Some(kf_pts) {
                    return;
                }
                self.last_drag_kf_pts = Some(kf_pts);
            }
        } else {
            self.last_drag_kf_pts = None;
        }
        self.scrub_serial = self.scrub_serial.saturating_add(1);
        let serial = self.scrub_serial;
        if let Some(worker) = &mut self.worker {
            let _ = worker.send(WorkerCommand::Scrub {
                serial,
                target_pts: clamped,
                exact,
            });
        }
    }

    fn dispatch_step(&mut self, forward: bool) {
        let current = self.decoded_pts.unwrap_or(self.playhead_pts);
        self.last_drag_kf_pts = None;
        self.scrub_serial = self.scrub_serial.saturating_add(1);
        let serial = self.scrub_serial;
        if let Some(worker) = &mut self.worker {
            let _ = worker.send(WorkerCommand::Step {
                serial,
                forward,
                current_pts: current,
            });
        }
    }

    /// Non-blocking poll for worker frames, indexing progress, batch export events,
    /// playback stepping, and background worker retirement.
    pub fn poll(&mut self, ctx: &egui::Context) {
        self.retiring_workers.retain_mut(|w| !w.poll_retired());
        self.retiring_exports.retain_mut(|w| !w.poll_retired());
        self.external_children
            .retain_mut(|child| matches!(child.try_wait(), Ok(None)));

        // Drain clip scrubber/indexer worker events
        let mut worker_failed: Option<String> = None;
        let mut initial_seek_pts: Option<i64> = None;
        let mut worker_errored = false;
        if let Some(worker) = &mut self.worker {
            loop {
                match worker.try_recv() {
                    Ok(Ok(WorkerEvent::IndexProgress { packets })) => {
                        self.indexed_packets = packets;
                    }
                    Ok(Ok(WorkerEvent::Opened {
                        index,
                        preview_width,
                        preview_height,
                        cache_warning,
                        ..
                    })) => {
                        let first_pts = index.first_pts;
                        self.index = Some(*index);
                        self.indexing = false;
                        self.worker_crashed = false;
                        self.preview_size = (preview_width, preview_height);
                        self.playhead_pts = first_pts;
                        initial_seek_pts = Some(first_pts);
                        if let Some(warn) = cache_warning {
                            self.pending_errors.push((
                                "Seek index cache warning".into(),
                                warn,
                                self.source_path.clone(),
                            ));
                        }
                    }
                    Ok(Ok(WorkerEvent::Frame {
                        serial,
                        width,
                        height,
                        pts,
                        keyframe_aligned,
                        rgba,
                        ..
                    })) => {
                        if serial >= self.displayed_serial {
                            self.displayed_serial = serial;
                            self.decoded_pts = Some(pts);
                            // Preserve active pointer drag target, anchored playback, and newer
                            // pending scrub commands so stale frames never snap the playhead back.
                            if serial == self.scrub_serial
                                && self.drag_target_pts.is_none()
                                && !self.playing
                            {
                                self.playhead_pts = pts;
                            }
                            self.keyframe_aligned = keyframe_aligned;
                            let expected = (width as usize)
                                .saturating_mul(height as usize)
                                .saturating_mul(4);
                            if rgba.len() == expected && width > 0 && height > 0 {
                                let img = ColorImage::from_rgba_unmultiplied(
                                    [width as usize, height as usize],
                                    &rgba,
                                );
                                match &mut self.preview_texture {
                                    Some(tex) => tex.set(img, TextureOptions::LINEAR),
                                    None => {
                                        self.preview_texture = Some(ctx.load_texture(
                                            "clip-preview-frame",
                                            img,
                                            TextureOptions::LINEAR,
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    Ok(Ok(WorkerEvent::Error {
                        message, cancelled, ..
                    })) => {
                        self.indexing = false;
                        worker_errored = true;
                        if !cancelled {
                            self.pending_errors.push((
                                "Clip worker error".into(),
                                message,
                                self.source_path.clone(),
                            ));
                        }
                    }
                    Ok(Err(proto_err)) => {
                        worker_failed = Some(proto_err);
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        let tail = worker.stderr_summary();
                        let msg = if tail.is_empty() {
                            "Clip preview worker exited unexpectedly; your clip marks are preserved.".into()
                        } else {
                            format!(
                                "Clip preview worker exited unexpectedly ({tail}); your clip marks are preserved."
                            )
                        };
                        worker_failed = Some(msg);
                        break;
                    }
                }
            }
        }
        if worker_errored {
            self.pause_playback();
        }
        if let Some(err) = worker_failed {
            self.indexing = false;
            self.worker_crashed = true;
            self.pause_playback();
            if let Some(mut old) = self.worker.take() {
                old.retire();
                self.retiring_workers.push(old);
            }
            self.pending_errors.push((
                "Preview worker stopped".into(),
                err,
                self.source_path.clone(),
            ));
        }
        if let Some(pts) = initial_seek_pts {
            self.dispatch_scrub(pts, true);
        }

        // Software playback / audition stepping anchored to wall-clock start so <= 30 fps
        // recordings advance smoothly without decoded-frame PTS overwriting the playhead.
        if self.playing
            && let Some(idx) = self.index.clone()
        {
            let now = Instant::now();
            let (anchor_instant, anchor_pts) =
                *self.play_anchor.get_or_insert((now, self.playhead_pts));
            let elapsed_ms = now.duration_since(anchor_instant).as_millis() as u64;
            let anchor_ms = idx.pts_to_ms(anchor_pts).max(0) as u64;
            let next_pts = idx.timestamp_to_pts(anchor_ms.saturating_add(elapsed_ms));
            let stop_at = self.audition_end_pts.unwrap_or(idx.end_pts);
            if next_pts >= stop_at {
                self.pause_playback();
                self.dispatch_scrub(stop_at, true);
            } else {
                let frame_step = idx.nominal_frame_ticks().max(1);
                let should_dispatch = match self.last_play_dispatch_pts {
                    None => elapsed_ms >= 16,
                    Some(prev) => next_pts.saturating_sub(prev) >= frame_step,
                };
                self.playhead_pts = next_pts;
                if should_dispatch {
                    self.last_play_dispatch_pts = Some(next_pts);
                    self.dispatch_scrub(next_pts, true);
                }
            }
            ctx.request_repaint_after(Duration::from_millis(16));
        } else {
            self.play_anchor = None;
            self.last_play_dispatch_pts = None;
        }

        // Drain isolated batch export worker events
        let mut export_done = false;
        let mut export_disconnect: Option<String> = None;
        let mut export_terminal_status: Option<ClipExportStatus> = None;
        if let Some(ew) = &mut self.export_worker {
            if self.export_cancelling {
                ew.poll_cancel_escalation();
            }
            loop {
                match ew.try_recv() {
                    Ok(Ok(ExportWorkerEvent::Progress { progress })) => {
                        self.export_progress = Some((progress.completed, progress.total));
                        if let Some(st) = self.export_statuses.get_mut(&progress.mark_id) {
                            st.status = progress.status;
                            st.actual_mode = progress.actual_mode;
                            st.fallback_reason = progress.fallback_reason;
                            st.message = progress.message;
                        }
                    }
                    Ok(Ok(ExportWorkerEvent::Completed { receipt })) => {
                        if let Err(validation_err) =
                            validate_export_receipt(&receipt, self.expected_output_dir.as_deref())
                        {
                            self.export_cancelling = false;
                            self.export_error = Some(validation_err.clone());
                            self.pending_errors.push((
                                "Rejected export receipt".into(),
                                validation_err,
                                None,
                            ));
                            export_terminal_status = Some(ClipExportStatus::Failed);
                            export_done = true;
                            break;
                        }
                        if let Some(batch) = &receipt.batch {
                            for item in &batch.items {
                                if let Some(st) = self.export_statuses.get_mut(&item.mark_id) {
                                    st.status = ClipExportStatus::Done;
                                    st.actual_mode = Some(item.actual_mode);
                                    st.fallback_reason = item.fallback_reason.clone();
                                    st.snap_delta_ticks = Some(item.keyframe_snap_delta_ticks);
                                    st.message = item.expected_adjustment.clone();
                                }
                            }
                            self.export_progress = Some((batch.items.len(), batch.items.len()));
                        }
                        self.export_receipt = Some(*receipt);
                        self.export_cancelling = false;
                        export_done = true;
                        break;
                    }
                    Ok(Ok(ExportWorkerEvent::Cancelled)) => {
                        self.export_cancelling = false;
                        self.export_error = Some("Batch clip export cancelled".into());
                        export_terminal_status = Some(ClipExportStatus::Cancelled);
                        export_done = true;
                        break;
                    }
                    Ok(Ok(ExportWorkerEvent::Error { message })) => {
                        self.export_cancelling = false;
                        self.export_error = Some(message.clone());
                        self.pending_errors
                            .push(("Batch export failed".into(), message, None));
                        export_terminal_status = Some(ClipExportStatus::Failed);
                        export_done = true;
                        break;
                    }
                    Ok(Err(err)) => {
                        export_disconnect = Some(err);
                        break;
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        let tail = ew.stderr_summary();
                        let msg = if self.export_cancelling {
                            "Batch clip export cancelled".into()
                        } else if tail.is_empty() {
                            "Batch export worker stopped unexpectedly; your clip marks are preserved.".into()
                        } else {
                            format!("Batch export worker stopped unexpectedly ({tail})")
                        };
                        export_disconnect = Some(msg);
                        break;
                    }
                }
            }
        }
        if let Some(term) = export_terminal_status {
            self.transition_unfinished_exports(term);
        }
        if export_done {
            self.expected_output_dir = None;
            if let Some(mut ew) = self.export_worker.take() {
                ew.retire();
                self.retiring_exports.push(ew);
            }
        } else if let Some(msg) = export_disconnect {
            let was_cancelling = self.export_cancelling;
            self.export_cancelling = false;
            self.expected_output_dir = None;
            self.transition_unfinished_exports(if was_cancelling {
                ClipExportStatus::Cancelled
            } else {
                ClipExportStatus::Failed
            });
            self.export_error = Some(msg.clone());
            if !was_cancelling {
                self.pending_errors
                    .push(("Batch export failed".into(), msg, None));
            }
            if let Some(mut ew) = self.export_worker.take() {
                ew.retire();
                self.retiring_exports.push(ew);
            }
        }
        if self.busy() {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
    }

    /// Launch the isolated `--clip-export-worker` for the active project's clip marks on this recording.
    pub fn start_batch_export(
        &mut self,
        workspace: &Workspace,
        tab_id: Uuid,
        draft: &ExportDialogDraft,
        ctx: &egui::Context,
    ) -> Result<(), String> {
        if self.export_worker.is_some() || !self.retiring_exports.is_empty() {
            return Err("Wait for the previous batch export to finish shutting down".into());
        }
        let source_path = self
            .source_path
            .clone()
            .ok_or_else(|| "Open a video recording first".to_string())?;
        let index = self
            .index
            .as_ref()
            .ok_or_else(|| "Wait for seek indexing to complete before exporting".to_string())?;
        let tab = workspace
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .ok_or_else(|| "Active project tab not found".to_string())?;
        let project = tab.editor.project();
        let marks: Vec<ClipMark> = ordered_marks_for_source(project, &source_path)
            .into_iter()
            .cloned()
            .collect();
        if marks.is_empty() {
            return Err("Add at least one clip mark before exporting".into());
        }
        let output_dir = PathBuf::from(draft.output_dir.trim());
        if output_dir.as_os_str().is_empty() {
            return Err("Choose an output directory".into());
        }

        let exe = match &self.worker_exe {
            Some(p) => p.clone(),
            None => std::env::current_exe().map_err(|e| e.to_string())?,
        };
        let wake_ctx = ctx.clone();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || wake_ctx.request_repaint());

        self.export_statuses.clear();
        for m in &marks {
            self.export_statuses.insert(
                m.id,
                ClipExportItemState {
                    status: ClipExportStatus::Pending,
                    actual_mode: None,
                    fallback_reason: None,
                    snap_delta_ticks: None,
                    message: None,
                },
            );
        }
        self.export_progress = Some((0, marks.len()));
        self.export_receipt = None;
        self.export_error = None;
        self.export_cancelling = false;
        self.expected_output_dir = Some(output_dir.clone());

        let write_kdenlive = draft.write_kdenlive && !draft.markers_only;
        let mode_override = if draft.markers_only {
            None
        } else {
            draft.mode_override
        };
        let worker = ClipExportWorker::spawn(
            &exe,
            ExportWorkerCommand::Start {
                source_path,
                stream_index: index.stream_index,
                cache_dir: self.cache_dir.clone(),
                marks,
                output_dir,
                project_name: project.name.clone(),
                mode_override,
                jobs: draft.jobs,
                write_kdenlive,
                markers_only: draft.markers_only,
            },
            Some(wake),
        )
        .map_err(|e| {
            self.expected_output_dir = None;
            e.to_string()
        })?;
        self.export_worker = Some(worker);
        Ok(())
    }

    fn reconcile_selection(&mut self, workspace: &Workspace, tab_id: Uuid) {
        let Some(source_path) = &self.source_path else {
            self.selected_mark = None;
            self.renaming = None;
            return;
        };
        let Some(tab) = workspace.tabs.iter().find(|t| t.id == tab_id) else {
            self.selected_mark = None;
            self.renaming = None;
            return;
        };
        let marks = ordered_marks_for_source(tab.editor.project(), source_path);
        if let Some(sel) = self.selected_mark
            && !marks.iter().any(|m| m.id == sel)
        {
            self.selected_mark = None;
        }
        if let Some((ren_id, _)) = &self.renaming
            && !marks.iter().any(|m| m.id == *ren_id)
        {
            self.renaming = None;
            self.rename_focus_needed = false;
        }
    }

    /// Process clip-extraction keyboard shortcuts (only when mode == ClipExtract and no modal/popup/TextEdit holds focus).
    pub fn handle_keyboard(
        &mut self,
        ctx: &egui::Context,
        workspace: &mut Workspace,
        tab_id: Uuid,
        modal_active: bool,
    ) {
        self.reconcile_selection(workspace, tab_id);
        if modal_active || ctx.text_edit_focused() || egui::Popup::is_any_open(ctx) {
            return;
        }
        if self.renaming.is_some() {
            if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
                self.renaming = None;
                self.rename_focus_needed = false;
            }
            return;
        }
        let Some(source_path) = self.source_path.clone() else {
            return;
        };
        let Some(index) = self.index.clone() else {
            return;
        };

        let focused_id = ctx.memory(|m| m.focused());
        let space_enter_allowed = focused_id.is_none() || focused_id == Some(self.scrubber_id);

        let consume = |key: Key, mods: Modifiers| ctx.input_mut(|i| i.consume_key(mods, key));

        // Escape: release widget focus without wiping pending [In, Out] on the same frame
        // that egui already surrendered focus on Escape.
        if consume(Key::Escape, Modifiers::NONE) {
            if let Some(fid) = focused_id {
                ctx.memory_mut(|m| m.surrender_focus(fid));
                self.had_focus_prev_frame = false;
            } else if self.had_focus_prev_frame {
                self.had_focus_prev_frame = false;
            } else {
                self.pending_in = None;
                self.pending_out = None;
            }
            return;
        }

        // Play / Pause (Space when no non-scrubber widget focused, or K)
        if (space_enter_allowed && consume(Key::Space, Modifiers::NONE))
            || consume(Key::K, Modifiers::NONE)
        {
            if self.playing {
                self.pause_playback();
            } else {
                self.playing = true;
                self.play_anchor = Some((Instant::now(), self.playhead_pts));
                self.last_play_dispatch_pts = None;
                self.audition_end_pts = None;
            }
            return;
        }

        // Mark In: Shift+I (snapped to preceding keyframe) or I (exact playhead)
        if consume(Key::I, Modifiers::SHIFT) {
            let snapped = index
                .nearest_keyframe_at_or_before(self.playhead_pts)
                .map(|(_, pts)| pts)
                .unwrap_or(self.playhead_pts);
            self.pending_in = Some(snapped);
            self.pause_playback();
            self.dispatch_scrub(snapped, true);
            return;
        }
        if consume(Key::I, Modifiers::NONE) {
            self.pending_in = Some(self.playhead_pts);
            return;
        }

        // Mark Out: Shift+O (contiguous from previous clip's Out) or O (auto-In=first_pts only if zero marks)
        if consume(Key::O, Modifiers::SHIFT) {
            if let Some(tab) = workspace.tabs.iter().find(|t| t.id == tab_id) {
                let marks = ordered_marks_for_source(tab.editor.project(), &source_path);
                if let Some(prev) = marks.last() {
                    self.pending_in = Some(prev.end_tick);
                } else {
                    self.pending_in.get_or_insert(index.first_pts);
                }
            }
            self.pending_out = Some(self.playhead_pts);
            return;
        }
        if consume(Key::O, Modifiers::NONE) {
            if self.pending_in.is_none()
                && let Some(tab) = workspace.tabs.iter().find(|t| t.id == tab_id)
                && ordered_marks_for_source(tab.editor.project(), &source_path).is_empty()
            {
                self.pending_in = Some(index.first_pts);
            }
            self.pending_out = Some(self.playhead_pts);
            return;
        }

        // G: snap playhead to preceding keyframe
        if consume(Key::G, Modifiers::NONE) {
            if let Some((_, kf)) = index.nearest_keyframe_at_or_before(self.playhead_pts) {
                self.pause_playback();
                self.dispatch_scrub(kf, true);
            }
            return;
        }

        // M or Enter (when no non-scrubber button focused): commit [In, Out] clip mark
        if consume(Key::M, Modifiers::NONE)
            || (space_enter_allowed && consume(Key::Enter, Modifiers::NONE))
        {
            self.commit_pending_mark(workspace, tab_id, &source_path, &index);
            return;
        }

        // Frame & keyframe navigation (check modified chords BEFORE unmodified keys!)
        if consume(Key::ArrowLeft, Modifiers::SHIFT) {
            self.pause_playback();
            if let Some(prev_kf) = index.prev_keyframe(self.playhead_pts) {
                self.dispatch_scrub(prev_kf, true);
            }
            return;
        }
        if consume(Key::ArrowRight, Modifiers::SHIFT) {
            self.pause_playback();
            if let Some(next_kf) = index.next_keyframe(self.playhead_pts) {
                self.dispatch_scrub(next_kf, true);
            }
            return;
        }
        if consume(Key::ArrowLeft, Modifiers::ALT) || consume(Key::J, Modifiers::SHIFT) {
            self.jump_relative_ms(&index, -60_000);
            return;
        }
        if consume(Key::ArrowRight, Modifiers::ALT) || consume(Key::L, Modifiers::SHIFT) {
            self.jump_relative_ms(&index, 60_000);
            return;
        }
        if consume(Key::ArrowLeft, Modifiers::CTRL) || consume(Key::J, Modifiers::NONE) {
            self.jump_relative_ms(&index, -10_000);
            return;
        }
        if consume(Key::ArrowRight, Modifiers::CTRL) || consume(Key::L, Modifiers::NONE) {
            self.jump_relative_ms(&index, 10_000);
            return;
        }
        if consume(Key::ArrowLeft, Modifiers::NONE) {
            self.pause_playback();
            self.dispatch_step(false);
            return;
        }
        if consume(Key::ArrowRight, Modifiers::NONE) {
            self.pause_playback();
            self.dispatch_step(true);
            return;
        }
        if consume(Key::Home, Modifiers::NONE) {
            self.pause_playback();
            self.dispatch_scrub(index.first_pts, true);
            return;
        }
        if consume(Key::End, Modifiers::NONE) {
            self.pause_playback();
            self.dispatch_scrub(index.last_pts, true);
            return;
        }

        // Jump between saved clip edges: [ and ]
        if consume(Key::OpenBracket, Modifiers::NONE) {
            if let Some(tab) = workspace.tabs.iter().find(|t| t.id == tab_id)
                && let Some(edge) = adjacent_edge(
                    &tab.editor.project().clip_marks,
                    &source_path,
                    self.playhead_pts,
                    -1,
                )
            {
                self.dispatch_scrub(edge, true);
            }
            return;
        }
        if consume(Key::CloseBracket, Modifiers::NONE) {
            if let Some(tab) = workspace.tabs.iter().find(|t| t.id == tab_id)
                && let Some(edge) = adjacent_edge(
                    &tab.editor.project().clip_marks,
                    &source_path,
                    self.playhead_pts,
                    1,
                )
            {
                self.dispatch_scrub(edge, true);
            }
            return;
        }

        // Clip row selection: Up / Down
        if consume(Key::ArrowUp, Modifiers::NONE) {
            self.move_selection(workspace, tab_id, &source_path, -1);
            return;
        }
        if consume(Key::ArrowDown, Modifiers::NONE) {
            self.move_selection(workspace, tab_id, &source_path, 1);
            return;
        }

        // Rename selected clip: F2 or R
        if consume(Key::F2, Modifiers::NONE) || consume(Key::R, Modifiers::NONE) {
            if let Some(sel) = self.selected_mark
                && let Some(tab) = workspace.tabs.iter().find(|t| t.id == tab_id)
                && let Some(m) = tab.editor.project().clip_marks.iter().find(|m| m.id == sel)
            {
                self.renaming = Some((sel, m.name.clone()));
                self.rename_focus_needed = true;
            }
            return;
        }

        // Audition selected clip: P
        if consume(Key::P, Modifiers::NONE) {
            if let Some(sel) = self.selected_mark
                && let Some(tab) = workspace.tabs.iter().find(|t| t.id == tab_id)
                && let Some(m) = tab.editor.project().clip_marks.iter().find(|m| m.id == sel)
            {
                self.audition_end_pts = Some(m.end_tick);
                self.playing = true;
                self.play_anchor = Some((Instant::now(), m.start_tick));
                self.last_play_dispatch_pts = Some(m.start_tick);
                self.dispatch_scrub(m.start_tick, true);
            }
            return;
        }

        // Split selected clip at playhead: S
        if consume(Key::S, Modifiers::NONE) {
            if let Some(sel) = self.selected_mark {
                self.split_mark(workspace, tab_id, sel, self.playhead_pts);
            }
            return;
        }

        // Remove selected clip: X or Delete
        if (consume(Key::X, Modifiers::NONE) || consume(Key::Delete, Modifiers::NONE))
            && let Some(sel) = self.selected_mark
        {
            self.remove_mark(workspace, tab_id, sel);
        }
    }

    fn jump_relative_ms(&mut self, index: &SeekIndex, delta_ms: i64) {
        self.pause_playback();
        let cur_ms = index.pts_to_ms(self.playhead_pts);
        let next_ms = cur_ms.saturating_add(delta_ms).max(0) as u64;
        let target = index.timestamp_to_pts(next_ms);
        self.dispatch_scrub(target, true);
    }

    fn move_selection(&mut self, workspace: &Workspace, tab_id: Uuid, source: &Path, dir: isize) {
        let Some(tab) = workspace.tabs.iter().find(|t| t.id == tab_id) else {
            return;
        };
        let marks = ordered_marks_for_source(tab.editor.project(), source);
        if marks.is_empty() {
            self.selected_mark = None;
            return;
        }
        let next_idx = match self
            .selected_mark
            .and_then(|sel| marks.iter().position(|m| m.id == sel))
        {
            Some(i) => (i as isize + dir).clamp(0, (marks.len() - 1) as isize) as usize,
            None => 0,
        };
        self.selected_mark = Some(marks[next_idx].id);
    }

    fn commit_pending_mark(
        &mut self,
        workspace: &mut Workspace,
        tab_id: Uuid,
        source_path: &Path,
        index: &SeekIndex,
    ) {
        let (Some(in_pts), Some(out_pts)) = (self.pending_in, self.pending_out) else {
            self.pending_errors.push((
                "Incomplete clip range".into(),
                "Set both In (I) and Out (O) before adding a clip".into(),
                None,
            ));
            return;
        };
        if out_pts <= in_pts {
            self.pending_errors.push((
                "Invalid clip range".into(),
                "Out point must be strictly after In point".into(),
                None,
            ));
            return;
        }
        let Some((expected, name)) = workspace.tabs.iter().find(|t| t.id == tab_id).map(|t| {
            let p = t.editor.project();
            (DocumentVersion::of(p), next_clip_mark_name(&p.clip_marks))
        }) else {
            return;
        };
        let mark = ClipMark {
            id: Uuid::new_v4(),
            name,
            source_path: source_path.to_path_buf(),
            source_id: None,
            stream_index: index.stream_index,
            time_base: index.time_base,
            start_tick: in_pts,
            end_tick: out_pts,
            cut_mode: self.default_cut_mode,
            notes: String::new(),
            color: 0,
        };
        let new_id = mark.id;
        match workspace.apply(
            tab_id,
            expected,
            "Add clip mark".into(),
            &[DocumentCommand::SetClipMark { mark }],
        ) {
            Ok(()) => {
                self.pending_in = None;
                self.pending_out = None;
                self.selected_mark = Some(new_id);
                // Keep playhead at Out for rapid back-to-back marking!
                self.dispatch_scrub(out_pts, true);
            }
            Err(err) => self
                .pending_errors
                .push(("Could not add clip mark".into(), err, None)),
        }
    }

    fn split_mark(&mut self, workspace: &mut Workspace, tab_id: Uuid, id: Uuid, at_tick: i64) {
        let Some((expected, cmds)) = workspace.tabs.iter().find(|t| t.id == tab_id).map(|t| {
            let p = t.editor.project();
            (DocumentVersion::of(p), split_clip_mark(p, id, at_tick))
        }) else {
            return;
        };
        match cmds {
            Ok(commands) => {
                if let Err(err) =
                    workspace.apply(tab_id, expected, "Split clip mark".into(), &commands)
                {
                    self.pending_errors
                        .push(("Could not split clip".into(), err, None));
                }
            }
            Err(err) => self.pending_errors.push((
                "Cannot split clip at playhead".into(),
                err.to_string(),
                None,
            )),
        }
    }

    fn remove_mark(&mut self, workspace: &mut Workspace, tab_id: Uuid, id: Uuid) {
        let Some(expected) = workspace
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .map(|t| DocumentVersion::of(t.editor.project()))
        else {
            return;
        };
        match workspace.apply(
            tab_id,
            expected,
            "Remove clip mark".into(),
            &[DocumentCommand::RemoveClipMark { id }],
        ) {
            Ok(()) => {
                if self.selected_mark == Some(id) {
                    self.selected_mark = None;
                }
            }
            Err(err) => self
                .pending_errors
                .push(("Could not remove clip".into(), err, None)),
        }
    }

    fn update_mark_field(
        &mut self,
        workspace: &mut Workspace,
        tab_id: Uuid,
        mark: ClipMark,
        label: &str,
    ) {
        let Some(expected) = workspace
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .map(|t| DocumentVersion::of(t.editor.project()))
        else {
            return;
        };
        if let Err(err) = workspace.apply(
            tab_id,
            expected,
            label.into(),
            &[DocumentCommand::SetClipMark { mark }],
        ) {
            self.pending_errors
                .push(("Could not update clip".into(), err, None));
        }
    }

    /// Render the full-width `ClipExtract` mode UI.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        palette: &Palette,
        workspace: &mut Workspace,
        tab_id: Uuid,
        preview: &mut PreviewPane,
        default_dir: &Path,
    ) {
        self.reconcile_selection(workspace, tab_id);

        // 1. Pinned batch export progress / cancel / post-export strip
        self.render_export_strip(ui, palette, preview);

        // 2. Cold-cache indexing banner (non-transient)
        if self.indexing {
            egui::Frame::new()
                .fill(palette.panel)
                .stroke(Stroke::new(1.0, palette.accent))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        let fname = self
                            .source_path
                            .as_ref()
                            .and_then(|p| p.file_name())
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "recording".into());
                        ui.label(format!(
                            "Indexing keyframes for {fname}… ({} packets scanned)",
                            self.indexed_packets
                        ));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let cancel = icons::icon_button(
                                ui,
                                palette,
                                icons::STOP,
                                "Cancel indexing",
                                "Cancel indexing",
                                None,
                                true,
                            );
                            preview.observe_control("clip-cancel-index", &cancel, ui);
                            if cancel.clicked() {
                                self.cancel_indexing();
                            }
                        });
                    });
                });
            ui.add_space(8.0);
        } else if self.worker_crashed
            && self.worker.is_none()
            && let Some(src) = self.source_path.clone()
        {
            egui::Frame::new()
                .fill(palette.panel)
                .stroke(Stroke::new(1.5, palette.warning))
                .corner_radius(CornerRadius::same(6))
                .inner_margin(egui::Margin::symmetric(10, 6))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.colored_label(
                            palette.warning,
                            "Preview worker stopped. Your clip marks are preserved.",
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Restart preview").clicked() {
                                self.open_video(src, ui.ctx());
                            }
                        });
                    });
                });
            ui.add_space(8.0);
        }

        // Empty state when no video is opened yet
        if self.source_path.is_none() {
            egui::Frame::new()
                .fill(palette.panel)
                .stroke(Stroke::new(1.0, palette.border))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(24.0)
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.add_space(12.0);
                        ui.heading("Clip Extraction");
                        ui.label(
                            RichText::new(
                                "Drop a stream recording here or open a video to scrub keyframes, mark clips, and hand off to Kdenlive.",
                            )
                            .weak(),
                        );
                        ui.add_space(12.0);
                        let open = icons::icon_button(
                            ui,
                            palette,
                            icons::FOLDER_OPEN,
                            "Open video recording",
                            "Open video recording (Ctrl+Shift+O)",
                            None,
                            true,
                        );
                        preview.observe_control("clip-open-video-empty", &open, ui);
                        if open.clicked() {
                            self.pending_open_video_dialog = true;
                        }
                        ui.add_space(8.0);
                        ui.weak("Keys: I In · O Out · M Add · G Keyframe · ←/→ Frame · Shift+←/→ Keyframe · Ctrl+E Export");
                    });
                });
            return;
        }

        // 3. Preview canvas + Right clip queue split
        let total_w = ui.available_width();
        let queue_w = (total_w * 0.32).clamp(280.0, 420.0);
        let preview_w = (total_w - queue_w - 16.0).max(320.0);
        let preview_h = (ui.available_height() - 185.0).clamp(200.0, 520.0);

        ui.horizontal_top(|ui| {
            // Left: Video preview frame
            ui.allocate_ui_with_layout(
                vec2(preview_w, preview_h),
                egui::Layout::top_down(egui::Align::Center),
                |ui| {
                    let frame_rect =
                        Rect::from_min_size(ui.cursor().min, vec2(preview_w, preview_h));
                    let _ = ui.allocate_exact_size(vec2(preview_w, preview_h), Sense::hover());
                    ui.painter().rect(
                        frame_rect,
                        CornerRadius::same(6),
                        palette.canvas,
                        Stroke::new(1.0, palette.border),
                        StrokeKind::Inside,
                    );
                    if let Some(tex) = &self.preview_texture {
                        let [tw, th] = tex.size();
                        if tw > 0 && th > 0 {
                            let scale = (preview_w / tw as f32).min(preview_h / th as f32);
                            let size = vec2(tw as f32 * scale, th as f32 * scale);
                            let img_rect = Rect::from_center_size(frame_rect.center(), size);
                            ui.painter().image(
                                tex.id(),
                                img_rect,
                                Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)),
                                Color32::WHITE,
                            );
                        }
                    } else {
                        ui.painter().text(
                            frame_rect.center(),
                            Align2::CENTER_CENTER,
                            if self.indexing {
                                "Indexing recording…"
                            } else {
                                "Seeking frame…"
                            },
                            FontId::proportional(14.0),
                            palette.muted,
                        );
                    }
                },
            );

            ui.add_space(12.0);

            // Right: Clip marks list
            ui.allocate_ui_with_layout(
                vec2(queue_w, preview_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    self.render_clip_list(ui, palette, workspace, tab_id, preview);
                },
            );
        });

        ui.add_space(10.0);

        // 4. Full-width focusable keyframe scrubber
        self.render_scrubber(ui, palette, workspace, tab_id);

        ui.add_space(8.0);

        // 5. Icon-first transport, marking, cut-mode, timecode jump, and export bar
        self.render_controls(ui, palette, workspace, tab_id, preview, default_dir);

        self.had_focus_prev_frame = ui.ctx().memory(|m| m.focused().is_some());
    }

    fn render_export_strip(&mut self, ui: &mut Ui, palette: &Palette, preview: &mut PreviewPane) {
        let active = self.export_worker.is_some();
        if !active && self.export_receipt.is_none() && self.export_error.is_none() {
            return;
        }
        egui::Frame::new()
            .fill(palette.panel)
            .stroke(Stroke::new(
                1.5,
                if self.export_error.is_some() {
                    palette.warning
                } else if self.export_receipt.is_some() {
                    palette.success
                } else {
                    palette.accent
                },
            ))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(egui::Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if active {
                        let (done, total) = self.export_progress.unwrap_or((0, 1));
                        let frac = if total > 0 {
                            (done as f32 / total as f32).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        let pct = (frac * 100.0).round() as u32;
                        let label = if self.export_cancelling {
                            format!("Cancelling batch export… ({done}/{total})")
                        } else {
                            format!("Exporting clips: {done}/{total} ({pct}%)")
                        };
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::ProgressBar::new(frac)
                                    .desired_width(220.0)
                                    .fill(palette.progress_fill),
                            );
                            ui.label(label);
                        });
                        let cancel = icons::icon_button(
                            ui,
                            palette,
                            icons::STOP,
                            "Cancel batch export",
                            "Cancel batch export",
                            Some("Already cancelling"),
                            !self.export_cancelling,
                        );
                        preview.observe_control("clip-export-cancel", &cancel, ui);
                        if cancel.clicked() {
                            self.export_cancelling = true;
                            if let Some(ew) = &mut self.export_worker {
                                ew.request_cancel();
                            }
                        }
                    } else if let Some(receipt) = self.export_receipt.clone() {
                        let (icon_rect, _) = ui.allocate_exact_size(vec2(18., 18.), Sense::hover());
                        icons::paint_glyph(
                            ui,
                            icon_rect.center(),
                            icons::CHECK,
                            15.0,
                            palette.success,
                        );
                        let summary = if let Some(batch) = &receipt.batch {
                            format!(
                                "Exported {} clips ({} copied, {} re-encoded) to {}",
                                batch.items.len(),
                                batch.copy_count,
                                batch.reencode_count,
                                receipt.output_dir.display()
                            )
                        } else {
                            format!(
                                "Exported {} Kdenlive markers to {}",
                                receipt.marker_count,
                                receipt.output_dir.display()
                            )
                        };
                        ui.colored_label(palette.success, summary);

                        if let Some(kdenlive_path) = &receipt.kdenlive_project {
                            let open_k = icons::icon_button(
                                ui,
                                palette,
                                icons::OPEN_EXTERNAL,
                                "Open in Kdenlive",
                                "Open exported project in Kdenlive",
                                None,
                                true,
                            );
                            preview.observe_control("clip-open-kdenlive", &open_k, ui);
                            if open_k.clicked() {
                                self.launch_external("kdenlive", kdenlive_path);
                            }
                        }
                        let open_dir = icons::icon_button(
                            ui,
                            palette,
                            icons::FOLDER_OPEN,
                            "Open output folder",
                            "Open output folder",
                            None,
                            true,
                        );
                        preview.observe_control("clip-open-output-dir", &open_dir, ui);
                        if open_dir.clicked() {
                            self.launch_external("xdg-open", &receipt.output_dir);
                        }
                        let dismiss = icons::icon_button(
                            ui,
                            palette,
                            icons::CLOSE,
                            "Dismiss export summary",
                            "Dismiss",
                            None,
                            true,
                        );
                        if dismiss.clicked() {
                            self.export_receipt = None;
                        }
                    } else if let Some(err) = self.export_error.clone() {
                        let (icon_rect, _) = ui.allocate_exact_size(vec2(18., 18.), Sense::hover());
                        icons::paint_glyph(
                            ui,
                            icon_rect.center(),
                            icons::PROHIBIT,
                            15.0,
                            palette.warning,
                        );
                        ui.colored_label(palette.warning, err);
                        let dismiss = icons::icon_button(
                            ui,
                            palette,
                            icons::CLOSE,
                            "Dismiss export notice",
                            "Dismiss",
                            None,
                            true,
                        );
                        if dismiss.clicked() {
                            self.export_error = None;
                        }
                    }
                });
            });
        ui.add_space(6.0);
    }

    fn launch_external(&mut self, program: &str, path: &Path) {
        let meta = match std::fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(err) => {
                self.pending_errors.push((
                    format!("Could not locate output for {program}"),
                    format!("{}: {err}", path.display()),
                    Some(path.to_path_buf()),
                ));
                return;
            }
        };
        if meta.file_type().is_symlink() {
            self.pending_errors.push((
                format!("Refused to launch {program}"),
                format!("Refusing to open symlinked path: {}", path.display()),
                Some(path.to_path_buf()),
            ));
            return;
        }
        let expected_ok = match program {
            "xdg-open" => meta.is_dir(),
            "kdenlive" => {
                meta.is_file()
                    && path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("kdenlive"))
            }
            _ => false,
        };
        if !expected_ok {
            self.pending_errors.push((
                format!("Refused to launch {program}"),
                format!("Unexpected target path type: {}", path.display()),
                Some(path.to_path_buf()),
            ));
            return;
        }
        match std::fs::canonicalize(path) {
            Ok(canon) if canon.is_absolute() => {
                match Command::new(program)
                    .arg(&canon)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    Ok(child) => self.external_children.push(child),
                    Err(err) => {
                        self.pending_errors.push((
                            format!("Could not launch {program}"),
                            format!("{}: {err}", canon.display()),
                            Some(canon),
                        ));
                    }
                }
            }
            Ok(non_abs) => {
                self.pending_errors.push((
                    format!("Refused to launch {program}"),
                    format!("Path is not absolute: {}", non_abs.display()),
                    Some(non_abs),
                ));
            }
            Err(err) => {
                self.pending_errors.push((
                    format!("Could not locate output for {program}"),
                    format!("{}: {err}", path.display()),
                    Some(path.to_path_buf()),
                ));
            }
        }
    }

    fn render_scrubber(
        &mut self,
        ui: &mut Ui,
        palette: &Palette,
        workspace: &Workspace,
        tab_id: Uuid,
    ) {
        let Some(index) = self.index.clone() else {
            return;
        };
        let duration_ms = index.duration_ms().max(1);
        let span_ticks = (index.end_pts - index.first_pts).max(1);
        let desired = vec2(ui.available_width(), 44.0);
        let (_, rect) = ui.allocate_space(desired);
        let response = ui.interact(rect, self.scrubber_id, Sense::click_and_drag());

        // Lock arrow keys to the scrubber while focused so scrubbing and clip selection
        // never lose focus to neighboring buttons.
        if response.has_focus() {
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    response.id,
                    EventFilter {
                        tab: false,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: false,
                    },
                );
            });
        }

        // Handle AccessKit slider actions (Increment / Decrement / SetValue)
        let mut ak_seek: Option<i64> = None;
        let ak_events = ui.input(|i| i.events.clone());
        for ev in &ak_events {
            if let egui::Event::AccessKitActionRequest(req) = ev
                && req.target_tree == egui::accesskit::TreeId::ROOT
                && response.id.accesskit_id() == req.target_node
            {
                match req.action {
                    egui::accesskit::Action::Increment => {
                        let cur = index.pts_to_ms(self.playhead_pts).max(0) as u64;
                        ak_seek = Some(index.timestamp_to_pts(cur.saturating_add(1_000)));
                    }
                    egui::accesskit::Action::Decrement => {
                        let cur = index.pts_to_ms(self.playhead_pts).max(0) as u64;
                        ak_seek = Some(index.timestamp_to_pts(cur.saturating_sub(1_000)));
                    }
                    egui::accesskit::Action::SetValue => {
                        if let Some(egui::accesskit::ActionData::NumericValue(ms)) = &req.data
                            && ms.is_finite()
                        {
                            let clamped = ms.clamp(0.0, duration_ms as f64).round() as u64;
                            ak_seek = Some(index.timestamp_to_pts(clamped));
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Some(target) = ak_seek {
            self.pause_playback();
            self.dispatch_scrub(target, true);
        }

        // Pointer drag (with Shift+drag 10x fine scrub) & click
        if response.drag_started()
            && let Some(pos) = response.interact_pointer_pos()
        {
            self.pause_playback();
            self.drag_start_x = Some(pos.x);
            self.drag_start_pts = self.playhead_pts;
            self.drag_target_pts = Some(self.playhead_pts);
            self.last_drag_shift = ui.input(|i| i.modifiers.shift);
        }
        if response.dragged()
            && let Some(pos) = response.interact_pointer_pos()
        {
            let shift = ui.input(|i| i.modifiers.shift);
            if shift != self.last_drag_shift {
                self.drag_start_x = Some(pos.x);
                self.drag_start_pts = self.drag_target_pts.unwrap_or(self.playhead_pts);
                self.last_drag_shift = shift;
            }
            let target = if shift && let Some(start_x) = self.drag_start_x {
                let dx_frac = ((pos.x - start_x) / rect.width().max(1.0)) * 0.1;
                let delta = (dx_frac as f64 * span_ticks as f64).round() as i64;
                self.drag_start_pts
                    .saturating_add(delta)
                    .clamp(index.first_pts, index.end_pts)
            } else {
                let frac = ((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
                index
                    .first_pts
                    .saturating_add((frac as f64 * span_ticks as f64).round() as i64)
            };
            self.drag_target_pts = Some(target);
            self.dispatch_scrub(target, false);
        } else if response.drag_stopped() {
            let target = self.drag_target_pts.take().unwrap_or(self.playhead_pts);
            self.drag_start_x = None;
            self.last_drag_shift = false;
            self.dispatch_scrub(target, true);
        } else if response.clicked()
            && let Some(pos) = response.interact_pointer_pos()
        {
            self.pause_playback();
            response.request_focus();
            let frac = ((pos.x - rect.left()) / rect.width().max(1.0)).clamp(0.0, 1.0);
            let target = index
                .first_pts
                .saturating_add((frac as f64 * span_ticks as f64).round() as i64);
            self.dispatch_scrub(target, true);
        }

        // Paint scrubber track, keyframes, saved clips, pending [In, Out], playhead, focus ring
        if ui.is_rect_visible(rect) {
            let p = ui.painter();
            p.rect(
                rect,
                CornerRadius::same(6),
                palette.canvas,
                Stroke::new(1.0, palette.border),
                StrokeKind::Inside,
            );
            let x_of = |pts: i64| -> f32 {
                let frac = ((pts - index.first_pts) as f64 / span_ticks as f64).clamp(0.0, 1.0);
                rect.left() + frac as f32 * rect.width()
            };

            // Saved clip regions
            if let Some(src) = &self.source_path
                && let Some(tab) = workspace.tabs.iter().find(|t| t.id == tab_id)
            {
                for mark in ordered_marks_for_source(tab.editor.project(), src) {
                    let x0 = x_of(mark.start_tick);
                    let x1 = x_of(mark.end_tick).max(x0 + 2.0);
                    let is_sel = self.selected_mark == Some(mark.id);
                    let fill = if is_sel {
                        Color32::from_rgba_unmultiplied(
                            palette.accent.r(),
                            palette.accent.g(),
                            palette.accent.b(),
                            120,
                        )
                    } else {
                        Color32::from_rgba_unmultiplied(
                            palette.success.r(),
                            palette.success.g(),
                            palette.success.b(),
                            70,
                        )
                    };
                    let span_rect = Rect::from_min_max(
                        pos2(x0, rect.top() + 4.0),
                        pos2(x1, rect.bottom() - 12.0),
                    );
                    p.rect_filled(span_rect, CornerRadius::same(3), fill);
                    if is_sel {
                        p.rect_stroke(
                            span_rect,
                            CornerRadius::same(3),
                            Stroke::new(1.5, palette.accent),
                            StrokeKind::Inside,
                        );
                    }
                }
            }

            // Pending [In, Out] highlight (paint Out independently of In)
            if let Some(in_pts) = self.pending_in {
                let x_in = x_of(in_pts);
                p.line_segment(
                    [
                        pos2(x_in, rect.top() + 2.0),
                        pos2(x_in, rect.bottom() - 2.0),
                    ],
                    Stroke::new(2.0, palette.warning),
                );
            }
            if let Some(out_pts) = self.pending_out {
                let x_out = x_of(out_pts);
                p.line_segment(
                    [
                        pos2(x_out, rect.top() + 2.0),
                        pos2(x_out, rect.bottom() - 2.0),
                    ],
                    Stroke::new(2.0, palette.warning),
                );
            }
            if let (Some(in_pts), Some(out_pts)) = (self.pending_in, self.pending_out)
                && out_pts > in_pts
            {
                let x_in = x_of(in_pts);
                let x_out = x_of(out_pts);
                let r = Rect::from_min_max(
                    pos2(x_in, rect.top() + 2.0),
                    pos2(x_out, rect.bottom() - 10.0),
                );
                p.rect_filled(
                    r,
                    CornerRadius::same(2),
                    Color32::from_rgba_unmultiplied(
                        palette.warning.r(),
                        palette.warning.g(),
                        palette.warning.b(),
                        55,
                    ),
                );
            }

            // Keyframe ticks along bottom strip (decimated to <= 300 ticks for fast paint on 2h videos)
            let kf_step = (index.pts.len() / 300).max(1);
            for &kf_pts in index.pts.iter().step_by(kf_step) {
                let x = x_of(kf_pts);
                p.line_segment(
                    [pos2(x, rect.bottom() - 9.0), pos2(x, rect.bottom() - 2.0)],
                    Stroke::new(1.0, palette.muted),
                );
            }

            // Playhead needle
            let px = x_of(self.playhead_pts);
            p.line_segment(
                [pos2(px, rect.top() + 1.0), pos2(px, rect.bottom() - 1.0)],
                Stroke::new(2.5, palette.foreground),
            );
            p.circle_filled(pos2(px, rect.top() + 6.0), 4.0, palette.accent);

            if response.has_focus() {
                p.rect_stroke(
                    rect,
                    CornerRadius::same(6),
                    Stroke::new(2.0, palette.accent),
                    StrokeKind::Inside,
                );
            }
        }

        let cur_ms = index.pts_to_ms(self.playhead_pts).max(0) as f64;
        let tc = format_timecode_ms(cur_ms as i64);
        response.widget_info(move || {
            let mut info = WidgetInfo::slider(
                true,
                cur_ms,
                format!(
                    "Recording scrubber · {tc} of {}",
                    format_timecode_ms(duration_ms as i64)
                ),
            );
            info.typ = WidgetType::Slider;
            info
        });
        ui.ctx().accesskit_node_builder(response.id, |builder| {
            builder.add_action(egui::accesskit::Action::Increment);
            builder.add_action(egui::accesskit::Action::Decrement);
            builder.add_action(egui::accesskit::Action::SetValue);
            builder.set_min_numeric_value(0.0);
            builder.set_max_numeric_value(duration_ms as f64);
            builder.set_numeric_value_step(1000.0);
        });
    }

    fn render_controls(
        &mut self,
        ui: &mut Ui,
        palette: &Palette,
        workspace: &mut Workspace,
        tab_id: Uuid,
        preview: &mut PreviewPane,
        default_dir: &Path,
    ) {
        let Some(index) = self.index.clone() else {
            return;
        };
        let Some(source_path) = self.source_path.clone() else {
            return;
        };
        let cur_ms = index.pts_to_ms(self.playhead_pts);
        let dur_ms = index.duration_ms() as i64;
        let is_kf = index.is_closed_keyframe(self.playhead_pts);
        let can_add = self
            .pending_in
            .zip(self.pending_out)
            .is_some_and(|(a, b)| b > a);
        let can_split = self.selected_mark.is_some_and(|sel| {
            workspace
                .tabs
                .iter()
                .find(|t| t.id == tab_id)
                .and_then(|t| {
                    ordered_marks_for_source(t.editor.project(), &source_path)
                        .into_iter()
                        .find(|m| m.id == sel)
                })
                .is_some_and(|m| m.start_tick < self.playhead_pts && self.playhead_pts < m.end_tick)
        });
        let mark_count = workspace
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .map(|t| ordered_marks_for_source(t.editor.project(), &source_path).len())
            .unwrap_or(0);

        ui.horizontal_wrapped(|ui| {
            // Open video
            let open_btn = icons::icon_button(
                ui,
                palette,
                icons::FOLDER_OPEN,
                "Open another video recording",
                "Open video (Ctrl+Shift+O)",
                None,
                true,
            );
            preview.observe_control("clip-open-video", &open_btn, ui);
            if open_btn.clicked() {
                self.pending_open_video_dialog = true;
            }

            // Play / Pause
            let play_btn = icons::icon_toggle_button(
                ui,
                palette,
                if self.playing {
                    icons::PAUSE
                } else {
                    icons::PLAY
                },
                if self.playing { "Pause" } else { "Play" },
                "Play / Pause (Space or K)",
                None,
                true,
                self.playing,
            );
            preview.observe_control("clip-play-toggle", &play_btn, ui);
            if play_btn.clicked() {
                if self.playing {
                    self.pause_playback();
                } else {
                    self.playing = true;
                    self.play_anchor = Some((Instant::now(), self.playhead_pts));
                    self.last_play_dispatch_pts = None;
                    self.audition_end_pts = None;
                }
            }

            // Prev / Next Keyframe & Frame steps
            if icons::icon_button(
                ui,
                palette,
                icons::KEYFRAME_PREV,
                "Previous keyframe",
                "Previous keyframe (Shift+Left)",
                None,
                true,
            )
            .clicked()
                && let Some(kf) = index.prev_keyframe(self.playhead_pts)
            {
                self.playing = false;
                self.dispatch_scrub(kf, true);
            }
            if icons::icon_button(
                ui,
                palette,
                icons::STEP_BACK,
                "Previous frame",
                "Step back 1 frame (Left)",
                None,
                true,
            )
            .clicked()
            {
                self.playing = false;
                self.dispatch_step(false);
            }
            if icons::icon_button(
                ui,
                palette,
                icons::STEP_FORWARD,
                "Next frame",
                "Step forward 1 frame (Right)",
                None,
                true,
            )
            .clicked()
            {
                self.playing = false;
                self.dispatch_step(true);
            }
            if icons::icon_button(
                ui,
                palette,
                icons::KEYFRAME_NEXT,
                "Next keyframe",
                "Next keyframe (Shift+Right)",
                None,
                true,
            )
            .clicked()
                && let Some(kf) = index.next_keyframe(self.playhead_pts)
            {
                self.playing = false;
                self.dispatch_scrub(kf, true);
            }

            ui.separator();

            // Mark In / Out / Snap Keyframe / Add Clip
            let in_btn = icons::icon_button(
                ui,
                palette,
                icons::MARK_IN,
                "Mark clip In point",
                "Mark In (I; Shift+I keyframe-snapped)",
                None,
                true,
            );
            preview.observe_control("clip-mark-in", &in_btn, ui);
            if in_btn.clicked() {
                self.pending_in = Some(self.playhead_pts);
            }
            let out_btn = icons::icon_button(
                ui,
                palette,
                icons::MARK_OUT,
                "Mark clip Out point",
                "Mark Out (O; Shift+O contiguous)",
                None,
                true,
            );
            preview.observe_control("clip-mark-out", &out_btn, ui);
            if out_btn.clicked() {
                if self.pending_in.is_none() && mark_count == 0 {
                    self.pending_in = Some(index.first_pts);
                }
                self.pending_out = Some(self.playhead_pts);
            }
            if icons::icon_button(
                ui,
                palette,
                icons::SNAP_KEYFRAME,
                "Snap playhead to preceding keyframe",
                "Snap to keyframe (G)",
                None,
                true,
            )
            .clicked()
                && let Some((_, kf)) = index.nearest_keyframe_at_or_before(self.playhead_pts)
            {
                self.dispatch_scrub(kf, true);
            }
            let add_btn = icons::icon_button(
                ui,
                palette,
                icons::ADD_CLIP,
                "Add clip mark",
                "Add clip [In, Out] (M or Enter)",
                Some("Set both In and Out (In < Out) first"),
                can_add,
            );
            preview.observe_control("clip-add-mark", &add_btn, ui);
            if add_btn.clicked() {
                self.commit_pending_mark(workspace, tab_id, &source_path, &index);
            }

            let split_btn = icons::icon_button(
                ui,
                palette,
                icons::SPLIT_CLIP,
                "Split selected clip at playhead",
                "Split clip at playhead (S)",
                Some("Select a clip spanning the playhead first"),
                can_split,
            );
            if split_btn.clicked()
                && let Some(sel) = self.selected_mark
            {
                self.split_mark(workspace, tab_id, sel, self.playhead_pts);
            }

            ui.separator();

            // Timecode readout + color-blind-safe KF alignment pill
            ui.label(
                RichText::new(format!(
                    "{} / {}",
                    format_timecode_ms(cur_ms),
                    format_timecode_ms(dur_ms)
                ))
                .monospace(),
            );
            render_status_pill(
                ui,
                palette,
                if is_kf {
                    icons::LIGHTNING
                } else {
                    icons::SLIDERS
                },
                if is_kf {
                    "KF · Copy"
                } else {
                    "Non-KF · Re-encode"
                },
                if is_kf {
                    palette.success
                } else {
                    palette.warning
                },
            );

            // Accessible labelled_by timecode jump input
            let jump_label = ui.label("Jump:");
            let jump_resp = ui
                .add(
                    egui::TextEdit::singleline(&mut self.jump_input)
                        .id(egui::Id::new("clip-jump-input"))
                        .hint_text("HH:MM:SS")
                        .desired_width(82.0),
                )
                .labelled_by(jump_label.id);
            if jump_resp.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                match parse_timecode_input(&self.jump_input, &index) {
                    Ok(pts) => {
                        self.jump_error = None;
                        self.playing = false;
                        self.dispatch_scrub(pts, true);
                    }
                    Err(err) => self.jump_error = Some(err),
                }
            }
            if let Some(err) = &self.jump_error {
                ui.colored_label(palette.error, err);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let export_btn = icons::icon_button(
                    ui,
                    palette,
                    icons::EXPORT,
                    "Batch export clips",
                    "Batch export clips & Kdenlive project (Ctrl+E)",
                    Some("Add at least one clip mark before exporting"),
                    mark_count > 0
                        && self.export_worker.is_none()
                        && self.retiring_exports.is_empty(),
                );
                preview.observe_control("clip-batch-export", &export_btn, ui);
                if export_btn.clicked() {
                    self.open_export_modal(default_dir);
                }

                // Default cut-mode selector for newly marked clips
                egui::ComboBox::from_id_salt("clip-default-cut-mode")
                    .selected_text(mode_short_label(self.default_cut_mode))
                    .width(96.0)
                    .show_ui(ui, |ui| {
                        for mode in [
                            ClipCutMode::Auto,
                            ClipCutMode::StreamCopy,
                            ClipCutMode::FrameAccurate,
                        ] {
                            ui.selectable_value(
                                &mut self.default_cut_mode,
                                mode,
                                mode_short_label(mode),
                            );
                        }
                    })
                    .response
                    .widget_info(|| {
                        WidgetInfo::labeled(WidgetType::ComboBox, true, "Default clip cut mode")
                    });
            });
        });

        // Pending In/Out hint row
        if self.pending_in.is_some() || self.pending_out.is_some() {
            ui.horizontal(|ui| {
                let in_str = self
                    .pending_in
                    .map(|p| format_timecode_ms(index.pts_to_ms(p)))
                    .unwrap_or_else(|| "—".into());
                let out_str = self
                    .pending_out
                    .map(|p| format_timecode_ms(index.pts_to_ms(p)))
                    .unwrap_or_else(|| "—".into());
                ui.colored_label(
                    palette.warning,
                    format!("Pending range: In {in_str} → Out {out_str} (press M or Enter to add, Esc to clear)"),
                );
            });
        }
    }

    fn render_clip_list(
        &mut self,
        ui: &mut Ui,
        palette: &Palette,
        workspace: &mut Workspace,
        tab_id: Uuid,
        preview: &mut PreviewPane,
    ) {
        let Some(source_path) = self.source_path.clone() else {
            return;
        };
        let marks: Vec<ClipMark> = workspace
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .map(|t| {
                ordered_marks_for_source(t.editor.project(), &source_path)
                    .into_iter()
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        ui.horizontal(|ui| {
            ui.heading(format!("Clips ({})", marks.len()));
        });
        ui.separator();

        if marks.is_empty() {
            ui.weak("No clips marked yet. Press I for In, O for Out, and M to add.");
            return;
        }

        let index_opt = self.index.clone();
        let mut seek_to: Option<i64> = None;
        let mut audition: Option<(i64, i64)> = None;
        let mut delete_id: Option<Uuid> = None;
        let mut commit_rename: Option<(Uuid, String)> = None;
        let mut cancel_rename = false;
        let mut mode_change: Option<(ClipMark, ClipCutMode)> = None;

        egui::ScrollArea::vertical()
            .id_salt("clip-marks-queue")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for (i, mark) in marks.iter().enumerate() {
                    let selected = self.selected_mark == Some(mark.id);
                    let border = if selected {
                        Stroke::new(1.5, palette.accent)
                    } else {
                        Stroke::new(1.0, palette.border)
                    };
                    egui::Frame::new()
                        .fill(if selected {
                            palette.selected_fill()
                        } else {
                            palette.panel
                        })
                        .stroke(border)
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(egui::Margin::symmetric(8, 6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                let is_renaming =
                                    self.renaming.as_ref().is_some_and(|(id, _)| *id == mark.id);
                                if is_renaming {
                                    if let Some((_, draft)) = &mut self.renaming {
                                        let edit = ui.add(
                                            egui::TextEdit::singleline(draft)
                                                .id(egui::Id::new(("clip-rename", mark.id)))
                                                .desired_width(140.0),
                                        );
                                        if self.rename_focus_needed {
                                            edit.request_focus();
                                            self.rename_focus_needed = false;
                                        }
                                        if ui.input(|inp| inp.key_pressed(Key::Escape)) {
                                            edit.surrender_focus();
                                            cancel_rename = true;
                                        } else if ui.input(|inp| inp.key_pressed(Key::Enter))
                                            || edit.lost_focus()
                                        {
                                            edit.surrender_focus();
                                            commit_rename = Some((mark.id, draft.clone()));
                                        }
                                    }
                                } else {
                                    let row_btn = ui.selectable_label(
                                        selected,
                                        format!("{:03} · {}", i + 1, mark.name),
                                    );
                                    if row_btn.clicked() {
                                        self.selected_mark = Some(mark.id);
                                        seek_to = Some(mark.start_tick);
                                    }
                                }

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let del_name = format!("Delete {}", mark.name);
                                        let del = icons::icon_button(
                                            ui,
                                            palette,
                                            icons::DELETE,
                                            &del_name,
                                            "Delete clip (X or Delete)",
                                            None,
                                            true,
                                        );
                                        preview.observe_control(
                                            &format!("clip-delete-{}", i + 1),
                                            &del,
                                            ui,
                                        );
                                        if del.clicked() {
                                            delete_id = Some(mark.id);
                                        }

                                        let ren_name = format!("Rename {}", mark.name);
                                        if icons::icon_button(
                                            ui,
                                            palette,
                                            icons::RENAME,
                                            &ren_name,
                                            "Rename clip (F2 or R)",
                                            None,
                                            true,
                                        )
                                        .clicked()
                                        {
                                            self.selected_mark = Some(mark.id);
                                            self.renaming = Some((mark.id, mark.name.clone()));
                                            self.rename_focus_needed = true;
                                        }

                                        let play_name = format!("Audition {}", mark.name);
                                        if icons::icon_button(
                                            ui,
                                            palette,
                                            icons::PLAY,
                                            &play_name,
                                            "Audition clip (P)",
                                            None,
                                            true,
                                        )
                                        .clicked()
                                        {
                                            self.selected_mark = Some(mark.id);
                                            audition = Some((mark.start_tick, mark.end_tick));
                                        }
                                    },
                                );
                            });

                            ui.horizontal_wrapped(|ui| {
                                if let Some(idx) = &index_opt {
                                    let start_s =
                                        format_timecode_ms(idx.pts_to_ms(mark.start_tick));
                                    let end_s = format_timecode_ms(idx.pts_to_ms(mark.end_tick));
                                    ui.weak(format!("{start_s} → {end_s}"));
                                }
                                let mut mode_val = mark.cut_mode;
                                egui::ComboBox::from_id_salt(("clip-mode", mark.id))
                                    .selected_text(mode_short_label(mode_val))
                                    .width(84.0)
                                    .show_ui(ui, |ui| {
                                        for m in [
                                            ClipCutMode::Auto,
                                            ClipCutMode::StreamCopy,
                                            ClipCutMode::FrameAccurate,
                                        ] {
                                            ui.selectable_value(
                                                &mut mode_val,
                                                m,
                                                mode_short_label(m),
                                            );
                                        }
                                    })
                                    .response
                                    .widget_info(|| {
                                        WidgetInfo::labeled(
                                            WidgetType::ComboBox,
                                            true,
                                            format!("Cut mode for {}", mark.name),
                                        )
                                    });
                                if mode_val != mark.cut_mode {
                                    mode_change = Some((mark.clone(), mode_val));
                                }

                                if let Some(st) = self.export_statuses.get(&mark.id) {
                                    let (glyph, label, color) = match st.status {
                                        ClipExportStatus::Pending => {
                                            (icons::CIRCLE, "Pending", palette.muted)
                                        }
                                        ClipExportStatus::Running => {
                                            (icons::LIGHTNING, "Exporting", palette.accent)
                                        }
                                        ClipExportStatus::Done => (
                                            icons::CHECK,
                                            match st.actual_mode {
                                                Some(ClipCutMode::StreamCopy) => "Copied",
                                                Some(ClipCutMode::FrameAccurate) => "Re-encoded",
                                                _ => "Done",
                                            },
                                            palette.success,
                                        ),
                                        ClipExportStatus::Cancelled => {
                                            (icons::PROHIBIT, "Cancelled", palette.warning)
                                        }
                                        ClipExportStatus::Failed => {
                                            (icons::WARNING, "Failed", palette.error)
                                        }
                                    };
                                    render_status_pill(ui, palette, glyph, label, color);
                                    if let Some(reason) = &st.fallback_reason {
                                        ui.weak(reason);
                                    }
                                    if let Some(delta) = st.snap_delta_ticks
                                        && delta != 0
                                        && let Some(idx) = &index_opt
                                    {
                                        let delta_ms = idx.pts_to_ms(idx.first_pts + delta);
                                        ui.weak(format!("KF snap {delta_ms}ms"));
                                    }
                                    if let Some(msg) = &st.message {
                                        ui.weak(msg);
                                    }
                                }
                            });
                        });
                    ui.add_space(4.0);
                }
            });

        if delete_id.is_some() && commit_rename.as_ref().map(|(id, _)| *id) == delete_id {
            commit_rename = None;
            cancel_rename = true;
        }
        if cancel_rename {
            self.renaming = None;
            self.rename_focus_needed = false;
        } else if let Some((id, new_name)) = commit_rename {
            self.renaming = None;
            self.rename_focus_needed = false;
            let trimmed = new_name.trim().to_string();
            if !trimmed.is_empty()
                && let Some(mut mark) = marks.into_iter().find(|m| m.id == id)
                && mark.name != trimmed
            {
                mark.name = trimmed;
                self.update_mark_field(workspace, tab_id, mark, "Rename clip mark");
            }
        }
        if let Some((mut mark, new_mode)) = mode_change {
            mark.cut_mode = new_mode;
            self.update_mark_field(workspace, tab_id, mark, "Change clip cut mode");
        }
        if let Some(id) = delete_id {
            if self.renaming.as_ref().is_some_and(|(rid, _)| *rid == id) {
                self.renaming = None;
                self.rename_focus_needed = false;
            }
            self.remove_mark(workspace, tab_id, id);
        }
        if let Some((start, end)) = audition {
            self.audition_end_pts = Some(end);
            self.playing = true;
            self.play_anchor = Some((Instant::now(), start));
            self.last_play_dispatch_pts = Some(start);
            self.dispatch_scrub(start, true);
        } else if let Some(pts) = seek_to {
            self.pause_playback();
            self.dispatch_scrub(pts, true);
        }
    }

    /// Render the `egui::Modal` batch export options dialog (focus-trapping + Escape support).
    pub fn show_modals(
        &mut self,
        ctx: &egui::Context,
        palette: &Palette,
        workspace: &Workspace,
        tab_id: Option<Uuid>,
    ) {
        let Some(mut draft) = self.export_modal.clone() else {
            return;
        };
        let mut keep = true;
        let mut start_now = false;
        let modal = egui::Modal::new(egui::Id::new("clip-batch-export-modal")).show(ctx, |ui| {
            ui.set_min_width(420.0);
            ui.heading("Batch Export Clips");
            ui.add_space(6.0);

            let out_label =
                ui.label("Output directory (new folder; existing files are never overwritten)");
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut draft.output_dir)
                        .id(egui::Id::new("clip-export-dir-input"))
                        .desired_width(340.0),
                )
                .labelled_by(out_label.id);
                if icons::icon_button(
                    ui,
                    palette,
                    icons::FOLDER_OPEN,
                    "Browse output directory",
                    "Choose output directory",
                    None,
                    true,
                )
                .clicked()
                {
                    self.pending_pick_export_dir = true;
                }
            });

            ui.add_space(6.0);
            ui.checkbox(
                &mut draft.markers_only,
                "Markers only (skip video extraction, write .kdenlive-markers.json)",
            );
            if draft.markers_only {
                draft.write_kdenlive = false;
                draft.mode_override = None;
            }
            ui.add_enabled(
                !draft.markers_only,
                egui::Checkbox::new(
                    &mut draft.write_kdenlive,
                    "Generate Kdenlive 1.1 project (.kdenlive) and sidecar markers",
                ),
            );

            ui.horizontal(|ui| {
                ui.label("Cut mode override:");
                ui.add_enabled_ui(!draft.markers_only, |ui| {
                    egui::ComboBox::from_id_salt("clip-export-mode-override")
                        .selected_text(match draft.mode_override {
                            None => "Per-clip",
                            Some(m) => mode_short_label(m),
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut draft.mode_override, None, "Per-clip");
                            ui.selectable_value(
                                &mut draft.mode_override,
                                Some(ClipCutMode::Auto),
                                "Auto",
                            );
                            ui.selectable_value(
                                &mut draft.mode_override,
                                Some(ClipCutMode::StreamCopy),
                                "Stream copy",
                            );
                            ui.selectable_value(
                                &mut draft.mode_override,
                                Some(ClipCutMode::FrameAccurate),
                                "Frame-accurate",
                            );
                        })
                        .response
                        .widget_info(|| {
                            WidgetInfo::labeled(
                                WidgetType::ComboBox,
                                !draft.markers_only,
                                "Batch export cut mode override",
                            )
                        });
                });
            });

            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let can_start = !draft.output_dir.trim().is_empty()
                    && tab_id.is_some()
                    && self.export_worker.is_none()
                    && self.retiring_exports.is_empty();
                if ui
                    .add_enabled(can_start, egui::Button::new("Start export"))
                    .clicked()
                {
                    start_now = true;
                    keep = false;
                }
                if ui.button("Cancel").clicked() {
                    keep = false;
                }
            });
        });

        if modal.should_close() {
            keep = false;
        }
        if start_now
            && let Some(tid) = tab_id
            && let Err(err) = self.start_batch_export(workspace, tid, &draft, ctx)
        {
            self.pending_errors
                .push(("Could not start batch export".into(), err, None));
        }
        self.export_modal = if keep { Some(draft) } else { None };
    }
}

fn validate_export_receipt(
    receipt: &ClipBundleReceipt,
    expected_dir: Option<&Path>,
) -> Result<(), String> {
    let expected = expected_dir.ok_or_else(|| "Unexpected export completion".to_string())?;
    let canon_expected = std::fs::canonicalize(expected)
        .map_err(|e| format!("Expected export directory missing: {e}"))?;
    let canon_actual = std::fs::canonicalize(&receipt.output_dir)
        .map_err(|e| format!("Export receipt output directory invalid: {e}"))?;
    if canon_actual != canon_expected {
        return Err(format!(
            "Export worker reported unexpected output directory: {}",
            receipt.output_dir.display()
        ));
    }
    let check_inside = |p: &Path, label: &str| -> Result<(), String> {
        let meta = std::fs::symlink_metadata(p)
            .map_err(|e| format!("Export receipt {label} inaccessible: {e}"))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!("Export receipt {label} is not a regular file"));
        }
        let canon = std::fs::canonicalize(p)
            .map_err(|e| format!("Export receipt {label} canonicalization failed: {e}"))?;
        if !canon.starts_with(&canon_expected) {
            return Err(format!(
                "Export receipt {label} escapes output directory: {}",
                p.display()
            ));
        }
        Ok(())
    };
    if let Some(p) = &receipt.kdenlive_project {
        check_inside(p, ".kdenlive project")?;
    }
    if let Some(p) = &receipt.kdenlive_markers {
        check_inside(p, "markers JSON")?;
    }
    if let Some(p) = &receipt.manifest_path {
        check_inside(p, "manifest JSON")?;
    }
    Ok(())
}

fn render_status_pill(ui: &mut Ui, palette: &Palette, glyph: &str, text: &str, accent: Color32) {
    let frame = egui::Frame::new()
        .fill(palette.widget)
        .stroke(Stroke::new(1.0, accent))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(6, 2));
    let resp = frame
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let (icon_rect, _) = ui.allocate_exact_size(vec2(12., 12.), Sense::hover());
                icons::paint_glyph(ui, icon_rect.center(), glyph, 12.0, accent);
                ui.colored_label(accent, RichText::new(text).small());
            });
        })
        .response;
    let label = text.to_owned();
    resp.widget_info(move || WidgetInfo::labeled(WidgetType::Label, true, label.clone()));
}

fn mode_short_label(mode: ClipCutMode) -> &'static str {
    match mode {
        ClipCutMode::Auto => "Auto",
        ClipCutMode::StreamCopy => "Copy",
        ClipCutMode::FrameAccurate => "Accurate",
    }
}

pub fn format_timecode_ms(ms: i64) -> String {
    let neg = ms < 0;
    let abs = ms.unsigned_abs();
    let millis = abs % 1_000;
    let total_secs = abs / 1_000;
    let secs = total_secs % 60;
    let mins = (total_secs / 60) % 60;
    let hours = total_secs / 3600;
    if neg {
        format!("-{hours:02}:{mins:02}:{secs:02}.{millis:03}")
    } else {
        format!("{hours:02}:{mins:02}:{secs:02}.{millis:03}")
    }
}

pub fn parse_timecode_input(raw: &str, index: &SeekIndex) -> Result<i64, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("Enter HH:MM:SS, seconds, or f<frame>".into());
    }
    if let Some(frame_str) = s.strip_prefix('f').or_else(|| s.strip_prefix('F')) {
        let frame: i64 = frame_str
            .trim()
            .parse()
            .map_err(|_| "Invalid frame number".to_string())?;
        if frame < 0 {
            return Err("Frame number must be non-negative".into());
        }
        let ticks = index
            .first_pts
            .saturating_add(frame.saturating_mul(index.nominal_frame_ticks()));
        return Ok(ticks.clamp(index.first_pts, index.end_pts));
    }
    let parts: Vec<&str> = s.split(':').collect();
    let secs: f64 = match parts.len() {
        1 => parts[0]
            .parse::<f64>()
            .map_err(|_| "Invalid seconds value".to_string())?,
        2 => {
            let m: f64 = parts[0]
                .parse()
                .map_err(|_| "Invalid minutes value".to_string())?;
            let sec: f64 = parts[1]
                .parse()
                .map_err(|_| "Invalid seconds value".to_string())?;
            m * 60.0 + sec
        }
        3 => {
            let h: f64 = parts[0]
                .parse()
                .map_err(|_| "Invalid hours value".to_string())?;
            let m: f64 = parts[1]
                .parse()
                .map_err(|_| "Invalid minutes value".to_string())?;
            let sec: f64 = parts[2]
                .parse()
                .map_err(|_| "Invalid seconds value".to_string())?;
            h * 3600.0 + m * 60.0 + sec
        }
        _ => return Err("Expected HH:MM:SS.mmm, MM:SS, seconds, or f<frame>".into()),
    };
    if !secs.is_finite() || secs < 0.0 {
        return Err("Timestamp must be non-negative".into());
    }
    let ms = (secs * 1_000.0).round() as u64;
    Ok(index.timestamp_to_pts(ms))
}
