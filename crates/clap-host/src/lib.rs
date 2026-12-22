//! General CLAP host library for CodeBeat.

mod bundle;
mod clock;
mod error;
mod events;
mod host;
mod main_loop;
mod mixer;
mod processor;
mod session;
mod types;

pub use clock::{ClockInfo, HostClock};
pub use error::ClapHostError;
pub use events::{EventKind, ScheduledEvent};
pub use mixer::{
    DEFAULT_LIMITER_CEILING, DEFAULT_LIMITER_LOOKAHEAD_MS, DEFAULT_LIMITER_RELEASE_MS,
    LookaheadLimiter, MasterBus, MasterMixer, TrackMixer,
};
pub use processor::{ClapPluginProcessor, PluginProcessor};
pub use session::{ClapPluginSession, MainThreadService};
pub use types::{
    Anchor, AudioBuffers, AudioConfig, AudioError, AudioPortLayout, HostParamInfo, HostProfile,
    NegotiatedNoteDialect, NotePortLayout, PortLayout, Rounding,
};
