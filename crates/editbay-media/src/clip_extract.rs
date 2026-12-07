use crate::{
    Cancellation, Error, Result,
    atomic_fs::PinnedDir,
    clip_index::{ClipSource, SeekIndex},
    ffi::{ExtractAccurateParams, ExtractCopyParams, NativeClipExtractor},
};
use editbay_core::{ClipCutMode, FrameRate, TimeBase};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashSet, VecDeque},
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::Instant,
};
use uuid::Uuid;

/// Maximum allowed concurrent clip export workers.
pub const MAX_EXPORT_JOBS: usize = 16;

/// One clip scheduled for batch extraction.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ClipExportItem {
    pub mark_id: Uuid,
    pub index: usize,
    pub name: String,
    pub output_filename: String,
    pub start_tick: i64,
    pub end_tick: i64,
    pub requested_mode: ClipCutMode,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub color: u8,
}

/// Batch extraction plan over a single indexed recording.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ClipExportPlan {
    pub items: Vec<ClipExportItem>,
    /// `0` selects automatic parallelism based on available cores and cut modes.
    #[serde(default)]
    pub jobs: usize,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ClipExportStatus {
    Pending,
    Running,
    Done,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClipExportProgress {
    pub completed: usize,
    pub total: usize,
    pub item_index: usize,
    pub mark_id: Uuid,
    pub output_filename: String,
    pub status: ClipExportStatus,
    pub actual_mode: Option<ClipCutMode>,
    pub fallback_reason: Option<String>,
    pub message: Option<String>,
}

/// Verified per-clip export receipt produced from the actual written MP4 file.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ClipExportItemReceipt {
    pub mark_id: Uuid,
    pub index: usize,
    pub name: String,
    pub output_filename: String,
    pub relative_path: String,
    pub requested_mode: ClipCutMode,
    pub actual_mode: ClipCutMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_adjustment: Option<String>,
    pub requested_start_tick: i64,
    pub requested_end_tick: i64,
    pub actual_start_tick: i64,
    pub actual_end_tick: i64,
    pub keyframe_snap_delta_ticks: i64,
    pub out_duration_ticks: i64,
    pub out_time_base: TimeBase,
    pub out_frame_rate: FrameRate,
    pub video_frames: u64,
    pub audio_packets: u64,
    pub src_width: u32,
    pub src_height: u32,
    pub out_width: u32,
    pub out_height: u32,
    pub has_audio: bool,
    pub file_bytes: u64,
    pub sha256: String,
    pub elapsed_ms: f64,
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub color: u8,
    #[serde(skip)]
    pub published_dev_ino: Option<(u64, u64)>,
}

/// Verified receipt for an entire clip extraction batch.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ClipBatchReceipt {
    pub source_path: PathBuf,
    pub source_sha256_partial: String,
    pub source_file_bytes: u64,
    pub stream_index: u32,
    pub source_time_base: TimeBase,
    pub source_frame_rate: FrameRate,
    pub source_first_pts: i64,
    pub jobs_used: usize,
    pub total_elapsed_ms: f64,
    pub copy_count: usize,
    pub reencode_count: usize,
    pub items: Vec<ClipExportItemReceipt>,
}

/// Lock-free cancel-vs-publish barrier so no worker can publish a clip after cancel begins.
struct CancelPublishBarrier {
    state: AtomicUsize,
}

const CANCEL_BIT: usize = 1usize << (usize::BITS - 1);

struct PublishGuard<'a> {
    barrier: &'a CancelPublishBarrier,
}

impl Drop for PublishGuard<'_> {
    fn drop(&mut self) {
        self.barrier.state.fetch_sub(1, Ordering::AcqRel);
    }
}

impl CancelPublishBarrier {
    fn new() -> Self {
        Self {
            state: AtomicUsize::new(0),
        }
    }

    fn request_cancel(&self) {
        self.state.fetch_or(CANCEL_BIT, Ordering::AcqRel);
    }

    fn is_cancelled(&self) -> bool {
        (self.state.load(Ordering::Acquire) & CANCEL_BIT) != 0
    }

    fn try_begin_publish(&self, cancel: &Cancellation) -> Option<PublishGuard<'_>> {
        if cancel.is_cancelled() {
            self.request_cancel();
            return None;
        }
        loop {
            let cur = self.state.load(Ordering::Acquire);
            if (cur & CANCEL_BIT) != 0 {
                return None;
            }
            let next = cur.checked_add(1)?;
            if (next & CANCEL_BIT) != 0 {
                return None;
            }
            if self
                .state
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                if cancel.is_cancelled() {
                    self.request_cancel();
                    self.state.fetch_sub(1, Ordering::AcqRel);
                    return None;
                }
                return Some(PublishGuard { barrier: self });
            }
        }
    }

    fn wait_for_active_publishers(&self) {
        while (self.state.load(Ordering::Acquire) & !CANCEL_BIT) != 0 {
            std::thread::yield_now();
        }
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn validate_output_filename(name: &str) -> Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.len() > 255
    {
        return Err(Error::Invalid(format!(
            "invalid clip output filename: {name:?}"
        )));
    }
    Ok(())
}

fn choose_jobs(plan: &ClipExportPlan) -> usize {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2);
    let requested = if plan.jobs > 0 {
        plan.jobs.clamp(1, MAX_EXPORT_JOBS)
    } else {
        let all_copy = plan
            .items
            .iter()
            .all(|i| i.requested_mode == ClipCutMode::StreamCopy);
        if all_copy {
            cores.clamp(1, 4)
        } else {
            (cores / 2).clamp(1, 4)
        }
    };
    requested.min(plan.items.len().max(1))
}

fn hash_staged_file(file: &mut std::fs::File) -> Result<(u64, String)> {
    file.sync_all().map_err(map_io_err)?;
    file.seek(SeekFrom::Start(0)).map_err(map_io_err)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf).map_err(map_io_err)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total
            .checked_add(n as u64)
            .ok_or_else(|| Error::Invalid("output clip size overflow".into()))?;
    }
    Ok((total, hex_encode(&hasher.finalize())))
}

fn map_io_err(err: std::io::Error) -> Error {
    match err.raw_os_error() {
        Some(libc::ENOSPC) | Some(libc::EDQUOT) => Error::DiskFull(err.to_string()),
        _ => Error::Io(err),
    }
}

fn resolve_item_mode(
    item: &ClipExportItem,
    index: &SeekIndex,
    can_copy: &std::result::Result<(), String>,
) -> Result<(ClipCutMode, i64, i64, Option<String>)> {
    if index.pts.is_empty() {
        return Err(Error::Invalid("seek index has no keyframes".into()));
    }
    let (nearest_idx, nearest_kf) = index
        .nearest_keyframe_at_or_before(item.start_tick)
        .unwrap_or((0, index.pts[0]));
    let nearest_kf_dts = index.keyframe_dts(nearest_idx);

    match item.requested_mode {
        ClipCutMode::FrameAccurate => {
            Ok((ClipCutMode::FrameAccurate, nearest_kf, nearest_kf_dts, None))
        }
        ClipCutMode::StreamCopy => {
            if let Err(reason) = can_copy {
                return Err(Error::StreamCopyUnsupported(reason.clone()));
            }
            Ok((ClipCutMode::StreamCopy, nearest_kf, nearest_kf_dts, None))
        }
        ClipCutMode::Auto => {
            if let Err(reason) = can_copy {
                return Ok((
                    ClipCutMode::FrameAccurate,
                    nearest_kf,
                    nearest_kf_dts,
                    Some(format!("re-encoded: {reason}")),
                ));
            }
            match index.pts.binary_search(&item.start_tick) {
                Ok(kf_idx) if index.open_gop.get(kf_idx).copied().unwrap_or(1) == 0 => Ok((
                    ClipCutMode::StreamCopy,
                    item.start_tick,
                    index.keyframe_dts(kf_idx),
                    None,
                )),
                Ok(_) => Ok((
                    ClipCutMode::FrameAccurate,
                    nearest_kf,
                    nearest_kf_dts,
                    Some("keyframe is open-GOP; re-encoded for clean start".into()),
                )),
                Err(_) => Ok((
                    ClipCutMode::FrameAccurate,
                    nearest_kf,
                    nearest_kf_dts,
                    Some("in-point is not on a keyframe; re-encoded for frame accuracy".into()),
                )),
            }
        }
    }
}

fn open_worker_extractor(
    source: &ClipSource,
    index: &SeekIndex,
    cancel: &Cancellation,
) -> Result<NativeClipExtractor> {
    let mut ex = NativeClipExtractor::open(
        source.file(),
        source.path(),
        index.stream_index,
        index.audio_stream_index,
        cancel.clone(),
    )?;
    ex.seed_keyframes(&index.pts, &index.dts, &index.pos)?;
    Ok(ex)
}

/// Extract all clips in `plan` into the pinned `clips_dir` without overwriting any existing file.
///
/// `relative_prefix` is prepended to each receipt's `relative_path` (for example `"clips"` ->
/// `"clips/001_intro.mp4"`, or `""` -> `"001_intro.mp4"`).
pub fn run_clip_batch<F>(
    source: &ClipSource,
    index: &SeekIndex,
    clips_dir: &PinnedDir,
    relative_prefix: &str,
    plan: &ClipExportPlan,
    cancel: &Cancellation,
    mut on_progress: F,
) -> Result<ClipBatchReceipt>
where
    F: FnMut(ClipExportProgress) + Send,
{
    let batch_start = Instant::now();
    if plan.items.is_empty() {
        return Err(Error::Invalid("clip export plan has no items".into()));
    }
    source.check_current(cancel)?;

    // Preflight filenames, duplicates, intervals, existing entries, and source-alias protection.
    let mut seen_names = HashSet::with_capacity(plan.items.len());
    for item in &plan.items {
        validate_output_filename(&item.output_filename)?;
        if !seen_names.insert(item.output_filename.as_str()) {
            return Err(Error::Invalid(format!(
                "duplicate output filename in batch: {}",
                item.output_filename
            )));
        }
        if item.end_tick <= item.start_tick {
            return Err(Error::Invalid(format!(
                "clip '{}' has non-positive duration",
                item.name
            )));
        }
        if let Some((dev, ino)) = clips_dir.entry_inode(&item.output_filename)? {
            let src_stamp = source.stamp();
            if dev == src_stamp.device && ino == src_stamp.inode {
                return Err(Error::Invalid(
                    "refusing to write clip over its own source recording".into(),
                ));
            }
            return Err(Error::Exists(clips_dir.path().join(&item.output_filename)));
        }
    }

    let jobs = choose_jobs(plan);
    let total = plan.items.len();

    let queue = Mutex::new(
        plan.items
            .iter()
            .enumerate()
            .map(|(slot, item)| (slot, item.clone()))
            .collect::<VecDeque<_>>(),
    );
    let results: Mutex<Vec<Option<ClipExportItemReceipt>>> = Mutex::new(vec![None; total]);
    let published: Mutex<Vec<(String, (u64, u64))>> = Mutex::new(Vec::with_capacity(total));
    let completed = AtomicUsize::new(0);
    let first_error: Mutex<Option<Error>> = Mutex::new(None);
    let progress_cb = Mutex::new(&mut on_progress);
    let barrier = CancelPublishBarrier::new();

    struct PanicBarrierGuard<'a>(&'a CancelPublishBarrier);
    impl Drop for PanicBarrierGuard<'_> {
        fn drop(&mut self) {
            if std::thread::panicking() {
                self.0.request_cancel();
            }
        }
    }

    let fps_num = i32::try_from(index.frame_rate.numerator)
        .map_err(|_| Error::Invalid("frame rate numerator overflow".into()))?;
    let fps_den = i32::try_from(index.frame_rate.denominator)
        .map_err(|_| Error::Invalid("frame rate denominator overflow".into()))?;
    let nominal_ticks = index.nominal_frame_ticks();

    std::thread::scope(|scope| {
        for worker_idx in 0..jobs {
            let queue = &queue;
            let results = &results;
            let published = &published;
            let completed = &completed;
            let first_error = &first_error;
            let progress_cb = &progress_cb;
            let barrier = &barrier;

            let _ = worker_idx;
            scope.spawn(move || {
                let _panic_guard = PanicBarrierGuard(barrier);
                let mut extractor: Option<NativeClipExtractor> = None;
                let mut can_copy_cache: Option<std::result::Result<(), String>> = None;

                loop {
                    if cancel.is_cancelled() || barrier.is_cancelled() {
                        break;
                    }
                    let next_item = {
                        let Ok(mut q) = queue.lock() else { break };
                        q.pop_front()
                    };
                    let Some((slot, item)) = next_item else {
                        break;
                    };

                    if let Ok(mut cb) = progress_cb.lock() {
                        cb(ClipExportProgress {
                            completed: completed.load(Ordering::Acquire),
                            total,
                            item_index: item.index,
                            mark_id: item.mark_id,
                            output_filename: item.output_filename.clone(),
                            status: ClipExportStatus::Running,
                            actual_mode: None,
                            fallback_reason: None,
                            message: None,
                        });
                    }

                    let item_start = Instant::now();
                    let outcome: Result<ClipExportItemReceipt> = (|| {
                        source.check_current(cancel)?;

                        if extractor.as_ref().is_none_or(|e| e.is_broken()) {
                            let ex = open_worker_extractor(source, index, cancel)?;
                            can_copy_cache = Some(ex.can_copy());
                            extractor = Some(ex);
                        }
                        let can_copy = can_copy_cache
                            .as_ref()
                            .expect("can_copy_cache populated with extractor");
                        let (actual_mode, target_kf_pts, target_kf_dts, mut fallback_reason) =
                            resolve_item_mode(&item, index, can_copy)?;

                        let mut staged = clips_dir.stage_file()?;
                        let progress_pkts = AtomicU64::new(0);
                        let raw = match actual_mode {
                            ClipCutMode::StreamCopy => {
                                let copy_res = {
                                    let ex = extractor.as_mut().expect("extractor initialized");
                                    ex.extract_copy(
                                        staged.file(),
                                        &ExtractCopyParams {
                                            target_kf_pts,
                                            target_kf_dts,
                                            end_tick: item.end_tick,
                                            nominal_frame_ticks: nominal_ticks,
                                            fps_num,
                                            fps_den,
                                            progress: Some(&progress_pkts),
                                        },
                                    )
                                };
                                match copy_res {
                                    Ok(raw) => raw,
                                    Err(
                                        err @ (Error::StreamCopyUnsupported(_) | Error::Codec(_)),
                                    ) if item.requested_mode == ClipCutMode::Auto
                                        && !cancel.is_cancelled() =>
                                    {
                                        // Runtime fallback to frame-accurate re-encode on fresh staged file.
                                        drop(staged);
                                        if extractor.as_ref().is_none_or(|e| e.is_broken()) {
                                            let ex = open_worker_extractor(source, index, cancel)?;
                                            can_copy_cache = Some(ex.can_copy());
                                            extractor = Some(ex);
                                        }
                                        staged = clips_dir.stage_file()?;
                                        fallback_reason =
                                            Some(format!("stream copy failed ({err}); re-encoded"));
                                        let ex = extractor.as_mut().expect("extractor initialized");
                                        ex.extract_accurate(
                                            staged.file(),
                                            &ExtractAccurateParams {
                                                start_tick: item.start_tick,
                                                end_tick: item.end_tick,
                                                target_kf_pts,
                                                first_pts: index.first_pts,
                                                nominal_frame_ticks: nominal_ticks,
                                                fps_num,
                                                fps_den,
                                                progress: Some(&progress_pkts),
                                            },
                                        )?
                                    }
                                    Err(err) => return Err(err),
                                }
                            }
                            ClipCutMode::FrameAccurate | ClipCutMode::Auto => {
                                let ex = extractor.as_mut().expect("extractor initialized");
                                ex.extract_accurate(
                                    staged.file(),
                                    &ExtractAccurateParams {
                                        start_tick: item.start_tick,
                                        end_tick: item.end_tick,
                                        target_kf_pts,
                                        first_pts: index.first_pts,
                                        nominal_frame_ticks: nominal_ticks,
                                        fps_num,
                                        fps_den,
                                        progress: Some(&progress_pkts),
                                    },
                                )?
                            }
                        };

                        // Validate output metadata BEFORE publishing to disk.
                        let out_tb = TimeBase {
                            numerator: u32::try_from(raw.out_tb_num)
                                .map_err(|_| Error::Invalid("invalid output time base".into()))?,
                            denominator: u32::try_from(raw.out_tb_den)
                                .map_err(|_| Error::Invalid("invalid output time base".into()))?,
                        };
                        out_tb.validate().map_err(Error::Document)?;
                        let out_fps = FrameRate::new(
                            u32::try_from(raw.out_fps_num)
                                .map_err(|_| Error::Invalid("invalid output fps".into()))?,
                            u32::try_from(raw.out_fps_den)
                                .map_err(|_| Error::Invalid("invalid output fps".into()))?,
                        )
                        .map_err(Error::Document)?;

                        source.check_current(cancel)?;
                        let (file_bytes, sha256) = hash_staged_file(staged.file_mut())?;

                        // Acquire lock-free cancel-vs-publish barrier right before publishing.
                        let Some(_publish_guard) = barrier.try_begin_publish(cancel) else {
                            return Err(Error::Cancelled);
                        };
                        let dev_ino =
                            clips_dir.publish_no_overwrite(staged, &item.output_filename)?;
                        if let Ok(mut pub_list) = published.lock() {
                            pub_list.push((item.output_filename.clone(), dev_ino));
                        }
                        drop(_publish_guard);

                        let expected_adjustment = if raw.padded_odd_dim != 0 {
                            Some(format!(
                                "padded odd dimension {}x{} -> {}x{} with YUV black",
                                raw.src_width, raw.src_height, raw.out_width, raw.out_height
                            ))
                        } else {
                            None
                        };

                        let relative_path = if relative_prefix.is_empty() {
                            item.output_filename.clone()
                        } else {
                            format!(
                                "{}/{}",
                                relative_prefix.trim_end_matches('/'),
                                item.output_filename
                            )
                        };

                        let resolved_mode = if raw.actual_mode == 0 {
                            ClipCutMode::StreamCopy
                        } else {
                            ClipCutMode::FrameAccurate
                        };

                        Ok(ClipExportItemReceipt {
                            mark_id: item.mark_id,
                            index: item.index,
                            name: item.name.clone(),
                            output_filename: item.output_filename.clone(),
                            relative_path,
                            requested_mode: item.requested_mode,
                            actual_mode: resolved_mode,
                            fallback_reason,
                            expected_adjustment,
                            requested_start_tick: item.start_tick,
                            requested_end_tick: item.end_tick,
                            actual_start_tick: raw.actual_start_tick,
                            actual_end_tick: raw.actual_end_tick,
                            keyframe_snap_delta_ticks: raw
                                .actual_start_tick
                                .saturating_sub(item.start_tick),
                            out_duration_ticks: raw.out_duration_ticks,
                            out_time_base: out_tb,
                            out_frame_rate: out_fps,
                            video_frames: raw.video_frames,
                            audio_packets: raw.audio_packets,
                            src_width: raw.src_width,
                            src_height: raw.src_height,
                            out_width: raw.out_width,
                            out_height: raw.out_height,
                            has_audio: raw.has_audio != 0,
                            file_bytes,
                            sha256,
                            elapsed_ms: item_start.elapsed().as_secs_f64() * 1000.0,
                            notes: item.notes.clone(),
                            color: item.color,
                            published_dev_ino: Some(dev_ino),
                        })
                    })();

                    match outcome {
                        Ok(receipt) => {
                            let progress = ClipExportProgress {
                                completed: completed.fetch_add(1, Ordering::AcqRel) + 1,
                                total,
                                item_index: receipt.index,
                                mark_id: receipt.mark_id,
                                output_filename: receipt.output_filename.clone(),
                                status: ClipExportStatus::Done,
                                actual_mode: Some(receipt.actual_mode),
                                fallback_reason: receipt.fallback_reason.clone(),
                                message: receipt.expected_adjustment.clone(),
                            };
                            if let Ok(mut r) = results.lock() {
                                r[slot] = Some(receipt);
                            }
                            if let Ok(mut cb) = progress_cb.lock() {
                                cb(progress);
                            }
                        }
                        Err(err) => {
                            let is_external_cancel = cancel.is_cancelled();
                            let is_cancel = matches!(err, Error::Cancelled) || is_external_cancel;
                            let err_msg = err.to_string();
                            // Record first real error BEFORE signalling barrier so sibling
                            // barrier-aborted workers cannot mask a real failure as Cancelled.
                            if let Ok(mut fe) = first_error.lock() {
                                if !is_cancel {
                                    if fe.is_none() || matches!(fe.as_ref(), Some(Error::Cancelled))
                                    {
                                        *fe = Some(err);
                                    }
                                } else if fe.is_none() && is_external_cancel {
                                    *fe = Some(Error::Cancelled);
                                }
                            }
                            barrier.request_cancel();
                            if let Ok(mut cb) = progress_cb.lock() {
                                cb(ClipExportProgress {
                                    completed: completed.load(Ordering::Acquire),
                                    total,
                                    item_index: item.index,
                                    mark_id: item.mark_id,
                                    output_filename: item.output_filename.clone(),
                                    status: if is_cancel {
                                        ClipExportStatus::Cancelled
                                    } else {
                                        ClipExportStatus::Failed
                                    },
                                    actual_mode: None,
                                    fallback_reason: None,
                                    message: Some(err_msg),
                                });
                            }
                            break;
                        }
                    }
                }
            });
        }
    });

    barrier.wait_for_active_publishers();

    let rollback_published = || {
        if let Ok(pub_list) = published.lock() {
            for (name, (dev, ino)) in pub_list.iter().rev() {
                let _ = clips_dir.unlink_if_same_inode(name, *dev, *ino);
            }
            let _ = clips_dir.sync();
        }
    };

    if let Ok(mut fe) = first_error.lock()
        && let Some(err) = fe.take()
    {
        rollback_published();
        return Err(err);
    }
    if cancel.is_cancelled() || barrier.is_cancelled() {
        rollback_published();
        return Err(Error::Cancelled);
    }

    if let Err(err) = clips_dir.sync() {
        rollback_published();
        return Err(err);
    }

    let mut receipts = Vec::with_capacity(total);
    let mut copy_count = 0usize;
    let mut reencode_count = 0usize;
    let mut guard = match results.into_inner() {
        Ok(g) => g,
        Err(_) => {
            rollback_published();
            return Err(Error::Invalid("batch result lock poisoned".into()));
        }
    };
    for slot in guard.drain(..) {
        let Some(receipt) = slot else {
            rollback_published();
            return Err(Error::Invalid("missing batch export receipt".into()));
        };
        if receipt.actual_mode == ClipCutMode::StreamCopy {
            copy_count += 1;
        } else {
            reencode_count += 1;
        }
        receipts.push(receipt);
    }

    Ok(ClipBatchReceipt {
        source_path: source.path().to_path_buf(),
        source_sha256_partial: hex_encode(source.partial_hash()),
        source_file_bytes: source.stamp().bytes,
        stream_index: index.stream_index,
        source_time_base: index.time_base,
        source_frame_rate: index.frame_rate,
        source_first_pts: index.first_pts,
        jobs_used: jobs,
        total_elapsed_ms: batch_start.elapsed().as_secs_f64() * 1000.0,
        copy_count,
        reencode_count,
        items: receipts,
    })
}

/// Probe whether `source` + `index` is eligible for MP4 stream copy without writing any file.
pub fn probe_stream_copy_support(
    source: &ClipSource,
    index: &SeekIndex,
    cancel: &Cancellation,
) -> Result<std::result::Result<(), String>> {
    let ex = open_worker_extractor(source, index, cancel)?;
    Ok(ex.can_copy())
}
