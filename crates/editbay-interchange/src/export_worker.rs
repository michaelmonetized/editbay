//! Supervised isolated child process (`--clip-export-worker`) for batch clip extraction
//! and Kdenlive bundle publication so codec/muxer failures cannot affect the GUI process.

use crate::kdenlive::{ClipBundleOptions, ClipBundleReceipt, export_clip_bundle};
use editbay_core::{ClipCutMode, ClipMark};
use editbay_media::{
    Cancellation,
    atomic_fs::PinnedDir,
    clip_extract::ClipExportProgress,
    clip_index::{ClipSource, IndexOptions, open_or_build_seek_index},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread::JoinHandle,
    time::{Duration, Instant},
};

const STDERR_TAIL_BYTES: usize = 64 * 1024;
const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExportWorkerCommand {
    Start {
        source_path: PathBuf,
        stream_index: u32,
        cache_dir: Option<PathBuf>,
        marks: Vec<ClipMark>,
        output_dir: PathBuf,
        project_name: String,
        mode_override: Option<ClipCutMode>,
        jobs: usize,
        write_kdenlive: bool,
        markers_only: bool,
    },
    Cancel,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExportWorkerEvent {
    Progress { progress: ClipExportProgress },
    Completed { receipt: Box<ClipBundleReceipt> },
    Cancelled,
    Error { message: String },
}

fn write_json_line(writer: &mut impl Write, value: &impl Serialize) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(std::io::Error::other)?;
    writer.write_all(&bytes)?;
    writer.write_all(b"\n")?;
    writer.flush()
}

fn read_bounded_line(reader: &mut impl BufRead, out: &mut String) -> std::io::Result<usize> {
    out.clear();
    let mut raw = Vec::new();
    loop {
        let buf = match reader.fill_buf() {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if buf.is_empty() {
            break;
        }
        let newline = buf.iter().position(|&b| b == b'\n');
        let take = newline.map(|i| i + 1).unwrap_or(buf.len());
        if raw.len().saturating_add(take) > MAX_LINE_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "export worker line exceeds budget",
            ));
        }
        raw.extend_from_slice(&buf[..take]);
        reader.consume(take);
        if newline.is_some() {
            break;
        }
    }
    let total = raw.len();
    if total > 0 {
        let decoded = String::from_utf8(raw)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        *out = decoded;
    }
    Ok(total)
}

/// Entrypoint for `--clip-export-worker`.
pub fn serve_export_worker() -> std::result::Result<(), Box<dyn std::error::Error>> {
    editbay_media::apply_export_worker_limits()?;
    let mut stdin = BufReader::new(std::io::stdin());
    let mut line = String::new();
    let n = read_bounded_line(&mut stdin, &mut line)?;
    if n == 0 {
        return Ok(());
    }
    let cmd: ExportWorkerCommand = serde_json::from_str(line.trim())?;
    let ExportWorkerCommand::Start {
        source_path,
        stream_index,
        cache_dir,
        marks,
        output_dir,
        project_name,
        mode_override,
        jobs,
        write_kdenlive,
        markers_only,
    } = cmd
    else {
        return Ok(());
    };

    let cancel = Cancellation::new()?;
    let watcher_cancel = cancel.clone();
    let watcher = std::thread::Builder::new()
        .name("editbay-export-ctrl".into())
        .spawn(move || {
            let mut next = String::new();
            loop {
                match read_bounded_line(&mut stdin, &mut next) {
                    Ok(0) | Err(_) => {
                        watcher_cancel.cancel();
                        break;
                    }
                    Ok(_) => {
                        if let Ok(ExportWorkerCommand::Cancel) = serde_json::from_str(next.trim()) {
                            watcher_cancel.cancel();
                            break;
                        }
                    }
                }
            }
        })?;

    let stdout = Arc::new(Mutex::new(std::io::stdout()));
    let prog_stdout = stdout.clone();
    let prog_cancel = cancel.clone();
    let res = (|| -> crate::kdenlive::KdenliveResult<ClipBundleReceipt> {
        let source = ClipSource::open(&source_path, &cancel)?;
        let loaded = open_or_build_seek_index(
            &source,
            Some(stream_index),
            cache_dir.as_deref(),
            IndexOptions::default(),
            &cancel,
            None,
        )?;
        export_clip_bundle(
            &source,
            &loaded.index,
            &marks,
            &output_dir,
            &ClipBundleOptions {
                project_name,
                mode_override,
                jobs,
                write_kdenlive,
                markers_only,
            },
            &cancel,
            move |progress| {
                if let Ok(mut out) = prog_stdout.lock()
                    && write_json_line(&mut *out, &ExportWorkerEvent::Progress { progress })
                        .is_err()
                {
                    prog_cancel.cancel();
                }
            },
        )
    })();

    if let Ok(mut out) = stdout.lock() {
        match res {
            Ok(receipt) => {
                let _ = write_json_line(
                    &mut *out,
                    &ExportWorkerEvent::Completed {
                        receipt: Box::new(receipt),
                    },
                );
            }
            Err(crate::kdenlive::KdenliveError::Media(editbay_media::Error::Cancelled)) => {
                let _ = write_json_line(&mut *out, &ExportWorkerEvent::Cancelled);
            }
            Err(err) => {
                if cancel.is_cancelled() {
                    let _ = write_json_line(&mut *out, &ExportWorkerEvent::Cancelled);
                } else {
                    let _ = write_json_line(
                        &mut *out,
                        &ExportWorkerEvent::Error {
                            message: err.to_string(),
                        },
                    );
                }
            }
        }
    }
    let _ = watcher;
    Ok(())
}

/// Supervised client for `--clip-export-worker`.
pub struct ClipExportWorker {
    child: Option<Child>,
    cmd_tx: Option<mpsc::SyncSender<ExportWorkerCommand>>,
    events_rx: Option<mpsc::Receiver<std::result::Result<ExportWorkerEvent, String>>>,
    stderr_tail: Arc<Mutex<VecDeque<u8>>>,
    exit_status: Option<ExitStatus>,
    writer_thread: Option<JoinHandle<()>>,
    reader_thread: Option<JoinHandle<()>>,
    reap_thread: Option<JoinHandle<()>>,
    cancelled_at: Option<Instant>,
    killed: bool,
    output_dir: PathBuf,
}

impl ClipExportWorker {
    pub fn spawn(
        executable: &Path,
        start: ExportWorkerCommand,
        wake: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> std::io::Result<Self> {
        let output_dir = match &start {
            ExportWorkerCommand::Start { output_dir, .. } => output_dir.clone(),
            ExportWorkerCommand::Cancel => PathBuf::new(),
        };
        let mut child = Command::new(executable)
            .arg("--clip-export-worker")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let cleanup_child = |c: &mut Child| {
            let _ = c.kill();
            let _ = c.wait();
        };

        let Some(stdin) = child.stdin.take() else {
            cleanup_child(&mut child);
            return Err(std::io::Error::other("export worker missing stdin"));
        };
        let Some(stdout) = child.stdout.take() else {
            cleanup_child(&mut child);
            return Err(std::io::Error::other("export worker missing stdout"));
        };
        let Some(mut stderr) = child.stderr.take() else {
            cleanup_child(&mut child);
            return Err(std::io::Error::other("export worker missing stderr"));
        };

        let stderr_tail = Arc::new(Mutex::new(VecDeque::new()));
        let tail_clone = stderr_tail.clone();
        let stderr_thread = match std::thread::Builder::new()
            .name("editbay-clipexp-stderr".into())
            .spawn(move || {
                let mut buf = [0u8; 2048];
                while let Ok(n) = stderr.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    if let Ok(mut tail) = tail_clone.lock() {
                        tail.extend(&buf[..n]);
                        while tail.len() > STDERR_TAIL_BYTES {
                            tail.pop_front();
                        }
                    }
                }
            }) {
            Ok(h) => h,
            Err(err) => {
                cleanup_child(&mut child);
                return Err(err);
            }
        };

        let (cmd_tx, cmd_rx) = mpsc::sync_channel::<ExportWorkerCommand>(4);
        let _ = cmd_tx.try_send(start);
        let writer_thread = match std::thread::Builder::new()
            .name("editbay-clipexp-stdin".into())
            .spawn(move || {
                let mut stdin = stdin;
                for cmd in cmd_rx {
                    let is_cancel = matches!(cmd, ExportWorkerCommand::Cancel);
                    if write_json_line(&mut stdin, &cmd).is_err() || is_cancel {
                        break;
                    }
                }
            }) {
            Ok(h) => h,
            Err(err) => {
                drop(cmd_tx);
                cleanup_child(&mut child);
                let _ = stderr_thread.join();
                return Err(err);
            }
        };

        let (events_tx, events_rx) = mpsc::sync_channel(64);
        let reader_thread = match std::thread::Builder::new()
            .name("editbay-clipexp-stdout".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                let mut line = String::new();
                loop {
                    match read_bounded_line(&mut reader, &mut line) {
                        Ok(0) => break,
                        Ok(_) => match serde_json::from_str::<ExportWorkerEvent>(line.trim()) {
                            Ok(ev) => {
                                if events_tx.send(Ok(ev)).is_err() {
                                    break;
                                }
                                if let Some(w) = &wake {
                                    w();
                                }
                            }
                            Err(err) => {
                                let _ = events_tx
                                    .send(Err(format!("invalid export worker JSON: {err}")));
                                if let Some(w) = &wake {
                                    w();
                                }
                                break;
                            }
                        },
                        Err(err) => {
                            let _ = events_tx.send(Err(err.to_string()));
                            if let Some(w) = &wake {
                                w();
                            }
                            break;
                        }
                    }
                }
                // Wait for stderr drain before dropping events_tx so stderr_summary() is complete
                // when callers observe Disconnected.
                let _ = stderr_thread.join();
                drop(events_tx);
                if let Some(w) = &wake {
                    w();
                }
            }) {
            Ok(h) => h,
            Err(err) => {
                drop(cmd_tx);
                drop(events_rx);
                cleanup_child(&mut child);
                let _ = writer_thread.join();
                return Err(err);
            }
        };

        Ok(Self {
            child: Some(child),
            cmd_tx: Some(cmd_tx),
            events_rx: Some(events_rx),
            stderr_tail,
            exit_status: None,
            writer_thread: Some(writer_thread),
            reader_thread: Some(reader_thread),
            reap_thread: None,
            cancelled_at: None,
            killed: false,
            output_dir,
        })
    }

    pub fn try_recv(
        &self,
    ) -> std::result::Result<std::result::Result<ExportWorkerEvent, String>, mpsc::TryRecvError>
    {
        match self.events_rx.as_ref() {
            Some(rx) => rx.try_recv(),
            None => Err(mpsc::TryRecvError::Disconnected),
        }
    }

    pub fn stderr_summary(&self) -> String {
        self.stderr_tail
            .lock()
            .ok()
            .map(|b| {
                String::from_utf8_lossy(&b.iter().copied().collect::<Vec<_>>())
                    .trim()
                    .to_owned()
            })
            .unwrap_or_default()
    }

    pub fn exit_status(&mut self) -> Option<ExitStatus> {
        if self.exit_status.is_none()
            && let Some(child) = self.child.as_mut()
            && let Ok(Some(status)) = child.try_wait()
        {
            self.exit_status = Some(status);
            self.child = None;
            self.cmd_tx = None;
            if !status.success() {
                self.spawn_sweep_only();
            }
        }
        self.exit_status
    }

    pub fn request_cancel(&mut self) {
        if self.cancelled_at.is_none() {
            if let Some(tx) = self.cmd_tx.take() {
                let _ = tx.try_send(ExportWorkerCommand::Cancel);
            }
            self.cancelled_at = Some(Instant::now());
        }
    }

    /// Drop unread events receiver and initiate cooperative cancellation + 2s kill deadline.
    pub fn retire(&mut self) {
        self.events_rx = None;
        self.request_cancel();
    }

    /// Check the 2-second cancellation deadline for an active UI export; returns true if
    /// escalated to SIGKILL + temp sweep.
    pub fn poll_cancel_escalation(&mut self) -> bool {
        if !self.killed
            && self.child.is_some()
            && self
                .cancelled_at
                .is_some_and(|at| at.elapsed() >= Duration::from_secs(2))
        {
            self.kill_and_sweep();
            return true;
        }
        false
    }

    pub fn poll_retired(&mut self) -> bool {
        self.events_rx = None;
        if self.child.is_some() && self.cancelled_at.is_none() {
            self.request_cancel();
        }
        if let Some(child) = self.child.as_mut() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    self.exit_status = Some(status);
                    self.child = None;
                    self.cmd_tx = None;
                    if !status.success() {
                        self.spawn_sweep_only();
                    }
                }
                Ok(None) => {
                    if !self.killed
                        && self
                            .cancelled_at
                            .is_some_and(|at| at.elapsed() >= Duration::from_secs(2))
                    {
                        self.kill_and_sweep();
                    }
                    return false;
                }
                Err(_) => self.kill_and_sweep(),
            }
        } else {
            self.cmd_tx = None;
        }
        let w = self
            .writer_thread
            .as_ref()
            .is_none_or(JoinHandle::is_finished);
        let r = self
            .reader_thread
            .as_ref()
            .is_none_or(JoinHandle::is_finished);
        let reap = self
            .reap_thread
            .as_ref()
            .is_none_or(JoinHandle::is_finished);
        if w && let Some(h) = self.writer_thread.take() {
            let _ = h.join();
        }
        if r && let Some(h) = self.reader_thread.take() {
            let _ = h.join();
        }
        if reap && let Some(h) = self.reap_thread.take() {
            let _ = h.join();
        }
        self.child.is_none() && w && r && reap
    }

    fn spawn_sweep_only(&mut self) {
        if self.reap_thread.is_some() || self.output_dir.as_os_str().is_empty() {
            return;
        }
        let out_dir = self.output_dir.clone();
        match std::thread::Builder::new()
            .name("editbay-clipexp-sweep".into())
            .spawn(move || {
                sweep_stage_temps(&out_dir);
                sweep_stage_temps(&out_dir.join("clips"));
            }) {
            Ok(h) => self.reap_thread = Some(h),
            Err(_) => {
                sweep_stage_temps(&self.output_dir);
                sweep_stage_temps(&self.output_dir.join("clips"));
            }
        }
    }

    fn kill_and_sweep(&mut self) {
        self.events_rx = None;
        self.cmd_tx = None;
        self.killed = true;
        let out_dir = self.output_dir.clone();
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let slot = Arc::new(Mutex::new(Some(child)));
            let slot_bg = slot.clone();
            match std::thread::Builder::new()
                .name("editbay-clipexp-reap".into())
                .spawn(move || {
                    if let Ok(mut guard) = slot_bg.lock()
                        && let Some(mut c) = guard.take()
                    {
                        let _ = c.wait();
                    }
                    sweep_stage_temps(&out_dir);
                    sweep_stage_temps(&out_dir.join("clips"));
                }) {
                Ok(h) => self.reap_thread = Some(h),
                Err(_) => {
                    if let Ok(mut guard) = slot.lock()
                        && let Some(mut c) = guard.take()
                    {
                        let _ = c.wait();
                    }
                    sweep_stage_temps(&self.output_dir);
                    sweep_stage_temps(&self.output_dir.join("clips"));
                }
            }
        }
    }
}

fn sweep_stage_temps(dir: &Path) {
    let Ok(pinned) = PinnedDir::open_existing(dir) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(pinned.path()) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if name_str.starts_with(".editbay-stage-") && name_str.ends_with(".tmp") {
            let _ = pinned.unlink_entry(name_str);
        }
    }
}

impl Drop for ClipExportWorker {
    fn drop(&mut self) {
        self.retire();
        self.kill_and_sweep();
    }
}
