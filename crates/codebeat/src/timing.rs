//! Frame quantisation helpers and the per-track scheduling compensation policy.

use clap_host::{HostProfile, Rounding};
use std::fmt::{Display, Formatter};
use std::str::FromStr;

/// Rounds an absolute stream frame to the plugin's quantisation grid.
///
/// Stream-anchored quantisation uses frame 0 as the grid origin. For a
/// [`clap_host::Anchor::BlockStart`] profile the host still starts blocks on
/// grid-aligned frames (frame 0 and multiples of the grid), so the origin is 0
/// as well.
pub fn quantize_frame(frame: u64, grid: u64, rounding: Rounding) -> u64 {
    debug_assert!(grid > 0);
    match rounding {
        Rounding::Floor => frame / grid * grid,
        Rounding::Ceil => frame.div_ceil(grid) * grid,
        Rounding::Nearest => (frame + grid / 2) / grid * grid,
    }
}

/// Per-track scheduling policy for plugins with a measured quantisation grid.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TimingPolicy {
    /// Pre-round event stamps up to the plugin grid. The plugin's own rounding
    /// then lands on that exact grid frame, so playback is never early.
    #[default]
    NeverEarly,
    /// Round event stamps to the nearest grid frame. This is the opt-out that
    /// minimises average timing error instead of forbidding early playback.
    Nearest,
}

impl Display for TimingPolicy {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NeverEarly => f.write_str("never_early"),
            Self::Nearest => f.write_str("nearest"),
        }
    }
}

impl FromStr for TimingPolicy {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "never_early" | "never-early" => Ok(Self::NeverEarly),
            "nearest" => Ok(Self::Nearest),
            other => Err(format!(
                "unknown timing policy {other:?}; expected `never_early` or `nearest`"
            )),
        }
    }
}

/// Applies a track's timing policy to one absolute event frame.
///
/// Sample-exact profiles (`grid = None`) and degenerate one-frame grids leave
/// frames untouched.
pub fn compensate_frame(frame: u64, profile: &HostProfile, policy: TimingPolicy) -> u64 {
    let Some(grid) = profile.grid.filter(|&grid| grid > 1) else {
        return frame;
    };
    let rounding = match policy {
        TimingPolicy::NeverEarly => Rounding::Ceil,
        TimingPolicy::Nearest => Rounding::Nearest,
    };
    quantize_frame(frame, grid, rounding)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap_host::Anchor;

    fn profile(grid: Option<u64>) -> HostProfile {
        HostProfile {
            grid,
            anchor: Anchor::StreamStart,
            round: Rounding::Floor,
        }
    }

    #[test]
    fn sample_exact_profile_is_unchanged() {
        let profile = profile(None);
        for frame in [0, 1, 31, 32, 33, 12_345] {
            assert_eq!(
                compensate_frame(frame, &profile, TimingPolicy::NeverEarly),
                frame
            );
            assert_eq!(
                compensate_frame(frame, &profile, TimingPolicy::Nearest),
                frame
            );
        }
    }

    #[test]
    fn never_early_rounds_up_to_grid() {
        let profile = profile(Some(32));
        assert_eq!(compensate_frame(0, &profile, TimingPolicy::NeverEarly), 0);
        assert_eq!(compensate_frame(1, &profile, TimingPolicy::NeverEarly), 32);
        assert_eq!(compensate_frame(31, &profile, TimingPolicy::NeverEarly), 32);
        assert_eq!(compensate_frame(32, &profile, TimingPolicy::NeverEarly), 32);
        assert_eq!(compensate_frame(33, &profile, TimingPolicy::NeverEarly), 64);
    }

    #[test]
    fn nearest_rounds_to_closest_grid_frame() {
        let profile = profile(Some(32));
        assert_eq!(compensate_frame(0, &profile, TimingPolicy::Nearest), 0);
        assert_eq!(compensate_frame(1, &profile, TimingPolicy::Nearest), 0);
        assert_eq!(compensate_frame(15, &profile, TimingPolicy::Nearest), 0);
        assert_eq!(compensate_frame(16, &profile, TimingPolicy::Nearest), 32);
        assert_eq!(compensate_frame(33, &profile, TimingPolicy::Nearest), 32);
        assert_eq!(compensate_frame(48, &profile, TimingPolicy::Nearest), 64);
        assert_eq!(compensate_frame(64, &profile, TimingPolicy::Nearest), 64);
    }

    #[test]
    fn quantize_matches_rounding_modes() {
        assert_eq!(quantize_frame(33, 32, Rounding::Floor), 32);
        assert_eq!(quantize_frame(33, 32, Rounding::Ceil), 64);
        assert_eq!(quantize_frame(33, 32, Rounding::Nearest), 32);
        assert_eq!(quantize_frame(48, 32, Rounding::Nearest), 64);
    }
}
