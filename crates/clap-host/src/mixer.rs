//! Mixer gain/pan/mute stages and the master-bus lookahead limiter.

use crate::types::AudioBuffers;

/// Default master limiter ceiling: -1 dBFS.
pub const DEFAULT_LIMITER_CEILING: f32 = 0.891_250_9;
/// Default master limiter lookahead in milliseconds.
pub const DEFAULT_LIMITER_LOOKAHEAD_MS: f32 = 5.0;
/// Default master limiter release time in milliseconds.
pub const DEFAULT_LIMITER_RELEASE_MS: f32 = 100.0;

/// Per-track mixer settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackMixer {
    /// Linear gain applied to the track output. Negative/non-finite values fall back safely.
    pub gain: f32,
    /// Stereo balance in `-1.0..=1.0` (negative = left, positive = right).
    pub pan: f32,
    pub mute: bool,
}

impl Default for TrackMixer {
    fn default() -> Self {
        Self {
            gain: 1.0,
            pan: 0.0,
            mute: false,
        }
    }
}

impl TrackMixer {
    /// Mixes a plugin's main output channels into the stereo master bus.
    ///
    /// A mono source is duplicated to both master channels. Pan uses a balance
    /// law that is unity at the centre and attenuates the opposite channel.
    pub fn mix_into(&self, source: &[Vec<f32>], master: &mut AudioBuffers, n_frames: usize) {
        if self.mute || n_frames == 0 || source.is_empty() || master.channel_count() == 0 {
            return;
        }

        let gain = sanitize_gain(self.gain);
        if gain <= 0.0 {
            return;
        }
        let pan = if self.pan.is_finite() {
            self.pan.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let left_pan = if pan > 0.0 { 1.0 - pan } else { 1.0 };
        let right_pan = if pan < 0.0 { 1.0 + pan } else { 1.0 };
        let left_gain = gain * left_pan;
        let right_gain = gain * right_pan;

        if source.len() == 1 {
            let mono = &source[0][..n_frames];
            if master.channel_count() >= 2 {
                let left_dst = &mut master.channel_mut(0)[..n_frames];
                for (dst, src) in left_dst.iter_mut().zip(mono) {
                    *dst += *src * left_gain;
                }
                let right_dst = &mut master.channel_mut(1)[..n_frames];
                for (dst, src) in right_dst.iter_mut().zip(mono) {
                    *dst += *src * right_gain;
                }
            } else {
                let mono_gain = 0.5 * (left_gain + right_gain);
                let dst = &mut master.channel_mut(0)[..n_frames];
                for (dst, src) in dst.iter_mut().zip(mono) {
                    *dst += *src * mono_gain;
                }
            }
            return;
        }

        let left = &source[0][..n_frames];
        let right = &source[1][..n_frames];
        if master.channel_count() >= 2 {
            let left_dst = &mut master.channel_mut(0)[..n_frames];
            for (dst, src) in left_dst.iter_mut().zip(left) {
                *dst += *src * left_gain;
            }
            let right_dst = &mut master.channel_mut(1)[..n_frames];
            for (dst, src) in right_dst.iter_mut().zip(right) {
                *dst += *src * right_gain;
            }
        } else {
            let dst = &mut master.channel_mut(0)[..n_frames];
            for (dst, (left, right)) in dst.iter_mut().zip(left.iter().zip(right)) {
                *dst += (*left * left_gain + *right * right_gain) * 0.5;
            }
        }
    }
}

/// Master-bus mixer settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MasterMixer {
    pub gain: f32,
    pub mute: bool,
}

impl Default for MasterMixer {
    fn default() -> Self {
        Self {
            gain: 1.0,
            mute: false,
        }
    }
}

impl MasterMixer {
    /// Applies master gain and mute in place to all master channels.
    pub fn apply(&self, audio: &mut AudioBuffers, n_frames: usize) {
        if n_frames == 0 || audio.channel_count() == 0 {
            return;
        }
        if self.mute {
            for channel in audio.channels_mut() {
                channel[..n_frames].fill(0.0);
            }
            return;
        }
        let gain = sanitize_gain(self.gain);
        if (gain - 1.0).abs() <= f32::EPSILON {
            return;
        }
        for channel in audio.channels_mut() {
            for sample in &mut channel[..n_frames] {
                *sample *= gain;
            }
        }
    }
}

/// Stereo-linked lookahead brickwall limiter.
///
/// The limiter delays the signal by its lookahead so it can see peaks before
/// they reach the output. Gain reduction is applied immediately (attack) and
/// recovers exponentially over the release time. All memory is allocated when
/// the limiter is constructed; processing performs no allocation.
#[derive(Debug, Clone)]
pub struct LookaheadLimiter {
    delay: Vec<[f32; 2]>,
    write_index: usize,
    gain: f32,
    release_coeff: f32,
    ceiling: f32,
    sample_rate: f64,
}

impl LookaheadLimiter {
    /// Creates a limiter with the default lookahead, release, and ceiling.
    pub fn new(sample_rate: f64) -> Self {
        Self::with_settings(
            sample_rate,
            DEFAULT_LIMITER_LOOKAHEAD_MS,
            DEFAULT_LIMITER_RELEASE_MS,
            DEFAULT_LIMITER_CEILING,
        )
    }

    /// Creates a limiter with explicit settings.
    pub fn with_settings(
        sample_rate: f64,
        lookahead_ms: f32,
        release_ms: f32,
        ceiling: f32,
    ) -> Self {
        let sample_rate = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate
        } else {
            48_000.0
        };
        let lookahead_frames = if lookahead_ms.is_finite() && lookahead_ms > 0.0 {
            (sample_rate * f64::from(lookahead_ms) / 1000.0).round() as usize
        } else {
            0
        };
        let release_frames = if release_ms.is_finite() && release_ms > 0.0 {
            sample_rate * f64::from(release_ms) / 1000.0
        } else {
            0.0
        };
        let release_coeff = if release_frames <= 0.0 {
            0.0
        } else {
            (-1.0 / release_frames).exp() as f32
        };
        let ceiling = if ceiling.is_finite() && ceiling > 0.0 {
            ceiling
        } else {
            DEFAULT_LIMITER_CEILING
        };

        Self {
            delay: vec![[0.0; 2]; lookahead_frames],
            write_index: 0,
            gain: 1.0,
            release_coeff,
            ceiling,
            sample_rate,
        }
    }

    /// Latency in frames introduced by the lookahead delay.
    pub fn latency_frames(&self) -> usize {
        self.delay.len()
    }

    /// Configured sample rate.
    pub fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    /// Clears the delay line and resets gain reduction.
    pub fn reset(&mut self) {
        self.delay.fill([0.0; 2]);
        self.write_index = 0;
        self.gain = 1.0;
    }

    /// Processes the master audio in place.
    pub fn process(&mut self, audio: &mut AudioBuffers, n_frames: usize) {
        if n_frames == 0 || audio.channel_count() == 0 {
            return;
        }

        let channels = audio.channels_mut();
        let (left_channel, rest) = channels.split_first_mut().expect("channel count checked");
        let left = &mut left_channel[..n_frames];
        if let Some(right_channel) = rest.first_mut() {
            let right = &mut right_channel[..n_frames];
            for (left_sample, right_sample) in left.iter_mut().zip(right.iter_mut()) {
                let (out_l, out_r) = self.process_sample(*left_sample, *right_sample);
                *left_sample = out_l;
                *right_sample = out_r;
            }
        } else {
            for sample in left.iter_mut() {
                let (out_l, _) = self.process_sample(*sample, *sample);
                *sample = out_l;
            }
        }
    }

    fn process_sample(&mut self, left: f32, right: f32) -> (f32, f32) {
        if self.delay.is_empty() {
            let peak = left.abs().max(right.abs());
            let gain = self.update_gain(peak);
            return (left * gain, right * gain);
        }

        let delayed = self.delay[self.write_index];
        let mut peak = left.abs().max(right.abs());
        for frame in &self.delay {
            let ring_peak = frame[0].abs().max(frame[1].abs());
            if ring_peak > peak {
                peak = ring_peak;
            }
        }
        self.delay[self.write_index] = [left, right];
        self.write_index += 1;
        if self.write_index == self.delay.len() {
            self.write_index = 0;
        }
        let gain = self.update_gain(peak);
        (delayed[0] * gain, delayed[1] * gain)
    }

    fn update_gain(&mut self, peak: f32) -> f32 {
        let target = if peak > self.ceiling {
            self.ceiling / peak
        } else {
            1.0
        };
        if target < self.gain {
            self.gain = target;
        } else if target > self.gain {
            self.gain = target + (self.gain - target) * self.release_coeff;
            if self.gain > target {
                self.gain = target;
            }
        }
        self.gain
    }
}

/// Master-bus processing: master mixer followed by the lookahead limiter.
#[derive(Debug, Clone)]
pub struct MasterBus {
    pub mixer: MasterMixer,
    pub limiter: LookaheadLimiter,
}

impl MasterBus {
    pub fn new(sample_rate: f64) -> Self {
        Self {
            mixer: MasterMixer::default(),
            limiter: LookaheadLimiter::new(sample_rate),
        }
    }

    pub fn with_limiter(limiter: LookaheadLimiter) -> Self {
        Self {
            mixer: MasterMixer::default(),
            limiter,
        }
    }

    pub fn set_mixer(&mut self, mixer: MasterMixer) {
        self.mixer = mixer;
    }

    pub fn process(&mut self, audio: &mut AudioBuffers, n_frames: usize) {
        self.mixer.apply(audio, n_frames);
        self.limiter.process(audio, n_frames);
    }

    pub fn latency_frames(&self) -> usize {
        self.limiter.latency_frames()
    }
}

fn sanitize_gain(gain: f32) -> f32 {
    if gain.is_finite() { gain.max(0.0) } else { 1.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buffers(data: &[&[f32]]) -> AudioBuffers {
        let max_frames = data.iter().map(|channel| channel.len()).max().unwrap_or(0);
        let mut audio = AudioBuffers::new(data.len(), max_frames);
        for (index, channel) in data.iter().enumerate() {
            audio.channel_mut(index)[..channel.len()].copy_from_slice(channel);
        }
        audio
    }

    #[test]
    fn default_track_mixer_sums_stereo_at_unity() {
        let source = vec![vec![0.25, -0.5, 1.0], vec![0.5, 0.25, -1.0]];
        let mut master = AudioBuffers::new(2, 3);
        TrackMixer::default().mix_into(&source, &mut master, 3);
        assert_eq!(&master.channel(0)[..3], &[0.25, -0.5, 1.0]);
        assert_eq!(&master.channel(1)[..3], &[0.5, 0.25, -1.0]);
    }

    #[test]
    fn track_mixer_applies_gain_pan_and_mute() {
        let source = vec![vec![1.0, 1.0], vec![1.0, 1.0]];

        let mut master = AudioBuffers::new(2, 2);
        let mixer = TrackMixer {
            gain: 0.5,
            pan: -1.0,
            mute: false,
        };
        mixer.mix_into(&source, &mut master, 2);
        assert_eq!(&master.channel(0)[..2], &[0.5, 0.5]);
        assert_eq!(&master.channel(1)[..2], &[0.0, 0.0]);

        let mut master = AudioBuffers::new(2, 2);
        let mixer = TrackMixer {
            gain: 0.5,
            pan: 1.0,
            mute: false,
        };
        mixer.mix_into(&source, &mut master, 2);
        assert_eq!(&master.channel(0)[..2], &[0.0, 0.0]);
        assert_eq!(&master.channel(1)[..2], &[0.5, 0.5]);

        let mut master = AudioBuffers::new(2, 2);
        let mixer = TrackMixer {
            gain: 1.0,
            pan: 0.0,
            mute: true,
        };
        mixer.mix_into(&source, &mut master, 2);
        assert_eq!(&master.channel(0)[..2], &[0.0, 0.0]);
        assert_eq!(&master.channel(1)[..2], &[0.0, 0.0]);
    }

    #[test]
    fn mono_source_is_duplicated_with_pan() {
        let source = vec![vec![1.0, 2.0]];
        let mut master = AudioBuffers::new(2, 2);
        let mixer = TrackMixer {
            gain: 1.0,
            pan: 0.5,
            mute: false,
        };
        mixer.mix_into(&source, &mut master, 2);
        assert_eq!(&master.channel(0)[..2], &[0.5, 1.0]);
        assert_eq!(&master.channel(1)[..2], &[1.0, 2.0]);
    }

    #[test]
    fn master_mixer_applies_gain_and_mute() {
        let mut master = buffers(&[&[1.0, -2.0], &[0.5, 0.25]]);
        MasterMixer {
            gain: 0.5,
            mute: false,
        }
        .apply(&mut master, 2);
        assert_eq!(&master.channel(0)[..2], &[0.5, -1.0]);
        assert_eq!(&master.channel(1)[..2], &[0.25, 0.125]);

        MasterMixer {
            gain: 1.0,
            mute: true,
        }
        .apply(&mut master, 2);
        assert_eq!(&master.channel(0)[..2], &[0.0, 0.0]);
        assert_eq!(&master.channel(1)[..2], &[0.0, 0.0]);
    }

    #[test]
    fn limiter_delays_quiet_signal_by_lookahead() {
        let mut limiter = LookaheadLimiter::with_settings(48_000.0, 5.0, 50.0, 0.9);
        let lookahead = limiter.latency_frames();
        assert_eq!(lookahead, 240);

        let input: Vec<f32> = (0..512).map(|i| (i as f32 * 0.001).sin() * 0.1).collect();
        let mut master = buffers(&[&input, &input]);
        limiter.process(&mut master, input.len());

        assert!(master.channel(0)[..lookahead].iter().all(|&s| s == 0.0));
        for i in lookahead..input.len() {
            let expected = input[i - lookahead];
            assert!((master.channel(0)[i] - expected).abs() < 1e-6);
            assert!((master.channel(1)[i] - expected).abs() < 1e-6);
        }
    }

    #[test]
    fn limiter_keeps_transient_at_or_below_ceiling() {
        let ceiling = 0.8;
        let mut limiter = LookaheadLimiter::with_settings(48_000.0, 2.0, 100.0, ceiling);
        let lookahead = limiter.latency_frames();
        let mut input = vec![0.05f32; 2048];
        for sample in &mut input[900..950] {
            *sample = 1.5;
        }
        let input_copy = input.clone();
        let mut master = buffers(&[&input, &input]);
        limiter.process(&mut master, input.len());

        for channel in 0..2 {
            for (index, &sample) in master.channel(channel)[..input.len()].iter().enumerate() {
                assert!(
                    sample.abs() <= ceiling + 1e-6,
                    "channel {channel} frame {index} exceeded ceiling: {sample}"
                );
            }
        }
        // Outside the delayed transient, the quiet signal is untouched.
        assert!((master.channel(0)[lookahead + 10] - 0.05).abs() < 1e-6);
        // The delayed transient is limited near the ceiling.
        let transient_peak = master.channel(0)[lookahead + 920..lookahead + 950]
            .iter()
            .fold(0.0f32, |acc, &s| acc.max(s.abs()));
        assert!(
            (transient_peak - ceiling).abs() < 0.02,
            "peak was {transient_peak}"
        );
        let _ = input_copy;
    }

    #[test]
    fn limiter_is_stereo_linked() {
        let ceiling = 0.5;
        let mut limiter = LookaheadLimiter::with_settings(48_000.0, 1.0, 20.0, ceiling);
        let lookahead = limiter.latency_frames();
        let left = vec![1.0f32; 512];
        let right = vec![0.1f32; 512];
        let mut master = buffers(&[&left, &right]);
        limiter.process(&mut master, 512);

        let left_level = master.channel(0)[lookahead + 10];
        let right_level = master.channel(1)[lookahead + 10];
        assert!((left_level - ceiling).abs() < 1e-4);
        assert!((right_level - ceiling * 0.1).abs() < 1e-4);
    }

    #[test]
    fn limiter_releases_after_transient() {
        let ceiling = 0.5;
        let mut limiter = LookaheadLimiter::with_settings(48_000.0, 1.0, 5.0, ceiling);
        let lookahead = limiter.latency_frames();
        let mut input = vec![0.1f32; 48_000];
        for sample in &mut input[100..120] {
            *sample = 1.0;
        }
        let mut master = buffers(&[&input]);
        limiter.process(&mut master, input.len());

        let late_sample = master.channel(0)[input.len() - 1];
        assert!(
            (late_sample - 0.1).abs() < 1e-4,
            "late sample was {late_sample}"
        );
        assert_eq!(limiter.latency_frames(), lookahead);
    }

    #[test]
    fn master_bus_applies_mute() {
        let mut bus = MasterBus::new(48_000.0);
        bus.set_mixer(MasterMixer {
            gain: 0.5,
            mute: true,
        });
        let mut master = buffers(&[&[1.0; 64], &[1.0; 64]]);
        bus.process(&mut master, 64);
        assert!(master.channel(0)[..64].iter().all(|&s| s == 0.0));
        assert!(master.channel(1)[..64].iter().all(|&s| s == 0.0));
        assert_eq!(bus.latency_frames(), 240);
    }
}
