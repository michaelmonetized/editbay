//! Fast multi-hour packet indexing, persistent `.ebidx` seek-index caching,
//! and keyframe/GOP-aware bounded preview scrubbing.

use crate::{
    Cancellation, Error, Result,
    atomic_fs::PinnedDir,
    ffi::{self, NativeScrubber},
};
use editbay_core::{FrameRate, TimeBase};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fs::{File, OpenOptions},
    io::Read,
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

pub const EBIDX_MAGIC: [u8; 4] = *b"EBIX";
pub const EBIDX_VERSION: u16 = 1;
pub const EBIDX_HEADER_BYTES: usize = 192;
pub const EBIDX_FOOTER_BYTES: usize = 32;
pub const MAX_EBIDX_BYTES: u64 = 32 * 1024 * 1024;
pub const DEFAULT_MAX_VIDEO_PACKETS: u64 = 5_000_000;
pub const DEFAULT_MAX_KEYFRAMES: u32 = 500_000;

pub const FLAG_HAS_AUDIO: u16 = 1 << 0;
pub const FLAG_FRAME_INDEX_KNOWN: u16 = 1 << 1;
pub const FLAG_FASTPATH_CONTAINER: u16 = 1 << 2;
pub const FLAG_PTS_EXACT: u16 = 1 << 3;
pub const FLAG_VFR_SUSPECTED: u16 = 1 << 4;

const SAMPLE_WINDOW: u64 = 64 * 1024;
const CACHE_MAX_FILES: usize = 256;
const CACHE_MAX_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
const LRU_MAX_FRAMES: usize = 32;
const LRU_MAX_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipFileStamp {
    pub device: u64,
    pub inode: u64,
    pub bytes: u64,
    pub modified_sec: i64,
    pub modified_nsec: i32,
    pub changed_sec: i64,
    pub changed_nsec: i64,
}

impl ClipFileStamp {
    fn of(file: &File) -> Result<Self> {
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(Error::Invalid(
                "clip source must be a local regular file".into(),
            ));
        }
        Ok(Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            bytes: metadata.len(),
            modified_sec: metadata.mtime(),
            modified_nsec: i32::try_from(metadata.mtime_nsec()).unwrap_or(0),
            changed_sec: metadata.ctime(),
            changed_nsec: metadata.ctime_nsec(),
        })
    }
}

/// Read-only pinned source recording for fast multi-hour clip indexing, scrubbing, and extraction.
/// Uses a bounded 192 KiB partial fingerprint instead of hashing multi-GB files synchronously.
pub struct ClipSource {
    file: File,
    path: PathBuf,
    stamp: ClipFileStamp,
    partial_hash: [u8; 32],
}

impl ClipSource {
    /// Open a user-selected local recording once with `O_RDONLY | O_NOFOLLOW | O_NONBLOCK`.
    /// Canonicalizes the user-supplied path at most once, verifies `S_ISREG`, and computes
    /// the bounded partial fingerprint on that retained descriptor.
    pub fn open(path: &Path, cancel: &Cancellation) -> Result<Self> {
        cancel.check()?;
        let canonical = std::fs::canonicalize(path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                Error::Invalid(format!("recording not found: {}", path.display()))
            } else {
                Error::Io(e)
            }
        })?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(&canonical)
            .map_err(|e| {
                if e.raw_os_error() == Some(libc::ELOOP) {
                    Error::Invalid(format!(
                        "symlink changed while opening recording: {}",
                        path.display()
                    ))
                } else {
                    Error::Io(e)
                }
            })?;
        let stamp = ClipFileStamp::of(&file)?;
        let partial_hash = compute_partial_hash(&file, stamp.bytes, cancel)?;
        let source = Self {
            file,
            path: canonical,
            stamp,
            partial_hash,
        };
        source.check_current(cancel)?;
        Ok(source)
    }

    /// Borrow the canonical path of the recording.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Borrow the retained file identity stamp.
    pub fn stamp(&self) -> ClipFileStamp {
        self.stamp
    }

    /// Return the recording's byte size captured at open.
    pub fn file_size(&self) -> u64 {
        self.stamp.bytes
    }

    /// Borrow the 32-byte partial content hash (head/mid/tail 64 KiB windows).
    pub fn partial_hash(&self) -> &[u8; 32] {
        &self.partial_hash
    }

    /// Return the 64-character lowercase hex partial fingerprint.
    pub fn partial_hash_hex(&self) -> String {
        hex_lower(&self.partial_hash)
    }

    /// Borrow the retained read-only file descriptor.
    pub fn file(&self) -> &File {
        &self.file
    }

    /// Compute the deterministic 64-hex `.ebidx` cache key for `stream_index`.
    pub fn cache_key(&self, stream_index: u32) -> String {
        let mut digest = Sha256::new();
        digest.update(b"editbay-ebidx-v1\0");
        digest.update(self.stamp.bytes.to_le_bytes());
        digest.update(self.stamp.modified_sec.to_le_bytes());
        digest.update(self.stamp.modified_nsec.to_le_bytes());
        digest.update(stream_index.to_le_bytes());
        digest.update(self.partial_hash);
        let bytes: [u8; 32] = digest.finalize().into();
        hex_lower(&bytes)
    }

    /// Verify that the pinned file and its canonical pathname still share the exact open stamp.
    pub fn check_current(&self, cancel: &Cancellation) -> Result<()> {
        cancel.check()?;
        let current = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
            .open(&self.path)
            .map_err(|_| Error::SourceChanged(self.path.display().to_string()))?;
        if ClipFileStamp::of(&current)? != self.stamp
            || ClipFileStamp::of(&self.file)? != self.stamp
        {
            return Err(Error::SourceChanged(self.path.display().to_string()));
        }
        Ok(())
    }
}

fn read_exact_at_checked(
    file: &File,
    offset: u64,
    mut buf: &mut [u8],
    cancel: &Cancellation,
) -> Result<()> {
    let mut pos = offset;
    while !buf.is_empty() {
        cancel.check()?;
        match file.read_at(buf, pos) {
            Ok(0) => {
                return Err(Error::SourceChanged(
                    "recording was truncated during partial fingerprint".into(),
                ));
            }
            Ok(n) => {
                pos = pos
                    .checked_add(n as u64)
                    .ok_or_else(|| Error::Invalid("file offset overflow".into()))?;
                buf = &mut buf[n..];
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Error::Io(e)),
        }
    }
    Ok(())
}

fn compute_partial_hash(file: &File, size: u64, cancel: &Cancellation) -> Result<[u8; 32]> {
    let mut digest = Sha256::new();
    digest.update(size.to_le_bytes());
    if size <= SAMPLE_WINDOW * 3 {
        let mut buf = vec![0u8; size as usize];
        read_exact_at_checked(file, 0, &mut buf, cancel)?;
        digest.update(&buf);
    } else {
        let mut window = vec![0u8; SAMPLE_WINDOW as usize];
        let mid = (size / 2).saturating_sub(SAMPLE_WINDOW / 2);
        let tail = size - SAMPLE_WINDOW;
        for offset in [0u64, mid, tail] {
            read_exact_at_checked(file, offset, &mut window, cancel)?;
            digest.update(&window);
        }
    }
    Ok(digest.finalize().into())
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Tuning options for building or testing `SeekIndex`.
#[derive(Debug, Clone, Copy)]
pub struct IndexOptions {
    pub max_video_packets: u64,
    pub max_keyframes: u32,
    pub force_scan: bool,
}

impl Default for IndexOptions {
    fn default() -> Self {
        Self {
            max_video_packets: DEFAULT_MAX_VIDEO_PACKETS,
            max_keyframes: DEFAULT_MAX_KEYFRAMES,
            force_scan: false,
        }
    }
}

/// Compact SoA keyframe seek index for fast multi-hour scrubbing and cut-mode resolution.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeekIndex {
    pub stream_index: u32,
    pub audio_stream_index: Option<u32>,
    pub width: u32,
    pub height: u32,
    pub time_base: TimeBase,
    pub frame_rate: FrameRate,
    pub codec_id: i32,
    pub audio_codec_id: i32,
    pub audio_sample_rate: u32,
    pub audio_channels: u32,
    pub flags: u16,
    pub source_file_size: u64,
    pub source_mtime_sec: i64,
    pub source_mtime_nsec: i32,
    pub partial_hash: [u8; 32],
    pub total_video_packets: u64,
    pub first_pts: i64,
    pub last_pts: i64,
    pub end_pts: i64,
    pub pts: Vec<i64>,
    pub dts: Vec<i64>,
    pub pos: Vec<i64>,
    pub frame_index: Vec<u32>,
    pub open_gop: Vec<u8>,
}

/// Result of opening or building a `SeekIndex`, including cache diagnostics.
#[derive(Debug, Clone)]
pub struct SeekIndexLoad {
    pub index: SeekIndex,
    pub cache_hit: bool,
    pub cache_path: Option<PathBuf>,
    pub cache_bytes: Option<u64>,
    pub cache_warning: Option<String>,
    pub elapsed_ms: f64,
}

impl SeekIndex {
    pub fn has_audio(&self) -> bool {
        (self.flags & FLAG_HAS_AUDIO) != 0 && self.audio_stream_index.is_some()
    }

    pub fn frame_index_known(&self) -> bool {
        (self.flags & FLAG_FRAME_INDEX_KNOWN) != 0
    }

    pub fn used_fastpath(&self) -> bool {
        (self.flags & FLAG_FASTPATH_CONTAINER) != 0
    }

    pub fn pts_exact(&self) -> bool {
        (self.flags & FLAG_PTS_EXACT) != 0
    }

    pub fn vfr_suspected(&self) -> bool {
        (self.flags & FLAG_VFR_SUSPECTED) != 0
    }

    pub fn keyframe_count(&self) -> usize {
        self.pts.len()
    }

    /// Nominal single-frame duration in stream `time_base` ticks (`>= 1`).
    pub fn nominal_frame_ticks(&self) -> i64 {
        let num = i128::from(self.frame_rate.denominator) * i128::from(self.time_base.denominator);
        let den = i128::from(self.frame_rate.numerator) * i128::from(self.time_base.numerator);
        if den <= 0 {
            return 1;
        }
        i64::try_from((num / den).max(1)).unwrap_or(1)
    }

    /// Total duration in milliseconds relative to `first_pts` using checked `i128` rational math.
    pub fn duration_ms(&self) -> u64 {
        if self.time_base.denominator == 0 {
            return 0;
        }
        let span = i128::from(self.end_pts) - i128::from(self.first_pts);
        if span <= 0 {
            return 0;
        }
        let ms = span
            .saturating_mul(i128::from(self.time_base.numerator))
            .saturating_mul(1_000)
            / i128::from(self.time_base.denominator);
        u64::try_from(ms.max(0)).unwrap_or(u64::MAX)
    }

    /// Validate all structural, rational, and ordering invariants (used on untrusted IPC/cache inputs).
    pub fn validate(&self) -> Result<()> {
        self.time_base.validate().map_err(Error::Document)?;
        if self.frame_rate.numerator == 0 || self.frame_rate.denominator == 0 {
            return Err(Error::Invalid(
                "seek index frame_rate must be non-zero".into(),
            ));
        }
        if self.width == 0
            || self.height == 0
            || self.width > 8192
            || self.height > 8192
            || u64::from(self.width).saturating_mul(u64::from(self.height)) > 67_108_864
        {
            return Err(Error::Invalid(
                "seek index dimensions are out of bounds".into(),
            ));
        }
        if self.first_pts == i64::MIN || self.end_pts == i64::MIN || self.first_pts >= self.end_pts
        {
            return Err(Error::Invalid(
                "seek index timestamp range is invalid".into(),
            ));
        }
        let k = self.pts.len();
        if k == 0
            || k > DEFAULT_MAX_KEYFRAMES as usize
            || self.dts.len() != k
            || self.pos.len() != k
            || self.frame_index.len() != k
            || self.open_gop.len() != k
        {
            return Err(Error::Invalid(
                "seek index keyframe table lengths are invalid".into(),
            ));
        }
        for i in 0..k {
            if self.pts[i] == i64::MIN {
                return Err(Error::Invalid("seek index contains sentinel PTS".into()));
            }
            if i > 0 && self.pts[i] < self.pts[i - 1] {
                return Err(Error::Invalid("seek index keyframes are not sorted".into()));
            }
            if self.open_gop[i] > 1 {
                return Err(Error::Invalid("seek index open_gop flag is invalid".into()));
            }
        }
        Ok(())
    }

    /// Return the indexed DTS for keyframe `idx`, or `i64::MIN` (`AV_NOPTS_VALUE`) if absent.
    pub fn keyframe_dts(&self, idx: usize) -> i64 {
        self.dts.get(idx).copied().unwrap_or(i64::MIN)
    }

    /// Return `(keyframe_index, keyframe_pts)` for the greatest keyframe strictly before `pts`.
    pub fn prev_keyframe_with_index(&self, pts: i64) -> Option<(usize, i64)> {
        let pos = self.pts.partition_point(|&kf| kf < pts);
        pos.checked_sub(1).map(|idx| (idx, self.pts[idx]))
    }

    /// Convert a millisecond offset relative to `first_pts` into stream ticks (clamped to `[first_pts, end_pts]`).
    pub fn timestamp_to_pts(&self, offset_ms: u64) -> i64 {
        let num = i128::from(offset_ms) * i128::from(self.time_base.denominator);
        let den = i128::from(self.time_base.numerator) * 1_000i128;
        let delta = if den > 0 { num / den } else { 0 };
        let raw = i128::from(self.first_pts).saturating_add(delta);
        let clamped = raw.clamp(i128::from(self.first_pts), i128::from(self.end_pts));
        clamped as i64
    }

    /// Convert a stream PTS into milliseconds relative to `first_pts`.
    pub fn pts_to_ms(&self, pts: i64) -> i64 {
        let delta = i128::from(pts) - i128::from(self.first_pts);
        let num = delta
            .saturating_mul(i128::from(self.time_base.numerator))
            .saturating_mul(1_000);
        let den = i128::from(self.time_base.denominator);
        if den <= 0 {
            return 0;
        }
        i64::try_from(num / den).unwrap_or(0)
    }

    /// Exact match against indexed keyframes (zero tick tolerance).
    pub fn is_keyframe(&self, pts: i64) -> bool {
        self.pts.binary_search(&pts).is_ok()
    }

    /// Exact match against indexed closed-GOP keyframes (safe for zero-reencode stream copy).
    pub fn is_closed_keyframe(&self, pts: i64) -> bool {
        self.pts
            .binary_search(&pts)
            .ok()
            .is_some_and(|idx| self.open_gop.get(idx).copied().unwrap_or(1) == 0)
    }

    /// Return `(keyframe_index, keyframe_pts)` for the greatest keyframe `<= pts`,
    /// or index 0 if `pts` precedes the first keyframe.
    pub fn nearest_keyframe_at_or_before(&self, pts: i64) -> Option<(usize, i64)> {
        if self.pts.is_empty() {
            return None;
        }
        let idx = match self.pts.binary_search(&pts) {
            Ok(i) => i,
            Err(0) => 0,
            Err(i) => i - 1,
        };
        Some((idx, self.pts[idx]))
    }

    /// Return the greatest keyframe strictly before `pts`.
    pub fn prev_keyframe(&self, pts: i64) -> Option<i64> {
        let pos = self.pts.partition_point(|&kf| kf < pts);
        pos.checked_sub(1).map(|idx| self.pts[idx])
    }

    /// Return the smallest keyframe strictly after `pts`.
    pub fn next_keyframe(&self, pts: i64) -> Option<i64> {
        let pos = self.pts.partition_point(|&kf| kf <= pts);
        self.pts.get(pos).copied()
    }

    fn aligned_table_bytes(count: usize) -> Option<usize> {
        let raw = count.checked_mul(29)?;
        let padded = raw.checked_add(7)? & !7usize;
        Some(padded)
    }

    /// Encode this seek index into the 192-byte header + 5 SoA columns + SHA-256 footer binary format.
    pub fn to_ebidx_bytes(&self) -> Result<Vec<u8>> {
        let k = self.pts.len();
        if k == 0
            || k > DEFAULT_MAX_KEYFRAMES as usize
            || self.dts.len() != k
            || self.pos.len() != k
            || self.frame_index.len() != k
            || self.open_gop.len() != k
        {
            return Err(Error::Invalid(
                "seek index SoA columns are inconsistent".into(),
            ));
        }
        let table_bytes = Self::aligned_table_bytes(k)
            .ok_or_else(|| Error::Invalid("seek index byte size overflow".into()))?;
        let total = EBIDX_HEADER_BYTES
            .checked_add(table_bytes)
            .and_then(|v| v.checked_add(EBIDX_FOOTER_BYTES))
            .ok_or_else(|| Error::Invalid("seek index total size overflow".into()))?;
        if total as u64 > MAX_EBIDX_BYTES {
            return Err(Error::Invalid(
                "seek index exceeds 32 MiB cache limit".into(),
            ));
        }

        let mut buf = Vec::with_capacity(total);
        buf.extend_from_slice(&EBIDX_MAGIC);
        buf.extend_from_slice(&EBIDX_VERSION.to_le_bytes());
        buf.extend_from_slice(&self.flags.to_le_bytes());
        buf.extend_from_slice(&(EBIDX_HEADER_BYTES as u32).to_le_bytes());
        buf.extend_from_slice(&self.stream_index.to_le_bytes());
        buf.extend_from_slice(&self.source_file_size.to_le_bytes());
        buf.extend_from_slice(&self.source_mtime_sec.to_le_bytes());
        buf.extend_from_slice(&self.source_mtime_nsec.to_le_bytes());
        let audio_idx = self
            .audio_stream_index
            .and_then(|idx| i32::try_from(idx).ok())
            .unwrap_or(-1);
        buf.extend_from_slice(&audio_idx.to_le_bytes());
        buf.extend_from_slice(&self.partial_hash);
        buf.extend_from_slice(&self.width.to_le_bytes());
        buf.extend_from_slice(&self.height.to_le_bytes());
        buf.extend_from_slice(&self.time_base.numerator.to_le_bytes());
        buf.extend_from_slice(&self.time_base.denominator.to_le_bytes());
        buf.extend_from_slice(&self.frame_rate.numerator.to_le_bytes());
        buf.extend_from_slice(&self.frame_rate.denominator.to_le_bytes());
        buf.extend_from_slice(&self.codec_id.to_le_bytes());
        buf.extend_from_slice(&self.audio_codec_id.to_le_bytes());
        buf.extend_from_slice(&self.audio_sample_rate.to_le_bytes());
        buf.extend_from_slice(&self.audio_channels.to_le_bytes());
        buf.extend_from_slice(&self.total_video_packets.to_le_bytes());
        buf.extend_from_slice(&self.first_pts.to_le_bytes());
        buf.extend_from_slice(&self.last_pts.to_le_bytes());
        buf.extend_from_slice(&self.end_pts.to_le_bytes());
        buf.extend_from_slice(&(k as u32).to_le_bytes());
        debug_assert_eq!(buf.len(), 148);
        buf.resize(EBIDX_HEADER_BYTES, 0);

        for &v in &self.pts {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for &v in &self.dts {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for &v in &self.pos {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        for &v in &self.frame_index {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        buf.extend_from_slice(&self.open_gop);
        buf.resize(EBIDX_HEADER_BYTES + table_bytes, 0);

        let hash: [u8; 32] = Sha256::digest(&buf).into();
        buf.extend_from_slice(&hash);
        debug_assert_eq!(buf.len(), total);
        Ok(buf)
    }

    /// Decode and strictly validate an `.ebidx` payload, verifying SHA-256 BEFORE allocating tables.
    pub fn from_ebidx_bytes(
        bytes: &[u8],
        expected_source: &ClipSource,
        expected_stream: Option<u32>,
    ) -> Result<Self> {
        if bytes.len() < EBIDX_HEADER_BYTES + EBIDX_FOOTER_BYTES
            || (bytes.len() as u64) > MAX_EBIDX_BYTES
        {
            return Err(Error::Invalid("invalid .ebidx length".into()));
        }
        let payload_len = bytes.len() - EBIDX_FOOTER_BYTES;
        let expected_sha = &bytes[payload_len..];
        let actual_sha: [u8; 32] = Sha256::digest(&bytes[..payload_len]).into();
        if actual_sha.as_slice() != expected_sha {
            return Err(Error::Invalid(".ebidx checksum mismatch".into()));
        }

        let h = &bytes[..EBIDX_HEADER_BYTES];
        if h[0..4] != EBIDX_MAGIC {
            return Err(Error::Invalid(".ebidx magic mismatch".into()));
        }
        let version = u16::from_le_bytes([h[4], h[5]]);
        if version != EBIDX_VERSION {
            return Err(Error::Invalid(format!(
                "unsupported .ebidx version {version}"
            )));
        }
        let flags = u16::from_le_bytes([h[6], h[7]]);
        let header_bytes = u32::from_le_bytes(h[8..12].try_into().unwrap()) as usize;
        if header_bytes != EBIDX_HEADER_BYTES {
            return Err(Error::Invalid("invalid .ebidx header size".into()));
        }
        let stream_index = u32::from_le_bytes(h[12..16].try_into().unwrap());
        if expected_stream.is_some_and(|exp| exp != stream_index) {
            return Err(Error::Invalid(".ebidx stream mismatch".into()));
        }
        let source_file_size = u64::from_le_bytes(h[16..24].try_into().unwrap());
        let source_mtime_sec = i64::from_le_bytes(h[24..32].try_into().unwrap());
        let source_mtime_nsec = i32::from_le_bytes(h[32..36].try_into().unwrap());
        let audio_raw = i32::from_le_bytes(h[36..40].try_into().unwrap());
        let mut partial_hash = [0u8; 32];
        partial_hash.copy_from_slice(&h[40..72]);

        let stamp = expected_source.stamp();
        if source_file_size != stamp.bytes
            || source_mtime_sec != stamp.modified_sec
            || source_mtime_nsec != stamp.modified_nsec
            || &partial_hash != expected_source.partial_hash()
        {
            return Err(Error::Invalid(".ebidx source fingerprint mismatch".into()));
        }

        let width = u32::from_le_bytes(h[72..76].try_into().unwrap());
        let height = u32::from_le_bytes(h[76..80].try_into().unwrap());
        if !(1..=8192).contains(&width)
            || !(1..=8192).contains(&height)
            || u64::from(width) * u64::from(height) > 67_108_864
        {
            return Err(Error::Invalid(
                ".ebidx video dimensions out of range".into(),
            ));
        }
        let tb_num = u32::from_le_bytes(h[80..84].try_into().unwrap());
        let tb_den = u32::from_le_bytes(h[84..88].try_into().unwrap());
        let time_base = TimeBase {
            numerator: tb_num,
            denominator: tb_den,
        };
        time_base.validate().map_err(Error::Document)?;
        let fps_num = u32::from_le_bytes(h[88..92].try_into().unwrap());
        let fps_den = u32::from_le_bytes(h[92..96].try_into().unwrap());
        let frame_rate = FrameRate::new(fps_num, fps_den).map_err(Error::Document)?;

        let codec_id = i32::from_le_bytes(h[96..100].try_into().unwrap());
        let audio_codec_id = i32::from_le_bytes(h[100..104].try_into().unwrap());
        let audio_sample_rate = u32::from_le_bytes(h[104..108].try_into().unwrap());
        let audio_channels = u32::from_le_bytes(h[108..112].try_into().unwrap());
        let total_video_packets = u64::from_le_bytes(h[112..120].try_into().unwrap());
        let first_pts = i64::from_le_bytes(h[120..128].try_into().unwrap());
        let last_pts = i64::from_le_bytes(h[128..136].try_into().unwrap());
        let end_pts = i64::from_le_bytes(h[136..144].try_into().unwrap());
        let keyframe_count = u32::from_le_bytes(h[144..148].try_into().unwrap());

        if keyframe_count == 0 || keyframe_count > DEFAULT_MAX_KEYFRAMES {
            return Err(Error::Invalid(".ebidx keyframe count out of bounds".into()));
        }
        if first_pts == i64::MIN
            || last_pts == i64::MIN
            || end_pts == i64::MIN
            || end_pts <= first_pts
        {
            return Err(Error::Invalid(".ebidx timestamp bounds invalid".into()));
        }
        let k = keyframe_count as usize;
        let table_bytes = Self::aligned_table_bytes(k)
            .ok_or_else(|| Error::Invalid(".ebidx table size overflow".into()))?;
        if EBIDX_HEADER_BYTES + table_bytes != payload_len {
            return Err(Error::Invalid(
                ".ebidx length does not match keyframe count".into(),
            ));
        }

        let mut cursor = EBIDX_HEADER_BYTES;
        let read_i64_col = |cursor: &mut usize| -> Vec<i64> {
            let slice = &bytes[*cursor..*cursor + k * 8];
            *cursor += k * 8;
            slice
                .as_chunks::<8>()
                .0
                .iter()
                .map(|c| i64::from_le_bytes(*c))
                .collect()
        };
        let pts = read_i64_col(&mut cursor);
        let dts = read_i64_col(&mut cursor);
        let pos = read_i64_col(&mut cursor);
        let frame_index: Vec<u32> = bytes[cursor..cursor + k * 4]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect();
        cursor += k * 4;
        let open_gop = bytes[cursor..cursor + k].to_vec();

        if open_gop.iter().any(|&v| v > 1) {
            return Err(Error::Invalid(".ebidx open_gop flag invalid".into()));
        }
        for i in 0..k {
            if pts[i] == i64::MIN {
                return Err(Error::Invalid(".ebidx contains sentinel PTS".into()));
            }
            if i > 0 && pts[i] < pts[i - 1] {
                return Err(Error::Invalid(".ebidx keyframe PTS not sorted".into()));
            }
            if (flags & FLAG_FRAME_INDEX_KNOWN) != 0
                && u64::from(frame_index[i]) > total_video_packets
            {
                return Err(Error::Invalid(
                    ".ebidx frame_index exceeds packet count".into(),
                ));
            }
        }

        let audio_stream_index = u32::try_from(audio_raw).ok();
        Ok(Self {
            stream_index,
            audio_stream_index,
            width,
            height,
            time_base,
            frame_rate,
            codec_id,
            audio_codec_id,
            audio_sample_rate,
            audio_channels,
            flags,
            source_file_size,
            source_mtime_sec,
            source_mtime_nsec,
            partial_hash,
            total_video_packets,
            first_pts,
            last_pts,
            end_pts,
            pts,
            dts,
            pos,
            frame_index,
            open_gop,
        })
    }
}

/// Resolve the default per-user `.ebidx` cache directory (`$XDG_CACHE_HOME/editbay/seek-index`).
pub fn default_cache_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CACHE_HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(xdg).join("editbay/seek-index");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home).join(".cache/editbay/seek-index");
    }
    PathBuf::from(".cache/editbay/seek-index")
}

fn prune_cache_dir(dir: &PinnedDir) {
    let Ok(entries) = std::fs::read_dir(dir.path()) else {
        return;
    };
    let mut files: Vec<(String, u64, std::time::SystemTime)> = Vec::new();
    let mut total_bytes = 0u64;
    for entry in entries.flatten() {
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if !name.ends_with(".ebidx") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let len = meta.len();
        let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        total_bytes = total_bytes.saturating_add(len);
        files.push((name.to_owned(), len, modified));
    }
    if files.len() <= CACHE_MAX_FILES && total_bytes <= CACHE_MAX_TOTAL_BYTES {
        return;
    }
    files.sort_by_key(|(_, _, modified)| *modified);
    let mut count = files.len();
    for (name, len, _) in files {
        if count <= CACHE_MAX_FILES && total_bytes <= CACHE_MAX_TOTAL_BYTES {
            break;
        }
        if dir.unlink_entry(&name).is_ok() {
            count = count.saturating_sub(1);
            total_bytes = total_bytes.saturating_sub(len);
        }
    }
}

fn try_load_cached(
    cache_dir: &PinnedDir,
    source: &ClipSource,
    stream_index: u32,
) -> Option<(SeekIndex, PathBuf, u64)> {
    let filename = format!("{}.ebidx", source.cache_key(stream_index));
    let file = cache_dir.open_read_regular(&filename).ok()??;
    let len = file.metadata().ok()?.len();
    if len > MAX_EBIDX_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(MAX_EBIDX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_EBIDX_BYTES {
        return None;
    }
    let index = SeekIndex::from_ebidx_bytes(&bytes, source, Some(stream_index)).ok()?;
    Some((index, cache_dir.path().join(filename), bytes.len() as u64))
}

/// Load a validated cached `.ebidx` or build one natively from `source` and persist it atomically.
/// Cache write errors (e.g. read-only or full cache drive) are returned as non-fatal `cache_warning`.
pub fn open_or_build_seek_index(
    source: &ClipSource,
    requested_stream: Option<u32>,
    cache_dir_override: Option<&Path>,
    options: IndexOptions,
    cancel: &Cancellation,
    progress: Option<&AtomicU64>,
) -> Result<SeekIndexLoad> {
    let started = Instant::now();
    source.check_current(cancel)?;

    let cache_root = cache_dir_override
        .map(Path::to_path_buf)
        .unwrap_or_else(default_cache_dir);
    let mut cache_warning = None;
    let pinned_cache = match PinnedDir::open_or_create(&cache_root, 0o700, true) {
        Ok(dir) => Some(dir),
        Err(e) => {
            cache_warning = Some(format!("seek-index cache unavailable: {e}"));
            None
        }
    };

    if !options.force_scan
        && let Some(dir) = &pinned_cache
    {
        // Try explicit stream if known, or stream 0 fast probe.
        let candidate_stream = requested_stream.unwrap_or(0);
        if let Some((index, path, bytes)) = try_load_cached(dir, source, candidate_stream) {
            source.check_current(cancel)?;
            return Ok(SeekIndexLoad {
                index,
                cache_hit: true,
                cache_path: Some(path),
                cache_bytes: Some(bytes),
                cache_warning,
                elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
            });
        }
    }

    let raw = ffi::index_packets(
        source.file(),
        source.path(),
        &ffi::IndexScanParams {
            requested_stream,
            max_video_packets: options.max_video_packets,
            max_keyframes: options.max_keyframes,
            force_scan: options.force_scan,
            cancel,
            progress,
        },
    )?;
    source.check_current(cancel)?;

    let time_base = TimeBase {
        numerator: raw.base_num,
        denominator: raw.base_den,
    };
    time_base.validate().map_err(Error::Document)?;
    let frame_rate = FrameRate::new(raw.fps_num, raw.fps_den).map_err(Error::Document)?;
    let stamp = source.stamp();
    let index = SeekIndex {
        stream_index: raw.stream_index,
        audio_stream_index: u32::try_from(raw.audio_stream_index).ok(),
        width: raw.width,
        height: raw.height,
        time_base,
        frame_rate,
        codec_id: raw.codec_id,
        audio_codec_id: raw.audio_codec_id,
        audio_sample_rate: raw.audio_sample_rate,
        audio_channels: raw.audio_channels,
        flags: raw.flags,
        source_file_size: stamp.bytes,
        source_mtime_sec: stamp.modified_sec,
        source_mtime_nsec: stamp.modified_nsec,
        partial_hash: *source.partial_hash(),
        total_video_packets: raw.total_video_packets,
        first_pts: raw.first_pts,
        last_pts: raw.last_pts,
        end_pts: raw.end_pts,
        pts: raw.pts,
        dts: raw.dts,
        pos: raw.pos,
        frame_index: raw.frame_index,
        open_gop: raw.open_gop,
    };

    let mut cache_path = None;
    let mut cache_bytes = None;
    if let Some(dir) = &pinned_cache {
        match index.to_ebidx_bytes() {
            Ok(encoded) => {
                let filename = format!("{}.ebidx", source.cache_key(index.stream_index));
                match dir.write_replace_cache(&filename, &encoded) {
                    Ok(()) => {
                        cache_path = Some(dir.path().join(filename));
                        cache_bytes = Some(encoded.len() as u64);
                        prune_cache_dir(dir);
                    }
                    Err(e) => {
                        cache_warning = Some(format!("could not persist seek index: {e}"));
                    }
                }
            }
            Err(e) => {
                cache_warning = Some(format!("could not serialize seek index: {e}"));
            }
        }
    }

    cancel.check()?;
    Ok(SeekIndexLoad {
        index,
        cache_hit: false,
        cache_path,
        cache_bytes,
        cache_warning,
        elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
    })
}

/// One decoded preview frame returned by `ClipScrubber`.
#[derive(Debug, Clone)]
pub struct ScrubFrame {
    pub width: u32,
    pub height: u32,
    pub pts: i64,
    pub ms: i64,
    pub keyframe_aligned: bool,
    pub lru_hit: bool,
    pub rgba: Vec<u8>,
}

struct LruEntry {
    pts: i64,
    prev_pts: Option<i64>,
    rgba: Vec<u8>,
}

/// Warm keyframe-aware and GOP-aware preview scrubber with bounded LRU cache and in-flight preemption.
pub struct ClipScrubber {
    native: NativeScrubber,
    index: SeekIndex,
    preemption: Arc<AtomicU64>,
    buffer: Vec<u8>,
    lru: VecDeque<LruEntry>,
    lru_bytes: usize,
    last_pts: Option<i64>,
}

impl ClipScrubber {
    /// Open a warm preview scrubber bounded inside `max_width x max_height` (defaults `960x540`).
    pub fn open(
        source: &ClipSource,
        index: SeekIndex,
        max_width: u32,
        max_height: u32,
        cancel: Cancellation,
        preemption: Arc<AtomicU64>,
    ) -> Result<Self> {
        let mut native = NativeScrubber::open(
            source.file(),
            source.path(),
            index.stream_index,
            max_width,
            max_height,
            cancel,
        )?;
        native.seed_keyframes(&index.pts, &index.dts, &index.pos)?;
        let cap = (native.dst_width as usize)
            .checked_mul(native.dst_height as usize)
            .and_then(|v| v.checked_mul(4))
            .ok_or_else(|| Error::Invalid("preview frame buffer overflow".into()))?;
        Ok(Self {
            native,
            index,
            preemption,
            buffer: vec![0u8; cap],
            lru: VecDeque::new(),
            lru_bytes: 0,
            last_pts: None,
        })
    }

    pub fn index(&self) -> &SeekIndex {
        &self.index
    }

    pub fn preview_size(&self) -> (u32, u32) {
        (self.native.dst_width, self.native.dst_height)
    }

    pub fn last_pts(&self) -> Option<i64> {
        self.last_pts
    }

    fn lru_get(&mut self, pts: i64) -> Option<Vec<u8>> {
        let pos = self.lru.iter().position(|e| e.pts == pts)?;
        let entry = self.lru.remove(pos)?;
        let pixels = entry.rgba.clone();
        self.lru.push_back(entry);
        Some(pixels)
    }

    fn lru_prev_of(&self, pts: i64) -> Option<i64> {
        self.lru
            .iter()
            .find(|e| e.pts == pts)
            .and_then(|e| e.prev_pts)
    }

    fn lru_insert_current(&mut self, pts: i64, prev_pts: Option<i64>) {
        let frame_bytes = self.buffer.len();
        if frame_bytes > LRU_MAX_BYTES {
            return;
        }
        let mut preserved_prev = prev_pts;
        if let Some(pos) = self.lru.iter().position(|e| e.pts == pts)
            && let Some(old) = self.lru.remove(pos)
        {
            self.lru_bytes = self.lru_bytes.saturating_sub(old.rgba.len());
            if preserved_prev.is_none() {
                preserved_prev = old.prev_pts;
            }
        }
        while self.lru.len() >= LRU_MAX_FRAMES
            || self.lru_bytes.saturating_add(frame_bytes) > LRU_MAX_BYTES
        {
            let Some(evicted) = self.lru.pop_front() else {
                break;
            };
            self.lru_bytes = self.lru_bytes.saturating_sub(evicted.rgba.len());
        }
        self.lru_bytes = self.lru_bytes.saturating_add(frame_bytes);
        self.lru.push_back(LruEntry {
            pts,
            prev_pts: preserved_prev,
            rgba: self.buffer.clone(),
        });
    }

    /// Decode the nearest preceding keyframe for instant interactive scrubbing.
    pub fn scrub_keyframe(&mut self, target_pts: i64, serial: u64) -> Result<ScrubFrame> {
        let (kf_idx, kf_pts) = self
            .index
            .nearest_keyframe_at_or_before(target_pts)
            .ok_or_else(|| Error::Invalid("seek index has no keyframes".into()))?;
        let kf_dts = self.index.keyframe_dts(kf_idx);
        if let Some(cached) = self.lru_get(kf_pts) {
            self.last_pts = Some(kf_pts);
            return Ok(ScrubFrame {
                width: self.native.dst_width,
                height: self.native.dst_height,
                pts: kf_pts,
                ms: self.index.pts_to_ms(kf_pts),
                keyframe_aligned: true,
                lru_hit: true,
                rgba: cached,
            });
        }
        let decoded_pts = self.native.decode(
            false,
            target_pts,
            kf_pts,
            kf_dts,
            self.index.nominal_frame_ticks(),
            Some(&self.preemption),
            serial,
            &mut self.buffer,
        )?;
        self.lru_insert_current(decoded_pts, None);
        self.last_pts = Some(decoded_pts);
        Ok(ScrubFrame {
            width: self.native.dst_width,
            height: self.native.dst_height,
            pts: decoded_pts,
            ms: self.index.pts_to_ms(decoded_pts),
            keyframe_aligned: self.index.is_keyframe(decoded_pts),
            lru_hit: false,
            rgba: self.buffer.clone(),
        })
    }

    /// Decode the exact frame `<= target_pts` (reusing warm GOP state when advancing within a GOP).
    pub fn scrub_exact(&mut self, target_pts: i64, serial: u64) -> Result<ScrubFrame> {
        if let Some(cached) = self.lru_get(target_pts) {
            self.last_pts = Some(target_pts);
            return Ok(ScrubFrame {
                width: self.native.dst_width,
                height: self.native.dst_height,
                pts: target_pts,
                ms: self.index.pts_to_ms(target_pts),
                keyframe_aligned: self.index.is_keyframe(target_pts),
                lru_hit: true,
                rgba: cached,
            });
        }
        let (kf_idx, kf_pts) = self
            .index
            .nearest_keyframe_at_or_before(target_pts)
            .ok_or_else(|| Error::Invalid("seek index has no keyframes".into()))?;
        let kf_dts = self.index.keyframe_dts(kf_idx);
        let decoded_pts = self.native.decode(
            true,
            target_pts,
            kf_pts,
            kf_dts,
            self.index.nominal_frame_ticks(),
            Some(&self.preemption),
            serial,
            &mut self.buffer,
        )?;
        self.lru_insert_current(decoded_pts, None);
        self.last_pts = Some(decoded_pts);
        Ok(ScrubFrame {
            width: self.native.dst_width,
            height: self.native.dst_height,
            pts: decoded_pts,
            ms: self.index.pts_to_ms(decoded_pts),
            keyframe_aligned: self.index.is_keyframe(decoded_pts),
            lru_hit: false,
            rgba: self.buffer.clone(),
        })
    }

    /// Step forward by one presentation frame (VFR-safe; zero re-seek when warm).
    pub fn step_next(&mut self, current_pts: i64, serial: u64) -> Result<ScrubFrame> {
        let decoded_pts = match self.native.step_next(
            current_pts,
            Some(&self.preemption),
            serial,
            &mut self.buffer,
        ) {
            Ok(pts) => pts,
            Err(Error::Preempted) => return Err(Error::Preempted),
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(_) => {
                // Re-sync warm state at current_pts first, then step 1 frame.
                let (kf_idx, kf_pts) = self
                    .index
                    .nearest_keyframe_at_or_before(current_pts)
                    .ok_or_else(|| Error::Invalid("seek index has no keyframes".into()))?;
                let kf_dts = self.index.keyframe_dts(kf_idx);
                let synced_pts = self.native.decode(
                    true,
                    current_pts,
                    kf_pts,
                    kf_dts,
                    self.index.nominal_frame_ticks(),
                    Some(&self.preemption),
                    serial,
                    &mut self.buffer,
                )?;
                match self.native.step_next(
                    synced_pts,
                    Some(&self.preemption),
                    serial,
                    &mut self.buffer,
                ) {
                    Ok(pts) => pts,
                    Err(Error::Preempted) => return Err(Error::Preempted),
                    Err(Error::Cancelled) => return Err(Error::Cancelled),
                    Err(_) => synced_pts,
                }
            }
        };
        let prev_link = (decoded_pts > current_pts).then_some(current_pts);
        self.lru_insert_current(decoded_pts, prev_link);
        self.last_pts = Some(decoded_pts);
        Ok(ScrubFrame {
            width: self.native.dst_width,
            height: self.native.dst_height,
            pts: decoded_pts,
            ms: self.index.pts_to_ms(decoded_pts),
            keyframe_aligned: self.index.is_keyframe(decoded_pts),
            lru_hit: false,
            rgba: self.buffer.clone(),
        })
    }

    /// Step backward by one presentation frame (VFR-safe; checks LRU cache first).
    pub fn step_prev(&mut self, current_pts: i64, serial: u64) -> Result<ScrubFrame> {
        if let Some(known_prev) = self.lru_prev_of(current_pts)
            && let Some(cached) = self.lru_get(known_prev)
        {
            self.last_pts = Some(known_prev);
            return Ok(ScrubFrame {
                width: self.native.dst_width,
                height: self.native.dst_height,
                pts: known_prev,
                ms: self.index.pts_to_ms(known_prev),
                keyframe_aligned: self.index.is_keyframe(known_prev),
                lru_hit: true,
                rgba: cached,
            });
        }
        let (prev_kf_idx, prev_kf) = self
            .index
            .prev_keyframe_with_index(current_pts)
            .or_else(|| self.index.pts.first().copied().map(|p| (0, p)))
            .ok_or_else(|| Error::Invalid("seek index has no keyframes".into()))?;
        let prev_kf_dts = self.index.keyframe_dts(prev_kf_idx);
        let decoded_pts = self.native.step_prev(
            current_pts,
            prev_kf,
            prev_kf_dts,
            Some(&self.preemption),
            serial,
            &mut self.buffer,
        )?;
        if decoded_pts < current_pts
            && let Some(cur_entry) = self.lru.iter_mut().find(|e| e.pts == current_pts)
        {
            cur_entry.prev_pts = Some(decoded_pts);
        }
        self.lru_insert_current(decoded_pts, None);
        self.last_pts = Some(decoded_pts);
        Ok(ScrubFrame {
            width: self.native.dst_width,
            height: self.native.dst_height,
            pts: decoded_pts,
            ms: self.index.pts_to_ms(decoded_pts),
            keyframe_aligned: self.index.is_keyframe(decoded_pts),
            lru_hit: false,
            rgba: self.buffer.clone(),
        })
    }

    /// Expose preemption serial counter for direct callers.
    pub fn preemption(&self) -> &Arc<AtomicU64> {
        &self.preemption
    }
}

/// Update preemption serial cleanly.
pub fn set_preempt_serial(counter: &AtomicU64, serial: u64) {
    counter.store(serial, Ordering::Release);
}
