//! Minimal CLAP host library for CodeBeat.

mod bundle;
mod error;
mod events;
mod host;
mod processor;
mod session;
mod types;

pub use error::ClapHostError;
pub use events::{EventKind, ScheduledEvent};
pub use processor::{ClapPluginProcessor, PluginProcessor};
pub use session::ClapPluginSession;
pub use types::{
    Anchor, AudioBuffers, AudioConfig, AudioError, AudioPortLayout, HostProfile,
    NegotiatedNoteDialect, NotePortLayout, PortLayout, Rounding,
};
