//! Each handle exclusively owns its C resources. Buffers carry their exact length;
//! sound uses aligned float storage. C retains neither paths nor Rust buffers.
use crate::{Cancellation, Error, MediaInfo, Result};
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    fs::{File, OpenOptions},
    os::unix::{fs::OpenOptionsExt, io::AsRawFd},
    path::Path,
    ptr::NonNull,
    sync::Arc,
};

unsafe extern "C" {
    fn eb_color_open(
        bytes: *const u8,
        length: usize,
        gamut: c_int,
        premultiplied: c_int,
    ) -> *mut c_void;
    fn eb_color_close(color: *mut c_void);
    fn eb_color_apply(
        color: *mut c_void,
        rgba: *mut f32,
        pixels: usize,
        cancel: *mut c_void,
    ) -> c_int;
    fn eb_reader_open(
        descriptor: c_int,
        path: *const c_char,
        stream: c_int,
        mode: c_int,
        cancel: *mut c_void,
        info: *mut MediaInfo,
        details: *mut RawStream,
        error: *mut c_int,
    ) -> *mut c_void;
    fn eb_reader_close(reader: *mut c_void);
    fn eb_reader_output(reader: *mut c_void, encoding: c_int) -> c_int;
    fn eb_reader_icc_profile(reader: *mut c_void, data: *mut *const u8) -> c_int;
    fn eb_reader_hdr(reader: *mut c_void, output: *mut NativeHdr) -> c_int;
    fn eb_probe_hdr(probe: *mut c_void, index: c_int, output: *mut NativeHdr) -> c_int;
    fn eb_pixel_encoding(format: c_int) -> c_int;
    fn eb_pixel_model(format: c_int) -> c_int;
    fn eb_codec_profile_name(codec: c_int, profile: c_int) -> *const c_char;
    fn eb_pixel_format_name(format: c_int) -> *const c_char;
    fn eb_pixel_depth(format: c_int) -> c_int;
    fn eb_reader_next(
        reader: *mut c_void,
        output: *mut u8,
        capacity: usize,
        details: *mut RawFrame,
    ) -> c_int;
    fn eb_reader_seek(reader: *mut c_void, tick: i64) -> c_int;
    fn eb_reader_picture_at(
        reader: *mut c_void,
        tick: i64,
        output: *mut u8,
        capacity: usize,
        details: *mut RawFrame,
    ) -> c_int;
    fn eb_cancel_create() -> *mut c_void;
    fn eb_cancel_destroy(cancel: *mut c_void);
    fn eb_cancel_request(cancel: *mut c_void);
    fn eb_cancelled(cancel: *mut c_void) -> c_int;
    fn eb_probe_open(
        descriptor: c_int,
        path: *const c_char,
        cancel: *mut c_void,
        error: *mut c_int,
    ) -> *mut c_void;
    fn eb_probe_close(probe: *mut c_void);
    fn eb_probe_streams(probe: *mut c_void) -> c_int;
    fn eb_probe_info(
        probe: *mut c_void,
        stream: c_int,
        details: *mut RawStream,
        codec: *mut *const c_char,
    ) -> c_int;
    fn eb_probe_metadata(
        probe: *mut c_void,
        stream: c_int,
        index: c_int,
        key: *mut *const c_char,
        value: *mut *const c_char,
    ) -> c_int;
    fn eb_probe_channel(
        probe: *mut c_void,
        stream: c_int,
        index: c_int,
        name: *mut c_char,
        capacity: usize,
    ) -> c_int;
    fn eb_writer_open(
        descriptor: c_int,
        width: c_int,
        height: c_int,
        num: c_int,
        den: c_int,
        error: *mut c_int,
    ) -> *mut c_void;
    fn eb_writer_close(writer: *mut c_void);
    fn eb_writer_frame(writer: *mut c_void, rgba: *const u8, length: usize) -> c_int;
    fn eb_writer_finish(writer: *mut c_void) -> c_int;
    fn eb_delivery_open_color_profile(
        descriptor: c_int,
        width: c_int,
        height: c_int,
        num: c_int,
        den: c_int,
        rate: c_int,
        layout: *const c_char,
        format: c_int,
        color: *const NativeDeliveryColor,
        cancel: *mut c_void,
        error: *mut c_int,
    ) -> *mut c_void;
    fn eb_delivery_sound(writer: *mut c_void, samples: *const f32, length: usize) -> c_int;
    fn eb_delivery_available(format: c_int) -> c_int;
    fn eb_error(code: c_int, message: *mut c_char, length: usize);
    fn eb_version() -> *const c_char;
    fn eb_index_packets(
        descriptor: c_int,
        label: *const c_char,
        requested_stream: c_int,
        max_video_packets: u64,
        max_keyframes: u32,
        force_scan: c_int,
        cancel: *mut c_void,
        progress_packets: *mut std::sync::atomic::AtomicU64,
        out: *mut RawIndexResult,
    ) -> c_int;
    fn eb_index_free(res: *mut RawIndexResult);
    fn eb_scrubber_open(
        descriptor: c_int,
        label: *const c_char,
        stream_index: c_int,
        max_width: c_int,
        max_height: c_int,
        cancel: *mut c_void,
        out_dst_width: *mut c_int,
        out_dst_height: *mut c_int,
        error: *mut c_int,
    ) -> *mut c_void;
    fn eb_scrubber_seed_keyframes(
        scrubber: *mut c_void,
        pts: *const i64,
        dts: *const i64,
        pos: *const i64,
        count: u32,
    ) -> c_int;
    fn eb_scrubber_decode(
        scrubber: *mut c_void,
        mode: c_int,
        target_pts: i64,
        keyframe_pts: i64,
        keyframe_dts: i64,
        nominal_frame_ticks: i64,
        latest_serial: *const std::sync::atomic::AtomicU64,
        request_serial: u64,
        rgba_out: *mut u8,
        capacity: usize,
        out_pts: *mut i64,
    ) -> c_int;
    fn eb_scrubber_step_next(
        scrubber: *mut c_void,
        expected_pts: i64,
        latest_serial: *const std::sync::atomic::AtomicU64,
        request_serial: u64,
        rgba_out: *mut u8,
        capacity: usize,
        out_pts: *mut i64,
    ) -> c_int;
    fn eb_scrubber_step_prev(
        scrubber: *mut c_void,
        current_pts: i64,
        prev_keyframe_pts: i64,
        prev_keyframe_dts: i64,
        latest_serial: *const std::sync::atomic::AtomicU64,
        request_serial: u64,
        rgba_out: *mut u8,
        capacity: usize,
        out_pts: *mut i64,
    ) -> c_int;
    fn eb_scrubber_close(scrubber: *mut c_void);
}

/// One bounded native RGB ICC transform into the existing linear working gamut.
pub struct ColorTransform {
    pointer: NonNull<c_void>,
    cancel: Cancellation,
    premultiplied: bool,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct NativeHdr {
    mastering: i32,
    light: i32,
    primaries: [[u32; 2]; 3],
    white: [u32; 2],
    minimum: u32,
    maximum: u32,
    cll: u32,
    fall: u32,
}
impl NativeHdr {
    fn value(self) -> Result<editbay_core::HdrMetadata> {
        if ![0, 1].contains(&self.mastering) || ![0, 1].contains(&self.light) {
            return Err(Error::Invalid(
                "native HDR presence flags are invalid".into(),
            ));
        }
        let value = editbay_core::HdrMetadata {
            mastering_display: (self.mastering == 1).then_some(editbay_core::MasteringDisplay {
                primaries_xy_50000: self.primaries,
                white_xy_50000: self.white,
                minimum_luminance_10000: self.minimum,
                maximum_luminance_10000: self.maximum,
            }),
            content_light: (self.light == 1).then_some(editbay_core::ContentLight {
                maximum_content_light_nits: self.cll,
                maximum_frame_average_light_nits: self.fall,
            }),
        };
        value.validate()?;
        Ok(value)
    }
}
impl From<editbay_core::HdrMetadata> for NativeHdr {
    fn from(value: editbay_core::HdrMetadata) -> Self {
        let mut native = Self::default();
        if let Some(display) = value.mastering_display {
            native.mastering = 1;
            native.primaries = display.primaries_xy_50000;
            native.white = display.white_xy_50000;
            native.minimum = display.minimum_luminance_10000;
            native.maximum = display.maximum_luminance_10000;
        }
        if let Some(light) = value.content_light {
            native.light = 1;
            native.cll = light.maximum_content_light_nits;
            native.fall = light.maximum_frame_average_light_nits;
        }
        native
    }
}
#[repr(C)]
struct NativeDeliveryColor {
    primaries: i32,
    transfer: i32,
    hdr: NativeHdr,
}

impl ColorTransform {
    /// Read a bounded regular RGB ICC file without following links or opening a decoder.
    /// `path` and `cancel` select original bytes and ownership. Returns a retained profile;
    /// full native profile validation occurs when a transform is opened.
    pub fn read_profile(
        path: &std::path::Path,
        cancel: &Cancellation,
    ) -> Result<editbay_core::IccProfile> {
        use std::{io::Read, os::unix::fs::OpenOptionsExt};
        cancel.check()?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(path)?;
        if !file.metadata()?.is_file() || file.metadata()?.len() > 1024 * 1024 {
            return Err(Error::Invalid(
                "ICC input must be a regular file within 1 MiB".into(),
            ));
        }
        let mut bytes = Vec::new();
        file.take(1024 * 1024 + 1).read_to_end(&mut bytes)?;
        cancel.check()?;
        Ok(editbay_core::IccProfile::new(bytes)?)
    }
    /// Open captured profile bytes for one explicitly declared source interpretation.
    /// `profile`, `gamut`, `alpha` and `cancel` retain bytes, target and lifetime.
    /// Returns a private native transform; no image decoder or compositor is created.
    pub fn new(
        profile: &editbay_core::IccProfile,
        gamut: editbay_core::WorkingGamut,
        alpha: editbay_core::AlphaMode,
        cancel: Cancellation,
    ) -> Result<Self> {
        profile.validate()?;
        cancel.check()?;
        let gamut = match gamut {
            editbay_core::WorkingGamut::Bt709 => 1,
            editbay_core::WorkingGamut::Bt2020 => 9,
            editbay_core::WorkingGamut::DisplayP3 => 12,
        };
        let premultiplied = alpha == editbay_core::AlphaMode::Premultiplied;
        let pointer = NonNull::new(unsafe {
            eb_color_open(
                profile.bytes.as_ptr(),
                profile.bytes.len(),
                gamut,
                i32::from(premultiplied),
            )
        })
        .ok_or_else(|| {
            Error::Invalid("native RGB ICC profile or transform is unsupported".into())
        })?;
        let transform = Self {
            pointer,
            cancel,
            premultiplied,
        };
        transform.cancel.check()?;
        Ok(transform)
    }

    /// Convert private source pixels before spatial sampling in the float graph.
    /// `rgba` contains finite native normalized floats. Returns linear straight RGBA
    /// in place, or an error; cancelled/invalid partial pixels must be discarded.
    pub fn apply(&mut self, rgba: &mut [f32]) -> Result<()> {
        self.cancel.check()?;
        if rgba.is_empty()
            || !rgba.len().is_multiple_of(4)
            || rgba.len() / 4 > 8192 * 8192
            || rgba.iter().any(|v| !v.is_finite())
            || rgba.as_chunks::<4>().0.iter().any(|p| {
                !(0. ..=1.).contains(&p[3])
                    || (self.premultiplied && p[3] == 0. && p[..3].iter().any(|v| *v != 0.))
            })
        {
            return Err(Error::Invalid("ICC input has invalid geometry/color/alpha or unsupported additive zero-alpha light".into()));
        }
        let code = unsafe {
            eb_color_apply(
                self.pointer.as_ptr(),
                rgba.as_mut_ptr(),
                rgba.len() / 4,
                self.cancel.0.pointer(),
            )
        };
        self.cancel.check()?;
        if code != 0 || rgba.iter().any(|v| !v.is_finite()) {
            return Err(Error::Invalid("native ICC conversion failed".into()));
        }
        Ok(())
    }
}

impl Drop for ColorTransform {
    fn drop(&mut self) {
        unsafe { eb_color_close(self.pointer.as_ptr()) }
    }
}

fn error(code: i32) -> Error {
    let mut bytes = [0u8; 256];
    unsafe {
        eb_error(code, bytes.as_mut_ptr().cast(), bytes.len());
    }
    let message = CStr::from_bytes_until_nul(&bytes)
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|_| format!("error {code}"));
    Error::Codec(message)
}

fn check(code: i32, cancel: &Cancellation) -> Result<i32> {
    if cancel.is_cancelled() {
        Err(Error::Cancelled)
    } else if code < 0 {
        Err(error(code))
    } else {
        Ok(code)
    }
}

fn path_string(path: &Path) -> Result<CString> {
    CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| Error::Invalid("path contains NUL".into()))
}

#[derive(Debug, Clone, Copy, Default)]
#[repr(C)]
pub(crate) struct RawStream {
    pub index: i32,
    pub kind: i32,
    pub width: i32,
    pub height: i32,
    pub rate_num: i32,
    pub rate_den: i32,
    pub aspect_num: i32,
    pub aspect_den: i32,
    pub base_num: i32,
    pub base_den: i32,
    pub sample_rate: i32,
    pub channels: i32,
    pub channel_order: i32,
    pub pixel_format: i32,
    pub color_primaries: i32,
    pub color_transfer: i32,
    pub color_matrix: i32,
    pub color_range: i32,
    pub alpha_mode: i32,
    pub has_alpha: i32,
    pub disposition: i32,
    pub decoder_available: i32,
    pub start_tick: i64,
    pub duration_ticks: i64,
    pub rotation: f64,
    pub codec_id: i32,
    pub codec_profile: i32,
}

#[derive(Debug, Clone, Copy, Default)]
#[repr(C)]
pub(crate) struct RawFrame {
    pub pts: i64,
    pub duration: i64,
    pub sample_start: i64,
    pub color_primaries: i32,
    pub color_transfer: i32,
    pub color_matrix: i32,
    pub color_range: i32,
    pub alpha_mode: i32,
    pub has_alpha: i32,
    pub pixel_encoding: i32,
    pub pixel_model: i32,
}

pub(crate) fn pixel_encoding(format: i32) -> Result<crate::PixelEncoding> {
    crate::PixelEncoding::from_native(unsafe { eb_pixel_encoding(format) })
}

pub(crate) fn codec_profile_name(codec: i32, profile: i32) -> Result<String> {
    bounded_text(unsafe { eb_codec_profile_name(codec, profile) }, 256)
}

pub(crate) fn pixel_format_name(format: i32) -> Result<String> {
    bounded_text(unsafe { eb_pixel_format_name(format) }, 256)
}

pub(crate) fn pixel_depth(format: i32) -> i32 {
    unsafe { eb_pixel_depth(format) }
}

pub(crate) fn delivery_available(format: crate::DeliveryFormat) -> i32 {
    unsafe { eb_delivery_available(format.native_id()) }
}

pub(crate) fn pixel_model(format: i32) -> Result<&'static str> {
    model_name(unsafe { eb_pixel_model(format) })
}

pub(crate) fn model_name(model: i32) -> Result<&'static str> {
    match model {
        1 => Ok("rgb"),
        2 => Ok("gray"),
        3 => Ok("yuv"),
        _ => Err(Error::Invalid("unknown native pixel model".into())),
    }
}

struct CancelInner(NonNull<c_void>);

unsafe impl Send for CancelInner {}
unsafe impl Sync for CancelInner {}

impl Drop for CancelInner {
    fn drop(&mut self) {
        unsafe { eb_cancel_destroy(self.0.as_ptr()) }
    }
}

#[derive(Clone)]
pub(crate) struct Cancel(Arc<CancelInner>);

impl Cancel {
    pub(crate) fn new() -> Result<Self> {
        let pointer = NonNull::new(unsafe { eb_cancel_create() })
            .ok_or_else(|| Error::Invalid("unable to allocate cancellation token".into()))?;
        Ok(Self(Arc::new(CancelInner(pointer))))
    }

    pub(crate) fn request(&self) {
        unsafe { eb_cancel_request(self.0.0.as_ptr()) }
    }

    pub(crate) fn requested(&self) -> bool {
        unsafe { eb_cancelled(self.0.0.as_ptr()) != 0 }
    }

    fn pointer(&self) -> *mut c_void {
        self.0.0.as_ptr()
    }
}

pub(crate) struct Probe {
    pointer: NonNull<c_void>,
    cancel: Cancellation,
}

impl Probe {
    pub(crate) fn open(file: &File, label: &Path, cancel: Cancellation) -> Result<Self> {
        let label = path_string(label)?;
        let mut code = 0;
        let pointer = unsafe {
            eb_probe_open(
                file.as_raw_fd(),
                label.as_ptr(),
                cancel.0.pointer(),
                &mut code,
            )
        };
        let pointer = NonNull::new(pointer)
            .ok_or_else(|| check(code, &cancel).err().unwrap_or_else(|| error(code)))?;
        Ok(Self { pointer, cancel })
    }

    pub(crate) fn streams(&self) -> Result<usize> {
        let count = check(
            unsafe { eb_probe_streams(self.pointer.as_ptr()) },
            &self.cancel,
        )?;
        if count > 256 {
            return Err(Error::Invalid("source exceeds 256 streams".into()));
        }
        Ok(count as usize)
    }

    pub(crate) fn info(&self, stream: usize) -> Result<(RawStream, String)> {
        let mut raw = RawStream::default();
        let mut codec = std::ptr::null();
        check(
            unsafe { eb_probe_info(self.pointer.as_ptr(), stream as i32, &mut raw, &mut codec) },
            &self.cancel,
        )?;
        Ok((raw, bounded_text(codec, 256)?))
    }

    pub(crate) fn hdr_metadata(&self, stream: usize) -> Result<editbay_core::HdrMetadata> {
        let mut value = NativeHdr::default();
        check(
            unsafe { eb_probe_hdr(self.pointer.as_ptr(), stream as i32, &mut value) },
            &self.cancel,
        )?;
        value.value()
    }

    pub(crate) fn metadata(
        &self,
        stream: i32,
    ) -> Result<std::collections::BTreeMap<String, String>> {
        let mut result = std::collections::BTreeMap::new();
        for index in 0..=128 {
            let mut key = std::ptr::null();
            let mut value = std::ptr::null();
            let count = check(
                unsafe {
                    eb_probe_metadata(self.pointer.as_ptr(), stream, index, &mut key, &mut value)
                },
                &self.cancel,
            )?;
            if count == 0 {
                return Ok(result);
            }
            if index == 128 {
                return Err(Error::Invalid("source exceeds 128 metadata fields".into()));
            }
            result.insert(bounded_text(key, 1024)?, bounded_text(value, 16_384)?);
        }
        unreachable!()
    }

    pub(crate) fn channels(&self, stream: usize, count: i32) -> Result<Vec<String>> {
        if !(1..=64).contains(&count) {
            return Err(Error::Invalid("source channel count must be 1..64".into()));
        }
        (0..count)
            .map(|index| {
                let mut bytes = [0u8; 64];
                let length = check(
                    unsafe {
                        eb_probe_channel(
                            self.pointer.as_ptr(),
                            stream as i32,
                            index,
                            bytes.as_mut_ptr().cast(),
                            bytes.len(),
                        )
                    },
                    &self.cancel,
                )?;
                if length as usize >= bytes.len() {
                    return Err(Error::Invalid(
                        "source channel name exceeds 63 bytes".into(),
                    ));
                }
                Ok(CStr::from_bytes_until_nul(&bytes)
                    .map_err(|_| Error::Invalid("invalid channel name".into()))?
                    .to_string_lossy()
                    .into_owned())
            })
            .collect()
    }
}

fn bounded_text(pointer: *const c_char, limit: usize) -> Result<String> {
    if pointer.is_null() {
        return Err(Error::Invalid("missing codec metadata".into()));
    }
    let length = unsafe { libc::strnlen(pointer, limit + 1) };
    if length > limit {
        return Err(Error::Invalid(
            "codec metadata exceeds its byte budget".into(),
        ));
    }
    let bytes = unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), length) };
    String::from_utf8(bytes.to_vec())
        .map_err(|_| Error::Invalid("source metadata is not UTF-8".into()))
}

impl Drop for Probe {
    fn drop(&mut self) {
        unsafe { eb_probe_close(self.pointer.as_ptr()) }
    }
}

pub(crate) struct Reader {
    pointer: NonNull<c_void>,
    cancel: Cancellation,
    pub(crate) stream: RawStream,
}

impl Reader {
    pub(crate) fn hdr_metadata(&self) -> Result<editbay_core::HdrMetadata> {
        let mut value = NativeHdr::default();
        check(
            unsafe { eb_reader_hdr(self.pointer.as_ptr(), &mut value) },
            &self.cancel,
        )?;
        value.value()
    }
    pub(crate) fn icc_profile(&self) -> Result<Option<editbay_core::IccProfile>> {
        let mut data = std::ptr::null();
        let length = check(
            unsafe { eb_reader_icc_profile(self.pointer.as_ptr(), &mut data) },
            &self.cancel,
        )? as usize;
        if length == 0 {
            return Ok(None);
        }
        if data.is_null() || !(128..=1024 * 1024).contains(&length) {
            return Err(Error::Invalid("native ICC data exceeds its bound".into()));
        }
        let bytes = unsafe { std::slice::from_raw_parts(data, length) }.to_vec();
        Ok(Some(editbay_core::IccProfile::new(bytes)?))
    }
    pub(crate) fn output(&mut self, encoding: crate::PixelEncoding) -> Result<()> {
        check(
            unsafe { eb_reader_output(self.pointer.as_ptr(), encoding.native()) },
            &self.cancel,
        )?;
        Ok(())
    }
    pub(crate) fn open(path: &Path, audio: bool) -> Result<(Self, MediaInfo)> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)?;
        Self::from_file(&file, path, None, i32::from(audio), Cancellation::new()?)
    }

    pub(crate) fn from_file(
        file: &File,
        path: &Path,
        stream: Option<u32>,
        mode: i32,
        cancel: Cancellation,
    ) -> Result<(Self, MediaInfo)> {
        if !file.metadata()?.is_file() {
            return Err(Error::Invalid("source must be a local regular file".into()));
        }
        let path = path_string(path)?;
        let selected = stream
            .map(i32::try_from)
            .transpose()
            .map_err(|_| Error::Invalid("invalid stream index".into()))?
            .unwrap_or(-1);
        let mut info = MediaInfo::default();
        let mut details = RawStream::default();
        let mut code = 0;
        let pointer = unsafe {
            eb_reader_open(
                file.as_raw_fd(),
                path.as_ptr(),
                selected,
                mode,
                cancel.0.pointer(),
                &mut info,
                &mut details,
                &mut code,
            )
        };
        let pointer = NonNull::new(pointer)
            .ok_or_else(|| check(code, &cancel).err().unwrap_or_else(|| error(code)))?;
        let reader = Self {
            pointer,
            cancel,
            stream: details,
        };
        if details.base_num <= 0 || details.base_den <= 0 {
            return Err(Error::Invalid(
                "selected stream has no valid time base".into(),
            ));
        }
        Ok((reader, info))
    }

    pub(crate) fn next(&mut self, output: &mut [u8]) -> Result<(usize, RawFrame)> {
        let mut details = RawFrame::default();
        let count = unsafe {
            eb_reader_next(
                self.pointer.as_ptr(),
                output.as_mut_ptr(),
                output.len(),
                &mut details,
            )
        };
        Ok((check(count, &self.cancel)? as usize, details))
    }

    pub(crate) fn picture_at(&mut self, tick: i64, output: &mut [u8]) -> Result<(usize, RawFrame)> {
        let mut details = RawFrame::default();
        let count = unsafe {
            eb_reader_picture_at(
                self.pointer.as_ptr(),
                tick,
                output.as_mut_ptr(),
                output.len(),
                &mut details,
            )
        };
        Ok((check(count, &self.cancel)? as usize, details))
    }

    pub(crate) fn next_audio(&mut self, output: &mut [f32]) -> Result<(usize, RawFrame)> {
        let mut details = RawFrame::default();
        let count = unsafe {
            eb_reader_next(
                self.pointer.as_ptr(),
                output.as_mut_ptr().cast(),
                std::mem::size_of_val(output),
                &mut details,
            )
        };
        Ok((check(count, &self.cancel)? as usize, details))
    }

    pub(crate) fn next_timing(&mut self) -> Result<Option<RawFrame>> {
        let mut details = RawFrame::default();
        let count = check(
            unsafe { eb_reader_next(self.pointer.as_ptr(), std::ptr::null_mut(), 0, &mut details) },
            &self.cancel,
        )?;
        Ok((count != 0).then_some(details))
    }

    pub(crate) fn seek(&mut self, tick: i64) -> Result<()> {
        check(
            unsafe { eb_reader_seek(self.pointer.as_ptr(), tick) },
            &self.cancel,
        )?;
        Ok(())
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        unsafe {
            eb_reader_close(self.pointer.as_ptr());
        }
    }
}

pub struct VideoWriter(NonNull<c_void>);

/// Bounded, consecutive picture and sound encoding into a caller-owned file.
pub struct LosslessMovWriter {
    format: crate::DeliveryFormat,
    writer: VideoWriter,
    profile: crate::LosslessMovProfile,
    cancel: Cancellation,
    pictures: u64,
    sound: u64,
    failed: bool,
}

impl LosslessMovWriter {
    /// Open an empty regular file as a declared lossless MOV delivery.
    /// `file` is private unpublished storage; `profile` and `cancel` bound native
    /// encoding. Returns an exclusive writer. Publication belongs to the caller.
    pub fn new(
        file: &File,
        profile: crate::LosslessMovProfile,
        cancel: Cancellation,
    ) -> Result<Self> {
        Self::encoded(file, profile, crate::DeliveryFormat::LosslessMov, cancel)
    }

    /// Open a private file with a declared client codec and exact media clocks.
    /// `file`, `profile`, `format` and `cancel` retain checked ownership. Returns
    /// a bounded writer; H.264 flattens alpha and AAC rejects float headroom.
    pub fn encoded(
        file: &File,
        profile: crate::LosslessMovProfile,
        format: crate::DeliveryFormat,
        cancel: Cancellation,
    ) -> Result<Self> {
        Self::encoded_color(
            file,
            profile,
            format,
            crate::DeliveryColor::default(),
            cancel,
        )
    }

    /// Open one native encoder with explicit output color tags.
    /// `file`, `profile`, `format` and `cancel` retain bounded ownership;
    /// `color` declares the already-rendered RGB interpretation. Returns a writer.
    pub fn encoded_color(
        file: &File,
        profile: crate::LosslessMovProfile,
        format: crate::DeliveryFormat,
        color: crate::DeliveryColor,
        cancel: Cancellation,
    ) -> Result<Self> {
        color.validate(format)?;
        format.validate(&profile)?;
        format.validate_availability()?;
        check(0, &cancel)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() != 0 {
            return Err(Error::Invalid(
                "delivery requires an empty regular file".into(),
            ));
        }
        let layout = CString::new(profile.channels.join("+"))
            .map_err(|_| Error::Invalid("invalid delivery channel names".into()))?;
        let mut code = 0;
        let pointer = unsafe {
            eb_delivery_open_color_profile(
                file.as_raw_fd(),
                profile.width as i32,
                profile.height as i32,
                profile.frame_rate.numerator as i32,
                profile.frame_rate.denominator as i32,
                profile.sample_rate as i32,
                layout.as_ptr(),
                format.native_id(),
                &NativeDeliveryColor {
                    primaries: color.primaries,
                    transfer: color.transfer,
                    hdr: color.hdr_metadata.into(),
                },
                cancel.0.pointer(),
                &mut code,
            )
        };
        let pointer = NonNull::new(pointer)
            .ok_or_else(|| check(code, &cancel).err().unwrap_or_else(|| error(code)))?;
        Ok(Self {
            format,
            writer: VideoWriter(pointer),
            profile,
            cancel,
            pictures: 0,
            sound: 0,
            failed: false,
        })
    }

    /// Append one full-range straight-alpha picture in the validated output color space.
    /// `frame` is the consecutive relative ordinal; `rgba` has exact geometry and
    /// the format's declared pixel encoding (RGBA8 or little-endian RGBA16).
    /// Returns after encoding. Sound must catch up before the following picture.
    pub fn picture(&mut self, frame: u64, rgba: &[u8]) -> Result<()> {
        check(0, &self.cancel)?;
        if self.failed
            || frame != self.pictures
            || frame >= self.profile.frames
            || self.sound < self.profile.samples_through(frame)?
            || rgba.len()
                != self.profile.width as usize
                    * self.profile.height as usize
                    * self.format.pixel_encoding().bytes_per_pixel()
        {
            return Err(Error::Invalid(
                "invalid, stale or unbounded delivery picture".into(),
            ));
        }
        let result = self.writer.write(rgba);
        self.failed = result.is_err();
        result?;
        self.pictures += 1;
        Ok(())
    }

    /// Append original-channel float PCM for already written pictures.
    /// `first` is the consecutive relative sample; `samples` has at most 4096
    /// frames. Returns after muxing. Float PCM retains finite headroom;
    /// integer/AAC profiles reject full-scale overflow rather than silently clipping.
    pub fn sound(&mut self, first: u64, samples: &[f32]) -> Result<()> {
        check(0, &self.cancel)?;
        let channels = self.profile.channels.len();
        let frames = (samples.len() / channels) as u64;
        let limit = self.profile.samples_through(self.pictures)?;
        if self.failed
            || first != self.sound
            || samples.is_empty()
            || !samples.len().is_multiple_of(channels)
            || frames > 4096
            || first.checked_add(frames).is_none_or(|end| end > limit)
            || samples.iter().any(|v| !v.is_finite())
            || ((self.format.lossy_sound() || self.format.pcm24())
                && samples.iter().any(|v| v.abs() > 1.))
        {
            return Err(Error::Invalid(
                "invalid, stale or unbounded delivery sound".into(),
            ));
        }
        let code =
            unsafe { eb_delivery_sound(self.writer.0.as_ptr(), samples.as_ptr(), samples.len()) };
        let result = check(code, &self.cancel);
        self.failed = result.is_err();
        result?;
        self.sound += frames;
        Ok(())
    }

    /// Drain the encoder only when the entire declared interval was written.
    /// Consumes this writer; returns after trailer flush, never publishing a path.
    pub fn finish(self) -> Result<()> {
        check(0, &self.cancel)?;
        if self.failed
            || self.pictures != self.profile.frames
            || self.sound != self.profile.samples_through(self.profile.frames)?
        {
            return Err(Error::Invalid("delivery is incomplete".into()));
        }
        let code = unsafe { eb_writer_finish(self.writer.0.as_ptr()) };
        check(code, &self.cancel)?;
        Ok(())
    }
}

impl VideoWriter {
    /// Encode a prototype lossless picture stream.
    /// `path` must be a caller-owned temporary file; `info` supplies dimensions and rational rate.
    /// Returns an FFV1/Matroska encoder. Final publication belongs to the caller.
    pub fn open_temporary(path: &Path, info: MediaInfo) -> Result<Self> {
        if info.width <= 0
            || info.height <= 0
            || info.width > 8192
            || info.height > 8192
            || info.rate_num <= 0
            || info.rate_den <= 0
        {
            return Err(Error::Invalid("invalid export profile".into()));
        }
        let file = match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)
        {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NOFOLLOW)
                .open(path)?,
            Err(e) => return Err(e.into()),
        };
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() != 0 {
            return Err(Error::Invalid(
                "encoder requires an empty regular temporary file".into(),
            ));
        }
        let mut code = 0;
        let pointer = unsafe {
            eb_writer_open(
                file.as_raw_fd(),
                info.width,
                info.height,
                info.rate_num,
                info.rate_den,
                &mut code,
            )
        };
        NonNull::new(pointer).map(Self).ok_or_else(|| error(code))
    }

    /// Append an encoded picture.
    /// `rgba` contains one full-range RGBA8 picture. Returns a codec error on failure.
    pub fn write(&mut self, rgba: &[u8]) -> Result<()> {
        let result = unsafe { eb_writer_frame(self.0.as_ptr(), rgba.as_ptr(), rgba.len()) };
        if result < 0 {
            Err(error(result))
        } else {
            Ok(())
        }
    }

    /// Drain and close the stream trailer.
    /// Consumes the encoder and returns only after all frames are muxed.
    pub fn finish(self) -> Result<()> {
        let result = unsafe { eb_writer_finish(self.0.as_ptr()) };
        if result < 0 {
            Err(error(result))
        } else {
            Ok(())
        }
    }
}

impl Drop for VideoWriter {
    fn drop(&mut self) {
        unsafe {
            eb_writer_close(self.0.as_ptr());
        }
    }
}

pub(crate) fn version() -> String {
    unsafe { CStr::from_ptr(eb_version()).to_string_lossy().into_owned() }
}

pub(crate) fn worker_limits() -> Result<()> {
    for (resource, budget) in [
        (libc::RLIMIT_AS, crate::worker::VIRTUAL_MEMORY_BYTES),
        (libc::RLIMIT_CPU, crate::worker::CPU_SECONDS),
        (libc::RLIMIT_NOFILE, 512),
    ] {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if unsafe { libc::getrlimit(resource, &mut limit) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        limit.rlim_cur = limit.rlim_cur.min(budget).min(limit.rlim_max);
        if unsafe { libc::setrlimit(resource, &limit) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(())
}

pub fn apply_export_worker_limits() -> Result<()> {
    // Allow generous virtual memory for multi-threaded libx264 batch workers while keeping
    // an OS-enforced ceiling against hostile media memory/CPU/FD exhaustion.
    const EXPORT_VM_BYTES: u64 = 8 * 1024 * 1024 * 1024;
    const EXPORT_CPU_SECS: u64 = 7_200;
    const EXPORT_NOFILE: u64 = 1_024;
    for (resource, budget) in [
        (libc::RLIMIT_AS, EXPORT_VM_BYTES),
        (libc::RLIMIT_CPU, EXPORT_CPU_SECS),
        (libc::RLIMIT_NOFILE, EXPORT_NOFILE),
    ] {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if unsafe { libc::getrlimit(resource, &mut limit) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        limit.rlim_cur = limit.rlim_cur.min(budget).min(limit.rlim_max);
        if unsafe { libc::setrlimit(resource, &limit) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    Ok(())
}

pub(crate) fn effective_uid() -> u32 {
    unsafe { libc::geteuid() }
}

pub(crate) const EB_SCRUB_PREEMPTED: i32 = -20001;
pub(crate) const EB_ERR_STREAM_COPY_UNSUPPORTED: i32 = -20002;
pub(crate) const EB_ERR_PACKET_CAP: i32 = -20003;
pub(crate) const EB_ERR_KEYFRAME_CAP: i32 = -20004;
pub(crate) const EB_ERR_DISK_FULL: i32 = -20005;

pub(crate) fn map_clip_error(code: i32, cancel: &Cancellation) -> Error {
    if cancel.is_cancelled() {
        return Error::Cancelled;
    }
    match code {
        EB_SCRUB_PREEMPTED => Error::Preempted,
        EB_ERR_STREAM_COPY_UNSUPPORTED => Error::StreamCopyUnsupported(
            "container or codec is not MP4 stream-copy compatible".into(),
        ),
        EB_ERR_PACKET_CAP => Error::Invalid("recording exceeds the packet indexing budget".into()),
        EB_ERR_KEYFRAME_CAP => {
            Error::Invalid("recording exceeds the keyframe indexing budget".into())
        }
        EB_ERR_DISK_FULL => Error::DiskFull("no space left on device while writing clip".into()),
        c if c == -libc::ENOSPC || c == -libc::EDQUOT => Error::DiskFull(error(code).to_string()),
        _ => error(code),
    }
}

#[repr(C)]
#[derive(Default)]
struct RawIndexResult {
    stream_index: c_int,
    audio_stream_index: c_int,
    width: c_int,
    height: c_int,
    base_num: c_int,
    base_den: c_int,
    fps_num: c_int,
    fps_den: c_int,
    codec_id: c_int,
    audio_codec_id: c_int,
    audio_sample_rate: c_int,
    audio_channels: c_int,
    flags: u32,
    total_video_packets: u64,
    first_pts: i64,
    last_pts: i64,
    end_pts: i64,
    keyframe_count: u32,
    pts: *mut i64,
    dts: *mut i64,
    pos: *mut i64,
    frame_index: *mut u32,
    open_gop: *mut u8,
}

pub(crate) struct NativeIndexData {
    pub stream_index: u32,
    pub audio_stream_index: i32,
    pub width: u32,
    pub height: u32,
    pub base_num: u32,
    pub base_den: u32,
    pub fps_num: u32,
    pub fps_den: u32,
    pub codec_id: i32,
    pub audio_codec_id: i32,
    pub audio_sample_rate: u32,
    pub audio_channels: u32,
    pub flags: u16,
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

pub(crate) struct IndexScanParams<'a> {
    pub requested_stream: Option<u32>,
    pub max_video_packets: u64,
    pub max_keyframes: u32,
    pub force_scan: bool,
    pub cancel: &'a Cancellation,
    pub progress: Option<&'a std::sync::atomic::AtomicU64>,
}

pub(crate) fn index_packets(
    file: &File,
    label: &Path,
    params: &IndexScanParams<'_>,
) -> Result<NativeIndexData> {
    let label = path_string(label)?;
    let req = match params.requested_stream {
        Some(idx) => {
            i32::try_from(idx).map_err(|_| Error::Invalid("stream index overflow".into()))?
        }
        None => -1,
    };
    let mut raw = RawIndexResult {
        audio_stream_index: -1,
        ..Default::default()
    };
    let progress_ptr = params
        .progress
        .map(|p| std::ptr::from_ref(p).cast_mut())
        .unwrap_or(std::ptr::null_mut());
    let code = unsafe {
        eb_index_packets(
            file.as_raw_fd(),
            label.as_ptr(),
            req,
            params.max_video_packets,
            params.max_keyframes,
            c_int::from(params.force_scan),
            params.cancel.0.pointer(),
            progress_ptr,
            &mut raw,
        )
    };
    struct Guard(RawIndexResult);
    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe { eb_index_free(&mut self.0) };
        }
    }
    let guard = Guard(raw);
    if code < 0 {
        return Err(map_clip_error(code, params.cancel));
    }
    params.cancel.check()?;
    let r = &guard.0;
    let count = r.keyframe_count as usize;
    if count == 0
        || r.pts.is_null()
        || r.dts.is_null()
        || r.pos.is_null()
        || r.frame_index.is_null()
        || r.open_gop.is_null()
    {
        return Err(Error::Invalid(
            "native packet index returned empty keyframes".into(),
        ));
    }
    let pts = unsafe { std::slice::from_raw_parts(r.pts, count) }.to_vec();
    let dts = unsafe { std::slice::from_raw_parts(r.dts, count) }.to_vec();
    let pos = unsafe { std::slice::from_raw_parts(r.pos, count) }.to_vec();
    let frame_index = unsafe { std::slice::from_raw_parts(r.frame_index, count) }.to_vec();
    let open_gop = unsafe { std::slice::from_raw_parts(r.open_gop, count) }.to_vec();
    Ok(NativeIndexData {
        stream_index: u32::try_from(r.stream_index)
            .map_err(|_| Error::Invalid("invalid video stream index".into()))?,
        audio_stream_index: r.audio_stream_index,
        width: u32::try_from(r.width).map_err(|_| Error::Invalid("invalid video width".into()))?,
        height: u32::try_from(r.height)
            .map_err(|_| Error::Invalid("invalid video height".into()))?,
        base_num: u32::try_from(r.base_num)
            .map_err(|_| Error::Invalid("invalid time_base numerator".into()))?,
        base_den: u32::try_from(r.base_den)
            .map_err(|_| Error::Invalid("invalid time_base denominator".into()))?,
        fps_num: u32::try_from(r.fps_num)
            .map_err(|_| Error::Invalid("invalid fps numerator".into()))?,
        fps_den: u32::try_from(r.fps_den)
            .map_err(|_| Error::Invalid("invalid fps denominator".into()))?,
        codec_id: r.codec_id,
        audio_codec_id: r.audio_codec_id,
        audio_sample_rate: u32::try_from(r.audio_sample_rate.max(0)).unwrap_or(0),
        audio_channels: u32::try_from(r.audio_channels.max(0)).unwrap_or(0),
        flags: r.flags as u16,
        total_video_packets: r.total_video_packets,
        first_pts: r.first_pts,
        last_pts: r.last_pts,
        end_pts: r.end_pts,
        pts,
        dts,
        pos,
        frame_index,
        open_gop,
    })
}

pub(crate) struct NativeScrubber {
    pointer: NonNull<c_void>,
    cancel: Cancellation,
    pub dst_width: u32,
    pub dst_height: u32,
}

unsafe impl Send for NativeScrubber {}

impl NativeScrubber {
    pub(crate) fn open(
        file: &File,
        label: &Path,
        stream_index: u32,
        max_width: u32,
        max_height: u32,
        cancel: Cancellation,
    ) -> Result<Self> {
        let label = path_string(label)?;
        let st = i32::try_from(stream_index)
            .map_err(|_| Error::Invalid("stream index overflow".into()))?;
        let mw = i32::try_from(max_width).unwrap_or(960);
        let mh = i32::try_from(max_height).unwrap_or(540);
        let mut dst_w = 0;
        let mut dst_h = 0;
        let mut code = 0;
        let ptr = unsafe {
            eb_scrubber_open(
                file.as_raw_fd(),
                label.as_ptr(),
                st,
                mw,
                mh,
                cancel.0.pointer(),
                &mut dst_w,
                &mut dst_h,
                &mut code,
            )
        };
        let pointer = NonNull::new(ptr).ok_or_else(|| map_clip_error(code, &cancel))?;
        let mut scrubber = Self {
            pointer,
            cancel,
            dst_width: 0,
            dst_height: 0,
        };
        let dst_width = u32::try_from(dst_w)
            .ok()
            .filter(|&v| v > 0)
            .ok_or_else(|| Error::Invalid("invalid preview width".into()))?;
        let dst_height = u32::try_from(dst_h)
            .ok()
            .filter(|&v| v > 0)
            .ok_or_else(|| Error::Invalid("invalid preview height".into()))?;
        scrubber.dst_width = dst_width;
        scrubber.dst_height = dst_height;
        Ok(scrubber)
    }

    pub(crate) fn seed_keyframes(&mut self, pts: &[i64], dts: &[i64], pos: &[i64]) -> Result<()> {
        if pts.len() != dts.len() || pts.len() != pos.len() {
            return Err(Error::Invalid("keyframe arrays length mismatch".into()));
        }
        let count = u32::try_from(pts.len())
            .map_err(|_| Error::Invalid("keyframe count overflow".into()))?;
        let code = unsafe {
            eb_scrubber_seed_keyframes(
                self.pointer.as_ptr(),
                pts.as_ptr(),
                dts.as_ptr(),
                pos.as_ptr(),
                count,
            )
        };
        if code < 0 {
            Err(map_clip_error(code, &self.cancel))
        } else {
            Ok(())
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn decode(
        &mut self,
        exact: bool,
        target_pts: i64,
        keyframe_pts: i64,
        keyframe_dts: i64,
        nominal_frame_ticks: i64,
        latest_serial: Option<&std::sync::atomic::AtomicU64>,
        request_serial: u64,
        rgba: &mut [u8],
    ) -> Result<i64> {
        let mut out_pts = 0i64;
        let serial_ptr = latest_serial
            .map(std::ptr::from_ref)
            .unwrap_or(std::ptr::null());
        let code = unsafe {
            eb_scrubber_decode(
                self.pointer.as_ptr(),
                c_int::from(exact),
                target_pts,
                keyframe_pts,
                keyframe_dts,
                nominal_frame_ticks,
                serial_ptr,
                request_serial,
                rgba.as_mut_ptr(),
                rgba.len(),
                &mut out_pts,
            )
        };
        if code < 0 {
            Err(map_clip_error(code, &self.cancel))
        } else {
            Ok(out_pts)
        }
    }

    pub(crate) fn step_next(
        &mut self,
        expected_pts: i64,
        latest_serial: Option<&std::sync::atomic::AtomicU64>,
        request_serial: u64,
        rgba: &mut [u8],
    ) -> Result<i64> {
        let mut out_pts = 0i64;
        let serial_ptr = latest_serial
            .map(std::ptr::from_ref)
            .unwrap_or(std::ptr::null());
        let code = unsafe {
            eb_scrubber_step_next(
                self.pointer.as_ptr(),
                expected_pts,
                serial_ptr,
                request_serial,
                rgba.as_mut_ptr(),
                rgba.len(),
                &mut out_pts,
            )
        };
        if code < 0 {
            Err(map_clip_error(code, &self.cancel))
        } else {
            Ok(out_pts)
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn step_prev(
        &mut self,
        current_pts: i64,
        prev_keyframe_pts: i64,
        prev_keyframe_dts: i64,
        latest_serial: Option<&std::sync::atomic::AtomicU64>,
        request_serial: u64,
        rgba: &mut [u8],
    ) -> Result<i64> {
        let mut out_pts = 0i64;
        let serial_ptr = latest_serial
            .map(std::ptr::from_ref)
            .unwrap_or(std::ptr::null());
        let code = unsafe {
            eb_scrubber_step_prev(
                self.pointer.as_ptr(),
                current_pts,
                prev_keyframe_pts,
                prev_keyframe_dts,
                serial_ptr,
                request_serial,
                rgba.as_mut_ptr(),
                rgba.len(),
                &mut out_pts,
            )
        };
        if code < 0 {
            Err(map_clip_error(code, &self.cancel))
        } else {
            Ok(out_pts)
        }
    }
}

#[repr(C)]
struct EBClipExtractor {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Default)]
pub(crate) struct RawClipExtractResult {
    pub actual_start_tick: i64,
    pub actual_end_tick: i64,
    pub out_duration_ticks: i64,
    pub video_frames: u64,
    pub audio_packets: u64,
    pub src_width: u32,
    pub src_height: u32,
    pub out_width: u32,
    pub out_height: u32,
    pub out_tb_num: i32,
    pub out_tb_den: i32,
    pub out_fps_num: i32,
    pub out_fps_den: i32,
    pub has_audio: i32,
    pub padded_odd_dim: i32,
    pub actual_mode: i32,
}

unsafe extern "C" {
    fn eb_clip_extractor_open(
        input_fd: c_int,
        label: *const c_char,
        video_stream: c_int,
        audio_stream: c_int,
        cancel: *mut c_void,
        error_out: *mut c_int,
    ) -> *mut EBClipExtractor;
    fn eb_clip_extractor_close(ex: *mut EBClipExtractor);
    fn eb_clip_extractor_is_broken(ex: *const EBClipExtractor) -> c_int;
    fn eb_clip_extractor_seed_keyframes(
        ex: *mut EBClipExtractor,
        pts: *const i64,
        dts: *const i64,
        pos: *const i64,
        count: u32,
    ) -> c_int;
    fn eb_clip_extractor_can_copy(
        ex: *const EBClipExtractor,
        reason_buf: *mut c_char,
        reason_cap: usize,
    ) -> c_int;
    fn eb_clip_extract_copy(
        ex: *mut EBClipExtractor,
        output_fd: c_int,
        target_kf_pts: i64,
        target_kf_dts: i64,
        end_tick: i64,
        nominal_frame_ticks: i64,
        fps_num: i32,
        fps_den: i32,
        cancel: *mut c_void,
        progress_packets: *mut std::sync::atomic::AtomicU64,
        out: *mut RawClipExtractResult,
    ) -> c_int;
    fn eb_clip_extract_accurate(
        ex: *mut EBClipExtractor,
        output_fd: c_int,
        start_tick: i64,
        end_tick: i64,
        target_kf_pts: i64,
        first_pts: i64,
        nominal_frame_ticks: i64,
        fps_num: i32,
        fps_den: i32,
        cancel: *mut c_void,
        progress_packets: *mut std::sync::atomic::AtomicU64,
        out: *mut RawClipExtractResult,
    ) -> c_int;
}

pub(crate) struct NativeClipExtractor {
    pointer: NonNull<EBClipExtractor>,
    cancel: Cancellation,
}

// SAFETY: NativeClipExtractor owns its FFmpeg AVFormatContext and is only accessed via `&mut self`.
unsafe impl Send for NativeClipExtractor {}

impl Drop for NativeClipExtractor {
    fn drop(&mut self) {
        unsafe { eb_clip_extractor_close(self.pointer.as_ptr()) };
    }
}

pub(crate) struct ExtractCopyParams<'a> {
    pub target_kf_pts: i64,
    pub target_kf_dts: i64,
    pub end_tick: i64,
    pub nominal_frame_ticks: i64,
    pub fps_num: i32,
    pub fps_den: i32,
    pub progress: Option<&'a std::sync::atomic::AtomicU64>,
}

pub(crate) struct ExtractAccurateParams<'a> {
    pub start_tick: i64,
    pub end_tick: i64,
    pub target_kf_pts: i64,
    pub first_pts: i64,
    pub nominal_frame_ticks: i64,
    pub fps_num: i32,
    pub fps_den: i32,
    pub progress: Option<&'a std::sync::atomic::AtomicU64>,
}

impl NativeClipExtractor {
    pub(crate) fn open(
        input_file: &File,
        label: &Path,
        video_stream: u32,
        audio_stream: Option<u32>,
        cancel: Cancellation,
    ) -> Result<Self> {
        let label = path_string(label)?;
        let vs =
            c_int::try_from(video_stream).map_err(|_| Error::Invalid("stream overflow".into()))?;
        let as_idx = match audio_stream {
            Some(a) => c_int::try_from(a).map_err(|_| Error::Invalid("stream overflow".into()))?,
            None => -1,
        };
        let mut err = 0;
        let ptr = unsafe {
            eb_clip_extractor_open(
                input_file.as_raw_fd(),
                label.as_ptr(),
                vs,
                as_idx,
                cancel.0.pointer(),
                &mut err,
            )
        };
        let Some(pointer) = NonNull::new(ptr) else {
            return Err(map_clip_error(err, &cancel));
        };
        Ok(Self { pointer, cancel })
    }

    pub(crate) fn is_broken(&self) -> bool {
        unsafe { eb_clip_extractor_is_broken(self.pointer.as_ptr()) != 0 }
    }

    pub(crate) fn seed_keyframes(&mut self, pts: &[i64], dts: &[i64], pos: &[i64]) -> Result<()> {
        if pts.len() != dts.len() || pts.len() != pos.len() {
            return Err(Error::Invalid("keyframe arrays length mismatch".into()));
        }
        let count = u32::try_from(pts.len())
            .map_err(|_| Error::Invalid("keyframe count overflow".into()))?;
        let code = unsafe {
            eb_clip_extractor_seed_keyframes(
                self.pointer.as_ptr(),
                pts.as_ptr(),
                dts.as_ptr(),
                pos.as_ptr(),
                count,
            )
        };
        if code < 0 {
            Err(map_clip_error(code, &self.cancel))
        } else {
            Ok(())
        }
    }

    pub(crate) fn can_copy(&self) -> std::result::Result<(), String> {
        let mut buf = [0u8; 256];
        let ok = unsafe {
            eb_clip_extractor_can_copy(
                self.pointer.as_ptr(),
                buf.as_mut_ptr().cast::<c_char>(),
                buf.len(),
            )
        };
        if ok != 0 {
            Ok(())
        } else {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            let msg = String::from_utf8_lossy(&buf[..end]).into_owned();
            Err(if msg.is_empty() {
                "stream copy unsupported for this recording".into()
            } else {
                msg
            })
        }
    }

    pub(crate) fn extract_copy(
        &mut self,
        output_file: &File,
        params: &ExtractCopyParams<'_>,
    ) -> Result<RawClipExtractResult> {
        let mut out = RawClipExtractResult::default();
        let progress_ptr = params
            .progress
            .map(|p| std::ptr::from_ref(p).cast_mut())
            .unwrap_or(std::ptr::null_mut());
        let code = unsafe {
            eb_clip_extract_copy(
                self.pointer.as_ptr(),
                output_file.as_raw_fd(),
                params.target_kf_pts,
                params.target_kf_dts,
                params.end_tick,
                params.nominal_frame_ticks,
                params.fps_num,
                params.fps_den,
                self.cancel.0.pointer(),
                progress_ptr,
                &mut out,
            )
        };
        if code < 0 {
            Err(map_clip_error(code, &self.cancel))
        } else {
            self.cancel.check()?;
            Ok(out)
        }
    }

    pub(crate) fn extract_accurate(
        &mut self,
        output_file: &File,
        params: &ExtractAccurateParams<'_>,
    ) -> Result<RawClipExtractResult> {
        let mut out = RawClipExtractResult::default();
        let progress_ptr = params
            .progress
            .map(|p| std::ptr::from_ref(p).cast_mut())
            .unwrap_or(std::ptr::null_mut());
        let code = unsafe {
            eb_clip_extract_accurate(
                self.pointer.as_ptr(),
                output_file.as_raw_fd(),
                params.start_tick,
                params.end_tick,
                params.target_kf_pts,
                params.first_pts,
                params.nominal_frame_ticks,
                params.fps_num,
                params.fps_den,
                self.cancel.0.pointer(),
                progress_ptr,
                &mut out,
            )
        };
        if code < 0 {
            Err(map_clip_error(code, &self.cancel))
        } else {
            self.cancel.check()?;
            Ok(out)
        }
    }
}

impl Drop for NativeScrubber {
    fn drop(&mut self) {
        unsafe { eb_scrubber_close(self.pointer.as_ptr()) };
    }
}
