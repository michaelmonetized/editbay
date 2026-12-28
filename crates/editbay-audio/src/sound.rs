use editbay_core::{DocumentVersion, SoundBlockPlan, SoundProfile, SoundSample, SoundSnapshot};
use editbay_media::{
    Cancellation, Error, NativePcmCache, PcmBudget, PcmProvider, PcmStats, Result,
};
use serde::Serialize;
mod kernels;
mod source_preparation;
pub use kernels::KernelStats;
use kernels::Kernels;
pub use source_preparation::{SoundPreparation, SoundSourceProgress};
use std::{
    f64::consts::PI,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

const MAXIMUM_STEP: f64 = 16.;
const SINC_LOBES: f64 = 48.;
const DOWNSAMPLE_CUTOFF: f64 = 0.95;

/// Bounds for worker-side sound mixing and band-limited interpolation.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct SoundRenderBudget {
    pub live_bytes: usize,
    pub operations: usize,
    pub kernel_bytes: usize,
    pub kernel_entries: usize,
}
impl Default for SoundRenderBudget {
    fn default() -> Self {
        Self {
            live_bytes: 32 * 1024 * 1024,
            operations: 16 * 1024 * 1024,
            kernel_bytes: 512 * 1024,
            kernel_entries: 256,
        }
    }
}
struct Charge {
    bytes: usize,
    live: Arc<AtomicUsize>,
}
impl Drop for Charge {
    fn drop(&mut self) {
        self.live.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

/// Immutable rendered float sound with retained consumer memory accounting.
pub struct SoundBuffer {
    samples: Vec<f32>,
    profile: SoundProfile,
    first_sample: u64,
    _charge: Charge,
}
impl SoundBuffer {
    /// Inspect rendered samples without channel conversion or clipping.
    /// Takes no arguments; returns interleaved float PCM in the declared layout.
    pub fn samples(&self) -> &[f32] {
        &self.samples
    }
    /// Inspect the explicit rate and channel identities.
    /// Takes no arguments; returns the immutable output profile.
    pub fn profile(&self) -> &SoundProfile {
        &self.profile
    }
    /// Inspect the exact output interval.
    /// Takes no arguments; returns first output sample and frame count.
    pub fn interval(&self) -> (u64, usize) {
        (
            self.first_sample,
            self.samples.len() / self.profile.channels.len(),
        )
    }
}

/// A privately owned, revision-bound sound publication.
/// Payload replacement cannot preserve a valid publication receipt.
/// ```compile_fail,E0616
/// fn replace(a: &mut editbay_audio::SoundResult, b: editbay_audio::SoundResult) {
///     a.sound = b.sound;
/// }
/// ```
pub struct SoundResult {
    sound: Arc<SoundBuffer>,
    version: DocumentVersion,
    content_sha256: String,
    owner: Arc<()>,
}
impl SoundResult {
    /// Retain this receipt's immutable rendered sound.
    /// Takes no arguments; returns the exact charged buffer without payload mutation.
    pub fn sound(&self) -> &Arc<SoundBuffer> {
        &self.sound
    }
    /// Inspect the captured document publication owner.
    /// Takes no arguments; returns this receipt's immutable document version.
    pub fn version(&self) -> DocumentVersion {
        self.version
    }
    /// Inspect the immutable sound block's semantic identity.
    /// Takes no arguments; returns its content hash separately from revision ownership.
    pub fn sha256(&self) -> &str {
        &self.content_sha256
    }
}

/// Retained native sound evaluator shared by preview and durable delivery workers.
pub struct SoundRenderer<P: PcmProvider = NativePcmCache> {
    snapshot: Arc<SoundSnapshot>,
    pcm: P,
    budget: SoundRenderBudget,
    live: Arc<AtomicUsize>,
    cancel: Cancellation,
    owner: Arc<()>,
    kernels: Kernels,
    mix_scratch: Vec<f64>,
}
impl SoundRenderer {
    /// Bind one compiled sound graph to bounded native PCM reads.
    /// `snapshot` owns the graph, both budgets bound memory/work and `cancel`
    /// interrupts decoding and mixing. Returns an empty worker-side evaluator.
    pub fn new(
        snapshot: Arc<SoundSnapshot>,
        pcm_budget: PcmBudget,
        budget: SoundRenderBudget,
        cancel: Cancellation,
    ) -> Result<Self> {
        let pcm = NativePcmCache::new(snapshot.evaluation().clone(), pcm_budget, cancel.clone())?;
        Self::with_provider(snapshot, pcm, budget)
    }
}
impl<P: PcmProvider> SoundRenderer<P> {
    /// Mutably inspect the privately owned provider before device startup.
    /// Takes no arguments; returns the provider for worker scheduling setup.
    pub fn pcm_provider_mut(&mut self) -> &mut P {
        &mut self.pcm
    }
    /// Inspect the source provider for supervision and resource measurements.
    /// Takes no arguments; returns the retained provider without ownership mutation.
    pub fn pcm_provider(&self) -> &P {
        &self.pcm
    }
    /// Bind a captured sound graph to an existing native or isolated PCM provider.
    /// `snapshot` and `pcm` must own the same evaluation snapshot; `budget`
    /// bounds rendering. Returns an evaluator sharing the provider's cancellation.
    pub fn with_provider(
        snapshot: Arc<SoundSnapshot>,
        pcm: P,
        budget: SoundRenderBudget,
    ) -> Result<Self> {
        let cancel = pcm.cancellation().clone();
        if cancel.is_cancelled() {
            return Err(Error::Cancelled);
        }
        if !Arc::ptr_eq(snapshot.evaluation(), pcm.snapshot()) {
            return Err(Error::Invalid(
                "sound provider owns a different source snapshot".into(),
            ));
        }
        if budget.live_bytes == 0
            || budget.live_bytes > 512 * 1024 * 1024
            || budget.operations == 0
            || budget.operations > 128 * 1024 * 1024
            || budget.kernel_bytes > 16 * 1024 * 1024
            || budget.kernel_entries > 4096
        {
            return Err(Error::Invalid(
                "sound render budgets exceed supported limits".into(),
            ));
        }
        Ok(Self {
            snapshot,
            pcm,
            budget,
            live: Arc::new(AtomicUsize::new(0)),
            cancel,
            owner: Arc::new(()),
            kernels: Kernels::new(budget.kernel_bytes, budget.kernel_entries),
            mix_scratch: Vec::new(),
        })
    }

    /// Evaluate an owned block using unchanged channels and finite float headroom.
    /// `plan` comes from this exact compiler. Returns summed original-channel PCM;
    /// fractional/retimed centers use a 48-lobe Blackman-windowed sinc with a
    /// 0.95 downsampling cutoff. Integer unity-rate samples are copied exactly.
    /// Freeze is declared silence; unsupported slopes above 16 are rejected.
    pub fn render(&mut self, plan: &SoundBlockPlan) -> Result<SoundResult> {
        self.check()?;
        self.snapshot.validate_plan(plan)?;
        let (first_sample, frames) = plan.interval();
        let channels = plan.profile().channels.len();
        let count = frames as usize * channels;
        let bytes = count * 4;
        let mut operations = 0usize;
        let mut source_points = Vec::with_capacity(plan.sources().len());
        for source in plan.sources() {
            let mut points = Vec::with_capacity(source.samples.len());
            for sample in &source.samples {
                let prepared = match sample {
                    Some(sample) => {
                        let p = point(*sample)?;
                        operations = operations
                            .checked_add(p.taps().checked_mul(channels).ok_or_else(|| {
                                Error::Invalid("sound operation count overflow".into())
                            })?)
                            .ok_or_else(|| {
                                Error::Invalid("sound operation count overflow".into())
                            })?;
                        if operations > self.budget.operations {
                            return Err(Error::Invalid(
                                "sound interpolation exceeds its operation budget".into(),
                            ));
                        }
                        Some(p)
                    }
                    None => None,
                };
                points.push(prepared);
            }
            source_points.push(points);
        }
        self.live
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |live| {
                live.checked_add(bytes)
                    .filter(|total| *total <= self.budget.live_bytes)
            })
            .map_err(|_| {
                Error::Invalid("rendered sound is pinned by consumers; release blocks".into())
            })?;
        let charge = Charge {
            bytes,
            live: self.live.clone(),
        };
        if self.mix_scratch.len() < count {
            self.mix_scratch.resize(count, 0.0);
        }
        self.mix_scratch[..count].fill(0.0);
        for (source, points) in plan.sources().iter().zip(&source_points) {
            self.check()?;
            let Some(start) = points.iter().flatten().map(|p| p.start).min() else {
                continue;
            };
            let end = points.iter().flatten().map(|p| p.end).max().unwrap();
            let length = u32::try_from(i128::from(end) - i128::from(start)).map_err(|_| {
                Error::Invalid("sound source window exceeds its bounded interval".into())
            })?;
            let input = self
                .pcm
                .interval(source.source, source.stream, start, length)?;
            let (actual_first, actual_frames, actual_channels) = input.pcm().interval();
            if actual_channels != channels {
                return Err(Error::Invalid("sound channel routing is undeclared".into()));
            }
            if actual_first != start
                || actual_frames != length as usize
                || (length as usize).checked_mul(channels) != Some(input.pcm().samples().len())
            {
                return Err(Error::Invalid(
                    "sound source window differs from requested interval".into(),
                ));
            }
            SourceMix {
                source: &source.samples,
                points,
                input: input.pcm().samples(),
                first: start,
                channels,
            }
            .mix(
                &mut self.mix_scratch[..count],
                &mut self.kernels,
                &self.cancel,
            )?;
            self.pcm.validate_result(&input)?;
        }
        self.check()?;
        let samples = self.mix_scratch[..count]
            .iter()
            .map(|&v| v as f32)
            .collect::<Vec<_>>();
        if samples.iter().any(|v| !v.is_finite()) {
            return Err(Error::Invalid(
                "mixed sound exceeds finite float headroom".into(),
            ));
        }
        Ok(SoundResult {
            sound: Arc::new(SoundBuffer {
                samples,
                profile: plan.profile().clone(),
                first_sample,
                _charge: charge,
            }),
            version: plan.version(),
            content_sha256: plan.sha256().into(),
            owner: self.owner.clone(),
        })
    }

    /// Reject foreign or obsolete rendered publications.
    /// `result` is a rendered block; returns success only under this worker owner.
    pub fn validate_result(&mut self, result: &SoundResult) -> Result<()> {
        self.check()?;
        if !Arc::ptr_eq(&self.owner, &result.owner) {
            return Err(Error::Invalid(
                "sound result belongs to a foreign or obsolete renderer".into(),
            ));
        }
        self.pcm.check_sources()
    }
    /// Recheck all decoded source bytes before durable delivery publication.
    /// Takes no arguments; returns after every retained source checksum matches.
    pub fn verify_sources(&mut self) -> Result<()> {
        self.pcm.verify_sources()
    }
    /// Check an idle provider and the identities of its retained sources.
    /// Takes no arguments; returns a visible cancellation, source or worker error.
    /// This runs on the preparation worker, never on a device callback.
    pub fn poll(&mut self) -> Result<()> {
        self.check()?;
        self.pcm.check_sources()
    }
    /// Inspect retained native sample accounting.
    /// Takes no arguments; returns PCM cache, consumer and decoder resource use.
    pub fn pcm_stats(&self) -> PcmStats {
        self.pcm.stats()
    }
    /// Inspect lifetime-charged rendered sound memory.
    /// Takes no arguments; returns bytes held by all consumers of this renderer.
    pub fn live_bytes(&self) -> usize {
        self.live.load(Ordering::Acquire)
    }
    /// Inspect bounded interpolation storage and exact coefficient reuse.
    /// Takes no arguments; returns actual entry metadata and coefficient bytes
    /// separately from rendered buffers and native PCM ownership.
    pub fn kernel_stats(&self) -> KernelStats {
        self.kernels.stats()
    }
    /// Release native source/cache ownership and invalidate sound publications.
    /// Takes no arguments; consumer-held sound remains immutable and charged.
    pub fn clear(&mut self) {
        self.pcm.clear();
        self.kernels.clear();
        self.mix_scratch = Vec::new();
        self.owner = Arc::new(());
    }
    fn check(&self) -> Result<()> {
        if self.cancel.is_cancelled() {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
}
struct SourceMix<'a> {
    source: &'a [Option<SoundSample>],
    points: &'a [Option<Point>],
    input: &'a [f32],
    first: i64,
    channels: usize,
}
impl SourceMix<'_> {
    /// Sum one pinned source using the audio library's compiled sample loop.
    /// `output` holds the mix, `kernels` bounds coefficient reuse and `cancel`
    /// interrupts every 32 frames. Returns after preserving tap and channel order.
    fn mix(&self, output: &mut [f64], kernels: &mut Kernels, cancel: &Cancellation) -> Result<()> {
        let channels = self.channels;
        for (frame, point) in self.points.iter().enumerate() {
            if frame.is_multiple_of(32) && cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let Some(point) = point else {
                continue;
            };
            let gain = self.source[frame].unwrap().gain;
            let out = &mut output[frame * channels..(frame + 1) * channels];
            if point.exact {
                let index = (point.start - self.first) as usize * channels;
                for (value, sample) in out.iter_mut().zip(&self.input[index..index + channels]) {
                    *value += f64::from(*sample) * gain;
                }
            } else if let Some(kernel) = kernels.get(point) {
                let normalization = kernel.normalization;
                if !normalization.is_finite() || normalization.abs() < 0.5 {
                    return Err(Error::Invalid("invalid sound interpolation kernel".into()));
                }
                let base = (point.origin + kernel.first_relative - self.first) as usize * channels;
                let window = &self.input[base..base + kernel.weights.len() * channels];
                match channels {
                    1 => {
                        let mut s0 = 0.0f64;
                        for (&sample, &weight) in window.iter().zip(&kernel.weights) {
                            s0 += f64::from(sample) * weight;
                        }
                        out[0] += s0 * gain / normalization;
                    }
                    2 => {
                        let (mut s0, mut s1) = (0.0f64, 0.0f64);
                        for (pair, &weight) in window.as_chunks::<2>().0.iter().zip(&kernel.weights)
                        {
                            s0 += f64::from(pair[0]) * weight;
                            s1 += f64::from(pair[1]) * weight;
                        }
                        out[0] += s0 * gain / normalization;
                        out[1] += s1 * gain / normalization;
                    }
                    _ => {
                        let mut sum = [0f64; 64];
                        let acc = &mut sum[..channels];
                        for (frame_samples, &weight) in
                            window.chunks_exact(channels).zip(&kernel.weights)
                        {
                            for (value, &sample) in acc.iter_mut().zip(frame_samples) {
                                *value += f64::from(sample) * weight;
                            }
                        }
                        for channel in 0..channels {
                            out[channel] += acc[channel] * gain / normalization;
                        }
                    }
                }
            } else {
                let mut sum = [0f64; 64];
                let mut normalization = 0.;
                for relative in point.start - point.origin..point.end - point.origin {
                    if let Some(weight) = point.weight(relative) {
                        normalization += weight;
                        let offset = (point.origin + relative - self.first) as usize * channels;
                        for (value, sample) in sum[..channels]
                            .iter_mut()
                            .zip(&self.input[offset..offset + channels])
                        {
                            *value += f64::from(*sample) * weight;
                        }
                    }
                }
                if !normalization.is_finite() || normalization.abs() < 0.5 {
                    return Err(Error::Invalid("invalid sound interpolation kernel".into()));
                }
                for channel in 0..channels {
                    out[channel] += sum[channel] * gain / normalization;
                }
            }
        }
        Ok(())
    }
}
struct Point {
    origin: i64,
    fraction: f64,
    cutoff: f64,
    start: i64,
    end: i64,
    exact: bool,
}
impl Point {
    fn taps(&self) -> usize {
        (self.end - self.start) as usize
    }
    fn weight(&self, relative: i64) -> Option<f64> {
        let distance = (relative as f64 - self.fraction) * self.cutoff;
        if !distance.is_finite() || distance.abs() >= SINC_LOBES {
            return None;
        }
        let phase = distance / SINC_LOBES;
        let window = 0.42 + 0.5 * (PI * phase).cos() + 0.08 * (2. * PI * phase).cos();
        let sinc = if distance.abs() < 1e-12 {
            1.
        } else {
            (PI * distance).sin() / (PI * distance)
        };
        Some(sinc * window * self.cutoff)
    }
}
fn point(sample: SoundSample) -> Result<Point> {
    if !sample.step.is_finite()
        || sample.step == 0.
        || sample.step.abs() > MAXIMUM_STEP
        || sample.center.denominator == 0
    {
        return Err(Error::Invalid("unsupported sound resampling slope".into()));
    }
    let numerator = i128::from(sample.center.numerator) * 2 - i128::from(sample.center.denominator);
    let denominator = i128::from(sample.center.denominator) * 2;
    let integer = numerator.div_euclid(denominator);
    let exact = sample.step.abs() <= 1. && numerator.rem_euclid(denominator) == 0;
    let origin = i64::try_from(integer)
        .map_err(|_| Error::Invalid("sound sample origin overflow".into()))?;
    let fraction = numerator.rem_euclid(denominator) as f64 / denominator as f64;
    let cutoff = if sample.step.abs() > 1. {
        DOWNSAMPLE_CUTOFF / sample.step.abs()
    } else {
        1.
    };
    let radius = if exact {
        0
    } else {
        (SINC_LOBES / cutoff).ceil() as i128
    };
    let start = i64::try_from(integer - radius)
        .map_err(|_| Error::Invalid("sound interpolation start overflow".into()))?;
    let end = i64::try_from(integer + radius + 1)
        .map_err(|_| Error::Invalid("sound interpolation end overflow".into()))?;
    Ok(Point {
        origin,
        fraction,
        cutoff,
        start,
        end,
        exact,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fractional_kernel_phase_survives_large_absolute_source_origins() {
        let origin = 1i64 << 54;
        let prepared = point(SoundSample {
            center: editbay_core::SourcePosition::new(origin, 1).unwrap(),
            gain: 1.,
            reverse: false,
            step: 1.5,
        })
        .unwrap();
        assert_eq!(prepared.origin, origin - 1);
        assert_eq!(prepared.fraction, 0.5);
        assert!(!prepared.exact);
        let distance = ((i128::from(origin) - i128::from(prepared.origin)) as f64
            - prepared.fraction)
            * prepared.cutoff;
        assert!((distance - 0.95 / 3.).abs() < 1e-15);
    }
}
