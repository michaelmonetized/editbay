//! Verified Kdenlive 26.08.3 / MLT 7.42.0 project format 1.1 clip hand-off,
//! sidecar markers, manifest generation, and atomic bundle orchestration.

use editbay_core::{
    ClipCutMode, ClipMark, FrameRate, TimeBase, clip_output_filename, sanitize_slug,
};
use editbay_media::{
    Cancellation,
    atomic_fs::PinnedDir,
    clip_extract::{
        ClipBatchReceipt, ClipExportItem, ClipExportItemReceipt, ClipExportPlan,
        ClipExportProgress, run_clip_batch,
    },
    clip_index::{ClipSource, SeekIndex},
};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    io::Write,
    path::{Path, PathBuf},
};
use uuid::Uuid;

/// Hard upper bound on generated Kdenlive XML, sidecar markers, or manifest payloads.
pub const MAX_INTERCHANGE_BYTES: usize = 32 * 1024 * 1024;

/// Typed error for Kdenlive hand-off and bundle publication.
#[derive(Debug)]
pub enum KdenliveError {
    Invalid(String),
    SizeLimit(String),
    Exists(PathBuf),
    Media(editbay_media::Error),
    Document(editbay_core::Error),
    Io(std::io::Error),
    Json(serde_json::Error),
}

impl fmt::Display for KdenliveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(msg) => write!(f, "invalid Kdenlive hand-off: {msg}"),
            Self::SizeLimit(msg) => write!(f, "Kdenlive output exceeds size budget: {msg}"),
            Self::Exists(path) => write!(f, "output already exists: {}", path.display()),
            Self::Media(err) => write!(f, "{err}"),
            Self::Document(err) => write!(f, "{err}"),
            Self::Io(err) => write!(f, "filesystem: {err}"),
            Self::Json(err) => write!(f, "JSON serialization: {err}"),
        }
    }
}

impl std::error::Error for KdenliveError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Media(e) => Some(e),
            Self::Document(e) => Some(e),
            Self::Io(e) => Some(e),
            Self::Json(e) => Some(e),
            _ => None,
        }
    }
}

impl From<editbay_media::Error> for KdenliveError {
    fn from(err: editbay_media::Error) -> Self {
        match err {
            editbay_media::Error::Exists(p) => Self::Exists(p),
            other => Self::Media(other),
        }
    }
}

impl From<editbay_core::Error> for KdenliveError {
    fn from(err: editbay_core::Error) -> Self {
        Self::Document(err)
    }
}

impl From<std::io::Error> for KdenliveError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<serde_json::Error> for KdenliveError {
    fn from(err: serde_json::Error) -> Self {
        Self::Json(err)
    }
}

pub type KdenliveResult<T> = std::result::Result<T, KdenliveError>;

/// Structured XML 1.0 writer that rejects illegal control characters and escapes all
/// attribute values and text content (never using CDATA or raw string interpolation).
struct XmlWriter {
    buf: Vec<u8>,
}

impl XmlWriter {
    fn new() -> Self {
        let mut buf = Vec::with_capacity(8192);
        buf.extend_from_slice(b"<?xml version=\"1.0\" encoding=\"utf-8\"?>\n");
        Self { buf }
    }

    fn check_xml_text(s: &str) -> KdenliveResult<()> {
        for ch in s.chars() {
            let code = ch as u32;
            let illegal =
                matches!(code, 0x00..=0x08 | 0x0B | 0x0C | 0x0E..=0x1F | 0x7F | 0xFFFE | 0xFFFF);
            if illegal {
                return Err(KdenliveError::Invalid(format!(
                    "XML 1.0 illegal control character U+{code:04X}"
                )));
            }
        }
        Ok(())
    }

    fn check_budget(&self, extra: usize) -> KdenliveResult<()> {
        if self.buf.len().saturating_add(extra) > MAX_INTERCHANGE_BYTES {
            return Err(KdenliveError::SizeLimit(format!(
                "XML payload exceeds {MAX_INTERCHANGE_BYTES} bytes"
            )));
        }
        Ok(())
    }

    fn push_raw(&mut self, s: &str) -> KdenliveResult<()> {
        self.check_budget(s.len())?;
        self.buf.extend_from_slice(s.as_bytes());
        Ok(())
    }

    fn push_escaped(&mut self, s: &str) -> KdenliveResult<()> {
        Self::check_xml_text(s)?;
        self.check_budget(s.len())?;
        for ch in s.chars() {
            match ch {
                '&' => self.push_raw("&amp;")?,
                '<' => self.push_raw("&lt;")?,
                '>' => self.push_raw("&gt;")?,
                '"' => self.push_raw("&quot;")?,
                '\'' => self.push_raw("&apos;")?,
                '\r' => self.push_raw("&#xD;")?,
                c => {
                    let mut tmp = [0u8; 4];
                    self.push_raw(c.encode_utf8(&mut tmp))?;
                }
            }
        }
        Ok(())
    }

    fn indent(&mut self, depth: usize) -> KdenliveResult<()> {
        for _ in 0..depth {
            self.push_raw(" ")?;
        }
        Ok(())
    }

    fn open_tag(&mut self, depth: usize, name: &str, attrs: &[(&str, &str)]) -> KdenliveResult<()> {
        self.indent(depth)?;
        self.push_raw("<")?;
        self.push_raw(name)?;
        for (k, v) in attrs {
            self.push_raw(" ")?;
            self.push_raw(k)?;
            self.push_raw("=\"")?;
            self.push_escaped(v)?;
            self.push_raw("\"")?;
        }
        self.push_raw(">\n")
    }

    fn empty_tag(
        &mut self,
        depth: usize,
        name: &str,
        attrs: &[(&str, &str)],
    ) -> KdenliveResult<()> {
        self.indent(depth)?;
        self.push_raw("<")?;
        self.push_raw(name)?;
        for (k, v) in attrs {
            self.push_raw(" ")?;
            self.push_raw(k)?;
            self.push_raw("=\"")?;
            self.push_escaped(v)?;
            self.push_raw("\"")?;
        }
        self.push_raw("/>\n")
    }

    fn close_tag(&mut self, depth: usize, name: &str) -> KdenliveResult<()> {
        self.indent(depth)?;
        self.push_raw("</")?;
        self.push_raw(name)?;
        self.push_raw(">\n")
    }

    fn property(&mut self, depth: usize, name: &str, value: &str) -> KdenliveResult<()> {
        self.indent(depth)?;
        self.push_raw("<property name=\"")?;
        self.push_escaped(name)?;
        self.push_raw("\">")?;
        self.push_escaped(value)?;
        self.push_raw("</property>\n")
    }

    fn finish(self) -> KdenliveResult<Vec<u8>> {
        if self.buf.len() > MAX_INTERCHANGE_BYTES {
            return Err(KdenliveError::SizeLimit(format!(
                "XML payload exceeds {MAX_INTERCHANGE_BYTES} bytes"
            )));
        }
        Ok(self.buf)
    }
}

/// Kdenlive guide entry serialized into `kdenlive:sequenceproperties.guides`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct KdenliveGuide {
    comment: String,
    pos: i64,
    #[serde(rename = "type")]
    kind: u8,
}

/// Kdenlive AVSplit group entry serialized into `kdenlive:sequenceproperties.groups`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct KdenliveGroup {
    children: Vec<KdenliveGroupChild>,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct KdenliveGroupChild {
    data: String,
    leaf: String,
    #[serde(rename = "type")]
    kind: String,
}

/// Kdenlive sidecar marker entry (`*.kdenlive-markers.json`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct KdenliveMarker {
    pub pos: i64,
    pub duration: i64,
    pub comment: String,
    #[serde(rename = "type")]
    pub kind: u8,
}

/// Top-level manifest written alongside extracted clips (`clip-manifest.json`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ClipBundleManifest {
    pub schema_version: u32,
    pub project_name: String,
    pub project_slug: String,
    pub kdenlive_project: Option<String>,
    pub kdenlive_markers: Option<String>,
    pub batch: ClipBatchReceipt,
}

/// Options controlling `export_clip_bundle`.
#[derive(Debug, Clone)]
pub struct ClipBundleOptions {
    pub project_name: String,
    pub mode_override: Option<ClipCutMode>,
    pub jobs: usize,
    pub write_kdenlive: bool,
    pub markers_only: bool,
}

/// Verified outputs emitted by `export_clip_bundle`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ClipBundleReceipt {
    pub output_dir: PathBuf,
    pub clips_dir: Option<PathBuf>,
    pub kdenlive_project: Option<PathBuf>,
    pub kdenlive_markers: Option<PathBuf>,
    pub manifest_path: Option<PathBuf>,
    pub batch: Option<ClipBatchReceipt>,
    pub marker_count: usize,
}

fn gcd_u32(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a.max(1)
}

fn validate_frame_rate(fps: FrameRate) -> KdenliveResult<()> {
    if fps.numerator == 0 || fps.denominator == 0 {
        return Err(KdenliveError::Invalid(
            "frame rate numerator and denominator must be non-zero".into(),
        ));
    }
    Ok(())
}

fn standard_mlt_profile(
    width: u32,
    height: u32,
    fps: FrameRate,
) -> Option<(&'static str, &'static str)> {
    let fps_tag = match (fps.numerator, fps.denominator) {
        (24000, 1001) => "2398",
        (24, 1) => "24",
        (25, 1) => "25",
        (30000, 1001) => "2997",
        (30, 1) => "30",
        (50, 1) => "50",
        (60000, 1001) => "5994",
        (60, 1) => "60",
        _ => return None,
    };
    match (width, height, fps_tag) {
        (1920, 1080, "2398") => Some(("atsc_1080p_2398", "HD 1080p 23.98 fps")),
        (1920, 1080, "24") => Some(("atsc_1080p_24", "HD 1080p 24 fps")),
        (1920, 1080, "25") => Some(("atsc_1080p_25", "HD 1080p 25 fps")),
        (1920, 1080, "2997") => Some(("atsc_1080p_2997", "HD 1080p 29.97 fps")),
        (1920, 1080, "30") => Some(("atsc_1080p_30", "HD 1080p 30 fps")),
        (1920, 1080, "50") => Some(("atsc_1080p_50", "HD 1080p 50 fps")),
        (1920, 1080, "5994") => Some(("atsc_1080p_5994", "HD 1080p 59.94 fps")),
        (1920, 1080, "60") => Some(("atsc_1080p_60", "HD 1080p 60 fps")),
        (1280, 720, "2398") => Some(("atsc_720p_2398", "HD 720p 23.98 fps")),
        (1280, 720, "24") => Some(("atsc_720p_24", "HD 720p 24 fps")),
        (1280, 720, "25") => Some(("atsc_720p_25", "HD 720p 25 fps")),
        (1280, 720, "2997") => Some(("atsc_720p_2997", "HD 720p 29.97 fps")),
        (1280, 720, "30") => Some(("atsc_720p_30", "HD 720p 30 fps")),
        (1280, 720, "50") => Some(("atsc_720p_50", "HD 720p 50 fps")),
        (1280, 720, "5994") => Some(("atsc_720p_5994", "HD 720p 59.94 fps")),
        (1280, 720, "60") => Some(("atsc_720p_60", "HD 720p 60 fps")),
        (2560, 1440, "2398") => Some(("qhd_1440p_2398", "2.5K QHD 1440p 23.98 fps")),
        (2560, 1440, "24") => Some(("qhd_1440p_24", "2.5K QHD 1440p 24 fps")),
        (2560, 1440, "25") => Some(("qhd_1440p_25", "2.5K QHD 1440p 25 fps")),
        (2560, 1440, "2997") => Some(("qhd_1440p_2997", "2.5K QHD 1440p 29.97 fps")),
        (2560, 1440, "30") => Some(("qhd_1440p_30", "2.5K QHD 1440p 30 fps")),
        (2560, 1440, "50") => Some(("qhd_1440p_50", "2.5K QHD 1440p 50 fps")),
        (2560, 1440, "5994") => Some(("qhd_1440p_5994", "2.5K QHD 1440p 59.94 fps")),
        (2560, 1440, "60") => Some(("qhd_1440p_60", "2.5K QHD 1440p 60 fps")),
        (3840, 2160, "2398") => Some(("uhd_2160p_2398", "4K UHD 2160p 23.98 fps")),
        (3840, 2160, "24") => Some(("uhd_2160p_24", "4K UHD 2160p 24 fps")),
        (3840, 2160, "25") => Some(("uhd_2160p_25", "4K UHD 2160p 25 fps")),
        (3840, 2160, "2997") => Some(("uhd_2160p_2997", "4K UHD 2160p 29.97 fps")),
        (3840, 2160, "30") => Some(("uhd_2160p_30", "4K UHD 2160p 30 fps")),
        (3840, 2160, "50") => Some(("uhd_2160p_50", "4K UHD 2160p 50 fps")),
        (3840, 2160, "5994") => Some(("uhd_2160p_5994", "4K UHD 2160p 59.94 fps")),
        (3840, 2160, "60") => Some(("uhd_2160p_60", "4K UHD 2160p 60 fps")),
        (1080, 1920, "30") => Some(("vertical_hd_30", "Vertical HD 30 fps")),
        (1080, 1920, "60") => Some(("vertical_hd_60", "Vertical HD 60 fps")),
        (1080, 1080, "30") => Some(("square_1080p_30", "Square 1080p 30 fps")),
        (1080, 1080, "60") => Some(("square_1080p_60", "Square 1080p 60 fps")),
        _ => None,
    }
}

/// Exact `i128` rational conversion from ticks in `tb` to rounded frame count at `fps`.
pub fn ticks_to_frames(ticks: i64, tb: TimeBase, fps: FrameRate) -> KdenliveResult<i64> {
    tb.validate()?;
    validate_frame_rate(fps)?;
    let num = i128::from(ticks)
        .checked_mul(i128::from(tb.numerator))
        .and_then(|v| v.checked_mul(i128::from(fps.numerator)))
        .ok_or_else(|| KdenliveError::Invalid("frame conversion numerator overflow".into()))?;
    let den = i128::from(tb.denominator)
        .checked_mul(i128::from(fps.denominator))
        .ok_or_else(|| KdenliveError::Invalid("frame conversion denominator overflow".into()))?;
    if den <= 0 {
        return Err(KdenliveError::Invalid(
            "invalid rational denominator".into(),
        ));
    }
    let rounded = if num >= 0 {
        (num + den / 2) / den
    } else {
        (num - den / 2) / den
    };
    i64::try_from(rounded).map_err(|_| KdenliveError::Invalid("frame count overflow".into()))
}

fn clip_length_frames(receipt: &ClipExportItemReceipt, seq_fps: FrameRate) -> KdenliveResult<i64> {
    let from_dur = ticks_to_frames(receipt.out_duration_ticks, receipt.out_time_base, seq_fps)?;
    let frames = from_dur.max(1);
    Ok(frames)
}

fn validate_relative_clip_path(rel: &str) -> KdenliveResult<()> {
    if rel.is_empty()
        || rel.starts_with('/')
        || rel.contains('\\')
        || rel.contains(':')
        || rel.contains('\0')
        || rel
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(KdenliveError::Invalid(format!(
            "clip path must be a safe relative POSIX path: {rel:?}"
        )));
    }
    XmlWriter::check_xml_text(rel)
}

fn marker_comment(name: &str, notes: &str) -> String {
    let n = name.trim();
    let extra = notes.trim();
    if extra.is_empty() {
        n.to_string()
    } else {
        format!("{n} — {extra}")
    }
}

/// Pure serializer producing an exact Kdenlive project format 1.1 (MLT 7.42.0 XML) document
/// from verified batch clip receipts.
///
/// Omits `<mlt root>`, uses strictly relative clip paths (`clips/NNN_slug.mp4`), separates V1
/// and A1 `<chain>` clones, guards `AVSplit` against video-only `<blank>` clips, places guides
/// on the sequence `<tractor>`, and keeps the wrapper `<tractor>` last.
pub fn render_kdenlive_xml(
    project_name: &str,
    batch: &ClipBatchReceipt,
    sequence_uuid: Uuid,
    document_id: u64,
) -> KdenliveResult<Vec<u8>> {
    if batch.items.is_empty() {
        return Err(KdenliveError::Invalid(
            "cannot render Kdenlive project with zero clips".into(),
        ));
    }
    XmlWriter::check_xml_text(project_name)?;

    let first = &batch.items[0];
    let width = if first.out_width % 2 == 1 {
        first
            .out_width
            .checked_add(1)
            .ok_or_else(|| KdenliveError::Invalid("clip width overflow".into()))?
    } else {
        first.out_width
    };
    let height = if first.out_height % 2 == 1 {
        first
            .out_height
            .checked_add(1)
            .ok_or_else(|| KdenliveError::Invalid("clip height overflow".into()))?
    } else {
        first.out_height
    };
    if width == 0 || height == 0 {
        return Err(KdenliveError::Invalid(
            "clip dimensions must be positive".into(),
        ));
    }
    let fps = batch.source_frame_rate;
    validate_frame_rate(fps)?;
    let g = gcd_u32(width, height);
    let dar_num = width / g;
    let dar_den = height / g;

    let mut clip_lengths = Vec::with_capacity(batch.items.len());
    let mut total_frames = 0i64;
    let mut any_audio = false;
    for item in &batch.items {
        validate_relative_clip_path(&item.relative_path)?;
        XmlWriter::check_xml_text(&item.name)?;
        XmlWriter::check_xml_text(&item.notes)?;
        XmlWriter::check_xml_text(&item.sha256)?;
        let len = clip_length_frames(item, fps)?;
        clip_lengths.push(len);
        total_frames = total_frames
            .checked_add(len)
            .ok_or_else(|| KdenliveError::Invalid("timeline duration overflow".into()))?;
        if item.has_audio {
            any_audio = true;
        }
    }
    let total_out = total_frames.saturating_sub(1);
    let seq_uuid = format!("{{{sequence_uuid}}}");

    let mut guides = Vec::with_capacity(batch.items.len());
    let mut groups = Vec::new();
    let mut cursor = 0i64;
    for (item, &len) in batch.items.iter().zip(&clip_lengths) {
        guides.push(KdenliveGuide {
            comment: marker_comment(&item.name, &item.notes),
            pos: cursor,
            kind: item.color.min(8),
        });
        if item.has_audio {
            // 0-based timeline track indices excluding black_track: "0:<pos>" = A1, "1:<pos>" = V1.
            groups.push(KdenliveGroup {
                children: vec![
                    KdenliveGroupChild {
                        data: format!("0:{cursor}"),
                        leaf: "clip".into(),
                        kind: "Leaf".into(),
                    },
                    KdenliveGroupChild {
                        data: format!("1:{cursor}"),
                        leaf: "clip".into(),
                        kind: "Leaf".into(),
                    },
                ],
                kind: "AVSplit".into(),
            });
        }
        cursor += len;
    }

    let guides_json = serde_json::to_string(&guides)?;
    let groups_json = serde_json::to_string(&groups)?;

    let mut xml = XmlWriter::new();
    // Root <mlt> intentionally omits `root` so moved bundles resolve relative to the .kdenlive file.
    xml.open_tag(
        0,
        "mlt",
        &[
            ("LC_NUMERIC", "C"),
            ("producer", "main_bin"),
            ("version", "7.42.0"),
        ],
    )?;

    let w_s = width.to_string();
    let h_s = height.to_string();
    let dar_num_s = dar_num.to_string();
    let dar_den_s = dar_den.to_string();
    let fps_num_s = fps.numerator.to_string();
    let fps_den_s = fps.denominator.to_string();
    let std_profile = standard_mlt_profile(width, height, fps);
    let profile_desc = match std_profile {
        Some((_, desc)) => desc.to_string(),
        None if fps.denominator == 1 => format!("{width}x{height} {}fps", fps.numerator),
        None => format!("{width}x{height} {}/{}fps", fps.numerator, fps.denominator),
    };
    xml.empty_tag(
        1,
        "profile",
        &[
            ("description", &profile_desc),
            ("width", &w_s),
            ("height", &h_s),
            ("progressive", "1"),
            ("sample_aspect_num", "1"),
            ("sample_aspect_den", "1"),
            ("display_aspect_num", &dar_num_s),
            ("display_aspect_den", &dar_den_s),
            ("frame_rate_num", &fps_num_s),
            ("frame_rate_den", &fps_den_s),
            ("colorspace", "709"),
        ],
    )?;

    let total_len_s = total_frames.to_string();
    let total_out_s = total_out.to_string();

    // 1. Background black_track producer
    xml.open_tag(
        1,
        "producer",
        &[("id", "black_track"), ("in", "0"), ("out", &total_out_s)],
    )?;
    xml.property(2, "length", &total_len_s)?;
    xml.property(2, "eof", "pause")?;
    xml.property(2, "resource", "black")?;
    xml.property(2, "aspect_ratio", "1")?;
    xml.property(2, "mlt_image_format", "rgba")?;
    xml.property(2, "set.test_audio", "0")?;
    xml.property(2, "mlt_service", "color")?;
    xml.close_tag(1, "producer")?;

    // 2. Bin chains (declared before main_bin)
    for (idx, (item, &len)) in batch.items.iter().zip(&clip_lengths).enumerate() {
        let chain_id = format!("chain{}", idx + 1);
        let kdenlive_id = (idx + 4).to_string();
        let len_s = len.to_string();
        let out_s = len.saturating_sub(1).to_string();
        let clip_type = if item.has_audio { "0" } else { "2" };
        let file_size_s = item.file_bytes.to_string();
        let short_hash: String = item.sha256.chars().take(16).collect();

        xml.open_tag(
            1,
            "chain",
            &[("id", &chain_id), ("in", "0"), ("out", &out_s)],
        )?;
        xml.property(2, "length", &len_s)?;
        xml.property(2, "eof", "pause")?;
        xml.property(2, "resource", &item.relative_path)?;
        xml.property(2, "mlt_service", "avformat-novalidate")?;
        xml.property(2, "kdenlive:id", &kdenlive_id)?;
        xml.property(2, "kdenlive:clipname", &item.name)?;
        xml.property(2, "kdenlive:clip_type", clip_type)?;
        xml.property(2, "kdenlive:originalurl", &item.relative_path)?;
        xml.property(2, "kdenlive:file_size", &file_size_s)?;
        xml.property(2, "kdenlive:file_hash", &short_hash)?;
        xml.close_tag(1, "chain")?;
    }

    // 3. Separate timeline chain clones for V1 and A1
    for (idx, (item, &len)) in batch.items.iter().zip(&clip_lengths).enumerate() {
        let kdenlive_id = (idx + 4).to_string();
        let len_s = len.to_string();
        let out_s = len.saturating_sub(1).to_string();
        let clip_type = if item.has_audio { "0" } else { "2" };

        let v_id = format!("chain_v{}", idx + 1);
        xml.open_tag(1, "chain", &[("id", &v_id), ("in", "0"), ("out", &out_s)])?;
        xml.property(2, "length", &len_s)?;
        xml.property(2, "eof", "pause")?;
        xml.property(2, "resource", &item.relative_path)?;
        xml.property(2, "mlt_service", "avformat-novalidate")?;
        xml.property(2, "audio_index", "-1")?;
        xml.property(2, "video_index", "0")?;
        xml.property(2, "set.test_audio", "1")?;
        xml.property(2, "set.test_image", "0")?;
        xml.property(2, "kdenlive:id", &kdenlive_id)?;
        xml.property(2, "kdenlive:clipname", &item.name)?;
        xml.property(2, "kdenlive:clip_type", clip_type)?;
        xml.close_tag(1, "chain")?;

        if item.has_audio {
            let a_id = format!("chain_a{}", idx + 1);
            xml.open_tag(1, "chain", &[("id", &a_id), ("in", "0"), ("out", &out_s)])?;
            xml.property(2, "length", &len_s)?;
            xml.property(2, "eof", "pause")?;
            xml.property(2, "resource", &item.relative_path)?;
            xml.property(2, "mlt_service", "avformat-novalidate")?;
            xml.property(2, "video_index", "-1")?;
            xml.property(2, "set.test_image", "1")?;
            xml.property(2, "set.test_audio", "0")?;
            xml.property(2, "kdenlive:id", &kdenlive_id)?;
            xml.property(2, "kdenlive:clipname", &item.name)?;
            xml.property(2, "kdenlive:clip_type", "0")?;
            xml.close_tag(1, "chain")?;
        }
    }

    // 4. Audio track A1 (dual-playlist + track tractor0)
    xml.open_tag(1, "playlist", &[("id", "playlist0")])?;
    xml.property(2, "kdenlive:audio_track", "1")?;
    for (idx, (item, &len)) in batch.items.iter().zip(&clip_lengths).enumerate() {
        let len_s = len.to_string();
        let out_s = len.saturating_sub(1).to_string();
        if item.has_audio {
            let a_id = format!("chain_a{}", idx + 1);
            let kdenlive_id = (idx + 4).to_string();
            xml.open_tag(
                2,
                "entry",
                &[("producer", &a_id), ("in", "0"), ("out", &out_s)],
            )?;
            xml.property(3, "kdenlive:id", &kdenlive_id)?;
            xml.close_tag(2, "entry")?;
        } else {
            xml.empty_tag(2, "blank", &[("length", &len_s)])?;
        }
    }
    xml.close_tag(1, "playlist")?;

    xml.open_tag(1, "playlist", &[("id", "playlist1")])?;
    xml.property(2, "kdenlive:audio_track", "1")?;
    xml.close_tag(1, "playlist")?;

    xml.open_tag(
        1,
        "tractor",
        &[("id", "tractor0"), ("in", "0"), ("out", &total_out_s)],
    )?;
    xml.property(2, "kdenlive:audio_track", "1")?;
    xml.property(2, "kdenlive:trackheight", "67")?;
    xml.property(2, "kdenlive:timeline_active", "1")?;
    xml.property(2, "kdenlive:collapsed", "0")?;
    xml.empty_tag(2, "property", &[("name", "kdenlive:thumbs_format")])?;
    xml.empty_tag(2, "property", &[("name", "kdenlive:audio_rec")])?;
    xml.empty_tag(2, "track", &[("hide", "video"), ("producer", "playlist0")])?;
    xml.empty_tag(2, "track", &[("hide", "video"), ("producer", "playlist1")])?;
    xml.close_tag(1, "tractor")?;

    // 5. Video track V1 (dual-playlist + track tractor1)
    xml.open_tag(1, "playlist", &[("id", "playlist2")])?;
    for (idx, (_, &len)) in batch.items.iter().zip(&clip_lengths).enumerate() {
        let v_id = format!("chain_v{}", idx + 1);
        let out_s = len.saturating_sub(1).to_string();
        let kdenlive_id = (idx + 4).to_string();
        xml.open_tag(
            2,
            "entry",
            &[("producer", &v_id), ("in", "0"), ("out", &out_s)],
        )?;
        xml.property(3, "kdenlive:id", &kdenlive_id)?;
        xml.close_tag(2, "entry")?;
    }
    xml.close_tag(1, "playlist")?;

    xml.empty_tag(1, "playlist", &[("id", "playlist3")])?;

    xml.open_tag(
        1,
        "tractor",
        &[("id", "tractor1"), ("in", "0"), ("out", &total_out_s)],
    )?;
    xml.property(2, "kdenlive:trackheight", "67")?;
    xml.property(2, "kdenlive:timeline_active", "1")?;
    xml.property(2, "kdenlive:collapsed", "0")?;
    xml.empty_tag(2, "property", &[("name", "kdenlive:thumbs_format")])?;
    xml.empty_tag(2, "property", &[("name", "kdenlive:audio_rec")])?;
    xml.empty_tag(2, "track", &[("hide", "audio"), ("producer", "playlist2")])?;
    xml.empty_tag(2, "track", &[("hide", "audio"), ("producer", "playlist3")])?;
    xml.close_tag(1, "tractor")?;

    // 6. Sequence tractor (declared BEFORE main_bin)
    xml.open_tag(
        1,
        "tractor",
        &[("id", &seq_uuid), ("in", "0"), ("out", &total_out_s)],
    )?;
    xml.property(2, "kdenlive:duration", &total_len_s)?;
    xml.property(2, "kdenlive:maxduration", &total_len_s)?;
    xml.property(2, "kdenlive:clipname", "Sequence 1")?;
    xml.empty_tag(2, "property", &[("name", "kdenlive:description")])?;
    xml.property(2, "kdenlive:uuid", &seq_uuid)?;
    xml.property(2, "kdenlive:producer_type", "17")?;
    xml.property(2, "kdenlive:id", "3")?;
    xml.property(2, "kdenlive:clip_type", "0")?;
    xml.property(2, "kdenlive:sequenceproperties.activeTrack", "1")?;
    xml.property(2, "kdenlive:sequenceproperties.documentuuid", &seq_uuid)?;
    xml.property(
        2,
        "kdenlive:sequenceproperties.hasAudio",
        if any_audio { "1" } else { "0" },
    )?;
    xml.property(2, "kdenlive:sequenceproperties.hasVideo", "1")?;
    xml.property(2, "kdenlive:sequenceproperties.position", "0")?;
    xml.property(2, "kdenlive:sequenceproperties.tracksCount", "2")?;
    xml.property(2, "kdenlive:sequenceproperties.guides", &guides_json)?;
    xml.property(2, "kdenlive:sequenceproperties.groups", &groups_json)?;
    xml.empty_tag(2, "track", &[("producer", "black_track")])?;
    xml.empty_tag(2, "track", &[("producer", "tractor0")])?;
    xml.empty_tag(2, "track", &[("producer", "tractor1")])?;

    xml.open_tag(2, "transition", &[("id", "transition0")])?;
    xml.property(3, "a_track", "0")?;
    xml.property(3, "b_track", "1")?;
    xml.property(3, "mlt_service", "mix")?;
    xml.property(3, "kdenlive_id", "mix")?;
    xml.property(3, "internal_added", "237")?;
    xml.property(3, "always_active", "1")?;
    xml.property(3, "sum", "1")?;
    xml.close_tag(2, "transition")?;

    xml.open_tag(2, "transition", &[("id", "transition1")])?;
    xml.property(3, "a_track", "0")?;
    xml.property(3, "b_track", "2")?;
    xml.property(3, "compositing", "0")?;
    xml.property(3, "distort", "0")?;
    xml.property(3, "rotate_center", "0")?;
    xml.property(3, "mlt_service", "qtblend")?;
    xml.property(3, "kdenlive_id", "qtblend")?;
    xml.property(3, "internal_added", "237")?;
    xml.property(3, "always_active", "1")?;
    xml.close_tag(2, "transition")?;
    xml.close_tag(1, "tractor")?;

    // 7. main_bin playlist (with xml_retain=1)
    let doc_id_s = document_id.to_string();
    xml.open_tag(1, "playlist", &[("id", "main_bin")])?;
    xml.property(2, "kdenlive:folder.-1.2", "Sequences")?;
    xml.property(2, "kdenlive:sequenceFolder", "2")?;
    xml.property(2, "kdenlive:docproperties.activetimeline", &seq_uuid)?;
    xml.property(2, "kdenlive:docproperties.audioChannels", "2")?;
    xml.property(2, "kdenlive:docproperties.decimalPoint", ".")?;
    xml.property(2, "kdenlive:docproperties.documentid", &doc_id_s)?;
    xml.property(2, "kdenlive:docproperties.kdenliveversion", "26.08.3")?;
    xml.property(2, "kdenlive:docproperties.opensequences", &seq_uuid)?;
    if let Some((profile_name, _)) = std_profile {
        xml.property(2, "kdenlive:docproperties.profile", profile_name)?;
    }
    xml.property(2, "kdenlive:docproperties.uuid", &seq_uuid)?;
    xml.property(2, "kdenlive:docproperties.version", "1.1")?;
    xml.property(2, "kdenlive:docmetadata.title", project_name)?;
    xml.property(2, "xml_retain", "1")?;
    xml.empty_tag(
        2,
        "entry",
        &[("producer", &seq_uuid), ("in", "0"), ("out", &total_out_s)],
    )?;
    for (idx, &len) in clip_lengths.iter().enumerate() {
        let chain_id = format!("chain{}", idx + 1);
        let out_s = len.saturating_sub(1).to_string();
        xml.empty_tag(
            2,
            "entry",
            &[("producer", &chain_id), ("in", "0"), ("out", &out_s)],
        )?;
    }
    xml.close_tag(1, "playlist")?;

    // 8. Final wrapper tractor LAST
    xml.open_tag(
        1,
        "tractor",
        &[("id", "tractor2"), ("in", "0"), ("out", &total_out_s)],
    )?;
    xml.property(2, "kdenlive:projectTractor", "1")?;
    xml.property(2, "global_feed", "1")?;
    xml.empty_tag(
        2,
        "track",
        &[("producer", &seq_uuid), ("in", "0"), ("out", &total_out_s)],
    )?;
    xml.close_tag(1, "tractor")?;

    xml.close_tag(0, "mlt")?;
    xml.finish()
}

/// Pure serializer for Kdenlive sidecar markers (`*.kdenlive-markers.json`),
/// anchored to `(start_tick - source_first_pts)` in the declared rational FPS.
pub fn render_kdenlive_markers(
    marks: &[ClipMark],
    source_first_pts: i64,
    fps: FrameRate,
) -> KdenliveResult<Vec<u8>> {
    validate_frame_rate(fps)?;
    let mut markers = Vec::with_capacity(marks.len());
    for mark in marks {
        let start_rel = mark
            .start_tick
            .checked_sub(source_first_pts)
            .ok_or_else(|| KdenliveError::Invalid("marker start tick underflow".into()))?;
        let end_rel = mark
            .end_tick
            .checked_sub(source_first_pts)
            .ok_or_else(|| KdenliveError::Invalid("marker end tick underflow".into()))?;
        let start_frame = ticks_to_frames(start_rel, mark.time_base, fps)?.max(0);
        let end_frame = ticks_to_frames(end_rel, mark.time_base, fps)?;
        let duration = end_frame.saturating_sub(start_frame).max(1);
        markers.push(KdenliveMarker {
            pos: start_frame,
            duration,
            comment: marker_comment(&mark.name, &mark.notes),
            kind: mark.color.min(8),
        });
    }
    let bytes = serde_json::to_vec_pretty(&markers)?;
    if bytes.len() > MAX_INTERCHANGE_BYTES {
        return Err(KdenliveError::SizeLimit(format!(
            "markers JSON exceeds {MAX_INTERCHANGE_BYTES} bytes"
        )));
    }
    Ok(bytes)
}

/// Pure serializer for `clip-manifest.json`.
pub fn render_clip_manifest(manifest: &ClipBundleManifest) -> KdenliveResult<Vec<u8>> {
    let bytes = serde_json::to_vec_pretty(manifest)?;
    if bytes.len() > MAX_INTERCHANGE_BYTES {
        return Err(KdenliveError::SizeLimit(format!(
            "manifest JSON exceeds {MAX_INTERCHANGE_BYTES} bytes"
        )));
    }
    Ok(bytes)
}

fn publish_metadata_files(dir: &PinnedDir, files: &[(&str, Vec<u8>)]) -> KdenliveResult<()> {
    let mut staged_list = Vec::with_capacity(files.len());
    for (name, bytes) in files {
        let mut staged = dir.stage_file()?;
        staged.file_mut().write_all(bytes)?;
        staged_list.push((*name, staged));
    }

    let mut published: Vec<(&str, (u64, u64))> = Vec::with_capacity(files.len());
    for (name, staged) in staged_list {
        match dir.publish_no_overwrite(staged, name) {
            Ok(inode) => published.push((name, inode)),
            Err(err) => {
                for (done_name, (done_dev, done_ino)) in published.into_iter().rev() {
                    let _ = dir.unlink_if_same_inode(done_name, done_dev, done_ino);
                }
                return Err(err.into());
            }
        }
    }
    dir.sync()?;
    Ok(())
}

/// Single shared atomic clip-bundle orchestrator used by CLI, GUI, and benchmarks.
///
/// Preflights all outputs, claims `clips/` exclusively via `mkdirat`, extracts clips,
/// generates verified Kdenlive 1.1 XML from actual receipts, and publishes metadata atomically
/// with inode-verified rollback on failure.
pub fn export_clip_bundle<F>(
    source: &ClipSource,
    index: &SeekIndex,
    marks: &[ClipMark],
    output_dir: &Path,
    options: &ClipBundleOptions,
    cancel: &Cancellation,
    on_progress: F,
) -> KdenliveResult<ClipBundleReceipt>
where
    F: FnMut(ClipExportProgress) + Send,
{
    cancel.check()?;
    source.check_current(cancel)?;
    if marks.is_empty() {
        return Err(KdenliveError::Invalid(
            "no clip marks selected for export".into(),
        ));
    }
    validate_frame_rate(index.frame_rate)?;
    if options.write_kdenlive {
        XmlWriter::check_xml_text(&options.project_name)?;
    }
    for mark in marks {
        mark.validate_fields()?;
        if mark.time_base != index.time_base {
            return Err(KdenliveError::Invalid(format!(
                "clip mark '{}' time_base {}/{} does not match recording time_base {}/{}",
                mark.name,
                mark.time_base.numerator,
                mark.time_base.denominator,
                index.time_base.numerator,
                index.time_base.denominator,
            )));
        }
    }

    let project_slug = sanitize_slug(&options.project_name);
    let markers_filename = format!("{project_slug}.kdenlive-markers.json");
    let kdenlive_filename = format!("{project_slug}.kdenlive");
    let manifest_filename = "clip-manifest.json".to_string();

    // Markers-only path: pre-render before creating output_dir, then publish atomically.
    if options.markers_only {
        let markers_bytes = render_kdenlive_markers(marks, index.first_pts, index.frame_rate)?;
        cancel.check()?;
        let pinned_out = PinnedDir::open_or_create(output_dir, 0o755, false)?;
        if pinned_out.entry_exists(&markers_filename)? {
            return Err(KdenliveError::Exists(
                pinned_out.path().join(&markers_filename),
            ));
        }
        cancel.check()?;
        publish_metadata_files(&pinned_out, &[(&markers_filename, markers_bytes)])?;
        return Ok(ClipBundleReceipt {
            output_dir: pinned_out.path().to_path_buf(),
            clips_dir: None,
            kdenlive_project: None,
            kdenlive_markers: Some(pinned_out.path().join(&markers_filename)),
            manifest_path: None,
            batch: None,
            marker_count: marks.len(),
        });
    }

    // Pre-render markers before creating output_dir or clips/ so any marker error fails cleanly.
    let pre_markers_bytes = if options.write_kdenlive {
        Some(render_kdenlive_markers(
            marks,
            index.first_pts,
            index.frame_rate,
        )?)
    } else {
        None
    };

    let pinned_out = PinnedDir::open_or_create(output_dir, 0o755, false)?;

    // Preflight every bundle output before creating clips/ or doing any media work.
    if pinned_out.entry_exists("clips")? {
        return Err(KdenliveError::Exists(pinned_out.path().join("clips")));
    }
    if pinned_out.entry_exists(&manifest_filename)? {
        return Err(KdenliveError::Exists(
            pinned_out.path().join(&manifest_filename),
        ));
    }
    if options.write_kdenlive {
        if pinned_out.entry_exists(&kdenlive_filename)? {
            return Err(KdenliveError::Exists(
                pinned_out.path().join(&kdenlive_filename),
            ));
        }
        if pinned_out.entry_exists(&markers_filename)? {
            return Err(KdenliveError::Exists(
                pinned_out.path().join(&markers_filename),
            ));
        }
    }

    let mut plan_items = Vec::with_capacity(marks.len());
    for (idx, mark) in marks.iter().enumerate() {
        let one_based = idx + 1;
        let filename = clip_output_filename(one_based, &mark.name);
        plan_items.push(ClipExportItem {
            mark_id: mark.id,
            index: one_based,
            name: mark.name.clone(),
            output_filename: filename,
            start_tick: mark.start_tick,
            end_tick: mark.end_tick,
            requested_mode: options.mode_override.unwrap_or(mark.cut_mode),
            notes: mark.notes.clone(),
            color: mark.color,
        });
    }
    let plan = ClipExportPlan {
        items: plan_items,
        jobs: options.jobs,
    };

    cancel.check()?;
    // Atomically claim clips/ via mkdirat so concurrent runs cannot interleave.
    let clips_dir = pinned_out.create_subdir_exclusive("clips", 0o755)?;
    let batch = match run_clip_batch(
        source,
        index,
        &clips_dir,
        "clips",
        &plan,
        cancel,
        on_progress,
    ) {
        Ok(batch) => batch,
        Err(err) => {
            let _ = pinned_out.rmdir_entry("clips");
            let _ = pinned_out.sync();
            return Err(err.into());
        }
    };

    let rollback_clips = |batch_ref: &ClipBatchReceipt| {
        for item in batch_ref.items.iter().rev() {
            if let Some((dev, ino)) = item.published_dev_ino {
                let _ = clips_dir.unlink_if_same_inode(&item.output_filename, dev, ino);
            }
        }
        let _ = clips_dir.sync();
        let _ = pinned_out.rmdir_entry("clips");
        let _ = pinned_out.sync();
    };

    let publish_res: KdenliveResult<()> = (|| {
        cancel.check()?;
        let mut metadata_payloads: Vec<(&str, Vec<u8>)> = Vec::with_capacity(3);
        if options.write_kdenlive {
            let seq_uuid = Uuid::new_v4();
            let doc_id = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(1);
            let xml_bytes = render_kdenlive_xml(&options.project_name, &batch, seq_uuid, doc_id)?;
            let markers_bytes = match pre_markers_bytes {
                Some(bytes) => bytes,
                None => render_kdenlive_markers(marks, index.first_pts, index.frame_rate)?,
            };
            metadata_payloads.push((&kdenlive_filename, xml_bytes));
            metadata_payloads.push((&markers_filename, markers_bytes));
        }
        // Keep portable clip-manifest.json free of local host directory paths (basename only).
        let mut portable_batch = batch.clone();
        if let Some(fname) = portable_batch.source_path.file_name() {
            portable_batch.source_path = PathBuf::from(fname);
        }
        let manifest = ClipBundleManifest {
            schema_version: 1,
            project_name: options.project_name.clone(),
            project_slug,
            kdenlive_project: options.write_kdenlive.then(|| kdenlive_filename.clone()),
            kdenlive_markers: options.write_kdenlive.then(|| markers_filename.clone()),
            batch: portable_batch,
        };
        let manifest_bytes = render_clip_manifest(&manifest)?;
        metadata_payloads.push((&manifest_filename, manifest_bytes));

        cancel.check()?;
        publish_metadata_files(&pinned_out, &metadata_payloads)?;
        Ok(())
    })();

    if let Err(err) = publish_res {
        rollback_clips(&batch);
        return Err(err);
    }

    Ok(ClipBundleReceipt {
        output_dir: pinned_out.path().to_path_buf(),
        clips_dir: Some(clips_dir.path().to_path_buf()),
        kdenlive_project: options
            .write_kdenlive
            .then(|| pinned_out.path().join(&kdenlive_filename)),
        kdenlive_markers: options
            .write_kdenlive
            .then(|| pinned_out.path().join(&markers_filename)),
        manifest_path: Some(pinned_out.path().join(&manifest_filename)),
        batch: Some(batch),
        marker_count: marks.len(),
    })
}
