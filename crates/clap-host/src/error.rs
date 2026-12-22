use std::fmt::{Display, Formatter};

/// Errors returned by the CLAP host library.
#[derive(Debug)]
pub enum ClapHostError {
    BundleNotFound(String),
    LoadFailed(String),
    NoAudioOutput(String),
    MissingPluginFactory(String),
    PluginNotFound(String),
    HostInfo(String),
    PluginInstance(String),
    Activation(String),
    StartProcessing(String),
    Processing(String),
    UnsupportedExtension(String),
    State(String),
}

impl Display for ClapHostError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BundleNotFound(path) => write!(f, "bundle not found: {path}"),
            Self::LoadFailed(msg) => write!(f, "failed to load CLAP bundle: {msg}"),
            Self::NoAudioOutput(msg) => write!(f, "plugin has no audio output: {msg}"),
            Self::MissingPluginFactory(path) => {
                write!(f, "CLAP bundle has no plugin factory: {path}")
            }
            Self::PluginNotFound(msg) => write!(f, "plugin not found: {msg}"),
            Self::HostInfo(msg) => write!(f, "failed to create host info: {msg}"),
            Self::PluginInstance(msg) => write!(f, "failed to create plugin instance: {msg}"),
            Self::Activation(msg) => write!(f, "failed to activate plugin: {msg}"),
            Self::StartProcessing(msg) => write!(f, "failed to start plugin processing: {msg}"),
            Self::Processing(msg) => write!(f, "plugin processing failed: {msg}"),
            Self::UnsupportedExtension(msg) => write!(f, "unsupported extension: {msg}"),
            Self::State(msg) => write!(f, "plugin state error: {msg}"),
        }
    }
}

impl std::error::Error for ClapHostError {}
