//! Coherent frame/time snapshots for control-plane clients.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Snapshot of the host transport position.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClockInfo {
    /// Audio frames processed since stream start.
    pub frame: u64,
    /// Wall-clock timestamp in nanoseconds corresponding to `frame`.
    pub timestamp_ns: u64,
    /// Sample rate used for the frame/timestamp mapping.
    pub sample_rate: f64,
}

/// Lock-free host clock readable from the control thread while audio advances.
#[derive(Debug)]
pub struct HostClock {
    frame: AtomicU64,
    sample_rate_bits: AtomicU64,
    base_timestamp_ns: AtomicU64,
}

impl HostClock {
    /// Creates a clock starting at frame 0 at the current wall-clock time.
    pub fn new(sample_rate: f64) -> Self {
        let sample_rate = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate
        } else {
            48_000.0
        };
        Self {
            frame: AtomicU64::new(0),
            sample_rate_bits: AtomicU64::new(sample_rate.to_bits()),
            base_timestamp_ns: AtomicU64::new(now_ns()),
        }
    }

    /// Advances the frame counter by `frames`.
    pub fn advance(&self, frames: u64) {
        self.frame.fetch_add(frames, Ordering::AcqRel);
    }

    /// Sets the absolute frame counter.
    pub fn set_frame(&self, frame: u64) {
        self.frame.store(frame, Ordering::Release);
    }

    /// Resets the frame counter and re-anchors the wall-clock timestamp.
    pub fn reset(&self) {
        self.frame.store(0, Ordering::Release);
        self.base_timestamp_ns.store(now_ns(), Ordering::Release);
    }

    /// Returns a coherent frame and timestamp snapshot.
    pub fn clock_info(&self) -> ClockInfo {
        let frame = self.frame.load(Ordering::Acquire);
        let sample_rate = f64::from_bits(self.sample_rate_bits.load(Ordering::Acquire));
        let base = self.base_timestamp_ns.load(Ordering::Acquire);
        let offset_ns = (frame as f64 * 1_000_000_000.0 / sample_rate) as u64;
        ClockInfo {
            frame,
            timestamp_ns: base.saturating_add(offset_ns),
            sample_rate,
        }
    }

    /// Alias for [`Self::clock_info`].
    pub fn snapshot(&self) -> ClockInfo {
        self.clock_info()
    }
}

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_info_tracks_frames_and_timestamps() {
        let clock = HostClock::new(48_000.0);
        let start = clock.clock_info();
        assert_eq!(start.frame, 0);
        assert_eq!(start.sample_rate, 48_000.0);

        clock.advance(1024);
        let later = clock.clock_info();
        assert_eq!(later.frame, 1024);
        let expected_offset = (1024.0 * 1_000_000_000.0 / 48_000.0) as u64;
        assert_eq!(later.timestamp_ns - start.timestamp_ns, expected_offset);

        clock.set_frame(48_000);
        let one_second = clock.clock_info();
        assert_eq!(one_second.frame, 48_000);
        assert_eq!(one_second.timestamp_ns - start.timestamp_ns, 1_000_000_000);
    }

    #[test]
    fn invalid_sample_rate_falls_back_to_48k() {
        let clock = HostClock::new(0.0);
        assert_eq!(clock.clock_info().sample_rate, 48_000.0);
    }
}
