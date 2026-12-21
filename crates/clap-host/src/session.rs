use crate::bundle::{load_bundle_entries, select_plugin};
use crate::error::ClapHostError;
use crate::host::{CodebeatHost, CodebeatHostMainThread, CodebeatHostShared};
use crate::processor::{ClapPluginProcessor, NoteInputConfig};
use crate::types::{
    AudioConfig, AudioPortLayout, HostProfile, NegotiatedNoteDialect, NotePortLayout, PortLayout,
};
use clack_extensions::audio_ports::{
    AudioPortFlags, AudioPortInfoBuffer, PluginAudioPorts,
};
use clack_extensions::note_ports::{
    NoteDialect, NotePortInfo, NotePortInfoBuffer, PluginNotePorts,
};
use clack_host::prelude::*;
use std::path::Path;

/// Main-thread handle to one loaded CLAP plugin instance.
pub struct ClapPluginSession {
    instance: PluginInstance<CodebeatHost>,
    plugin_id: String,
    plugin_name: String,
    plugin_version: String,
    layout: PortLayout,
    note_input: Option<NoteInputConfig>,
    main_output_index: usize,
    config: PluginAudioConfiguration,
    profile: HostProfile,
}

impl ClapPluginSession {
    /// Loads a CLAP bundle (shared object or directory of shared objects), instantiates
    /// the selected plugin (first plugin if `plugin_id` is `None`), and discovers its ports.
    pub fn load(
        bundle_path: impl AsRef<Path>,
        plugin_id: Option<&str>,
        config: AudioConfig,
    ) -> Result<Self, ClapHostError> {
        let path = bundle_path.as_ref();
        let entries = load_bundle_entries(path)?;
        let selected = select_plugin(&entries, plugin_id)?;
        let entry = &entries[selected.entry_index];

        let host_info = HostInfo::new(
            "Codebeat",
            "Codebeat",
            "https://github.com/example/codebeat",
            env!("CARGO_PKG_VERSION"),
        )
        .map_err(|e| ClapHostError::HostInfo(format!("invalid host info: {e}")))?;

        let shared = CodebeatHostShared::new(selected.name.clone());
        let mut instance = PluginInstance::<CodebeatHost>::new(
            |_| shared,
            |shared| CodebeatHostMainThread::new(shared),
            entry,
            &selected.id,
            &host_info,
        )
        .map_err(|e| ClapHostError::PluginInstance(format!("{e}")))?;

        let (layout, note_input) = discover_ports(&mut instance);
        if layout.audio_outputs.is_empty() {
            return Err(ClapHostError::NoAudioOutput(format!(
                "plugin {:?} declares no audio output ports",
                selected.name
            )));
        }
        let main_output_index = layout
            .audio_outputs
            .iter()
            .position(|port| port.is_main)
            .unwrap_or(0);

        let audio_configuration = PluginAudioConfiguration {
            sample_rate: config.sample_rate,
            min_frames_count: config.min_frames_count,
            max_frames_count: config.max_frames_count,
        };
        audio_configuration.validate();

        Ok(Self {
            instance,
            plugin_id: selected.id.to_string_lossy().into_owned(),
            plugin_name: selected.name,
            plugin_version: selected.version,
            layout,
            note_input,
            main_output_index,
            config: audio_configuration,
            profile: HostProfile::default(),
        })
    }

    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    pub fn plugin_name(&self) -> &str {
        &self.plugin_name
    }

    pub fn plugin_version(&self) -> &str {
        &self.plugin_version
    }

    pub fn layout(&self) -> &PortLayout {
        &self.layout
    }

    /// Records the measured or cached behaviour profile for this session.
    ///
    /// The profile is copied into processors returned by [`Self::start`].
    pub fn set_profile(&mut self, profile: HostProfile) {
        self.profile = profile;
    }

    /// Activates and starts processing, returning the audio-thread handle.
    pub fn start(&mut self) -> Result<ClapPluginProcessor, ClapHostError> {
        let config = self.config;
        let stopped = self
            .instance
            .activate(|_shared, _main| (), config)
            .map_err(|e| ClapHostError::Activation(format!("{e}")))?;

        let started = match stopped.start_processing() {
            Ok(started) => started,
            Err(err) => {
                let message = format!("{err}");
                let stopped = err.into_stopped_processor();
                self.instance.deactivate(stopped);
                return Err(ClapHostError::StartProcessing(message));
            }
        };

        Ok(ClapPluginProcessor::new(
            started,
            self.layout.clone(),
            self.main_output_index,
            self.note_input,
            config.max_frames_count as usize,
            self.profile,
        ))
    }

    /// Stops processing and deactivates the plugin on the main thread.
    pub fn stop(&mut self, processor: ClapPluginProcessor) {
        let stopped = processor.stop();
        self.instance.deactivate(stopped);
    }
}

fn discover_ports(
    instance: &mut PluginInstance<CodebeatHost>,
) -> (PortLayout, Option<NoteInputConfig>) {
    let mut layout = PortLayout::default();
    let mut note_input = None;

    let handle = instance.plugin_handle();

    if let Some(audio_ports) = handle.get_extension::<PluginAudioPorts>() {
        collect_audio_ports(&audio_ports, &handle, true, &mut layout.audio_inputs);
        collect_audio_ports(&audio_ports, &handle, false, &mut layout.audio_outputs);
    }

    if let Some(note_ports) = handle.get_extension::<PluginNotePorts>() {
        collect_note_ports(
            &note_ports,
            &handle,
            true,
            &mut layout.note_inputs,
            &mut note_input,
        );
        collect_note_ports(
            &note_ports,
            &handle,
            false,
            &mut layout.note_outputs,
            &mut None,
        );
    }

    (layout, note_input)
}

fn collect_audio_ports(
    extension: &PluginAudioPorts,
    handle: &PluginMainThreadHandle<'_>,
    is_input: bool,
    destination: &mut Vec<AudioPortLayout>,
) {
    let count = extension.count(handle, is_input);
    for index in 0..count {
        let mut buffer = AudioPortInfoBuffer::new();
        if let Some(info) = extension.get(handle, index, is_input, &mut buffer) {
            destination.push(AudioPortLayout {
                id: info.id.get(),
                name: String::from_utf8_lossy(info.name)
                    .trim_end_matches('\0')
                    .to_string(),
                channel_count: info.channel_count,
                is_main: info.flags.contains(AudioPortFlags::IS_MAIN),
            });
        }
    }
}

fn collect_note_ports(
    extension: &PluginNotePorts,
    handle: &PluginMainThreadHandle<'_>,
    is_input: bool,
    destination: &mut Vec<NotePortLayout>,
    first_input: &mut Option<NoteInputConfig>,
) {
    let count = extension.count(handle, is_input);
    for index in 0..count {
        let mut buffer = NotePortInfoBuffer::new();
        if let Some(info) = extension.get(handle, index, is_input, &mut buffer) {
            let dialect = negotiate_dialect(&info);
            destination.push(NotePortLayout {
                id: info.id.get(),
                name: String::from_utf8_lossy(info.name)
                    .trim_end_matches('\0')
                    .to_string(),
                dialect,
            });
            if is_input && first_input.is_none() {
                *first_input = Some(NoteInputConfig {
                    port_index: index as u16,
                    dialect,
                });
            }
        }
    }
}

fn negotiate_dialect(info: &NotePortInfo<'_>) -> NegotiatedNoteDialect {
    fn supported_runtime(dialect: NoteDialect) -> Option<NegotiatedNoteDialect> {
        match dialect {
            NoteDialect::Clap => Some(NegotiatedNoteDialect::Clap),
            NoteDialect::Midi | NoteDialect::MidiMpe => Some(NegotiatedNoteDialect::Midi),
            NoteDialect::Midi2 => None,
        }
    }

    if let Some(preferred) = info.preferred_dialect
        && info.supported_dialects.supports(preferred)
            && let Some(dialect) = supported_runtime(preferred) {
                return dialect;
            }
    if info.supported_dialects.supports(NoteDialect::Clap) {
        return NegotiatedNoteDialect::Clap;
    }
    if info.supported_dialects.supports(NoteDialect::Midi) {
        return NegotiatedNoteDialect::Midi;
    }
    if info.supported_dialects.supports(NoteDialect::MidiMpe) {
        return NegotiatedNoteDialect::Midi;
    }
    NegotiatedNoteDialect::Clap
}
