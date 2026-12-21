//! Offline plugin quantisation probe.
//!
//! The probe renders the plugin through [`ClapPluginSession`] and
//! [`PluginProcessor`] only — it does not touch JACK or any real-time thread.
//! It plays note pairs at high MIDI keys and sweeps the gap between the two
//! note-ons. Because both onsets share the same attack shape and latency, the
//! difference `delta = onset(probe) - onset(reference)` cancels those effects
//! and exposes the plugin's internal quantisation staircase.

use crate::timing::quantize_frame;
use clap_host::{
    Anchor, AudioBuffers, AudioConfig, ClapHostError, ClapPluginSession, HostProfile,
    PluginProcessor, Rounding, ScheduledEvent,
};
use std::fmt::{Display, Formatter};
use std::path::Path;

const PROBE_SAMPLE_RATE: f64 = 48_000.0;
const PROBE_MIN_FRAMES: u32 = 32;
const PROBE_MAX_FRAMES: u32 = 4096;
const PROBE_KEY: u8 = 127;
const PROBE_VELOCITY: f32 = 0.8;
const PROBE_GATE: u64 = 512;
const PAIR_SPACING: u64 = 8192;
const PROBE_OFFSET: u64 = 4096;
const SWEEP_PAIRS: usize = 512;
const MAX_PROBE_GRID: u64 = 512;
const ONSET_THRESHOLD_RATIO: f32 = 0.005;
const ONSET_WINDOW_BEFORE: u64 = 1024;
const ONSET_WINDOW_AFTER: u64 = 1536;

/// Result of probing one plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeOutcome {
    pub plugin_name: String,
    pub plugin_id: String,
    pub plugin_version: String,
    pub profile: HostProfile,
}

#[derive(Debug)]
pub enum ProbeError {
    Host(ClapHostError),
    NoNoteInput(String),
    Silent,
    OnsetNotFound { frame: u64 },
    Processing(String),
}

impl Display for ProbeError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Host(err) => write!(f, "{err}"),
            Self::NoNoteInput(plugin) => {
                write!(f, "plugin {plugin:?} has no note input port to probe")
            }
            Self::Silent => f.write_str("plugin rendered only silence"),
            Self::OnsetNotFound { frame } => {
                write!(f, "no audible onset found near frame {frame}")
            }
            Self::Processing(message) => write!(f, "plugin processing failed: {message}"),
        }
    }
}

impl std::error::Error for ProbeError {}

impl From<ClapHostError> for ProbeError {
    fn from(err: ClapHostError) -> Self {
        Self::Host(err)
    }
}

/// Loads a bundle, renders it offline, and measures its quantisation profile.
pub fn probe_bundle(
    bundle_path: impl AsRef<Path>,
    plugin_id: Option<&str>,
) -> Result<ProbeOutcome, ProbeError> {
    let config = AudioConfig {
        sample_rate: PROBE_SAMPLE_RATE,
        min_frames_count: PROBE_MIN_FRAMES,
        max_frames_count: PROBE_MAX_FRAMES,
    };
    let mut session = ClapPluginSession::load(bundle_path.as_ref(), plugin_id, config)?;
    if session.layout().note_inputs.is_empty() {
        return Err(ProbeError::NoNoteInput(session.plugin_name().to_owned()));
    }

    // Pass 1: block size aligned to the usual host grids, sweep the gap and
    // infer grid plus rounding. Stream-anchored and block-anchored models
    // coincide under aligned blocks, so anchor detection is a second pass.
    let pairs = build_pairs(SWEEP_PAIRS);
    let events = build_events(&pairs);
    let total_frames = pair_render_frames(SWEEP_PAIRS);
    let signal = render_signal(
        &mut session,
        &events,
        total_frames,
        PROBE_MAX_FRAMES as usize,
    )?;
    let samples = detect_pair_samples(&signal, &pairs)?;
    let (grid, round) = infer_stream_profile(&samples, MAX_PROBE_GRID);

    let anchor = if let Some(grid) = grid {
        // Pass 2: deliberately use a block size coprime with the grid so
        // block-relative and stream-relative grids drift against each other.
        let block_size = choose_unaligned_block(grid);
        let count = (grid * 2).clamp(128, SWEEP_PAIRS as u64) as usize;
        let anchor_pairs = build_pairs(count);
        let anchor_events = build_events(&anchor_pairs);
        let anchor_total = pair_render_frames(count);
        let anchor_signal = render_signal(&mut session, &anchor_events, anchor_total, block_size)?;
        let anchor_samples = detect_pair_samples(&anchor_signal, &anchor_pairs)?;
        infer_anchor(&anchor_samples, grid, round, block_size)
    } else {
        Anchor::StreamStart
    };

    Ok(ProbeOutcome {
        plugin_name: session.plugin_name().to_owned(),
        plugin_id: session.plugin_id().to_owned(),
        plugin_version: session.plugin_version().to_owned(),
        profile: HostProfile {
            grid,
            anchor,
            round,
        },
    })
}

fn build_pairs(count: usize) -> Vec<(u64, u64)> {
    (0..count)
        .map(|i| {
            let reference = (i as u64 + 1) * PAIR_SPACING;
            let gap = i as u64 + 1;
            (reference, reference + PROBE_OFFSET + gap)
        })
        .collect()
}

fn pair_render_frames(count: usize) -> usize {
    ((count as u64 + 1) * PAIR_SPACING) as usize
}

fn build_events(pairs: &[(u64, u64)]) -> Vec<ScheduledEvent> {
    let mut events = Vec::with_capacity(pairs.len() * 4);
    for &(reference, probe) in pairs {
        for frame in [reference, probe] {
            events.push(ScheduledEvent::note_on(frame, PROBE_KEY, PROBE_VELOCITY));
            events.push(ScheduledEvent::note_off(frame + PROBE_GATE, PROBE_KEY, 0.0));
        }
    }
    events.sort_by_key(|event| event.frame);
    events
}

fn render_signal(
    session: &mut ClapPluginSession,
    events: &[ScheduledEvent],
    total_frames: usize,
    block_size: usize,
) -> Result<Vec<f32>, ProbeError> {
    let mut processor = session.start()?;
    let mut master = AudioBuffers::new(2, PROBE_MAX_FRAMES as usize);
    let mut signal = Vec::with_capacity(total_frames);
    let mut pos = 0usize;

    while pos < total_frames {
        let n_frames = block_size.min(total_frames - pos);
        master.clear(n_frames);
        match processor.process_block(pos as u64, n_frames, events, &mut master) {
            Ok(()) => {
                let left = &master.channel(0)[..n_frames];
                let right = &master.channel(1)[..n_frames];
                for i in 0..n_frames {
                    signal.push(left[i].abs().max(right[i].abs()));
                }
            }
            Err(err) => {
                session.stop(processor);
                return Err(ProbeError::Processing(err.to_string()));
            }
        }
        pos += n_frames;
    }
    session.stop(processor);
    Ok(signal)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PairSample {
    reference: u64,
    probe: u64,
    delta: i64,
}

fn detect_pair_samples(
    signal: &[f32],
    pairs: &[(u64, u64)],
) -> Result<Vec<PairSample>, ProbeError> {
    let peak = signal.iter().fold(0.0f32, |a, &b| a.max(b));
    if peak < 1e-6 {
        return Err(ProbeError::Silent);
    }
    let threshold = peak * ONSET_THRESHOLD_RATIO;
    let find_onset = |frame: u64| -> Result<i64, ProbeError> {
        let start = frame.saturating_sub(ONSET_WINDOW_BEFORE) as usize;
        let end = ((frame + ONSET_WINDOW_AFTER) as usize).min(signal.len());
        if start >= end {
            return Err(ProbeError::OnsetNotFound { frame });
        }
        signal[start..end]
            .iter()
            .position(|&value| value > threshold)
            .map(|offset| (start + offset) as i64)
            .ok_or(ProbeError::OnsetNotFound { frame })
    };

    let mut samples = Vec::with_capacity(pairs.len());
    for &(reference, probe) in pairs {
        let onset_reference = find_onset(reference)?;
        let onset_probe = find_onset(probe)?;
        samples.push(PairSample {
            reference,
            probe,
            delta: onset_probe - onset_reference,
        });
    }
    Ok(samples)
}

/// Robust residual score: 90th percentile of the absolute residual. Pair
/// differences cancel latency, so a correct model's residuals are centred on
/// zero; unlike a range-only score, this also penalises a wrong rounding mode
/// whose residuals form a plateau away from zero. The quantile tolerates a few
/// onset-detection glitches.
fn residual_score(residuals: &mut [i64]) -> i64 {
    if residuals.is_empty() {
        return 0;
    }
    for residual in residuals.iter_mut() {
        *residual = residual.abs();
    }
    residuals.sort_unstable();
    let index = (residuals.len() * 90 / 100).min(residuals.len() - 1);
    residuals[index]
}

fn model_spread(samples: &[PairSample], predict: impl Fn(u64) -> u64) -> i64 {
    let mut residuals: Vec<i64> = samples
        .iter()
        .map(|sample| {
            let predicted = predict(sample.probe) as i64 - predict(sample.reference) as i64;
            sample.delta - predicted
        })
        .collect();
    residual_score(&mut residuals)
}

fn infer_stream_profile(samples: &[PairSample], max_grid: u64) -> (Option<u64>, Rounding) {
    let exact_score = model_spread(samples, |frame| frame);
    let mut best: Option<(u64, Rounding, i64)> = None;
    for grid in 2..=max_grid {
        for rounding in [Rounding::Floor, Rounding::Ceil, Rounding::Nearest] {
            let score = model_spread(samples, |frame| quantize_frame(frame, grid, rounding));
            if best.is_none_or(|(_, _, best_score)| score < best_score) {
                best = Some((grid, rounding, score));
            }
        }
    }
    if let Some((grid, rounding, score)) = best {
        let improvement = exact_score - score;
        let relative_improvement = score * 100 <= exact_score * 70;
        if improvement >= 2 && relative_improvement {
            return (Some(grid), rounding);
        }
    }
    (None, Rounding::Floor)
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let next = a % b;
        a = b;
        b = next;
    }
    a
}

fn choose_unaligned_block(grid: u64) -> usize {
    let mut candidate = u64::from(PROBE_MAX_FRAMES);
    while candidate >= u64::from(PROBE_MIN_FRAMES) && gcd(candidate, grid) != 1 {
        candidate -= 1;
    }
    if candidate < u64::from(PROBE_MIN_FRAMES) {
        candidate = u64::from(PROBE_MAX_FRAMES) - 1;
        while candidate >= u64::from(PROBE_MIN_FRAMES) && candidate % grid == 0 {
            candidate -= 1;
        }
    }
    candidate as usize
}

fn infer_anchor(
    samples: &[PairSample],
    grid: u64,
    rounding: Rounding,
    block_size: usize,
) -> Anchor {
    let block_size = block_size as u64;
    let stream_score = model_spread(samples, |frame| quantize_frame(frame, grid, rounding));
    let block_score = model_spread(samples, |frame| {
        let block_start = frame / block_size * block_size;
        block_start + quantize_frame(frame - block_start, grid, rounding)
    });
    if block_score < stream_score {
        Anchor::BlockStart
    } else {
        Anchor::StreamStart
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_samples<F>(count: usize, mut effective: F) -> Vec<PairSample>
    where
        F: FnMut(u64) -> u64,
    {
        build_pairs(count)
            .into_iter()
            .enumerate()
            .map(|(i, (reference, probe))| {
                // Deterministic small onset-threshold jitter.
                let jitter = (i as i64 % 5) - 2;
                let latency = 85i64;
                let onset_reference = effective(reference) as i64 + latency + jitter;
                let onset_probe = effective(probe) as i64 + latency - jitter;
                PairSample {
                    reference,
                    probe,
                    delta: onset_probe - onset_reference,
                }
            })
            .collect()
    }

    #[test]
    fn synthetic_surge_profile() {
        let samples = synthetic_samples(256, |frame| quantize_frame(frame, 32, Rounding::Floor));
        assert_eq!(
            infer_stream_profile(&samples, MAX_PROBE_GRID),
            (Some(32), Rounding::Floor)
        );
    }

    #[test]
    fn synthetic_dexed_profile() {
        let samples = synthetic_samples(256, |frame| quantize_frame(frame, 64, Rounding::Ceil));
        assert_eq!(
            infer_stream_profile(&samples, MAX_PROBE_GRID),
            (Some(64), Rounding::Ceil)
        );
    }

    #[test]
    fn synthetic_nearest_profile() {
        let samples = synthetic_samples(256, |frame| quantize_frame(frame, 48, Rounding::Nearest));
        assert_eq!(
            infer_stream_profile(&samples, MAX_PROBE_GRID),
            (Some(48), Rounding::Nearest)
        );
    }

    #[test]
    fn synthetic_sample_exact_profile() {
        let samples = synthetic_samples(256, |frame| frame);
        assert_eq!(
            infer_stream_profile(&samples, MAX_PROBE_GRID),
            (None, Rounding::Floor)
        );
    }

    #[test]
    fn synthetic_anchor_detection() {
        let grid = 32;
        let rounding = Rounding::Ceil;
        let block_size = choose_unaligned_block(grid);
        let stream_samples = synthetic_samples(512, |frame| quantize_frame(frame, grid, rounding));
        assert_eq!(
            infer_anchor(&stream_samples, grid, rounding, block_size),
            Anchor::StreamStart
        );

        let block_samples = synthetic_samples(512, |frame| {
            let block_start = frame / block_size as u64 * block_size as u64;
            block_start + quantize_frame(frame - block_start, grid, rounding)
        });
        assert_eq!(
            infer_anchor(&block_samples, grid, rounding, block_size),
            Anchor::BlockStart
        );
    }

    #[test]
    fn surge_xt_ground_truth() {
        let path = Path::new("/usr/lib/clap/Surge XT.clap");
        if !path.exists() {
            eprintln!("skipping Surge XT probe: bundle not installed");
            return;
        }
        let outcome = probe_bundle(path, None).expect("probe Surge XT");
        assert_eq!(
            outcome.profile,
            HostProfile {
                grid: Some(32),
                anchor: Anchor::StreamStart,
                round: Rounding::Floor,
            },
            "Surge XT ground truth profile"
        );
    }

    #[test]
    fn dexed_measured_profile() {
        let path = Path::new("/usr/lib/clap/Dexed.clap");
        if !path.exists() {
            eprintln!("skipping Dexed probe: bundle not installed");
            return;
        }
        let outcome = probe_bundle(path, None).expect("probe Dexed");
        assert_eq!(
            outcome.profile,
            HostProfile {
                grid: Some(64),
                anchor: Anchor::StreamStart,
                round: Rounding::Ceil,
            },
            "Dexed measured profile"
        );
    }
}
