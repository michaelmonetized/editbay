use crate::{DocumentCommand, Error, Project, Result, StreamFormat, TimeBase};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const MAX_CLIP_MARKS: usize = 1_000;
pub const MAX_CLIP_MARK_NAME_CHARS: usize = 120;
pub const MAX_CLIP_MARK_NOTES_CHARS: usize = 500;
pub const MAX_CLIP_MARK_PATH_BYTES: usize = 32_768;
pub const MAX_CLIP_MARK_COLOR: u8 = 8;

/// Cut execution policy for one marked clip range.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ClipCutMode {
    /// Stream-copy when start aligns to a closed keyframe and container codecs match; re-encode otherwise.
    #[default]
    Auto,
    /// Snap start to the nearest preceding keyframe and remux without re-encoding.
    StreamCopy,
    /// Decode from the preceding keyframe and re-encode exact in/out boundaries.
    FrameAccurate,
}

/// One non-destructive marked clip range on a source recording.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ClipMark {
    pub id: Uuid,
    pub name: String,
    pub source_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<Uuid>,
    pub stream_index: u32,
    pub time_base: TimeBase,
    pub start_tick: i64,
    pub end_tick: i64,
    #[serde(default)]
    pub cut_mode: ClipCutMode,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub notes: String,
    #[serde(default)]
    pub color: u8,
}

impl ClipMark {
    /// Validate standalone field bounds and timing arithmetic without requiring a full project.
    pub fn validate_fields(&self) -> Result<()> {
        if self.id.is_nil() {
            return Err(Error::Invalid("clip mark identity must be nonempty".into()));
        }
        if let Some(source_id) = self.source_id {
            if source_id.is_nil() {
                return Err(Error::Invalid("clip mark source_id must not be nil".into()));
            }
            if source_id == self.id {
                return Err(Error::Invalid(
                    "clip mark source_id must not equal mark id".into(),
                ));
            }
        }
        validate_mark_name(&self.name)?;
        validate_mark_notes(&self.notes)?;
        validate_source_path(&self.source_path)?;
        self.time_base.validate()?;
        if self.start_tick == i64::MIN || self.end_tick == i64::MIN {
            return Err(Error::Invalid(
                "clip mark timestamps cannot use sentinel i64::MIN".into(),
            ));
        }
        if !self
            .end_tick
            .checked_sub(self.start_tick)
            .is_some_and(|duration| duration > 0)
        {
            return Err(Error::Invalid(
                "clip mark requires start_tick < end_tick without signed overflow".into(),
            ));
        }
        if self.color > MAX_CLIP_MARK_COLOR {
            return Err(Error::Invalid(format!(
                "clip mark color must be in 0..={MAX_CLIP_MARK_COLOR}"
            )));
        }
        Ok(())
    }

    /// Validate field bounds, timing arithmetic, and optional source link without touching disk.
    pub fn validate(&self, project: &Project) -> Result<()> {
        self.validate_fields()?;
        if let Some(source_id) = self.source_id {
            let source = project
                .sources
                .iter()
                .find(|source| source.id == source_id)
                .ok_or_else(|| Error::Invalid("clip mark source_id is absent".into()))?;
            let asset = project
                .assets
                .iter()
                .find(|asset| asset.id == source.asset)
                .ok_or_else(|| Error::Invalid("clip mark source asset is absent".into()))?;
            if self.source_path != asset.path {
                return Err(Error::Invalid(
                    "clip mark source_path must match referenced source asset path".into(),
                ));
            }
            let stream = source
                .streams
                .iter()
                .find(|stream| stream.index == self.stream_index)
                .ok_or_else(|| {
                    Error::Invalid("clip mark stream_index is absent on referenced source".into())
                })?;
            if !matches!(stream.format, StreamFormat::Video { .. }) {
                return Err(Error::Invalid(
                    "clip mark stream_index must reference a video stream".into(),
                ));
            }
            if stream.time_base != self.time_base {
                return Err(Error::Invalid(
                    "clip mark time_base must match referenced source stream time_base".into(),
                ));
            }
        }
        Ok(())
    }
}

fn is_forbidden_unicode(ch: char) -> bool {
    matches!(ch, '\u{FFFE}' | '\u{FFFF}')
}

fn validate_mark_name(name: &str) -> Result<()> {
    if name.trim().is_empty() {
        return Err(Error::Invalid("clip mark needs a nonempty name".into()));
    }
    if name.chars().count() > MAX_CLIP_MARK_NAME_CHARS {
        return Err(Error::Invalid(format!(
            "clip mark name exceeds {MAX_CLIP_MARK_NAME_CHARS} characters"
        )));
    }
    if name
        .chars()
        .any(|ch| ch.is_control() || is_forbidden_unicode(ch))
    {
        return Err(Error::Invalid(
            "clip mark name cannot contain control or noncharacter code points".into(),
        ));
    }
    Ok(())
}

fn validate_mark_notes(notes: &str) -> Result<()> {
    if notes.chars().count() > MAX_CLIP_MARK_NOTES_CHARS {
        return Err(Error::Invalid(format!(
            "clip mark notes exceed {MAX_CLIP_MARK_NOTES_CHARS} characters"
        )));
    }
    if notes
        .chars()
        .any(|ch| (ch.is_control() && !matches!(ch, '\n' | '\t')) || is_forbidden_unicode(ch))
    {
        return Err(Error::Invalid(
            "clip mark notes cannot contain NUL or XML-illegal control characters".into(),
        ));
    }
    Ok(())
}

fn validate_source_path(path: &Path) -> Result<()> {
    let text = path
        .to_str()
        .ok_or_else(|| Error::Invalid("clip mark source_path must be valid UTF-8".into()))?;
    if text.is_empty() || text.len() > MAX_CLIP_MARK_PATH_BYTES {
        return Err(Error::Invalid(format!(
            "clip mark source_path must be 1..={MAX_CLIP_MARK_PATH_BYTES} UTF-8 bytes"
        )));
    }
    if text
        .chars()
        .any(|ch| ch.is_control() || is_forbidden_unicode(ch))
    {
        return Err(Error::Invalid(
            "clip mark source_path cannot contain control characters".into(),
        ));
    }
    if path.starts_with(crate::storage::ARCHIVE_MEDIA) {
        return Err(Error::Invalid(
            "clip mark source_path cannot use reserved relative .editbay-media prefix".into(),
        ));
    }
    Ok(())
}

/// Normalize a user label into a safe lowercase ASCII slug (`[a-z0-9_-]`, 1..=64 bytes).
pub fn sanitize_slug(name: &str) -> String {
    let mut slug = String::new();
    let mut prev_sep = false;
    for ch in name.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            slug.push(lower);
            prev_sep = false;
        } else if lower == '_' || lower == '-' || lower.is_whitespace() {
            if !slug.is_empty() && !prev_sep {
                slug.push(if lower == '_' { '_' } else { '-' });
                prev_sep = true;
            }
        } else if !slug.is_empty() && !prev_sep {
            slug.push('-');
            prev_sep = true;
        }
        if slug.len() >= 64 {
            break;
        }
    }
    let trimmed = slug.trim_matches(['-', '_']);
    if trimmed.is_empty() {
        "clip".into()
    } else {
        trimmed.into()
    }
}

/// Build the numbered output filename for one exported clip (single path component).
pub fn clip_output_filename(index_1based: usize, name: &str) -> String {
    format!("{index_1based:03}_{}.mp4", sanitize_slug(name))
}

/// Generate the next unused sequential default mark label (`Clip 001`, `Clip 002`, ...).
pub fn next_clip_mark_name(existing: &[ClipMark]) -> String {
    let mut n = existing.len().saturating_add(1);
    loop {
        let candidate = format!("Clip {n:03}");
        if !existing.iter().any(|mark| mark.name == candidate) {
            return candidate;
        }
        n = n.saturating_add(1);
    }
}

/// Return all clip marks belonging to `source_path`, ordered by `(start_tick, end_tick, id)`.
pub fn ordered_marks_for_source<'a>(project: &'a Project, source_path: &Path) -> Vec<&'a ClipMark> {
    let mut marks: Vec<_> = project
        .clip_marks
        .iter()
        .filter(|mark| mark.source_path == source_path)
        .collect();
    marks.sort_by_key(|mark| (mark.start_tick, mark.end_tick, mark.id));
    marks
}

/// Find the nearest clip mark edge before (`direction < 0`) or after (`direction > 0`) `tick`.
pub fn adjacent_edge(
    marks: &[ClipMark],
    source_path: &Path,
    tick: i64,
    direction: i8,
) -> Option<i64> {
    if direction == 0 {
        return None;
    }
    let edges = marks
        .iter()
        .filter(|mark| mark.source_path == source_path)
        .flat_map(|mark| [mark.start_tick, mark.end_tick]);
    if direction < 0 {
        edges.filter(|edge| *edge < tick).max()
    } else {
        edges.filter(|edge| *edge > tick).min()
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> &str {
    match text.char_indices().nth(max_chars) {
        Some((byte_index, _)) => &text[..byte_index],
        None => text,
    }
}

fn split_right_name(base: &str) -> String {
    const SUFFIX: &str = " (2)";
    let max_prefix = MAX_CLIP_MARK_NAME_CHARS - SUFFIX.chars().count();
    let trimmed = truncate_chars(base.trim_end(), max_prefix).trim_end();
    if trimmed.is_empty() {
        format!("Clip{SUFFIX}")
    } else {
        format!("{trimmed}{SUFFIX}")
    }
}

/// Build an atomic two-command split for a clip mark at a strict interior timestamp.
pub fn split_clip_mark(project: &Project, id: Uuid, at_tick: i64) -> Result<Vec<DocumentCommand>> {
    let original = project
        .clip_marks
        .iter()
        .find(|mark| mark.id == id)
        .ok_or_else(|| Error::Invalid("clip mark to split is absent".into()))?;
    if at_tick <= original.start_tick || at_tick >= original.end_tick {
        return Err(Error::Invalid(
            "split timestamp must lie strictly inside the clip mark range".into(),
        ));
    }
    let mut left = original.clone();
    left.end_tick = at_tick;
    let mut right = original.clone();
    right.id = Uuid::new_v4();
    right.name = split_right_name(&original.name);
    right.start_tick = at_tick;
    left.validate(project)?;
    right.validate(project)?;
    Ok(vec![
        DocumentCommand::SetClipMark { mark: left },
        DocumentCommand::SetClipMark { mark: right },
    ])
}
