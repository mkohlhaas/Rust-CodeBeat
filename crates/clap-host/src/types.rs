//! Host-owned planar audio buffers and public host types.

use std::fmt::{Display, Formatter};

/// Planar audio storage owned by the host.
#[derive(Debug, Clone)]
pub struct AudioBuffers {
    channels: Vec<Vec<f32>>,
}

impl AudioBuffers {
    /// Allocates `channel_count` channels, each holding up to `max_frames` frames.
    pub fn new(channel_count: usize, max_frames: usize) -> Self {
        Self {
            channels: (0..channel_count)
                .map(|_| vec![0.0f32; max_frames])
                .collect(),
        }
    }

    /// Number of channels.
    pub fn channel_count(&self) -> usize {
        self.channels.len()
    }

    /// Maximum frames each channel can hold.
    pub fn max_frames(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }

    /// Zeroes the first `frames` frames of every channel.
    pub fn clear(&mut self, frames: usize) {
        for channel in &mut self.channels {
            channel[..frames].fill(0.0);
        }
    }

    /// Immutable access to all channels.
    pub fn channels(&self) -> &[Vec<f32>] {
        &self.channels
    }

    /// Immutable access to one channel.
    pub fn channel(&self, index: usize) -> &[f32] {
        &self.channels[index]
    }

    /// Mutable access to one channel.
    pub fn channel_mut(&mut self, index: usize) -> &mut [f32] {
        &mut self.channels[index]
    }

    /// Mutable access to all channels.
    pub fn channels_mut(&mut self) -> &mut [Vec<f32>] {
        &mut self.channels
    }

    /// Adds `other` into `self` for the first `frames` frames.
    pub fn mix_from(&mut self, other: &AudioBuffers, frames: usize) {
        let pairs = self.channels.iter_mut().zip(other.channels.iter());
        for (dst, src) in pairs {
            for (d, s) in dst[..frames].iter_mut().zip(&src[..frames]) {
                *d += *s;
            }
        }
    }
}

/// Configuration passed to `clap_plugin.activate`.
#[derive(Debug, Clone, Copy)]
pub struct AudioConfig {
    pub sample_rate: f64,
    pub min_frames_count: u32,
    pub max_frames_count: u32,
}

/// Errors raised while processing a block on the audio thread.
#[derive(Debug, Clone)]
pub enum AudioError {
    ProcessingFailed(String),
    FramesExceedCapacity { requested: usize, capacity: usize },
}

impl Display for AudioError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ProcessingFailed(msg) => write!(f, "plugin processing failed: {msg}"),
            Self::FramesExceedCapacity {
                requested,
                capacity,
            } => write!(
                f,
                "requested {requested} frames, but host buffers only hold {capacity}"
            ),
        }
    }
}

impl std::error::Error for AudioError {}

/// Measured quantisation behaviour of a plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostProfile {
    /// Quantisation grid in frames; `None` means sample-exact.
    pub grid: Option<u64>,
    pub anchor: Anchor,
    pub round: Rounding,
}

impl Default for HostProfile {
    fn default() -> Self {
        Self {
            grid: None,
            anchor: Anchor::StreamStart,
            round: Rounding::Floor,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    StreamStart,
    BlockStart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rounding {
    Floor,
    Ceil,
    Nearest,
}

/// Note dialect selected for a note port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NegotiatedNoteDialect {
    Clap,
    Midi,
}

/// Metadata describing an audio port, copied from the plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioPortLayout {
    pub id: u32,
    pub name: String,
    pub channel_count: u32,
    pub is_main: bool,
}

/// Metadata describing a note port, copied from the plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotePortLayout {
    pub id: u32,
    pub name: String,
    pub dialect: NegotiatedNoteDialect,
}

/// Metadata describing one CLAP parameter. Values are plain CLAP values, not
/// normalised to `0.0..=1.0`.
#[derive(Debug, Clone, PartialEq)]
pub struct HostParamInfo {
    pub id: u32,
    pub name: String,
    pub module: String,
    pub min_value: f64,
    pub max_value: f64,
    pub default_value: f64,
    /// Raw CLAP parameter-info flag bits.
    pub flags: u32,
}

impl HostParamInfo {
    pub fn is_stepped(&self) -> bool {
        use clack_extensions::params::ParamInfoFlags;
        self.flags & ParamInfoFlags::IS_STEPPED.bits() != 0
    }

    pub fn is_readonly(&self) -> bool {
        use clack_extensions::params::ParamInfoFlags;
        self.flags & ParamInfoFlags::IS_READONLY.bits() != 0
    }

    pub fn is_hidden(&self) -> bool {
        use clack_extensions::params::ParamInfoFlags;
        self.flags & ParamInfoFlags::IS_HIDDEN.bits() != 0
    }
}

/// Declared port layout, used for buffer allocation.
#[derive(Debug, Clone, Default)]
pub struct PortLayout {
    pub audio_inputs: Vec<AudioPortLayout>,
    pub audio_outputs: Vec<AudioPortLayout>,
    pub note_inputs: Vec<NotePortLayout>,
    pub note_outputs: Vec<NotePortLayout>,
}
