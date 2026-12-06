//! Isolated `--clip-worker` child process for crash-safe multi-hour indexing and
//! low-latency scrubbing with a 2-thread control/decode split and binary RGBA IPC.

use crate::{
    Cancellation, Error, Result,
    clip_index::{ClipScrubber, ClipSource, IndexOptions, SeekIndex, open_or_build_seek_index},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::VecDeque,
    io::{BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

const MAX_HEADER_BYTES: usize = 8 * 1024 * 1024;
const MAX_PIXEL_BYTES: usize = 16 * 1024 * 1024;
const STDERR_TAIL_BYTES: usize = 8192;

const TAG_EVENT_JSON: u8 = 1;
const TAG_FRAME_RGBA: u8 = 2;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkerCommand {
    Open {
        path: PathBuf,
        stream: Option<u32>,
        cache_dir: Option<PathBuf>,
        max_width: u32,
        max_height: u32,
    },
    Scrub {
        serial: u64,
        target_pts: i64,
        exact: bool,
    },
    Step {
        serial: u64,
        forward: bool,
        current_pts: i64,
    },
    Cancel,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkerEventHeader {
    IndexProgress {
        packets: u64,
    },
    Opened {
        index: Box<SeekIndex>,
        preview_width: u32,
        preview_height: u32,
        cache_hit: bool,
        cache_warning: Option<String>,
        elapsed_ms: f64,
    },
    Frame {
        serial: u64,
        width: u32,
        height: u32,
        pts: i64,
        ms: i64,
        keyframe_aligned: bool,
        lru_hit: bool,
    },
    Error {
        serial: Option<u64>,
        message: String,
        cancelled: bool,
    },
}

#[derive(Debug, Clone)]
pub enum WorkerEvent {
    IndexProgress {
        packets: u64,
    },
    Opened {
        index: Box<SeekIndex>,
        preview_width: u32,
        preview_height: u32,
        cache_hit: bool,
        cache_warning: Option<String>,
        elapsed_ms: f64,
    },
    Frame {
        serial: u64,
        width: u32,
        height: u32,
        pts: i64,
        ms: i64,
        keyframe_aligned: bool,
        lru_hit: bool,
        rgba: Vec<u8>,
    },
    Error {
        serial: Option<u64>,
        message: String,
        cancelled: bool,
    },
}

fn write_cmd(writer: &mut impl Write, cmd: &WorkerCommand) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(cmd).map_err(std::io::Error::other)?;
    if bytes.len() > MAX_HEADER_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "worker command exceeds budget",
        ));
    }
    writer.write_all(&(bytes.len() as u32).to_le_bytes())?;
    writer.write_all(&bytes)?;
    writer.flush()
}

fn read_cmd(reader: &mut impl Read) -> std::io::Result<Option<WorkerCommand>> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > MAX_HEADER_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "worker command length invalid",
        ));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf)?;
    let cmd = serde_json::from_slice(&buf).map_err(std::io::Error::other)?;
    Ok(Some(cmd))
}

fn write_event(
    writer: &mut impl Write,
    header: &WorkerEventHeader,
    pixels: Option<&[u8]>,
) -> std::io::Result<()> {
    let hdr_bytes = serde_json::to_vec(header).map_err(std::io::Error::other)?;
    if hdr_bytes.len() > MAX_HEADER_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "worker event header exceeds budget",
        ));
    }
    let tag = if pixels.is_some() {
        TAG_FRAME_RGBA
    } else {
        TAG_EVENT_JSON
    };
    writer.write_all(&[tag])?;
    writer.write_all(&(hdr_bytes.len() as u32).to_le_bytes())?;
    writer.write_all(&hdr_bytes)?;
    if let Some(rgba) = pixels {
        if rgba.len() > MAX_PIXEL_BYTES {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "worker RGBA payload exceeds budget",
            ));
        }
        writer.write_all(&(rgba.len() as u32).to_le_bytes())?;
        writer.write_all(rgba)?;
    }
    writer.flush()
}

fn read_event(reader: &mut impl Read) -> std::io::Result<Option<WorkerEvent>> {
    let mut tag_buf = [0u8; 1];
    match reader.read_exact(&mut tag_buf) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf)?;
    let hdr_len = u32::from_le_bytes(len_buf) as usize;
    if hdr_len == 0 || hdr_len > MAX_HEADER_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "worker event header length invalid",
        ));
    }
    let mut hdr_buf = vec![0u8; hdr_len];
    reader.read_exact(&mut hdr_buf)?;
    let header: WorkerEventHeader =
        serde_json::from_slice(&hdr_buf).map_err(std::io::Error::other)?;

    match (tag_buf[0], header) {
        (TAG_EVENT_JSON, WorkerEventHeader::IndexProgress { packets }) => {
            Ok(Some(WorkerEvent::IndexProgress { packets }))
        }
        (
            TAG_EVENT_JSON,
            WorkerEventHeader::Opened {
                index,
                preview_width,
                preview_height,
                cache_hit,
                cache_warning,
                elapsed_ms,
            },
        ) => Ok(Some(WorkerEvent::Opened {
            index,
            preview_width,
            preview_height,
            cache_hit,
            cache_warning,
            elapsed_ms,
        })),
        (
            TAG_EVENT_JSON,
            WorkerEventHeader::Error {
                serial,
                message,
                cancelled,
            },
        ) => Ok(Some(WorkerEvent::Error {
            serial,
            message,
            cancelled,
        })),
        (
            TAG_FRAME_RGBA,
            WorkerEventHeader::Frame {
                serial,
                width,
                height,
                pts,
                ms,
                keyframe_aligned,
                lru_hit,
            },
        ) => {
            let mut pix_len_buf = [0u8; 4];
            reader.read_exact(&mut pix_len_buf)?;
            let pix_len = u32::from_le_bytes(pix_len_buf) as usize;
            if pix_len > MAX_PIXEL_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "worker RGBA length invalid",
                ));
            }
            let mut rgba = vec![0u8; pix_len];
            reader.read_exact(&mut rgba)?;
            Ok(Some(WorkerEvent::Frame {
                serial,
                width,
                height,
                pts,
                ms,
                keyframe_aligned,
                lru_hit,
                rgba,
            }))
        }
        _ => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "mismatched worker frame tag and header",
        )),
    }
}

enum DecodeWork {
    Open {
        path: PathBuf,
        stream: Option<u32>,
        cache_dir: Option<PathBuf>,
        max_width: u32,
        max_height: u32,
    },
    Scrub {
        serial: u64,
        target_pts: i64,
        exact: bool,
    },
    Step {
        serial: u64,
        forward: bool,
        current_pts: i64,
    },
}

struct MailboxState {
    pending_open: Option<DecodeWork>,
    pending_scrub: Option<DecodeWork>,
    shutdown: bool,
}

/// Entrypoint for `editbay --clip-worker`: two-thread control/decode loop over private stdio.
pub fn serve() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let cancel = Cancellation::new()?;
    let latest_serial = Arc::new(AtomicU64::new(0));
    let mailbox = Arc::new((
        Mutex::new(MailboxState {
            pending_open: None,
            pending_scrub: None,
            shutdown: false,
        }),
        Condvar::new(),
    ));

    let ctrl_cancel = cancel.clone();
    let ctrl_serial = latest_serial.clone();
    let ctrl_mailbox = mailbox.clone();

    // Dedicated stdin control thread: updates preemption atomic and single-slot scrub mailbox immediately.
    let control = std::thread::Builder::new()
        .name("editbay-clip-ctrl".into())
        .spawn(move || {
            let mut stdin = BufReader::new(std::io::stdin().lock());
            loop {
                match read_cmd(&mut stdin) {
                    Ok(Some(WorkerCommand::Open {
                        path,
                        stream,
                        cache_dir,
                        max_width,
                        max_height,
                    })) => {
                        let (lock, cv) = &*ctrl_mailbox;
                        if let Ok(mut state) = lock.lock() {
                            state.pending_open = Some(DecodeWork::Open {
                                path,
                                stream,
                                cache_dir,
                                max_width,
                                max_height,
                            });
                            state.pending_scrub = None;
                            cv.notify_one();
                        }
                    }
                    Ok(Some(WorkerCommand::Scrub {
                        serial,
                        target_pts,
                        exact,
                    })) => {
                        ctrl_serial.store(serial, Ordering::Release);
                        let (lock, cv) = &*ctrl_mailbox;
                        if let Ok(mut state) = lock.lock() {
                            state.pending_scrub = Some(DecodeWork::Scrub {
                                serial,
                                target_pts,
                                exact,
                            });
                            cv.notify_one();
                        }
                    }
                    Ok(Some(WorkerCommand::Step {
                        serial,
                        forward,
                        current_pts,
                    })) => {
                        ctrl_serial.store(serial, Ordering::Release);
                        let (lock, cv) = &*ctrl_mailbox;
                        if let Ok(mut state) = lock.lock() {
                            state.pending_scrub = Some(DecodeWork::Step {
                                serial,
                                forward,
                                current_pts,
                            });
                            cv.notify_one();
                        }
                    }
                    Ok(Some(WorkerCommand::Cancel)) => {
                        ctrl_cancel.cancel();
                        let (lock, cv) = &*ctrl_mailbox;
                        if let Ok(mut state) = lock.lock() {
                            state.shutdown = true;
                            cv.notify_one();
                        }
                        break;
                    }
                    Ok(Some(WorkerCommand::Shutdown)) | Ok(None) | Err(_) => {
                        ctrl_cancel.cancel();
                        let (lock, cv) = &*ctrl_mailbox;
                        if let Ok(mut state) = lock.lock() {
                            state.shutdown = true;
                            cv.notify_one();
                        }
                        break;
                    }
                }
            }
        })?;

    let stdout = Arc::new(Mutex::new(BufWriter::new(std::io::stdout())));
    let mut scrubber: Option<ClipScrubber> = None;

    loop {
        let work = {
            let (lock, cv) = &*mailbox;
            let mut state = lock.lock().map_err(|_| "clip worker mutex poisoned")?;
            while !state.shutdown && state.pending_open.is_none() && state.pending_scrub.is_none() {
                state = cv.wait(state).map_err(|_| "clip worker condvar failed")?;
            }
            if state.shutdown {
                break;
            }
            state
                .pending_open
                .take()
                .or_else(|| state.pending_scrub.take())
        };

        let Some(work) = work else { continue };
        match work {
            DecodeWork::Open {
                path,
                stream,
                cache_dir,
                max_width,
                max_height,
            } => {
                scrubber = None;
                let progress = Arc::new(AtomicU64::new(0));
                let done = Arc::new(AtomicBool::new(false));
                let p_progress = progress.clone();
                let p_done = done.clone();
                let p_out = stdout.clone();
                let reporter = std::thread::Builder::new()
                    .name("editbay-clip-idx-prog".into())
                    .spawn(move || {
                        let mut last = 0u64;
                        while !p_done.load(Ordering::Acquire) {
                            std::thread::sleep(Duration::from_millis(80));
                            let cur = p_progress.load(Ordering::Relaxed);
                            if cur != last {
                                last = cur;
                                if let Ok(mut out) = p_out.lock() {
                                    let _ = write_event(
                                        &mut *out,
                                        &WorkerEventHeader::IndexProgress { packets: cur },
                                        None,
                                    );
                                }
                            }
                        }
                    })?;

                let open_res = (|| -> Result<(ClipScrubber, bool, Option<String>, f64)> {
                    let source = ClipSource::open(&path, &cancel)?;
                    let loaded = open_or_build_seek_index(
                        &source,
                        stream,
                        cache_dir.as_deref(),
                        IndexOptions::default(),
                        &cancel,
                        Some(&progress),
                    )?;
                    let s = ClipScrubber::open(
                        &source,
                        loaded.index,
                        max_width,
                        max_height,
                        cancel.clone(),
                        latest_serial.clone(),
                    )?;
                    Ok((s, loaded.cache_hit, loaded.cache_warning, loaded.elapsed_ms))
                })();

                done.store(true, Ordering::Release);
                let _ = reporter.join();

                let mut out = stdout.lock().map_err(|_| "stdout mutex poisoned")?;
                match open_res {
                    Ok((s, cache_hit, cache_warning, elapsed_ms)) => {
                        let (pw, ph) = s.preview_size();
                        let index = Box::new(s.index().clone());
                        scrubber = Some(s);
                        if write_event(
                            &mut *out,
                            &WorkerEventHeader::Opened {
                                index,
                                preview_width: pw,
                                preview_height: ph,
                                cache_hit,
                                cache_warning,
                                elapsed_ms,
                            },
                            None,
                        )
                        .is_err()
                        {
                            break;
                        }
                    }
                    Err(e) => {
                        let cancelled = matches!(e, Error::Cancelled) || cancel.is_cancelled();
                        let _ = write_event(
                            &mut *out,
                            &WorkerEventHeader::Error {
                                serial: None,
                                message: e.to_string(),
                                cancelled,
                            },
                            None,
                        );
                        if cancelled {
                            break;
                        }
                    }
                }
            }
            DecodeWork::Scrub {
                serial,
                target_pts,
                exact,
            } => {
                if latest_serial.load(Ordering::Acquire) != serial {
                    continue;
                }
                let Some(s) = scrubber.as_mut() else {
                    if let Ok(mut out) = stdout.lock() {
                        let _ = write_event(
                            &mut *out,
                            &WorkerEventHeader::Error {
                                serial: Some(serial),
                                message: "no recording opened in clip worker".into(),
                                cancelled: false,
                            },
                            None,
                        );
                    }
                    continue;
                };
                let res = if exact {
                    s.scrub_exact(target_pts, serial)
                } else {
                    s.scrub_keyframe(target_pts, serial)
                };
                match res {
                    Ok(frame) => {
                        if let Ok(mut out) = stdout.lock()
                            && write_event(
                                &mut *out,
                                &WorkerEventHeader::Frame {
                                    serial,
                                    width: frame.width,
                                    height: frame.height,
                                    pts: frame.pts,
                                    ms: frame.ms,
                                    keyframe_aligned: frame.keyframe_aligned,
                                    lru_hit: frame.lru_hit,
                                },
                                Some(&frame.rgba),
                            )
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(Error::Preempted) => continue,
                    Err(e) => {
                        let cancelled = matches!(e, Error::Cancelled) || cancel.is_cancelled();
                        if let Ok(mut out) = stdout.lock() {
                            let _ = write_event(
                                &mut *out,
                                &WorkerEventHeader::Error {
                                    serial: Some(serial),
                                    message: e.to_string(),
                                    cancelled,
                                },
                                None,
                            );
                        }
                        if cancelled {
                            break;
                        }
                    }
                }
            }
            DecodeWork::Step {
                serial,
                forward,
                current_pts,
            } => {
                if latest_serial.load(Ordering::Acquire) != serial {
                    continue;
                }
                let Some(s) = scrubber.as_mut() else {
                    continue;
                };
                let res = if forward {
                    s.step_next(current_pts, serial)
                } else {
                    s.step_prev(current_pts, serial)
                };
                match res {
                    Ok(frame) => {
                        if let Ok(mut out) = stdout.lock()
                            && write_event(
                                &mut *out,
                                &WorkerEventHeader::Frame {
                                    serial,
                                    width: frame.width,
                                    height: frame.height,
                                    pts: frame.pts,
                                    ms: frame.ms,
                                    keyframe_aligned: frame.keyframe_aligned,
                                    lru_hit: frame.lru_hit,
                                },
                                Some(&frame.rgba),
                            )
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(Error::Preempted) => continue,
                    Err(e) => {
                        let cancelled = matches!(e, Error::Cancelled) || cancel.is_cancelled();
                        if let Ok(mut out) = stdout.lock() {
                            let _ = write_event(
                                &mut *out,
                                &WorkerEventHeader::Error {
                                    serial: Some(serial),
                                    message: e.to_string(),
                                    cancelled,
                                },
                                None,
                            );
                        }
                        if cancelled {
                            break;
                        }
                    }
                }
            }
        }
    }

    let _ = control.join();
    Ok(())
}

/// Non-blocking supervised client for `--clip-worker`.
pub struct ClipWorker {
    child: Option<Child>,
    cmd_tx: Option<mpsc::SyncSender<WorkerCommand>>,
    events_rx: mpsc::Receiver<std::result::Result<WorkerEvent, String>>,
    stderr_tail: Arc<Mutex<VecDeque<u8>>>,
    writer_thread: Option<JoinHandle<()>>,
    reader_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
    cancelled_at: Option<Instant>,
}

impl ClipWorker {
    /// Spawn a supervised `--clip-worker` using `executable` and optional repaint wakeup callback.
    pub fn spawn(executable: &Path, wake: Option<Arc<dyn Fn() + Send + Sync>>) -> Result<Self> {
        let mut child = Command::new(executable)
            .arg("--clip-worker")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| Error::Invalid("clip worker missing stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| Error::Invalid("clip worker missing stdout".into()))?;
        let mut stderr = child
            .stderr
            .take()
            .ok_or_else(|| Error::Invalid("clip worker missing stderr".into()))?;

        let stderr_tail = Arc::new(Mutex::new(VecDeque::new()));
        let tail_clone = stderr_tail.clone();
        let stderr_thread = std::thread::Builder::new()
            .name("editbay-clip-stderr".into())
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
            })?;

        let (cmd_tx, cmd_rx) = mpsc::sync_channel::<WorkerCommand>(32);
        let writer_thread = std::thread::Builder::new()
            .name("editbay-clip-stdin".into())
            .spawn(move || {
                let mut writer = BufWriter::new(stdin);
                for cmd in cmd_rx {
                    let stop = matches!(cmd, WorkerCommand::Shutdown | WorkerCommand::Cancel);
                    if write_cmd(&mut writer, &cmd).is_err() || stop {
                        break;
                    }
                }
            })?;

        let (events_tx, events_rx) = mpsc::sync_channel(16);
        let reader_thread = std::thread::Builder::new()
            .name("editbay-clip-stdout".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    match read_event(&mut reader) {
                        Ok(Some(ev)) => {
                            if events_tx.send(Ok(ev)).is_err() {
                                break;
                            }
                            if let Some(w) = &wake {
                                w();
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            let _ = events_tx.send(Err(e.to_string()));
                            if let Some(w) = &wake {
                                w();
                            }
                            break;
                        }
                    }
                }
                if let Some(w) = &wake {
                    w();
                }
            })?;

        Ok(Self {
            child: Some(child),
            cmd_tx: Some(cmd_tx),
            events_rx,
            stderr_tail,
            writer_thread: Some(writer_thread),
            reader_thread: Some(reader_thread),
            stderr_thread: Some(stderr_thread),
            cancelled_at: None,
        })
    }

    /// Return the child process ID if still alive.
    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    /// Queue a command to the worker without blocking the UI thread.
    pub fn send(&mut self, cmd: WorkerCommand) -> Result<()> {
        let tx = self
            .cmd_tx
            .as_ref()
            .ok_or_else(|| Error::Invalid("clip worker channel closed".into()))?;
        tx.try_send(cmd)
            .map_err(|e| Error::Invalid(format!("clip worker queue busy or closed: {e}")))
    }

    /// Poll one ready event without blocking.
    pub fn try_recv(
        &self,
    ) -> std::result::Result<std::result::Result<WorkerEvent, String>, mpsc::TryRecvError> {
        self.events_rx.try_recv()
    }

    /// Wait up to `timeout` for the next worker event (for tests / CLI helpers).
    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> std::result::Result<std::result::Result<WorkerEvent, String>, mpsc::RecvTimeoutError> {
        self.events_rx.recv_timeout(timeout)
    }

    /// Return bounded diagnostic stderr captured from the child.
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

    /// Request cooperative cancellation; escalate to SIGKILL if child does not exit within 2s.
    pub fn request_cancel(&mut self) {
        if self.cancelled_at.is_none() {
            if let Some(tx) = self.cmd_tx.take() {
                let _ = tx.try_send(WorkerCommand::Cancel);
            }
            self.cancelled_at = Some(Instant::now());
        }
    }

    /// Non-blocking poll for retirement; kills and spawns off-thread reap if cancel deadline elapsed.
    pub fn poll_retired(&mut self) -> bool {
        if let Some(child) = self.child.as_mut() {
            match child.try_wait() {
                Ok(Some(_)) => {
                    self.child = None;
                    self.cmd_tx = None;
                }
                Ok(None) => {
                    if self
                        .cancelled_at
                        .is_some_and(|at| at.elapsed() >= Duration::from_secs(2))
                    {
                        self.kill_async();
                    }
                    return false;
                }
                Err(_) => {
                    self.kill_async();
                }
            }
        } else {
            self.cmd_tx = None;
        }
        let writer_done = self
            .writer_thread
            .as_ref()
            .is_none_or(JoinHandle::is_finished);
        let reader_done = self
            .reader_thread
            .as_ref()
            .is_none_or(JoinHandle::is_finished);
        let stderr_done = self
            .stderr_thread
            .as_ref()
            .is_none_or(JoinHandle::is_finished);
        if writer_done && let Some(h) = self.writer_thread.take() {
            let _ = h.join();
        }
        if reader_done && let Some(h) = self.reader_thread.take() {
            let _ = h.join();
        }
        if stderr_done && let Some(h) = self.stderr_thread.take() {
            let _ = h.join();
        }
        self.child.is_none() && writer_done && reader_done && stderr_done
    }

    fn kill_async(&mut self) {
        self.cmd_tx = None;
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = std::thread::Builder::new()
                .name("editbay-clip-reap".into())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
    }
}

impl Drop for ClipWorker {
    fn drop(&mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.try_send(WorkerCommand::Shutdown);
        }
        self.kill_async();
    }
}
